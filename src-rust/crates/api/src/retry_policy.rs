// retry_policy.rs — Single source of truth for provider error recovery and
// cooldown policy.
//
// Routing, key rotation, the health poller, and the agent loop all ask the
// same questions about a provider error: does it bench the credential, for
// how long, and how long may a turn sleep before retrying. This module answers
// them from `ProviderError::recovery_class()` and the provider cooldown
// profile so callers cannot disagree.

use crate::provider_error::{ProviderError, RecoveryClass};
use crate::providers::free::ProviderCooldownProfile;
use crate::time_extract::{clamp_key_cooldown_secs, estimate_cooldown};

/// Which class of failure benches a credential slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyExhaustSignal {
    Quota,
    RateLimit,
    Auth,
}

/// Default cooldown for a quota exhaustion without a server hint (1 hour).
pub const DEFAULT_QUOTA_COOLDOWN_SECS: u64 = 3_600;

/// Default cooldown for a rejected credential without a server hint (5 min).
pub const DEFAULT_AUTH_COOLDOWN_SECS: u64 = 300;

/// Maximum wait the query loop honors for a provider-stated `retry_after`.
pub const MAX_RATE_LIMIT_BACKOFF_SECS: u64 = 120;

/// Default wait when a rate limit omits `retry_after`.
pub const DEFAULT_RATE_LIMIT_BACKOFF_SECS: u64 = 5;

/// Cooldown decision for one credential slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCooldown {
    pub secs: u64,
    /// Bench only the model the failed request targeted.
    pub per_model: bool,
}

/// Message text carried by an error, used for cooldown hint parsing and logs.
pub fn error_message(err: &ProviderError) -> &str {
    match err {
        ProviderError::QuotaExceeded { message, .. }
        | ProviderError::AuthFailed { message, .. }
        | ProviderError::ServerError { message, .. }
        | ProviderError::InvalidRequest { message, .. }
        | ProviderError::ContentFiltered { message, .. }
        | ProviderError::ContextOverflow { message, .. }
        | ProviderError::StreamError { message, .. }
        | ProviderError::Other { message, .. } => message.as_str(),
        ProviderError::RateLimited { .. } => "rate limited",
        ProviderError::Timeout { .. } => "request timed out",
        ProviderError::ModelNotFound { model, .. } => model.as_str(),
        ProviderError::Exhausted { message, .. } => message.as_str(),
    }
}

/// Whether `err` benches a credential slot, and why.
pub fn key_exhaust_signal(
    err: &ProviderError,
    profile: &ProviderCooldownProfile,
) -> Option<KeyExhaustSignal> {
    match err.recovery_class() {
        RecoveryClass::InvalidCredential => Some(KeyExhaustSignal::Auth),
        RecoveryClass::RateLimited => Some(KeyExhaustSignal::RateLimit),
        RecoveryClass::QuotaExhausted => {
            // A 402 "payment required" is ambiguous: for a provider whose
            // profile says out-of-credits is not terminal (Cline), it only
            // gates paid models, so the key stays usable for free ones.
            if matches!(
                err,
                ProviderError::Other {
                    status: Some(402),
                    ..
                }
            ) && !profile.no_credits_is_terminal
            {
                None
            } else {
                Some(KeyExhaustSignal::Quota)
            }
        }
        _ => None,
    }
}

/// Cooldown for a credential that [`key_exhaust_signal`] matched.
///
/// A server-supplied hint wins (header, `retry_after` field, or body text) and
/// keeps long quota windows such as Cline's 20h54m daily cap. Without a hint,
/// rate limits use the provider profile's base cooldown and quota/auth use
/// fixed defaults.
pub fn key_cooldown(
    err: &ProviderError,
    signal: KeyExhaustSignal,
    profile: &ProviderCooldownProfile,
) -> KeyCooldown {
    let hint = match err.retry_after_secs() {
        Some(secs) => Some(clamp_key_cooldown_secs(secs)),
        None => {
            let body = match err {
                ProviderError::Other { body, .. } => body.as_deref(),
                _ => None,
            };
            estimate_cooldown(None, error_message(err), body).retry_after_secs
        }
    };
    let default_secs = match signal {
        KeyExhaustSignal::Quota => DEFAULT_QUOTA_COOLDOWN_SECS,
        KeyExhaustSignal::Auth => DEFAULT_AUTH_COOLDOWN_SECS,
        KeyExhaustSignal::RateLimit => profile
            .rate_limit_cooldown_secs
            .min(profile.max_cooldown_secs)
            .max(1),
    };
    KeyCooldown {
        secs: hint.unwrap_or(default_secs).max(1),
        per_model: signal == KeyExhaustSignal::RateLimit && profile.limit_scope == "per-model",
    }
}

/// How long to wait before retrying a provider error, if a backoff applies.
///
/// - `RateLimited` with a stated `retry_after` -> the stated value, capped at
///   [`MAX_RATE_LIMIT_BACKOFF_SECS`].
/// - `RateLimited` without one -> [`DEFAULT_RATE_LIMIT_BACKOFF_SECS`].
/// - `Exhausted` with a last rejection keeps that rejection's class and gets
///   no backoff (the caller escalates or rotates instead).
/// - Any other error -> `None`.
pub fn rate_limit_backoff_secs(err: &ProviderError) -> Option<u64> {
    match err {
        ProviderError::RateLimited {
            retry_after: Some(secs),
            ..
        } => Some((*secs).min(MAX_RATE_LIMIT_BACKOFF_SECS)),
        ProviderError::RateLimited { .. } => Some(DEFAULT_RATE_LIMIT_BACKOFF_SECS),
        ProviderError::Exhausted {
            last_rejection: Some(_),
            ..
        } => None,
        ProviderError::Exhausted {
            retry_after_secs: Some(secs),
            ..
        } => Some((*secs).min(MAX_RATE_LIMIT_BACKOFF_SECS)),
        ProviderError::Exhausted {
            rate_limited: true, ..
        } => Some(DEFAULT_RATE_LIMIT_BACKOFF_SECS),
        _ => match err.recovery_class() {
            RecoveryClass::RateLimited => Some(
                err.retry_after_secs()
                    .map(|secs| secs.min(MAX_RATE_LIMIT_BACKOFF_SECS))
                    .unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF_SECS),
            ),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::provider_id::ProviderId;

    fn provider() -> ProviderId {
        ProviderId::new("test")
    }

    fn profile() -> ProviderCooldownProfile {
        ProviderCooldownProfile {
            rate_limit_cooldown_secs: 90,
            max_cooldown_secs: 600,
            limit_scope: "per-key".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn quota_400_body_cools_the_key_as_quota() {
        let err = ProviderError::Other {
            provider: provider(),
            message: "insufficient quota".into(),
            status: Some(400),
            body: Some("{\"code\":\"insufficient_quota\"}".into()),
        };
        assert_eq!(
            key_exhaust_signal(&err, &profile()),
            Some(KeyExhaustSignal::Quota)
        );
        let cooldown = key_cooldown(&err, KeyExhaustSignal::Quota, &profile());
        assert_eq!(cooldown.secs, DEFAULT_QUOTA_COOLDOWN_SECS);
        assert!(!cooldown.per_model);
    }

    #[test]
    fn payment_required_cools_only_when_profile_says_it_is_terminal() {
        let err = ProviderError::Other {
            provider: provider(),
            message: "payment required".into(),
            status: Some(402),
            body: None,
        };
        let mut non_terminal = profile();
        non_terminal.no_credits_is_terminal = false;
        assert_eq!(key_exhaust_signal(&err, &non_terminal), None);

        let mut terminal = profile();
        terminal.no_credits_is_terminal = true;
        assert_eq!(
            key_exhaust_signal(&err, &terminal),
            Some(KeyExhaustSignal::Quota)
        );
    }

    #[test]
    fn long_quota_hint_survives_and_profile_sets_rate_limit_default() {
        let long = ProviderError::RateLimited {
            provider: provider(),
            retry_after: Some(75_240),
        };
        let cooldown = key_cooldown(&long, KeyExhaustSignal::RateLimit, &profile());
        assert_eq!(cooldown.secs, 75_240);

        let no_hint = ProviderError::RateLimited {
            provider: provider(),
            retry_after: None,
        };
        let cooldown = key_cooldown(&no_hint, KeyExhaustSignal::RateLimit, &profile());
        assert_eq!(cooldown.secs, 90);
        assert!(!cooldown.per_model);

        let mut per_model = profile();
        per_model.limit_scope = "per-model".to_string();
        let cooldown = key_cooldown(&no_hint, KeyExhaustSignal::RateLimit, &per_model);
        assert!(cooldown.per_model);
    }

    #[test]
    fn backoff_uses_recovery_class_for_untyped_rate_limits() {
        let untyped = ProviderError::Other {
            provider: provider(),
            message: "slow down".into(),
            status: Some(429),
            body: None,
        };
        assert_eq!(
            rate_limit_backoff_secs(&untyped),
            Some(DEFAULT_RATE_LIMIT_BACKOFF_SECS)
        );
    }
}
