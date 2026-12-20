//! Managed-run budget policy and reserve/settle ledger.
//!
//! A `RunBudget` is created once per top-level query run when managed agents
//! or a USD cap is active. Manager and executor loops reserve before dispatch
//! and settle with the provider's reported usage. The ledger also records
//! token counts for every model, so free-tier usage is tracked even when its
//! USD price is zero.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::{BudgetSplitPolicy, ManagedAgentConfig};
use crate::cost::ModelPricing;
use crate::types::UsageInfo;

const EPSILON: f64 = 1e-9;

/// Invalid managed-agent budget configuration.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BudgetConfigError {
    #[error("total budget must be a positive finite USD amount")]
    InvalidTotal,
    #[error("manager percentage must be between 1 and 100")]
    InvalidPercentage,
    #[error("percentage budget split requires total_budget_usd")]
    PercentageRequiresTotal,
    #[error("fixed manager cap must be a non-negative finite USD amount")]
    InvalidFixedManagerCap,
    #[error("fixed executor cap must be a non-negative finite USD amount")]
    InvalidFixedExecutorCap,
    #[error("max_concurrent_executors must be at least 1")]
    InvalidConcurrency,
}

/// Resolved limits for one run.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetPolicy {
    /// Effective outer USD cap (the smaller of the CLI and managed caps).
    pub total_usd: Option<f64>,
    /// Manager-only cap, when the split defines one.
    pub manager_cap_usd: Option<f64>,
    /// Aggregate executor pool cap. For a percentage split this is the
    /// remainder while the manager is active; unused manager allocation is
    /// returned to the outer total after `RunBudget::close_manager`.
    pub executor_pool_usd: Option<f64>,
    /// Per-executor cap from `FixedCaps`.
    pub executor_cap_each_usd: Option<f64>,
    /// Managed executor slot count. Zero means no managed concurrency limit.
    pub max_concurrent_executors: usize,
    percentage_split: bool,
}

impl BudgetPolicy {
    /// Validate a managed-agent configuration before it is saved.
    pub fn validate_managed_config(cfg: &ManagedAgentConfig) -> Result<(), BudgetConfigError> {
        if let Some(total) = cfg.total_budget_usd {
            if !total.is_finite() || total <= 0.0 {
                return Err(BudgetConfigError::InvalidTotal);
            }
        }
        if cfg.max_concurrent_executors == 0 {
            return Err(BudgetConfigError::InvalidConcurrency);
        }
        match &cfg.budget_split {
            BudgetSplitPolicy::SharedPool => Ok(()),
            BudgetSplitPolicy::Percentage { manager_pct } => {
                if !(1..=100).contains(manager_pct) {
                    return Err(BudgetConfigError::InvalidPercentage);
                }
                if cfg.total_budget_usd.is_none() {
                    return Err(BudgetConfigError::PercentageRequiresTotal);
                }
                Ok(())
            }
            BudgetSplitPolicy::FixedCaps {
                manager_usd,
                executor_usd,
            } => {
                if !manager_usd.is_finite() || *manager_usd < 0.0 {
                    return Err(BudgetConfigError::InvalidFixedManagerCap);
                }
                if !executor_usd.is_finite() || *executor_usd < 0.0 {
                    return Err(BudgetConfigError::InvalidFixedExecutorCap);
                }
                if !(manager_usd + executor_usd).is_finite() {
                    return Err(BudgetConfigError::InvalidTotal);
                }
                Ok(())
            }
        }
    }

    /// Resolve the policy for a query run.
    ///
    /// A disabled managed configuration contributes no constraints. When a
    /// managed configuration is enabled, the CLI cap folds into the effective
    /// outer cap as the smaller positive value.
    pub fn resolve(
        managed: Option<&ManagedAgentConfig>,
        cli_cap: Option<f64>,
    ) -> Result<Option<Self>, BudgetConfigError> {
        if let Some(cap) = cli_cap {
            if !cap.is_finite() || cap <= 0.0 {
                return Err(BudgetConfigError::InvalidTotal);
            }
        }

        let Some(cfg) = managed.filter(|c| c.enabled) else {
            return Ok(cli_cap.map(|total| Self {
                total_usd: Some(total),
                manager_cap_usd: Some(total),
                executor_pool_usd: Some(total),
                executor_cap_each_usd: None,
                max_concurrent_executors: 0,
                percentage_split: false,
            }));
        };

        Self::validate_managed_config(cfg)?;
        let effective_total = match (cfg.total_budget_usd, cli_cap) {
            (Some(managed_total), Some(cli)) => Some(managed_total.min(cli)),
            (Some(managed_total), None) => Some(managed_total),
            (None, Some(cli)) => Some(cli),
            (None, None) => None,
        };

        let (manager_cap_usd, executor_pool_usd, executor_cap_each_usd, percentage_split) =
            match &cfg.budget_split {
                BudgetSplitPolicy::SharedPool => (None, effective_total, None, false),
                BudgetSplitPolicy::Percentage { manager_pct } => {
                    let base = effective_total.ok_or(BudgetConfigError::PercentageRequiresTotal)?;
                    let manager = base * f64::from(*manager_pct) / 100.0;
                    (Some(manager), Some((base - manager).max(0.0)), None, true)
                }
                BudgetSplitPolicy::FixedCaps {
                    manager_usd,
                    executor_usd,
                } => (
                    Some(*manager_usd),
                    Some(*executor_usd),
                    Some(*executor_usd),
                    false,
                ),
            };

        // Fixed caps without a total still bound combined spend to their sum.
        let total_usd = match &cfg.budget_split {
            BudgetSplitPolicy::FixedCaps {
                manager_usd,
                executor_usd,
            } if effective_total.is_none() => Some(manager_usd + executor_usd),
            _ => effective_total,
        };

        Ok(Some(Self {
            total_usd,
            manager_cap_usd,
            executor_pool_usd,
            executor_cap_each_usd,
            max_concurrent_executors: cfg.max_concurrent_executors as usize,
            percentage_split,
        }))
    }
}

/// Which part of a managed run spends a request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BudgetRole {
    Manager,
    Executor {
        id: String,
        parent_request: Option<String>,
    },
}

impl BudgetRole {
    /// Stable label used in errors and status messages.
    pub fn label(&self) -> String {
        match self {
            Self::Manager => "manager".to_string(),
            Self::Executor { id, .. } => format!("executor {id}"),
        }
    }
}

impl fmt::Display for BudgetRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Which limit was reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetScope {
    Total,
    Manager,
    ExecutorPool,
    Executor(String),
}

impl fmt::Display for BudgetScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Total => f.write_str("total USD budget"),
            Self::Manager => f.write_str("manager USD budget"),
            Self::ExecutorPool => f.write_str("executor pool USD budget"),
            Self::Executor(id) => write!(f, "executor {id} USD budget"),
        }
    }
}

/// A refused or completed-over-limit budget check.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetLimitExceeded {
    pub role: BudgetRole,
    pub scope: BudgetScope,
    pub spent_usd: f64,
    pub reserved_usd: f64,
    pub limit_usd: f64,
}

impl fmt::Display for BudgetLimitExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.reserved_usd > 0.0 {
            write!(
                f,
                "{} exceeded {}: spent ${:.4} + reserved ${:.4} of ${:.4}",
                self.role, self.scope, self.spent_usd, self.reserved_usd, self.limit_usd
            )
        } else {
            write!(
                f,
                "{} exceeded {}: spent ${:.4} of ${:.4}",
                self.role, self.scope, self.spent_usd, self.limit_usd
            )
        }
    }
}

/// Concurrency refusal from the managed executor semaphore.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("max concurrent executors reached ({max})")]
pub struct BudgetConcurrencyError {
    pub max: usize,
}

/// Token counters stored by the budget ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub reasoning_tokens: u64,
}

impl BudgetTokenUsage {
    fn from_usage(usage: &UsageInfo) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            reasoning_tokens: usage.reasoning_tokens,
        }
    }

    fn add(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_creation_input_tokens = self
            .cache_creation_input_tokens
            .saturating_add(other.cache_creation_input_tokens);
        self.cache_read_input_tokens = self
            .cache_read_input_tokens
            .saturating_add(other.cache_read_input_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
    }

    /// Total tokens across input, output, cache creation, and cache reads.
    pub fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_creation_input_tokens)
            .saturating_add(self.cache_read_input_tokens)
    }
}

/// Read-only view of the run ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetSnapshot {
    pub total_spent_usd: f64,
    pub manager_spent_usd: f64,
    pub executors_spent_usd: f64,
    pub reserved_usd: f64,
    pub total_limit_usd: Option<f64>,
    pub manager_limit_usd: Option<f64>,
    pub executor_pool_limit_usd: Option<f64>,
    pub tokens: BudgetTokenUsage,
    pub active_executors: usize,
    pub max_concurrent_executors: usize,
}

#[derive(Debug, Clone)]
struct Reservation {
    role: BudgetRole,
    cost_usd: f64,
    model: String,
}

#[derive(Debug)]
struct Ledger {
    manager_spent_usd: f64,
    executors_spent_usd: f64,
    per_executor_spent_usd: HashMap<String, f64>,
    reservations: HashMap<u64, Reservation>,
    next_id: u64,
    manager_closed: bool,
    tokens: BudgetTokenUsage,
    tokens_by_model: HashMap<String, BudgetTokenUsage>,
}

impl Ledger {
    fn new() -> Self {
        Self {
            manager_spent_usd: 0.0,
            executors_spent_usd: 0.0,
            per_executor_spent_usd: HashMap::new(),
            reservations: HashMap::new(),
            next_id: 1,
            manager_closed: false,
            tokens: BudgetTokenUsage::default(),
            tokens_by_model: HashMap::new(),
        }
    }

    fn role_reserved(&self, role: &BudgetRole) -> f64 {
        self.reservations
            .values()
            .filter(|r| &r.role == role)
            .map(|r| r.cost_usd)
            .sum()
    }

    fn reserved_total(&self) -> f64 {
        self.reservations.values().map(|r| r.cost_usd).sum()
    }

    fn reserved_executors(&self) -> f64 {
        self.reservations
            .values()
            .filter(|r| matches!(r.role, BudgetRole::Executor { .. }))
            .map(|r| r.cost_usd)
            .sum()
    }

    fn reserved_for_executor(&self, id: &str) -> f64 {
        self.reservations
            .values()
            .filter(|r| matches!(&r.role, BudgetRole::Executor { id: rid, .. } if rid == id))
            .map(|r| r.cost_usd)
            .sum()
    }

    fn executor_pool_limit(&self, policy: &BudgetPolicy) -> Option<f64> {
        if policy.percentage_split && self.manager_closed {
            policy.total_usd
        } else {
            policy.executor_pool_usd
        }
    }

    fn limit_exceeded(
        &self,
        policy: &BudgetPolicy,
        role: &BudgetRole,
        additional_cost: f64,
    ) -> Option<BudgetLimitExceeded> {
        let total_spent = self.manager_spent_usd + self.executors_spent_usd;
        let total_reserved = self.reserved_total();
        if let Some(limit) = policy.total_usd {
            if total_spent + total_reserved + additional_cost > limit + EPSILON {
                return Some(BudgetLimitExceeded {
                    role: role.clone(),
                    scope: BudgetScope::Total,
                    spent_usd: total_spent,
                    reserved_usd: total_reserved,
                    limit_usd: limit,
                });
            }
        }

        match role {
            BudgetRole::Manager => {
                if let Some(limit) = policy.manager_cap_usd {
                    let reserved = self.role_reserved(role);
                    if self.manager_spent_usd + reserved + additional_cost > limit + EPSILON {
                        return Some(BudgetLimitExceeded {
                            role: role.clone(),
                            scope: BudgetScope::Manager,
                            spent_usd: self.manager_spent_usd,
                            reserved_usd: reserved,
                            limit_usd: limit,
                        });
                    }
                }
            }
            BudgetRole::Executor { id, .. } => {
                if let Some(limit) = policy.executor_cap_each_usd {
                    let spent = *self.per_executor_spent_usd.get(id).unwrap_or(&0.0);
                    let reserved = self.reserved_for_executor(id);
                    if spent + reserved + additional_cost > limit + EPSILON {
                        return Some(BudgetLimitExceeded {
                            role: role.clone(),
                            scope: BudgetScope::Executor(id.clone()),
                            spent_usd: spent,
                            reserved_usd: reserved,
                            limit_usd: limit,
                        });
                    }
                }
                if let Some(limit) = self.executor_pool_limit(policy) {
                    let reserved = self.reserved_executors();
                    if self.executors_spent_usd + reserved + additional_cost > limit + EPSILON {
                        return Some(BudgetLimitExceeded {
                            role: role.clone(),
                            scope: BudgetScope::ExecutorPool,
                            spent_usd: self.executors_spent_usd,
                            reserved_usd: reserved,
                            limit_usd: limit,
                        });
                    }
                }
            }
        }
        None
    }

    fn spent_limit_reached(
        &self,
        policy: &BudgetPolicy,
        role: &BudgetRole,
    ) -> Option<BudgetLimitExceeded> {
        let reached = |spent: f64, limit: f64| {
            spent > limit + EPSILON || (limit > 0.0 && spent + EPSILON >= limit)
        };
        let total_spent = self.manager_spent_usd + self.executors_spent_usd;
        if let Some(limit) = policy.total_usd {
            if reached(total_spent, limit) {
                return Some(BudgetLimitExceeded {
                    role: role.clone(),
                    scope: BudgetScope::Total,
                    spent_usd: total_spent,
                    reserved_usd: 0.0,
                    limit_usd: limit,
                });
            }
        }
        match role {
            BudgetRole::Manager => {
                if let Some(limit) = policy.manager_cap_usd {
                    if reached(self.manager_spent_usd, limit) {
                        return Some(BudgetLimitExceeded {
                            role: role.clone(),
                            scope: BudgetScope::Manager,
                            spent_usd: self.manager_spent_usd,
                            reserved_usd: 0.0,
                            limit_usd: limit,
                        });
                    }
                }
            }
            BudgetRole::Executor { id, .. } => {
                if let Some(limit) = policy.executor_cap_each_usd {
                    let spent = *self.per_executor_spent_usd.get(id).unwrap_or(&0.0);
                    if reached(spent, limit) {
                        return Some(BudgetLimitExceeded {
                            role: role.clone(),
                            scope: BudgetScope::Executor(id.clone()),
                            spent_usd: spent,
                            reserved_usd: 0.0,
                            limit_usd: limit,
                        });
                    }
                }
                if let Some(limit) = self.executor_pool_limit(policy) {
                    if reached(self.executors_spent_usd, limit) {
                        return Some(BudgetLimitExceeded {
                            role: role.clone(),
                            scope: BudgetScope::ExecutorPool,
                            spent_usd: self.executors_spent_usd,
                            reserved_usd: 0.0,
                            limit_usd: limit,
                        });
                    }
                }
            }
        }
        None
    }
}

/// Result of settling one reserved request.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetSettlement {
    pub charged_usd: f64,
    pub charged_tokens: BudgetTokenUsage,
    /// Set when the settled charge reached or exceeded a limit.
    pub over_limit: Option<BudgetLimitExceeded>,
}

/// Shared ledger and executor semaphore for one managed run.
#[derive(Debug)]
pub struct RunBudget {
    policy: BudgetPolicy,
    ledger: Mutex<Ledger>,
    slots: Option<Arc<Semaphore>>,
}

impl RunBudget {
    pub fn new(policy: BudgetPolicy) -> Self {
        let slots = (policy.max_concurrent_executors > 0)
            .then(|| Arc::new(Semaphore::new(policy.max_concurrent_executors)));
        Self {
            policy,
            ledger: Mutex::new(Ledger::new()),
            slots,
        }
    }

    /// Reserve the maximum estimated cost of one request before dispatch.
    pub fn reserve(
        self: &Arc<Self>,
        role: BudgetRole,
        model: impl Into<String>,
        pricing: ModelPricing,
        estimated_input_tokens: u64,
        max_output_tokens: u32,
    ) -> Result<BudgetLease, BudgetLimitExceeded> {
        let model = model.into();
        let reserved_usd = (estimated_input_tokens as f64 * pricing.input_per_mtk
            + f64::from(max_output_tokens) * pricing.output_per_mtk)
            / 1_000_000.0;

        let mut ledger = self.ledger.lock();
        if let Some(exceeded) = ledger.limit_exceeded(&self.policy, &role, reserved_usd) {
            return Err(exceeded);
        }
        let id = ledger.next_id;
        ledger.next_id = ledger.next_id.saturating_add(1);
        ledger.reservations.insert(
            id,
            Reservation {
                role: role.clone(),
                cost_usd: reserved_usd,
                model,
            },
        );
        Ok(BudgetLease {
            budget: Arc::clone(self),
            id,
            role,
            pricing,
            estimated_input_tokens,
            max_output_tokens,
            reserved_usd,
            settled: false,
        })
    }

    fn release(&self, id: u64) {
        self.ledger.lock().reservations.remove(&id);
    }

    fn settle(&self, lease: &BudgetLease, usage: &UsageInfo) -> BudgetSettlement {
        let reported_tokens = usage
            .input_tokens
            .saturating_add(usage.output_tokens)
            .saturating_add(usage.cache_creation_input_tokens)
            .saturating_add(usage.cache_read_input_tokens);
        let (charged_usd, charged_tokens) = if reported_tokens == 0 {
            let fallback = UsageInfo {
                input_tokens: lease.estimated_input_tokens,
                output_tokens: u64::from(lease.max_output_tokens),
                ..Default::default()
            };
            (lease.reserved_usd, BudgetTokenUsage::from_usage(&fallback))
        } else {
            let cost = (usage.input_tokens as f64 * lease.pricing.input_per_mtk
                + usage.output_tokens as f64 * lease.pricing.output_per_mtk
                + usage.cache_creation_input_tokens as f64 * lease.pricing.cache_creation_per_mtk
                + usage.cache_read_input_tokens as f64 * lease.pricing.cache_read_per_mtk)
                / 1_000_000.0;
            (cost, BudgetTokenUsage::from_usage(usage))
        };

        let mut ledger = self.ledger.lock();
        let reservation = ledger.reservations.remove(&lease.id);
        match &lease.role {
            BudgetRole::Manager => ledger.manager_spent_usd += charged_usd,
            BudgetRole::Executor { id, .. } => {
                ledger.executors_spent_usd += charged_usd;
                *ledger
                    .per_executor_spent_usd
                    .entry(id.clone())
                    .or_insert(0.0) += charged_usd;
            }
        }
        ledger.tokens.add(&charged_tokens);
        if let Some(model) = reservation.as_ref().map(|r| r.model.as_str()) {
            ledger
                .tokens_by_model
                .entry(model.to_string())
                .or_default()
                .add(&charged_tokens);
        }
        let over_limit = ledger.spent_limit_reached(&self.policy, &lease.role);
        BudgetSettlement {
            charged_usd,
            charged_tokens,
            over_limit,
        }
    }

    /// Return unused percentage-split manager allocation to the shared total.
    pub fn close_manager(&self) {
        self.ledger.lock().manager_closed = true;
    }

    /// Try to take one managed executor slot. Returns `Ok(None)` when this
    /// policy has no managed concurrency limit.
    pub fn try_acquire_executor_slot(
        self: &Arc<Self>,
    ) -> Result<Option<OwnedSemaphorePermit>, BudgetConcurrencyError> {
        let Some(slots) = self.slots.as_ref() else {
            return Ok(None);
        };
        match Arc::clone(slots).try_acquire_owned() {
            Ok(permit) => Ok(Some(permit)),
            Err(_) => Err(BudgetConcurrencyError {
                max: self.policy.max_concurrent_executors,
            }),
        }
    }

    /// Live ledger snapshot.
    pub fn snapshot(&self) -> BudgetSnapshot {
        let ledger = self.ledger.lock();
        let total_spent_usd = ledger.manager_spent_usd + ledger.executors_spent_usd;
        let active_executors = self.slots.as_ref().map_or(0, |s| {
            self.policy.max_concurrent_executors - s.available_permits()
        });
        BudgetSnapshot {
            total_spent_usd,
            manager_spent_usd: ledger.manager_spent_usd,
            executors_spent_usd: ledger.executors_spent_usd,
            reserved_usd: ledger.reserved_total(),
            total_limit_usd: self.policy.total_usd,
            manager_limit_usd: self.policy.manager_cap_usd,
            executor_pool_limit_usd: ledger.executor_pool_limit(&self.policy),
            tokens: ledger.tokens,
            active_executors,
            max_concurrent_executors: self.policy.max_concurrent_executors,
        }
    }

    /// Recorded tokens per model, including free-tier usage.
    pub fn tokens_by_model(&self) -> HashMap<String, BudgetTokenUsage> {
        self.ledger.lock().tokens_by_model.clone()
    }
}

/// Active reservation for one provider dispatch. Dropping an unsettled lease
/// releases the reservation.
#[derive(Debug)]
pub struct BudgetLease {
    budget: Arc<RunBudget>,
    id: u64,
    role: BudgetRole,
    pricing: ModelPricing,
    estimated_input_tokens: u64,
    max_output_tokens: u32,
    reserved_usd: f64,
    settled: bool,
}

impl BudgetLease {
    pub fn role(&self) -> &BudgetRole {
        &self.role
    }

    pub fn reserved_usd(&self) -> f64 {
        self.reserved_usd
    }

    /// Replace the reservation with the actual charge (or the reservation
    /// itself when the provider reported no usage).
    pub fn settle(mut self, usage: &UsageInfo) -> BudgetSettlement {
        self.settled = true;
        self.budget.settle(&self, usage)
    }
}

impl Drop for BudgetLease {
    fn drop(&mut self) {
        if !self.settled {
            self.budget.release(self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn managed(enabled: bool) -> ManagedAgentConfig {
        ManagedAgentConfig {
            enabled,
            manager_model: "anthropic/claude-opus-4-6".to_string(),
            executor_model: "anthropic/claude-sonnet-4-6".to_string(),
            executor_max_turns: 10,
            max_concurrent_executors: 2,
            budget_split: BudgetSplitPolicy::SharedPool,
            total_budget_usd: Some(10.0),
            preset_name: None,
            executor_isolation: false,
        }
    }

    fn usage(input: u64, output: u64) -> UsageInfo {
        UsageInfo {
            input_tokens: input,
            output_tokens: output,
            ..Default::default()
        }
    }

    fn executor(id: &str) -> BudgetRole {
        BudgetRole::Executor {
            id: id.to_string(),
            parent_request: None,
        }
    }

    #[test]
    fn shared_pool_keeps_one_outer_cap() {
        let policy = BudgetPolicy::resolve(Some(&managed(true)), None)
            .expect("valid")
            .expect("active");
        assert_eq!(policy.total_usd, Some(10.0));
        assert_eq!(policy.manager_cap_usd, None);
        assert_eq!(policy.executor_pool_usd, Some(10.0));
        assert_eq!(policy.max_concurrent_executors, 2);
    }

    #[test]
    fn disabled_managed_config_ignores_its_limits() {
        let mut cfg = managed(false);
        cfg.total_budget_usd = Some(10.0);
        assert!(BudgetPolicy::resolve(Some(&cfg), None)
            .expect("disabled config is inert")
            .is_none());
        let policy = BudgetPolicy::resolve(Some(&cfg), Some(2.0))
            .expect("valid cli cap")
            .expect("active");
        assert_eq!(policy.total_usd, Some(2.0));
    }

    #[test]
    fn percentage_split_derives_manager_and_executor_pools() {
        for pct in [1u8, 100] {
            let mut cfg = managed(true);
            cfg.budget_split = BudgetSplitPolicy::Percentage { manager_pct: pct };
            let policy = BudgetPolicy::resolve(Some(&cfg), None)
                .expect("valid")
                .expect("active");
            let manager = 10.0 * f64::from(pct) / 100.0;
            assert!((policy.manager_cap_usd.unwrap() - manager).abs() < 1e-9);
            assert!((policy.executor_pool_usd.unwrap() - (10.0 - manager)).abs() < 1e-9);
        }
    }

    #[test]
    fn percentage_split_requires_total_and_valid_percentage() {
        let mut cfg = managed(true);
        cfg.total_budget_usd = None;
        cfg.budget_split = BudgetSplitPolicy::Percentage { manager_pct: 20 };
        assert_eq!(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap_err(),
            BudgetConfigError::PercentageRequiresTotal
        );
        cfg.total_budget_usd = Some(10.0);
        for pct in [0u8, 101] {
            cfg.budget_split = BudgetSplitPolicy::Percentage { manager_pct: pct };
            assert_eq!(
                BudgetPolicy::resolve(Some(&cfg), None).unwrap_err(),
                BudgetConfigError::InvalidPercentage
            );
        }
    }

    #[test]
    fn cli_cap_folds_into_the_smaller_outer_cap() {
        let policy = BudgetPolicy::resolve(Some(&managed(true)), Some(4.0))
            .expect("valid")
            .expect("active");
        assert_eq!(policy.total_usd, Some(4.0));
        let mut cfg = managed(true);
        cfg.total_budget_usd = Some(3.0);
        let policy = BudgetPolicy::resolve(Some(&cfg), Some(4.0))
            .expect("valid")
            .expect("active");
        assert_eq!(policy.total_usd, Some(3.0));
    }

    #[test]
    fn fixed_caps_work_with_and_without_a_total() {
        let mut cfg = managed(true);
        cfg.total_budget_usd = None;
        cfg.budget_split = BudgetSplitPolicy::FixedCaps {
            manager_usd: 1.0,
            executor_usd: 2.0,
        };
        let policy = BudgetPolicy::resolve(Some(&cfg), None)
            .expect("valid")
            .expect("active");
        assert_eq!(policy.total_usd, Some(3.0));
        assert_eq!(policy.manager_cap_usd, Some(1.0));
        assert_eq!(policy.executor_pool_usd, Some(2.0));
        assert_eq!(policy.executor_cap_each_usd, Some(2.0));

        cfg.total_budget_usd = Some(5.0);
        let policy = BudgetPolicy::resolve(Some(&cfg), None)
            .expect("valid")
            .expect("active");
        assert_eq!(policy.total_usd, Some(5.0));
        let policy = BudgetPolicy::resolve(Some(&cfg), Some(2.0))
            .expect("valid")
            .expect("active");
        assert_eq!(policy.total_usd, Some(2.0));
    }

    #[test]
    fn validation_rejects_non_finite_negative_and_zero_values() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            let mut cfg = managed(true);
            cfg.total_budget_usd = Some(bad);
            assert_eq!(
                BudgetPolicy::resolve(Some(&cfg), None).unwrap_err(),
                BudgetConfigError::InvalidTotal
            );
            assert!(BudgetPolicy::resolve(None, Some(bad)).is_err());
        }
        let mut cfg = managed(true);
        cfg.max_concurrent_executors = 0;
        assert_eq!(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap_err(),
            BudgetConfigError::InvalidConcurrency
        );
        cfg = managed(true);
        cfg.budget_split = BudgetSplitPolicy::FixedCaps {
            manager_usd: -0.1,
            executor_usd: 1.0,
        };
        assert_eq!(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap_err(),
            BudgetConfigError::InvalidFixedManagerCap
        );
        cfg.budget_split = BudgetSplitPolicy::FixedCaps {
            manager_usd: 0.0,
            executor_usd: f64::NAN,
        };
        assert_eq!(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap_err(),
            BudgetConfigError::InvalidFixedExecutorCap
        );
    }

    #[test]
    fn reserve_blocks_before_dispatch_and_drop_releases() {
        let budget = Arc::new(RunBudget::new(
            BudgetPolicy::resolve(None, Some(0.01)).unwrap().unwrap(),
        ));
        // 1M input tokens at $3/M = $3, far above the $0.01 cap.
        assert!(budget
            .reserve(
                BudgetRole::Manager,
                "sonnet",
                ModelPricing::SONNET,
                1_000_000,
                10
            )
            .is_err());
        let lease = budget
            .reserve(BudgetRole::Manager, "sonnet", ModelPricing::SONNET, 100, 10)
            .expect("small reservation fits");
        assert!(lease.reserved_usd() > 0.0);
        assert!(budget
            .reserve(
                BudgetRole::Manager,
                "sonnet",
                ModelPricing::SONNET,
                1_000_000,
                10
            )
            .is_err());
        drop(lease);
        assert_eq!(budget.snapshot().reserved_usd, 0.0);
        assert!(budget
            .reserve(BudgetRole::Manager, "sonnet", ModelPricing::SONNET, 100, 10)
            .is_ok());
    }

    #[test]
    fn settle_charges_actual_usage_and_reports_limit_reached() {
        let budget = Arc::new(RunBudget::new(
            BudgetPolicy::resolve(None, Some(0.001)).unwrap().unwrap(),
        ));
        let lease = budget
            .reserve(BudgetRole::Manager, "sonnet", ModelPricing::SONNET, 100, 10)
            .expect("fits");
        let settled = lease.settle(&usage(500, 100));
        let expected = (500.0 * 3.0 + 100.0 * 15.0) / 1_000_000.0;
        assert!((settled.charged_usd - expected).abs() < 1e-12);
        let snap = budget.snapshot();
        assert!((snap.total_spent_usd - expected).abs() < 1e-12);
        assert_eq!(snap.reserved_usd, 0.0);
        assert_eq!(snap.tokens.input_tokens, 500);
        assert_eq!(snap.tokens.output_tokens, 100);
    }

    #[test]
    fn free_pricing_charges_zero_but_records_tokens() {
        let budget = Arc::new(RunBudget::new(
            BudgetPolicy::resolve(None, Some(0.001)).unwrap().unwrap(),
        ));
        let lease = budget
            .reserve(
                BudgetRole::Manager,
                "free/auto",
                ModelPricing::FREE,
                1000,
                500,
            )
            .expect("free always fits");
        let settled = lease.settle(&usage(1234, 567));
        assert_eq!(settled.charged_usd, 0.0);
        assert!(settled.over_limit.is_none());
        let snap = budget.snapshot();
        assert_eq!(snap.total_spent_usd, 0.0);
        assert_eq!(snap.tokens.total(), 1801);
        let by_model = budget.tokens_by_model();
        assert_eq!(by_model["free/auto"].total(), 1801);
    }

    #[test]
    fn percentage_split_caps_manager_and_releases_unused_share_after_close() {
        let mut cfg = managed(true);
        cfg.budget_split = BudgetSplitPolicy::Percentage { manager_pct: 20 };
        let budget = Arc::new(RunBudget::new(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap().unwrap(),
        ));
        let manager_lease = budget
            .reserve(BudgetRole::Manager, "sonnet", ModelPricing::SONNET, 0, 0)
            .unwrap();
        assert!((manager_lease.reserved_usd() - 0.0).abs() < 1e-12);
        // Manager cap is $2; a $3 reservation must fail.
        assert!(budget
            .reserve(
                BudgetRole::Manager,
                "sonnet",
                ModelPricing::SONNET,
                1_000_000,
                0
            )
            .is_err());
        // Executors get 80% of $10 = $8 while the manager is active.
        let exec_role = executor("e1");
        assert!(budget
            .reserve(
                exec_role.clone(),
                "sonnet",
                ModelPricing::SONNET,
                2_700_000,
                0
            )
            .is_err());
        let exec_lease = budget
            .reserve(
                exec_role.clone(),
                "sonnet",
                ModelPricing::SONNET,
                2_000_000,
                0,
            )
            .expect("$6 fits in the $8 executor pool");
        drop(manager_lease);
        drop(exec_lease);
        budget.close_manager();
        assert_eq!(budget.snapshot().executor_pool_limit_usd, Some(10.0));
        assert!(budget
            .reserve(
                exec_role.clone(),
                "sonnet",
                ModelPricing::SONNET,
                3_400_000,
                0
            )
            .is_err());
        let lease = budget
            .reserve(exec_role, "sonnet", ModelPricing::SONNET, 2_700_000, 0)
            .expect("$8.10 fits after unused manager share returns");
        drop(lease);
    }

    #[test]
    fn fixed_caps_bound_each_role_and_the_outer_total() {
        let mut cfg = managed(true);
        cfg.total_budget_usd = None;
        cfg.budget_split = BudgetSplitPolicy::FixedCaps {
            manager_usd: 1.0,
            executor_usd: 2.0,
        };
        let budget = Arc::new(RunBudget::new(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap().unwrap(),
        ));
        let manager = BudgetRole::Manager;
        assert!(budget
            .reserve(manager.clone(), "sonnet", ModelPricing::SONNET, 400_000, 0)
            .is_err());
        let m = budget
            .reserve(manager, "sonnet", ModelPricing::SONNET, 300_000, 0)
            .expect("$0.90 fits manager $1 cap");
        let exec = executor("e1");
        assert!(budget
            .reserve(exec.clone(), "sonnet", ModelPricing::SONNET, 700_000, 0)
            .is_err());
        let e = budget
            .reserve(exec, "sonnet", ModelPricing::SONNET, 600_000, 0)
            .expect("$1.80 fits executor $2 cap");
        drop(m);
        drop(e);
    }

    #[test]
    fn managed_executor_slots_fail_fast_and_release_on_drop() {
        let mut cfg = managed(true);
        cfg.max_concurrent_executors = 2;
        let budget = Arc::new(RunBudget::new(
            BudgetPolicy::resolve(Some(&cfg), None).unwrap().unwrap(),
        ));
        let p1 = budget
            .try_acquire_executor_slot()
            .expect("first slot")
            .expect("managed limit returns permit");
        let p2 = budget
            .try_acquire_executor_slot()
            .expect("second slot")
            .expect("managed limit returns permit");
        let err = budget.try_acquire_executor_slot().unwrap_err();
        assert_eq!(err.max, 2);
        assert_eq!(budget.snapshot().active_executors, 2);
        drop(p1);
        assert_eq!(budget.snapshot().active_executors, 1);
        let p3 = budget
            .try_acquire_executor_slot()
            .expect("released slot is reusable");
        assert!(p3.is_some());
        drop(p2);
        drop(p3);
        assert_eq!(budget.snapshot().active_executors, 0);
    }
}
