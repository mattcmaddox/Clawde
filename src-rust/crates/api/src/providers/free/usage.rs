//! Lifetime free-mode usage ledger.
//!
//! One successful free dispatch adds its request and token counts to
//! `state_dir()/free-usage.json`. The file stores counters only; savings are
//! derived at read time from the named Claude Sonnet list-price baseline so a
//! price update does not need a migration. A missing or corrupt file reads as
//! zero totals, and the next successful dispatch replaces it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use clawde_core::cost::ModelPricing;
use clawde_core::types::UsageInfo;
use serde::{Deserialize, Serialize};

use super::{with_state_file_lock, write_private_json_contents};

/// Baseline used to estimate what free-mode traffic would have cost on a
/// paid list-price model.
pub const FREE_USAGE_BASELINE_MODEL: &str = "anthropic/claude-sonnet-4-6";

const FREE_USAGE_LEDGER_VERSION: u32 = 1;

static FREE_USAGE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Stored token and request counters for one upstream or for all upstreams.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeUsageCounters {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl FreeUsageCounters {
    fn record(&mut self, usage: &UsageInfo) {
        self.requests = self.requests.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(usage.cache_creation_input_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(usage.cache_read_input_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(usage.reasoning_tokens);
    }

    fn merge(&mut self, other: &Self) {
        self.requests = self.requests.saturating_add(other.requests);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
    }

    fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_creation_tokens)
            .saturating_add(self.cache_read_tokens)
    }

    fn estimated_savings_usd(&self) -> f64 {
        let pricing = ModelPricing::SONNET;
        let cost = self.input_tokens as f64 * pricing.input_per_mtk
            + self.output_tokens as f64 * pricing.output_per_mtk
            + self.cache_creation_tokens as f64 * pricing.cache_creation_per_mtk
            + self.cache_read_tokens as f64 * pricing.cache_read_per_mtk;
        cost / 1_000_000.0
    }
}

/// One public counter row with its derived total and estimated savings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct FreeUsageRow {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub estimated_savings_usd: f64,
}

impl From<&FreeUsageCounters> for FreeUsageRow {
    fn from(counters: &FreeUsageCounters) -> Self {
        Self {
            requests: counters.requests,
            input_tokens: counters.input_tokens,
            output_tokens: counters.output_tokens,
            cache_creation_tokens: counters.cache_creation_tokens,
            cache_read_tokens: counters.cache_read_tokens,
            reasoning_tokens: counters.reasoning_tokens,
            total_tokens: counters.total_tokens(),
            estimated_savings_usd: counters.estimated_savings_usd(),
        }
    }
}

/// The named list-price model used as the savings baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreeUsageBaseline {
    pub model: String,
    pub input_usd_per_million: f64,
    pub output_usd_per_million: f64,
    pub cache_creation_usd_per_million: f64,
    pub cache_read_usd_per_million: f64,
}

impl FreeUsageBaseline {
    fn sonnet() -> Self {
        let pricing = ModelPricing::SONNET;
        Self {
            model: FREE_USAGE_BASELINE_MODEL.to_string(),
            input_usd_per_million: pricing.input_per_mtk,
            output_usd_per_million: pricing.output_per_mtk,
            cache_creation_usd_per_million: pricing.cache_creation_per_mtk,
            cache_read_usd_per_million: pricing.cache_read_per_mtk,
        }
    }
}

/// Snapshot returned to `/stats` and `/status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreeUsageSnapshot {
    pub baseline: FreeUsageBaseline,
    pub totals: FreeUsageRow,
    pub estimated_savings_usd: f64,
    pub upstreams: BTreeMap<String, FreeUsageRow>,
}

impl Default for FreeUsageSnapshot {
    fn default() -> Self {
        Self {
            baseline: FreeUsageBaseline::sonnet(),
            totals: FreeUsageRow::default(),
            estimated_savings_usd: 0.0,
            upstreams: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FreeUsageLedger {
    #[serde(default = "default_ledger_version")]
    version: u32,
    #[serde(default = "default_ledger_baseline")]
    baseline: String,
    #[serde(default)]
    upstreams: BTreeMap<String, FreeUsageCounters>,
}

fn default_ledger_version() -> u32 {
    FREE_USAGE_LEDGER_VERSION
}

fn default_ledger_baseline() -> String {
    FREE_USAGE_BASELINE_MODEL.to_string()
}

impl Default for FreeUsageLedger {
    fn default() -> Self {
        Self {
            version: FREE_USAGE_LEDGER_VERSION,
            baseline: default_ledger_baseline(),
            upstreams: BTreeMap::new(),
        }
    }
}

fn free_usage_path() -> PathBuf {
    clawde_core::config::Settings::state_dir().join("free-usage.json")
}

fn read_ledger(path: &Path) -> FreeUsageLedger {
    let Ok(json) = std::fs::read_to_string(path) else {
        return FreeUsageLedger::default();
    };
    let mut ledger: FreeUsageLedger =
        serde_json::from_str(&json).unwrap_or_else(|_| FreeUsageLedger::default());
    // The stored name is informational; the current price table is the source
    // of truth so a price correction takes effect on the next read.
    ledger.version = FREE_USAGE_LEDGER_VERSION;
    ledger.baseline = default_ledger_baseline();
    ledger
}

fn snapshot_from_ledger(ledger: &FreeUsageLedger) -> FreeUsageSnapshot {
    let mut totals = FreeUsageCounters::default();
    let mut upstreams = BTreeMap::new();
    for (id, counters) in &ledger.upstreams {
        totals.merge(counters);
        upstreams.insert(id.clone(), FreeUsageRow::from(counters));
    }
    let totals_row = FreeUsageRow::from(&totals);
    FreeUsageSnapshot {
        baseline: FreeUsageBaseline::sonnet(),
        totals: totals_row,
        estimated_savings_usd: totals_row.estimated_savings_usd,
        upstreams,
    }
}

fn snapshot_from_path(path: &Path) -> FreeUsageSnapshot {
    snapshot_from_ledger(&read_ledger(path))
}

fn record_usage_at_path(path: &Path, upstream_id: &str, usage: &UsageInfo) -> FreeUsageSnapshot {
    let _guard = FREE_USAGE_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(snapshot) = with_state_file_lock(path, || {
        // Read-modify-write must run under the lock: two processes that both
        // read before either writes would lose one update.
        let mut ledger = read_ledger(path);
        ledger
            .upstreams
            .entry(upstream_id.to_string())
            .or_default()
            .record(usage);
        if let Ok(json) = serde_json::to_string_pretty(&ledger) {
            write_private_json_contents(path, &json);
        }
        snapshot_from_ledger(&ledger)
    }) {
        return snapshot;
    }
    snapshot_from_path(path)
}

pub(super) fn record_free_usage(upstream_id: &str, usage: &UsageInfo) {
    let _ = record_usage_at_path(&free_usage_path(), upstream_id, usage);
}

/// Read lifetime free-mode usage and estimated savings. A missing or corrupt
/// ledger file returns zero totals.
pub fn free_usage_snapshot() -> FreeUsageSnapshot {
    snapshot_from_path(&free_usage_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, output: u64) -> UsageInfo {
        UsageInfo {
            input_tokens: input,
            output_tokens: output,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            reasoning_tokens: 0,
        }
    }

    #[test]
    fn ledger_records_lifetime_totals_and_savings_against_the_named_baseline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("free-usage.json");

        record_usage_at_path(&path, "groq", &usage(1_000_000, 500_000));
        let snapshot = record_usage_at_path(&path, "nvidia", &usage(250_000, 100_000));

        assert_eq!(snapshot.baseline.model, FREE_USAGE_BASELINE_MODEL);
        assert_eq!(snapshot.totals.requests, 2);
        assert_eq!(snapshot.totals.input_tokens, 1_250_000);
        assert_eq!(snapshot.totals.output_tokens, 600_000);
        assert_eq!(snapshot.totals.total_tokens, 1_850_000);
        assert_eq!(snapshot.upstreams["groq"].requests, 1);
        assert_eq!(snapshot.upstreams["groq"].total_tokens, 1_500_000);
        assert_eq!(snapshot.upstreams["nvidia"].total_tokens, 350_000);
        // Sonnet list price: $3/M input, $15/M output.
        let expected = 1.25 * 3.0 + 0.6 * 15.0;
        assert!((snapshot.estimated_savings_usd - expected).abs() < 1e-9);
        assert_eq!(
            snapshot.estimated_savings_usd,
            snapshot.totals.estimated_savings_usd
        );
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read ledger"))
                .expect("valid ledger json");
        assert_eq!(stored["version"], 1);
        assert_eq!(stored["baseline"], FREE_USAGE_BASELINE_MODEL);
        assert_eq!(stored["upstreams"]["groq"]["requests"], 1);
    }

    #[test]
    fn corrupt_ledger_degrades_to_zero_and_is_replaced_by_the_next_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("free-usage.json");
        std::fs::write(&path, "{ not valid json").expect("write corrupt file");

        let zero = snapshot_from_path(&path);
        assert_eq!(zero.totals.requests, 0);
        assert!(zero.upstreams.is_empty());
        assert_eq!(zero.baseline.model, FREE_USAGE_BASELINE_MODEL);

        let repaired = record_usage_at_path(&path, "groq", &usage(10, 20));
        assert_eq!(repaired.totals.requests, 1);
        assert_eq!(repaired.totals.total_tokens, 30);
        let reread = snapshot_from_path(&path);
        assert_eq!(reread, repaired);
    }
}
