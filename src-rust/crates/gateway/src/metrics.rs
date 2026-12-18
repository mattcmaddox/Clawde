//! Gateway observability: Prometheus `/metrics` and optional JSONL routing
//! events.
//!
//! Metrics keep only bounded route labels, never request bodies or bearer
//! keys. Routing events carry route metadata only: endpoint, requested model,
//! resolved provider and wire model, mode flags, and routing-hint state.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clawde_api::ProviderRegistry;
use serde::Serialize;

/// One routing decision recorded by the gateway. The event deliberately
/// excludes prompt text, tool arguments, auth headers, keys and session ids.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoutingEvent {
    pub ts_unix_ms: u64,
    pub endpoint: &'static str,
    pub requested_model: String,
    pub provider: String,
    pub wire_model: String,
    pub stream: bool,
    pub agent_mode: bool,
    pub session_hint: bool,
    pub strict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload: Option<&'static str>,
}

impl RoutingEvent {
    /// Build one route event with the current wall-clock timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        endpoint: &'static str,
        requested_model: &str,
        provider: &str,
        wire_model: &str,
        stream: bool,
        agent_mode: bool,
        workload: Option<&'static str>,
        strict: bool,
        session_hint: bool,
    ) -> Self {
        let ts_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        Self {
            ts_unix_ms,
            endpoint,
            requested_model: requested_model.to_string(),
            provider: provider.to_string(),
            wire_model: wire_model.to_string(),
            stream,
            agent_mode,
            session_hint,
            strict,
            workload,
        }
    }
}

/// Append-only JSONL routing event log. `None` disables the log.
#[derive(Debug)]
pub struct RoutingEventLog {
    path: Option<PathBuf>,
    write_lock: Mutex<()>,
}

impl RoutingEventLog {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path: path.filter(|p| !p.as_os_str().is_empty()),
            write_lock: Mutex::new(()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Append one JSON line. Returns true only when the line was written.
    pub fn record(&self, event: &RoutingEvent) -> bool {
        let Some(path) = self.path.as_deref() else {
            return false;
        };
        let line = match serde_json::to_string(event) {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(error = %error, "failed to serialize routing event");
                return false;
            }
        };
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(error) = std::fs::create_dir_all(parent) {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    "failed to create routing event directory"
                );
                return false;
            }
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = match OpenOptions::new().create(true).append(true).open(path) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    "failed to open routing event log"
                );
                return false;
            }
        };
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        if let Err(error) = file.write_all(&bytes) {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "failed to append routing event"
            );
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct RequestStat {
    count: u64,
    duration_micros: u64,
}

#[derive(Debug, Default)]
struct HttpStats {
    by_endpoint_status: BTreeMap<(&'static str, u16), RequestStat>,
    duration_micros_by_endpoint: BTreeMap<&'static str, u64>,
    duration_count_by_endpoint: BTreeMap<&'static str, u64>,
}

/// In-process gateway HTTP and routing event counters.
#[derive(Debug, Default)]
pub struct GatewayMetrics {
    http: Mutex<HttpStats>,
    routing_events_total: AtomicU64,
}

impl GatewayMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one completed HTTP request. Paths are normalized to a small
    /// fixed set of endpoint labels so untrusted paths cannot grow cardinality.
    pub fn record_http(&self, path: &str, status: u16, duration: Duration) {
        let endpoint = normalized_endpoint(path);
        let micros = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        let mut stats = self.http.lock().unwrap_or_else(|p| p.into_inner());
        let entry = stats
            .by_endpoint_status
            .entry((endpoint, status))
            .or_default();
        entry.count = entry.count.saturating_add(1);
        entry.duration_micros = entry.duration_micros.saturating_add(micros);
        let total = stats
            .duration_micros_by_endpoint
            .entry(endpoint)
            .or_default();
        *total = total.saturating_add(micros);
        let count = stats
            .duration_count_by_endpoint
            .entry(endpoint)
            .or_default();
        *count = count.saturating_add(1);
    }

    pub fn record_routing_event(&self) {
        self.routing_events_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Render the Prometheus text exposition format (version 0.0.4).
    pub fn render_prometheus(
        &self,
        registry: &ProviderRegistry,
        active_streams: usize,
        draining: bool,
    ) -> String {
        let mut out = String::new();
        let http = self.http.lock().unwrap_or_else(|p| p.into_inner());

        push_metric_header(
            &mut out,
            "clawde_gateway_up",
            "Whether the gateway process is serving.",
            "gauge",
        );
        push_line(&mut out, "clawde_gateway_up 1");
        push_metric_header(
            &mut out,
            "clawde_gateway_draining",
            "Whether the gateway has begun graceful shutdown.",
            "gauge",
        );
        push_line(
            &mut out,
            format!("clawde_gateway_draining {}", u8::from(draining)),
        );
        push_metric_header(
            &mut out,
            "clawde_gateway_active_streams",
            "Active SSE streams.",
            "gauge",
        );
        push_line(
            &mut out,
            format!("clawde_gateway_active_streams {active_streams}"),
        );

        push_metric_header(
            &mut out,
            "clawde_gateway_http_requests_total",
            "Completed HTTP requests by endpoint and status.",
            "counter",
        );
        for ((endpoint, status), stat) in &http.by_endpoint_status {
            push_line(
                &mut out,
                format!(
                    "clawde_gateway_http_requests_total{{endpoint=\"{}\",status=\"{status}\"}} {}",
                    escape_label(endpoint),
                    stat.count
                ),
            );
        }

        push_metric_header(
            &mut out,
            "clawde_gateway_http_request_duration_seconds",
            "HTTP request duration summary by endpoint.",
            "summary",
        );
        for (endpoint, count) in &http.duration_count_by_endpoint {
            let micros = http
                .duration_micros_by_endpoint
                .get(endpoint)
                .copied()
                .unwrap_or(0);
            let seconds = micros as f64 / 1_000_000.0;
            push_line(
                &mut out,
                format!(
                    "clawde_gateway_http_request_duration_seconds_sum{{endpoint=\"{}\"}} {seconds:.6}",
                    escape_label(endpoint)
                ),
            );
            push_line(
                &mut out,
                format!(
                    "clawde_gateway_http_request_duration_seconds_count{{endpoint=\"{}\"}} {count}",
                    escape_label(endpoint)
                ),
            );
        }
        drop(http);

        push_metric_header(
            &mut out,
            "clawde_gateway_routing_events_total",
            "Routing events written to the JSONL log.",
            "counter",
        );
        push_line(
            &mut out,
            format!(
                "clawde_gateway_routing_events_total {}",
                self.routing_events_total.load(Ordering::Relaxed)
            ),
        );

        let usage = clawde_api::providers::free::free_usage_snapshot();
        push_metric_header(
            &mut out,
            "clawde_free_usage_requests_total",
            "Lifetime successful free-mode dispatches by upstream.",
            "counter",
        );
        for (upstream, row) in &usage.upstreams {
            push_line(
                &mut out,
                format!(
                    "clawde_free_usage_requests_total{{upstream=\"{}\"}} {}",
                    escape_label(upstream),
                    row.requests
                ),
            );
        }
        push_metric_header(
            &mut out,
            "clawde_free_usage_tokens_total",
            "Lifetime free-mode tokens by upstream and kind.",
            "counter",
        );
        for (upstream, row) in &usage.upstreams {
            let upstream = escape_label(upstream);
            for (kind, count) in [
                ("input", row.input_tokens),
                ("output", row.output_tokens),
                ("cache_creation", row.cache_creation_tokens),
                ("cache_read", row.cache_read_tokens),
                ("reasoning", row.reasoning_tokens),
                ("total", row.total_tokens),
            ] {
                push_line(
                    &mut out,
                    format!(
                        "clawde_free_usage_tokens_total{{upstream=\"{upstream}\",kind=\"{kind}\"}} {count}"
                    ),
                );
            }
        }
        push_metric_header(
            &mut out,
            "clawde_free_usage_estimated_savings_usd",
            "Estimated lifetime free-mode savings in USD.",
            "gauge",
        );
        for (upstream, row) in &usage.upstreams {
            push_line(
                &mut out,
                format!(
                    "clawde_free_usage_estimated_savings_usd{{upstream=\"{}\"}} {:.6}",
                    escape_label(upstream),
                    row.estimated_savings_usd
                ),
            );
        }

        push_metric_header(
            &mut out,
            "clawde_free_upstream_success_rate",
            "Composite-provider upstream dispatch success rate (0 to 1).",
            "gauge",
        );
        for (provider, entries) in registry.upstream_success_rate_summaries() {
            for (upstream, rate) in entries {
                if let Some(rate) = rate {
                    push_line(
                        &mut out,
                        format!(
                            "clawde_free_upstream_success_rate{{provider=\"{}\",upstream=\"{}\"}} {rate:.4}",
                            escape_label(&provider),
                            escape_label(&upstream)
                        ),
                    );
                }
            }
        }

        push_metric_header(
            &mut out,
            "clawde_free_upstream_latency_seconds",
            "Composite-provider upstream average dispatch latency in seconds.",
            "gauge",
        );
        for (provider, entries) in registry.upstream_latency_summaries() {
            for (upstream, latency) in entries {
                if let Some(latency) = latency {
                    push_line(
                        &mut out,
                        format!(
                            "clawde_free_upstream_latency_seconds{{provider=\"{}\",upstream=\"{}\"}} {latency:.6}",
                            escape_label(&provider),
                            escape_label(&upstream)
                        ),
                    );
                }
            }
        }

        let continuity = clawde_api::providers::free::continuity_snapshot();
        push_metric_header(
            &mut out,
            "clawde_free_continuity_turns_total",
            "Logical free-mode turns recorded for continuity metrics.",
            "counter",
        );
        push_line(
            &mut out,
            format!(
                "clawde_free_continuity_turns_total {}",
                continuity.counters.turns
            ),
        );
        push_metric_header(
            &mut out,
            "clawde_free_continuity_fallback_turns_total",
            "Free-mode turns that needed more than one provider attempt.",
            "counter",
        );
        push_line(
            &mut out,
            format!(
                "clawde_free_continuity_fallback_turns_total {}",
                continuity.counters.fallback_turns
            ),
        );
        push_metric_header(
            &mut out,
            "clawde_free_continuity_visible_interruptions_total",
            "Free-mode turns interrupted after visible output.",
            "counter",
        );
        push_line(
            &mut out,
            format!(
                "clawde_free_continuity_visible_interruptions_total {}",
                continuity.counters.visible_interruptions
            ),
        );
        push_metric_header(
            &mut out,
            "clawde_free_continuity_duplicate_visible_turns_total",
            "Free-mode turns where a later attempt replayed visible text.",
            "counter",
        );
        push_line(
            &mut out,
            format!(
                "clawde_free_continuity_duplicate_visible_turns_total {}",
                continuity.counters.duplicate_visible_turns
            ),
        );
        push_metric_header(
            &mut out,
            "clawde_free_continuity_duplicate_tool_call_turns_total",
            "Free-mode turns where a later attempt re-issued an emitted tool call.",
            "counter",
        );
        push_line(
            &mut out,
            format!(
                "clawde_free_continuity_duplicate_tool_call_turns_total {}",
                continuity.counters.duplicate_tool_call_turns
            ),
        );
        if let Some(rate) = continuity.fallback_success_rate {
            push_metric_header(
                &mut out,
                "clawde_free_continuity_fallback_success_rate",
                "Fraction of multi-attempt free-mode turns that completed (0 to 1).",
                "gauge",
            );
            push_line(
                &mut out,
                format!("clawde_free_continuity_fallback_success_rate {rate:.4}"),
            );
        }
        if let Some(rate) = continuity.continuity_preservation_rate {
            push_metric_header(
                &mut out,
                "clawde_free_continuity_preservation_rate",
                "Fraction of visible-output interruptions that completed (0 to 1).",
                "gauge",
            );
            push_line(
                &mut out,
                format!("clawde_free_continuity_preservation_rate {rate:.4}"),
            );
        }
        if let Some(overhead) = continuity.continuity_latency_overhead_ms {
            push_metric_header(
                &mut out,
                "clawde_free_continuity_latency_overhead_ms",
                "Average extra wall time in milliseconds for successful multi-attempt turns.",
                "gauge",
            );
            push_line(
                &mut out,
                format!("clawde_free_continuity_latency_overhead_ms {overhead:.3}"),
            );
        }
        if let Some(rate) = continuity.duplicate_visible_output_rate {
            push_metric_header(
                &mut out,
                "clawde_free_continuity_duplicate_visible_output_rate",
                "Fraction of free-mode turns with duplicate visible output (0 to 1).",
                "gauge",
            );
            push_line(
                &mut out,
                format!("clawde_free_continuity_duplicate_visible_output_rate {rate:.4}"),
            );
        }
        if let Some(rate) = continuity.duplicate_tool_call_rate {
            push_metric_header(
                &mut out,
                "clawde_free_continuity_duplicate_tool_call_rate",
                "Fraction of free-mode turns with a duplicate tool call (0 to 1).",
                "gauge",
            );
            push_line(
                &mut out,
                format!("clawde_free_continuity_duplicate_tool_call_rate {rate:.4}"),
            );
        }

        out
    }
}

fn normalized_endpoint(path: &str) -> &'static str {
    match path {
        "/v1/chat/completions" => "/v1/chat/completions",
        "/v1/responses" => "/v1/responses",
        "/v1/models" => "/v1/models",
        "/healthz" => "/healthz",
        "/status" => "/status",
        "/metrics" => "/metrics",
        other if other.starts_with("/v1/models/") => "/v1/models/{id}",
        _ => "other",
    }
}

fn push_metric_header(out: &mut String, name: &str, help: &str, kind: &str) {
    push_line(out, format!("# HELP {name} {help}"));
    push_line(out, format!("# TYPE {name} {kind}"));
}

fn push_line(out: &mut String, line: impl AsRef<str>) {
    out.push_str(line.as_ref());
    out.push('\n');
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn prometheus_exposes_http_and_routing_counters() {
        let metrics = GatewayMetrics::new();
        metrics.record_http("/v1/chat/completions", 200, Duration::from_millis(120));
        metrics.record_http("/v1/models/abc", 404, Duration::from_millis(10));
        metrics.record_http("/some/unknown/path", 404, Duration::from_millis(1));
        metrics.record_routing_event();

        let body = metrics.render_prometheus(&ProviderRegistry::new(), 2, false);
        assert!(body.contains("# TYPE clawde_gateway_http_requests_total counter"));
        assert!(body.contains(
            "clawde_gateway_http_requests_total{endpoint=\"/v1/chat/completions\",status=\"200\"} 1"
        ));
        assert!(body.contains(
            "clawde_gateway_http_requests_total{endpoint=\"/v1/models/{id}\",status=\"404\"} 1"
        ));
        assert!(body
            .contains("clawde_gateway_http_requests_total{endpoint=\"other\",status=\"404\"} 1"));
        assert!(body.contains(
            "clawde_gateway_http_request_duration_seconds_sum{endpoint=\"/v1/chat/completions\"} 0.120000"
        ));
        assert!(body.contains(
            "clawde_gateway_http_request_duration_seconds_count{endpoint=\"/v1/chat/completions\"} 1"
        ));
        assert!(body.contains("clawde_gateway_active_streams 2"));
        assert!(body.contains("clawde_gateway_routing_events_total 1"));
        assert!(body.contains("# TYPE clawde_free_usage_requests_total counter"));
        assert!(body.contains("# TYPE clawde_free_continuity_turns_total counter"));
        assert!(body.contains("clawde_free_continuity_turns_total "));
        assert!(body.contains("# TYPE clawde_free_continuity_fallback_turns_total counter"));
    }

    #[test]
    fn routing_event_log_appends_jsonl_without_prompt_or_key_fields() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("routing.jsonl");
        let log = RoutingEventLog::new(Some(path.clone()));
        assert!(log.enabled());
        assert_eq!(log.path(), Some(path.as_path()));

        let first = RoutingEvent::new(
            "chat.completions",
            "free/auto",
            "free",
            "free/auto",
            false,
            true,
            Some("coding"),
            false,
            true,
        );
        let second = RoutingEvent::new(
            "responses",
            "free/groq/test-model",
            "free",
            "free/groq/test-model",
            true,
            true,
            None,
            true,
            false,
        );
        assert!(log.record(&first));
        assert!(log.record(&second));

        let text = std::fs::read_to_string(&path).expect("log reads");
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid JSON line"))
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["endpoint"], "chat.completions");
        assert_eq!(lines[0]["requested_model"], "free/auto");
        assert_eq!(lines[0]["provider"], "free");
        assert_eq!(lines[0]["wire_model"], "free/auto");
        assert_eq!(lines[0]["stream"], false);
        assert_eq!(lines[0]["agent_mode"], true);
        assert_eq!(lines[0]["workload"], "coding");
        assert_eq!(lines[0]["strict"], false);
        assert_eq!(lines[0]["session_hint"], true);
        assert_eq!(lines[1]["endpoint"], "responses");
        assert_eq!(lines[1]["strict"], true);
        assert!(lines[1].get("workload").is_none());

        for forbidden in [
            "messages",
            "content",
            "prompt",
            "authorization",
            "bearer",
            "api_key",
            "allowed_keys",
            "session_id",
        ] {
            assert!(
                !text.contains(forbidden),
                "log must not contain {forbidden}: {text}"
            );
        }
    }

    #[test]
    fn routing_event_log_is_disabled_without_a_path() {
        let log = RoutingEventLog::new(None);
        assert!(!log.enabled());
        assert_eq!(log.path(), None);
        let event = RoutingEvent::new(
            "chat.completions",
            "free/auto",
            "free",
            "free/auto",
            false,
            false,
            None,
            false,
            false,
        );
        assert!(!log.record(&event));
    }

    #[tokio::test]
    async fn metrics_endpoint_requires_auth_and_records_requests() {
        use axum::body::{to_bytes, Body};
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let state = crate::router::GatewayState {
            config: crate::config::EffectiveGatewayConfig {
                allowed_keys: vec!["metrics-test-key".to_string()],
                ..crate::config::EffectiveGatewayConfig::default()
            },
            limiter: std::sync::Arc::new(crate::auth::RateLimiter::new(100, 100_000)),
            registry: std::sync::Arc::new(ProviderRegistry::new()),
            draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            active_streams: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            in_flight: std::sync::Arc::new(tokio::sync::Semaphore::new(8)),
            force_cancel: tokio_util::sync::CancellationToken::new(),
            sessions: std::sync::Arc::new(crate::session::SessionStore::new(8, 3600)),
            metrics: std::sync::Arc::new(GatewayMetrics::new()),
            routing_events: std::sync::Arc::new(RoutingEventLog::new(None)),
        };
        let router = crate::router::build_router(state);

        let unauthorized = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let wrong_key = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .header("authorization", "Bearer wrong-metrics-key")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(wrong_key.status(), StatusCode::UNAUTHORIZED);

        let models = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/models")
                    .header("authorization", "Bearer metrics-test-key")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(models.status(), StatusCode::OK);

        let response = router
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .header("authorization", "Bearer metrics-test-key")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(response.status(), StatusCode::OK);
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(content_type.starts_with("text/plain"));
        assert!(
            content_type.contains("version=0.0.4"),
            "unexpected content type: {content_type}"
        );
        let bytes = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body reads");
        let body = String::from_utf8(bytes.to_vec()).expect("utf8 body");
        assert!(body.contains("clawde_gateway_up 1"));
        assert!(body.contains(
            "clawde_gateway_http_requests_total{endpoint=\"/v1/models\",status=\"200\"} 1"
        ));
    }
}
