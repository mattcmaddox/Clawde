// provider_error.rs — Unified error type for all provider adapters.
//
// Every provider implementation maps its own error representation onto
// `ProviderError` so that the application-layer code can handle errors
// generically without knowing which provider was involved.

use clawde_core::error::ClaudeError;
use clawde_core::provider_id::ProviderId;
use std::fmt;

// ---------------------------------------------------------------------------
// ProviderError
// ---------------------------------------------------------------------------

/// Actionable failure cause split built on top of [`RecoveryClass`].
///
/// [`RecoveryClass`] answers "what may the router do next?". This split
/// answers "what is broken?" — bad key, bad model, bad request, quota, or one
/// of the operational retry classes — so diagnostics and routing can explain
/// the failure without matching provider-specific strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCause {
    BadKey,
    BadModel,
    BadRequest,
    Quota,
    RateLimited,
    Transient,
    ContextOverflow,
    ContentFiltered,
    VisibleStreamFailure,
    Unknown,
}

impl ErrorCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadKey => "bad_key",
            Self::BadModel => "bad_model",
            Self::BadRequest => "bad_request",
            Self::Quota => "quota",
            Self::RateLimited => "rate_limited",
            Self::Transient => "transient",
            Self::ContextOverflow => "context_overflow",
            Self::ContentFiltered => "content_filtered",
            Self::VisibleStreamFailure => "visible_stream_failure",
            Self::Unknown => "unknown",
        }
    }
}

fn looks_like_model_unavailable(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "model not found",
        "model_not_found",
        "unknown model",
        "invalid model",
        "unsupported model",
        "no such model",
        "does not exist",
        "is not a valid model",
        "model is not available",
        "model has been retired",
        "end of life",
        "model not available",
        "no endpoints found for",
        "model_decommissioned",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn looks_like_quota(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "insufficient_quota",
        "insufficient quota",
        "quota exceeded",
        "quota_exceeded",
        "creditserror",
        "credits_error",
        "insufficient_credits",
        "insufficient credit",
        "billing_not_active",
        "out of credits",
        "credit balance",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn looks_like_timeout(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "timed out",
        "timeout",
        "connection reset",
        "connection refused",
        "connection closed",
        "broken pipe",
        "dns error",
        "temporary failure in name resolution",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// The operational class that determines how an error may be recovered.
///
/// This is intentionally separate from [`ProviderError`]'s wire/provider
/// details. Routing, key rotation, and the agent loop can make policy decisions
/// from one stable taxonomy without matching provider-specific strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryClass {
    InvalidCredential,
    RateLimited,
    QuotaExhausted,
    TransientProvider,
    ContextOverflow,
    UnsupportedCapability,
    MalformedRequest,
    ContentFiltered,
    ModelUnavailable,
    VisibleStreamFailure,
    Unknown,
}

impl RecoveryClass {
    /// Stable machine-readable name for logs, diagnostics, and tests.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidCredential => "invalid_credential",
            Self::RateLimited => "rate_limited",
            Self::QuotaExhausted => "quota_exhausted",
            Self::TransientProvider => "transient_provider",
            Self::ContextOverflow => "context_overflow",
            Self::UnsupportedCapability => "unsupported_capability",
            Self::MalformedRequest => "malformed_request",
            Self::ContentFiltered => "content_filtered",
            Self::ModelUnavailable => "model_unavailable",
            Self::VisibleStreamFailure => "visible_stream_failure",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the same logical request may be sent to another upstream.
    ///
    /// A **malformed request** is fallbackable on purpose. This classification
    /// cannot tell a genuinely bad request (a broken tool schema, an invalid
    /// message shape) from a *provider-specific* rejection — an upstream that
    /// refuses a parameter, model, or capability another upstream accepts. The
    /// Groq `thinking` 400 is the canonical case: the request was valid for
    /// every other upstream in the chain, but `MalformedRequest` marked it
    /// terminal and the whole turn failed instead of moving on.
    ///
    /// Trying the next upstream is cheap and bounded: the free chain caps the
    /// walk with `turn_walk_budget_secs`, and the query layer switches fallback
    /// models at most once. It does not blame the credential (`cools_key` is
    /// false) or retry the same provider (`may_retry_same_provider` is false).
    /// A request that really is bad fails on every upstream and the last error
    /// surfaces — the same message the caller would have shown anyway.
    ///
    /// Content filters and already-visible stream failures stay terminal:
    /// re-sending filtered content to another provider is evasion, and a
    /// partially-rendered turn cannot be replayed without duplicating output.
    pub const fn may_fallback(self) -> bool {
        !matches!(self, Self::ContentFiltered | Self::VisibleStreamFailure)
    }

    /// Whether retrying the same provider can be useful. Key rotation may
    /// still choose a different key for credential/quota classes.
    pub const fn may_retry_same_provider(self) -> bool {
        matches!(self, Self::RateLimited | Self::TransientProvider)
    }

    /// Whether the failure should cool down a credential slot. Provider-wide
    /// outages and request-shape failures must not evict individual keys.
    pub const fn cools_key(self) -> bool {
        matches!(
            self,
            Self::InvalidCredential | Self::RateLimited | Self::QuotaExhausted
        )
    }

    /// Whether it is safe to replay the request when no output was committed.
    pub const fn replay_safe(self) -> bool {
        !matches!(self, Self::VisibleStreamFailure)
    }

    /// Actionable failure cause for this recovery class. Callers with richer
    /// error detail use [`ProviderError::cause`], which can refine an untyped
    /// client error into bad key/model/request/quota.
    pub const fn cause(self) -> ErrorCause {
        match self {
            Self::InvalidCredential => ErrorCause::BadKey,
            Self::ModelUnavailable => ErrorCause::BadModel,
            Self::QuotaExhausted => ErrorCause::Quota,
            Self::MalformedRequest | Self::UnsupportedCapability => ErrorCause::BadRequest,
            Self::RateLimited => ErrorCause::RateLimited,
            Self::TransientProvider => ErrorCause::Transient,
            Self::ContextOverflow => ErrorCause::ContextOverflow,
            Self::ContentFiltered => ErrorCause::ContentFiltered,
            Self::VisibleStreamFailure => ErrorCause::VisibleStreamFailure,
            Self::Unknown => ErrorCause::Unknown,
        }
    }
}

/// A structured error produced by any provider adapter.
#[derive(Debug, Clone)]
pub enum ProviderError {
    /// The request exceeded the model's context window.
    ContextOverflow {
        provider: ProviderId,
        message: String,
        /// The provider's advertised context limit in tokens, if known.
        max_tokens: Option<u64>,
    },

    /// The provider returned HTTP 429 or an equivalent rate-limit signal.
    RateLimited {
        provider: ProviderId,
        /// How long to wait before retrying, in seconds (if provided).
        retry_after: Option<u64>,
    },

    /// The request did not complete before the caller's deadline.
    Timeout {
        provider: ProviderId,
        /// The deadline that expired, in seconds.
        timeout_secs: u64,
    },

    /// The API key or credentials were rejected by the provider.
    AuthFailed {
        provider: ProviderId,
        message: String,
    },

    /// The account's usage quota has been exhausted.
    QuotaExceeded {
        provider: ProviderId,
        message: String,
    },

    /// The requested model does not exist or is not accessible.
    ModelNotFound {
        provider: ProviderId,
        model: String,
        /// Alternative model IDs the caller might try instead.
        suggestions: Vec<String>,
    },

    /// The provider returned a 5xx or equivalent server-side error.
    ServerError {
        provider: ProviderId,
        /// HTTP status code, if applicable.
        status: Option<u16>,
        message: String,
        /// Whether the caller should retry this request.
        is_retryable: bool,
    },

    /// The request itself was malformed or contained invalid parameters.
    InvalidRequest {
        provider: ProviderId,
        message: String,
    },

    /// The response was blocked by the provider's content-safety system.
    ContentFiltered {
        provider: ProviderId,
        message: String,
    },

    /// An error occurred during streaming after the response had already begun.
    StreamError {
        provider: ProviderId,
        message: String,
        /// Any content blocks that had been received before the error, if any.
        partial_response: Option<String>,
    },

    /// A catch-all variant for errors that do not fit any of the above.
    Other {
        provider: ProviderId,
        message: String,
        /// HTTP status code, if applicable.
        status: Option<u16>,
        /// Raw response body, if available.
        body: Option<String>,
    },

    /// Every upstream in a fallback chain failed before any output reached
    /// the caller. Carries the tried upstream ids, the soonest recovery wait,
    /// a suggested next model, and the last real 4xx rejection if one happened
    /// so callers can surface a useful 429/503 instead of a generic server
    /// error.
    Exhausted {
        provider: ProviderId,
        message: String,
        /// Distinct upstream ids tried, in attempt order.
        tried: Box<[String]>,
        /// Soonest expected recovery wait in seconds, if known.
        retry_after_secs: Option<u64>,
        /// Model id worth trying next, if one can be suggested.
        suggested_model: Option<Box<str>>,
        /// The last genuine 4xx rejection seen during the walk.
        last_rejection: Option<Box<ProviderError>>,
        /// True when every attempted failure was a rate-limit/quota signal.
        rate_limited: bool,
    },
}

// ---------------------------------------------------------------------------
// impl ProviderError
// ---------------------------------------------------------------------------

impl ProviderError {
    /// Server-provided or estimated retry hint in seconds, when the error
    /// carries one.
    ///
    /// [`ProviderError::RateLimited`] transports it from the `Retry-After`
    /// header or the error body; [`ProviderError::Exhausted`] carries the
    /// soonest chain recovery wait. Callers pace a retry with it instead of
    /// guessing a backoff schedule.
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            ProviderError::RateLimited { retry_after, .. } => *retry_after,
            ProviderError::Exhausted {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }
    /// Classify this error for routing, key rotation, and agent recovery.
    pub fn recovery_class(&self) -> RecoveryClass {
        match self {
            Self::ContextOverflow { .. } => RecoveryClass::ContextOverflow,
            Self::RateLimited { .. } => RecoveryClass::RateLimited,
            Self::Timeout { .. } => RecoveryClass::TransientProvider,
            Self::AuthFailed { .. } => RecoveryClass::InvalidCredential,
            Self::QuotaExceeded { .. } => RecoveryClass::QuotaExhausted,
            Self::ModelNotFound { .. } => RecoveryClass::ModelUnavailable,
            Self::ServerError { is_retryable, .. } => {
                if *is_retryable {
                    RecoveryClass::TransientProvider
                } else {
                    RecoveryClass::Unknown
                }
            }
            Self::InvalidRequest { message, .. } => {
                if crate::error_handling::is_context_overflow(message) {
                    RecoveryClass::ContextOverflow
                } else if looks_like_model_unavailable(message) {
                    RecoveryClass::ModelUnavailable
                } else {
                    RecoveryClass::MalformedRequest
                }
            }
            Self::ContentFiltered { .. } => RecoveryClass::ContentFiltered,
            Self::StreamError {
                partial_response: Some(_),
                ..
            } => RecoveryClass::VisibleStreamFailure,
            Self::StreamError {
                partial_response: None,
                ..
            } => RecoveryClass::TransientProvider,
            Self::Exhausted {
                last_rejection,
                rate_limited,
                ..
            } => match last_rejection {
                Some(inner) => inner.recovery_class(),
                None if *rate_limited => RecoveryClass::RateLimited,
                None => RecoveryClass::TransientProvider,
            },
            Self::Other {
                status,
                message,
                body,
                ..
            } => {
                let body_text = body.as_deref().unwrap_or("");
                let combined = if body_text.is_empty() {
                    message.as_str()
                } else {
                    body_text
                };
                if crate::error_handling::is_context_overflow(message)
                    || crate::error_handling::is_context_overflow(body_text)
                {
                    RecoveryClass::ContextOverflow
                } else if matches!(status, Some(401 | 403)) {
                    RecoveryClass::InvalidCredential
                } else if matches!(status, Some(402)) || looks_like_quota(combined) {
                    RecoveryClass::QuotaExhausted
                } else if matches!(status, Some(404 | 410))
                    || looks_like_model_unavailable(combined)
                {
                    RecoveryClass::ModelUnavailable
                } else {
                    match status {
                        Some(413) => RecoveryClass::ContextOverflow,
                        Some(429) => RecoveryClass::RateLimited,
                        Some(408 | 425 | 500..=599) => RecoveryClass::TransientProvider,
                        // Any other client error is the upstream rejecting the
                        // request, not a transport or credential problem. Fold
                        // it into the same class a typed `InvalidRequest` gets
                        // (which `parse_error_response` produces for bodies that
                        // carry `invalid_request_error`), so the fallback policy
                        // no longer depends on whether the body happened to
                        // name an error code: an untyped 400 and a typed one now
                        // behave identically.
                        Some(400..=499) => RecoveryClass::MalformedRequest,
                        _ if looks_like_timeout(combined) => RecoveryClass::TransientProvider,
                        _ => RecoveryClass::Unknown,
                    }
                }
            }
        }
    }

    /// Actionable cause split for this error. The four client-side buckets are
    /// bad key, bad model, bad request, and quota; operational classes stay
    /// distinct so retry policy and diagnostics do not conflate them.
    ///
    /// Derived from [`Self::recovery_class`] so the two classifications can
    /// never disagree.
    pub fn cause(&self) -> ErrorCause {
        self.recovery_class().cause()
    }

    /// Returns `true` if the caller should retry the same provider after a
    /// delay. Derived from [`Self::recovery_class`] so retry decisions and
    /// routing decisions use one taxonomy.
    pub fn is_retryable(&self) -> bool {
        self.recovery_class().may_retry_same_provider()
    }

    /// Whether another upstream may receive this logical request.
    pub fn may_fallback(&self) -> bool {
        self.recovery_class().may_fallback()
    }

    /// Whether replaying this request is safe after this error.
    pub fn replay_safe(&self) -> bool {
        self.recovery_class().replay_safe()
    }

    /// Returns the `ProviderId` of the provider that produced this error.
    pub fn provider_id(&self) -> &ProviderId {
        match self {
            ProviderError::ContextOverflow { provider, .. } => provider,
            ProviderError::RateLimited { provider, .. } => provider,
            ProviderError::Timeout { provider, .. } => provider,
            ProviderError::AuthFailed { provider, .. } => provider,
            ProviderError::QuotaExceeded { provider, .. } => provider,
            ProviderError::ModelNotFound { provider, .. } => provider,
            ProviderError::ServerError { provider, .. } => provider,
            ProviderError::InvalidRequest { provider, .. } => provider,
            ProviderError::ContentFiltered { provider, .. } => provider,
            ProviderError::StreamError { provider, .. } => provider,
            ProviderError::Other { provider, .. } => provider,
            ProviderError::Exhausted { provider, .. } => provider,
        }
    }
}

// ---------------------------------------------------------------------------
// Display
// ---------------------------------------------------------------------------

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::ContextOverflow {
                provider,
                message,
                max_tokens,
            } => {
                write!(f, "[{}] Context overflow: {}", provider, message)?;
                if let Some(max) = max_tokens {
                    write!(f, " (max {} tokens)", max)?;
                }
                Ok(())
            }
            ProviderError::RateLimited {
                provider,
                retry_after,
            } => {
                write!(f, "[{}] Rate limited", provider)?;
                if let Some(secs) = retry_after {
                    write!(f, "; retry after {}s", secs)?;
                }
                Ok(())
            }
            ProviderError::Timeout {
                provider,
                timeout_secs,
            } => {
                write!(
                    f,
                    "[{}] Request timed out after {}s",
                    provider, timeout_secs
                )
            }
            ProviderError::AuthFailed { provider, message } => {
                write!(f, "[{}] Authentication failed: {}", provider, message)
            }
            ProviderError::QuotaExceeded { provider, message } => {
                write!(f, "[{}] Quota exceeded: {}", provider, message)
            }
            ProviderError::ModelNotFound {
                provider,
                model,
                suggestions,
            } => {
                write!(f, "[{}] Model not found: {}", provider, model)?;
                if !suggestions.is_empty() {
                    write!(f, " (suggestions: {})", suggestions.join(", "))?;
                }
                Ok(())
            }
            ProviderError::ServerError {
                provider,
                status,
                message,
                ..
            } => match status {
                Some(s) => write!(f, "[{}] Server error {}: {}", provider, s, message),
                None => write!(f, "[{}] Server error: {}", provider, message),
            },
            ProviderError::InvalidRequest { provider, message } => {
                write!(f, "[{}] Invalid request: {}", provider, message)
            }
            ProviderError::ContentFiltered { provider, message } => {
                write!(f, "[{}] Content filtered: {}", provider, message)
            }
            ProviderError::StreamError {
                provider, message, ..
            } => {
                write!(f, "[{}] Stream error: {}", provider, message)
            }
            ProviderError::Other {
                provider,
                message,
                status,
                ..
            } => match status {
                Some(s) => write!(f, "[{}] Error {}: {}", provider, s, message),
                None => write!(f, "[{}] Error: {}", provider, message),
            },
            ProviderError::Exhausted { message, .. } => write!(f, "{}", message),
        }
    }
}

// ---------------------------------------------------------------------------
// std::error::Error
// ---------------------------------------------------------------------------

impl std::error::Error for ProviderError {}

// ---------------------------------------------------------------------------
// From<ProviderError> for ClaudeError
// ---------------------------------------------------------------------------

impl From<ProviderError> for ClaudeError {
    fn from(err: ProviderError) -> Self {
        match &err {
            ProviderError::ContextOverflow { .. } => ClaudeError::ContextWindowExceeded,
            ProviderError::RateLimited { .. } => ClaudeError::RateLimit,
            ProviderError::AuthFailed { message, .. } => ClaudeError::Auth(message.clone()),
            ProviderError::ServerError {
                status: Some(s),
                message,
                ..
            } => ClaudeError::ApiStatus {
                status: *s,
                message: message.clone(),
            },
            ProviderError::Exhausted {
                last_rejection: Some(inner),
                ..
            } => (**inner).clone().into(),
            _ => ClaudeError::Api(err.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorCause, ProviderError, RecoveryClass};
    use clawde_core::provider_id::ProviderId;

    fn provider() -> ProviderId {
        ProviderId::new("test")
    }

    #[test]
    fn recovery_classes_have_stable_policy() {
        let cases = [
            (
                ProviderError::AuthFailed {
                    provider: provider(),
                    message: "invalid".into(),
                },
                RecoveryClass::InvalidCredential,
                true,
                true,
            ),
            (
                ProviderError::QuotaExceeded {
                    provider: provider(),
                    message: "quota".into(),
                },
                RecoveryClass::QuotaExhausted,
                true,
                true,
            ),
            (
                ProviderError::ServerError {
                    provider: provider(),
                    status: Some(503),
                    message: "busy".into(),
                    is_retryable: true,
                },
                RecoveryClass::TransientProvider,
                true,
                false,
            ),
            (
                ProviderError::InvalidRequest {
                    provider: provider(),
                    message: "bad parameter".into(),
                },
                RecoveryClass::MalformedRequest,
                // Malformed requests are fallbackable: another upstream may
                // accept what this one rejected. The credential is still not
                // blamed (cools_key false) and the same provider is not
                // retried.
                true,
                false,
            ),
            (
                ProviderError::ContentFiltered {
                    provider: provider(),
                    message: "blocked".into(),
                },
                RecoveryClass::ContentFiltered,
                false,
                false,
            ),
        ];

        for (error, class, may_fallback, cools_key) in cases {
            assert_eq!(error.recovery_class(), class);
            assert_eq!(error.may_fallback(), may_fallback);
            assert_eq!(class.cools_key(), cools_key);
            assert!(!class.as_str().is_empty());
        }
    }

    #[test]
    fn untyped_client_errors_classify_as_malformed_and_fall_back() {
        // The same HTTP status must not mean different things depending on
        // whether the body carried an `invalid_request_error` code: a 400 with
        // no code lands in `Other`, and it has to match the typed path.
        for status in [400u16, 422] {
            let error = ProviderError::Other {
                provider: provider(),
                message: "property 'thinking' is unsupported".into(),
                status: Some(status),
                body: Some("{\"error\":\"unsupported\"}".into()),
            };
            assert_eq!(
                error.recovery_class(),
                RecoveryClass::MalformedRequest,
                "status {status}"
            );
            assert!(error.may_fallback(), "status {status} must fall back");
            // A rejected request shape is not the credential's fault and must
            // not be retried on the same upstream.
            assert!(!error.recovery_class().cools_key());
            assert!(!error.recovery_class().may_retry_same_provider());
        }
    }

    #[test]
    fn content_filtered_stays_terminal_even_though_malformed_falls_back() {
        let filtered = ProviderError::ContentFiltered {
            provider: provider(),
            message: "blocked".into(),
        };
        assert!(!filtered.may_fallback());
    }

    #[test]
    fn context_overflow_is_distinct_from_malformed_request() {
        let error = ProviderError::InvalidRequest {
            provider: provider(),
            message: "maximum context length exceeded".into(),
        };
        assert_eq!(error.recovery_class(), RecoveryClass::ContextOverflow);
        assert!(error.may_fallback());
        assert!(error.replay_safe());
    }

    #[test]
    fn visible_stream_failure_is_not_replay_safe() {
        let error = ProviderError::StreamError {
            provider: provider(),
            message: "connection closed".into(),
            partial_response: Some("already visible".into()),
        };
        assert_eq!(error.recovery_class(), RecoveryClass::VisibleStreamFailure);
        assert!(!error.may_fallback());
        assert!(!error.replay_safe());
    }

    #[test]
    fn status_based_other_errors_are_classified() {
        let cases = [
            (401, RecoveryClass::InvalidCredential),
            (402, RecoveryClass::QuotaExhausted),
            (413, RecoveryClass::ContextOverflow),
            (429, RecoveryClass::RateLimited),
            (503, RecoveryClass::TransientProvider),
        ];
        for (status, expected) in cases {
            let error = ProviderError::Other {
                provider: provider(),
                message: "provider response".into(),
                status: Some(status),
                body: None,
            };
            assert_eq!(error.recovery_class(), expected);
        }
    }

    #[test]
    fn error_cause_splits_bad_key_model_request_and_quota() {
        let cases: Vec<(ProviderError, ErrorCause)> = vec![
            (
                ProviderError::AuthFailed {
                    provider: provider(),
                    message: "invalid key".into(),
                },
                ErrorCause::BadKey,
            ),
            (
                ProviderError::ModelNotFound {
                    provider: provider(),
                    model: "retired-model".into(),
                    suggestions: vec![],
                },
                ErrorCause::BadModel,
            ),
            (
                ProviderError::InvalidRequest {
                    provider: provider(),
                    message: "invalid tool schema".into(),
                },
                ErrorCause::BadRequest,
            ),
            (
                ProviderError::QuotaExceeded {
                    provider: provider(),
                    message: "no credits".into(),
                },
                ErrorCause::Quota,
            ),
            (
                ProviderError::InvalidRequest {
                    provider: provider(),
                    message: "model foo does not exist".into(),
                },
                ErrorCause::BadModel,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "not found".into(),
                    status: Some(404),
                    body: None,
                },
                ErrorCause::BadModel,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "unknown model".into(),
                    status: Some(400),
                    body: None,
                },
                ErrorCause::BadModel,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "unsupported field".into(),
                    status: Some(400),
                    body: None,
                },
                ErrorCause::BadRequest,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "payment required".into(),
                    status: Some(402),
                    body: None,
                },
                ErrorCause::Quota,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "quota exceeded".into(),
                    status: Some(400),
                    body: Some("{\"code\":\"insufficient_quota\"}".into()),
                },
                ErrorCause::Quota,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "slow down".into(),
                    status: Some(429),
                    body: None,
                },
                ErrorCause::RateLimited,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "bad gateway".into(),
                    status: Some(502),
                    body: None,
                },
                ErrorCause::Transient,
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(error.cause(), expected, "error: {error:?}");
            assert!(!expected.as_str().is_empty());
        }
        // An exhausted chain inherits the actionable cause of its last real
        // rejection instead of collapsing every failure into one bucket.
        let exhausted = ProviderError::Exhausted {
            provider: provider(),
            message: "exhausted".into(),
            tried: Box::new(["groq".into()]),
            retry_after_secs: None,
            suggested_model: None,
            last_rejection: Some(Box::new(ProviderError::AuthFailed {
                provider: provider(),
                message: "bad key".into(),
            })),
            rate_limited: false,
        };
        assert_eq!(exhausted.cause(), ErrorCause::BadKey);
    }

    #[test]
    fn untyped_bad_model_is_model_unavailable_not_malformed() {
        let error = ProviderError::Other {
            provider: provider(),
            message: "model foo does not exist".into(),
            status: Some(400),
            body: Some("{\"error\":{\"message\":\"model foo does not exist\"}}".into()),
        };
        assert_eq!(error.recovery_class(), RecoveryClass::ModelUnavailable);
        assert_eq!(error.cause(), ErrorCause::BadModel);
    }

    #[test]
    fn classification_helpers_agree_for_quota_402_quota_400_and_timeouts() {
        let cases = [
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "payment required".into(),
                    status: Some(402),
                    body: None,
                },
                RecoveryClass::QuotaExhausted,
                ErrorCause::Quota,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "insufficient".into(),
                    status: Some(400),
                    body: Some("{\"code\":\"insufficient_quota\"}".into()),
                },
                RecoveryClass::QuotaExhausted,
                ErrorCause::Quota,
            ),
            (
                ProviderError::Other {
                    provider: provider(),
                    message: "request timed out".into(),
                    status: None,
                    body: None,
                },
                RecoveryClass::TransientProvider,
                ErrorCause::Transient,
            ),
        ];
        for (error, class, cause) in cases {
            assert_eq!(error.recovery_class(), class, "{error:?}");
            assert_eq!(error.cause(), cause, "{error:?}");
            assert_eq!(
                error.is_retryable(),
                class.may_retry_same_provider(),
                "{error:?}"
            );
        }
    }

    #[test]
    fn timeout_is_a_transient_retryable_failure() {
        let error = ProviderError::Timeout {
            provider: provider(),
            timeout_secs: 30,
        };
        assert_eq!(error.recovery_class(), RecoveryClass::TransientProvider);
        assert_eq!(error.cause(), ErrorCause::Transient);
        assert!(error.is_retryable());
        assert!(error.may_fallback());
        assert!(!RecoveryClass::TransientProvider.cools_key());
        assert!(error.to_string().contains("timed out after 30s"));
    }

    #[test]
    fn non_retryable_server_error_is_not_transient() {
        let error = ProviderError::ServerError {
            provider: provider(),
            status: Some(500),
            message: "fatal".into(),
            is_retryable: false,
        };
        assert_eq!(error.recovery_class(), RecoveryClass::Unknown);
        assert!(!error.is_retryable());
    }
}
