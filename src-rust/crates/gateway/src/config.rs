//! Gateway configuration — thin wrapper over `clawde_core::config::GatewayConfig`
//! plus CLI overrides.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use clawde_core::config::{GatewayConfig, GatewayVirtualKey};

use crate::tool_exec::GatewayPermissionMode;

/// A validated virtual key parsed from `gateway.virtualKeys`.
#[derive(Debug, Clone)]
pub struct EffectiveVirtualKey {
    pub key: String,
    pub name: String,
    pub allowed_models: Vec<String>,
    pub rpm: Option<u32>,
    pub tpm: Option<u32>,
    pub expires_at: Option<DateTime<Utc>>,
}

impl EffectiveVirtualKey {
    /// Whether `model` is allowed. An empty allowlist allows every model; a
    /// trailing `*` matches a prefix (for example `free/*`).
    pub fn allows_model(&self, model: &str) -> bool {
        self.allowed_models.is_empty()
            || self
                .allowed_models
                .iter()
                .any(|pattern| match pattern.strip_suffix('*') {
                    Some(prefix) => model.starts_with(prefix),
                    None => pattern == model,
                })
    }
}

/// Effective gateway config: settings base + CLI overrides.
///
/// `key` can come from `CLAWDE_GATEWAY_KEY` env or `--key` CLI flag; the
/// settings `allowed_keys` list is merged in.
#[derive(Debug, Clone)]
pub struct EffectiveGatewayConfig {
    pub listen: String,
    pub allow_non_loopback: bool,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,
    pub allowed_keys: Vec<String>,
    /// Scoped virtual keys from settings (validated, parsed expiry).
    pub virtual_keys: Vec<EffectiveVirtualKey>,
    pub rpm: u32,
    pub tpm: u32,
    pub max_in_flight_per_upstream: usize,
    pub request_timeout_secs: u64,
    pub discovery_refresh_secs: u64,
    pub shutdown_grace_secs: u64,
    /// Server-side agent loop enabled regardless of client `max_tool_calls`.
    pub agent_mode: bool,
    /// Default agent-loop tool-call cap (client `max_tool_calls` overrides).
    pub max_tool_calls: u32,
    /// Tool permission posture for the agent loop.
    pub permission_mode: GatewayPermissionMode,
    /// Workspace paths for the built-in tools; `[0]` is the working dir.
    pub workspace_paths: Vec<PathBuf>,
    /// Replacement list for the default built-in tool surface.
    pub builtin_tools: Vec<String>,
    /// Max in-memory response sessions retained for continuation (D5).
    pub session_capacity: usize,
    /// TTL for retained response sessions, in seconds.
    pub session_ttl_secs: u64,
    /// Optional append-only JSONL routing event log path.
    pub routing_events_path: Option<PathBuf>,
}

impl EffectiveGatewayConfig {
    /// Build from settings + CLI overrides. Fails when `permissionMode` is not
    /// one of `allow-readonly` | `allow` | `deny`.
    pub fn from_settings(base: &GatewayConfig, cli_key: Option<String>) -> Result<Self, String> {
        let mut allowed_keys = base.allowed_keys.clone();
        if let Some(key) = cli_key {
            if !allowed_keys.contains(&key) {
                allowed_keys.push(key);
            }
        }
        // Environment override is a single key.
        if let Ok(env_key) = std::env::var("CLAWDE_GATEWAY_KEY") {
            if !env_key.is_empty() && !allowed_keys.contains(&env_key) {
                allowed_keys.push(env_key);
            }
        }
        let virtual_keys = parse_virtual_keys(&base.virtual_keys, &allowed_keys)?;
        let permission_mode = parse_permission_mode(&base.permission_mode)?;
        let routing_events_path = base
            .routing_events_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        Ok(Self {
            listen: base.listen.clone(),
            allow_non_loopback: base.allow_non_loopback,
            tls_cert_path: base.tls_cert_path.clone(),
            tls_key_path: base.tls_key_path.clone(),
            allowed_keys,
            virtual_keys,
            rpm: base.rpm,
            tpm: base.tpm,
            max_in_flight_per_upstream: base.max_in_flight_per_upstream,
            request_timeout_secs: base.request_timeout_secs,
            discovery_refresh_secs: base.discovery_refresh_secs,
            shutdown_grace_secs: base.shutdown_grace_secs,
            agent_mode: base.agent_mode,
            max_tool_calls: base.max_tool_calls.max(1),
            permission_mode,
            workspace_paths: base.workspace_paths.clone(),
            builtin_tools: base.builtin_tools.clone(),
            session_capacity: base.session_capacity.max(1),
            session_ttl_secs: base.session_ttl_secs,
            routing_events_path,
        })
    }
}

impl Default for EffectiveGatewayConfig {
    fn default() -> Self {
        // The built-in default config is static and always valid.
        Self::from_settings(&GatewayConfig::default(), None)
            .expect("default gateway config is valid")
    }
}

/// Validate and parse configured virtual keys. Startup fails on an empty or
/// duplicate key, a zero cap, an empty allowlist entry, or a bad expiry.
fn parse_virtual_keys(
    raw: &[GatewayVirtualKey],
    allowed_keys: &[String],
) -> Result<Vec<EffectiveVirtualKey>, String> {
    let mut parsed: Vec<EffectiveVirtualKey> = Vec::with_capacity(raw.len());
    for (index, entry) in raw.iter().enumerate() {
        let label = if entry.name.trim().is_empty() {
            format!("gateway.virtualKeys[{index}]")
        } else {
            format!("gateway.virtualKeys[{index}] ({})", entry.name.trim())
        };
        let key = entry.key.trim();
        if key.is_empty() {
            return Err(format!("{label}: key must not be empty"));
        }
        if allowed_keys.iter().any(|allowed| allowed.as_str() == key) {
            return Err(format!(
                "{label}: key duplicates an unrestricted gateway key; remove it from allowedKeys/--key/CLAWDE_GATEWAY_KEY"
            ));
        }
        if parsed.iter().any(|existing| existing.key.as_str() == key) {
            return Err(format!("{label}: duplicates an earlier virtual key"));
        }
        if entry.rpm == Some(0) {
            return Err(format!("{label}: rpm must be greater than 0"));
        }
        if entry.tpm == Some(0) {
            return Err(format!("{label}: tpm must be greater than 0"));
        }
        let mut allowed_models: Vec<String> = Vec::with_capacity(entry.allowed_models.len());
        for pattern in &entry.allowed_models {
            let pattern = pattern.trim();
            if pattern.is_empty() {
                return Err(format!(
                    "{label}: allowedModels must not contain empty entries"
                ));
            }
            if !allowed_models
                .iter()
                .any(|existing| existing.as_str() == pattern)
            {
                allowed_models.push(pattern.to_string());
            }
        }
        let expires_at = match entry.expires_at.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => Some(
                DateTime::parse_from_rfc3339(value)
                    .map_err(|_| {
                        format!(
                            "{label}: invalid expiresAt '{value}' (expected RFC 3339, for example 2027-01-01T00:00:00Z)"
                        )
                    })?
                    .with_timezone(&Utc),
            ),
            _ => None,
        };
        parsed.push(EffectiveVirtualKey {
            key: key.to_string(),
            name: entry.name.trim().to_string(),
            allowed_models,
            rpm: entry.rpm,
            tpm: entry.tpm,
            expires_at,
        });
    }
    Ok(parsed)
}

/// Parse the `permissionMode` settings string into the executor posture.
fn parse_permission_mode(value: &str) -> Result<GatewayPermissionMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "allow-readonly" | "allow_readonly" | "readonly" => {
            Ok(GatewayPermissionMode::AllowReadonly)
        }
        "allow" => Ok(GatewayPermissionMode::Allow),
        "allow-autopilot" | "allow_autopilot" | "autopilot" => {
            Ok(GatewayPermissionMode::AllowAutopilot)
        }
        "deny" => Ok(GatewayPermissionMode::Deny),
        other => Err(format!(
            "invalid gateway.permissionMode '{other}' (expected 'allow-readonly', 'allow', 'allow-autopilot', or 'deny')"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_permission_modes() {
        for (s, want) in [
            ("allow-readonly", GatewayPermissionMode::AllowReadonly),
            ("allow_readonly", GatewayPermissionMode::AllowReadonly),
            ("allow", GatewayPermissionMode::Allow),
            ("allow-autopilot", GatewayPermissionMode::AllowAutopilot),
            ("allow_autopilot", GatewayPermissionMode::AllowAutopilot),
            ("autopilot", GatewayPermissionMode::AllowAutopilot),
            ("deny", GatewayPermissionMode::Deny),
        ] {
            let cfg = GatewayConfig {
                permission_mode: s.to_string(),
                ..GatewayConfig::default()
            };
            let eff = EffectiveGatewayConfig::from_settings(&cfg, None).unwrap();
            assert_eq!(eff.permission_mode, want, "for {s}");
        }
    }

    #[test]
    fn rejects_invalid_permission_mode() {
        let cfg = GatewayConfig {
            permission_mode: "everything".to_string(),
            ..GatewayConfig::default()
        };
        assert!(EffectiveGatewayConfig::from_settings(&cfg, None).is_err());
    }

    #[test]
    fn client_cap_defaults_from_settings() {
        let cfg = GatewayConfig {
            max_tool_calls: 5,
            agent_mode: true,
            ..GatewayConfig::default()
        };
        let eff = EffectiveGatewayConfig::from_settings(&cfg, None).unwrap();
        assert_eq!(eff.max_tool_calls, 5);
        assert!(eff.agent_mode);
    }

    #[test]
    fn routing_events_path_uses_camel_case_and_is_optional() {
        let cfg: GatewayConfig =
            serde_json::from_str(r#"{"routingEventsPath":"/tmp/routing.jsonl"}"#).unwrap();
        assert_eq!(
            cfg.routing_events_path.as_deref(),
            Some("/tmp/routing.jsonl")
        );
        let eff = EffectiveGatewayConfig::from_settings(&cfg, None).unwrap();
        assert_eq!(
            eff.routing_events_path,
            Some(PathBuf::from("/tmp/routing.jsonl"))
        );

        let default = serde_json::to_value(GatewayConfig::default()).unwrap();
        assert!(default.get("routingEventsPath").is_none());
        assert_eq!(
            EffectiveGatewayConfig::from_settings(&GatewayConfig::default(), None)
                .unwrap()
                .routing_events_path,
            None
        );

        let blank = GatewayConfig {
            routing_events_path: Some("   ".to_string()),
            ..GatewayConfig::default()
        };
        assert_eq!(
            EffectiveGatewayConfig::from_settings(&blank, None)
                .unwrap()
                .routing_events_path,
            None
        );
    }

    #[test]
    fn parses_documented_camel_case_gateway_knobs() {
        let cfg: GatewayConfig = serde_json::from_str(
            r#"{
                "allowedKeys": ["full-key"],
                "maxInFlightPerUpstream": 3,
                "requestTimeoutSecs": 45,
                "discoveryRefreshSecs": 60,
                "shutdownGraceSecs": 7
            }"#,
        )
        .unwrap();
        let eff = EffectiveGatewayConfig::from_settings(&cfg, None).unwrap();
        assert_eq!(eff.allowed_keys, vec!["full-key"]);
        assert_eq!(eff.max_in_flight_per_upstream, 3);
        assert_eq!(eff.request_timeout_secs, 45);
        assert_eq!(eff.discovery_refresh_secs, 60);
        assert_eq!(eff.shutdown_grace_secs, 7);
    }

    #[test]
    fn parses_virtual_keys_with_scope_caps_and_expiry() {
        let cfg: GatewayConfig = serde_json::from_str(
            r#"{
                "allowedKeys": ["full-key"],
                "virtualKeys": [{
                    "key": "scoped-key",
                    "name": "Team",
                    "allowedModels": ["free/*", " test/ok "],
                    "rpm": 5,
                    "tpm": 1000,
                    "expiresAt": "2999-01-01T00:00:00Z"
                }]
            }"#,
        )
        .unwrap();
        let eff = EffectiveGatewayConfig::from_settings(&cfg, None).unwrap();
        assert_eq!(eff.virtual_keys.len(), 1);
        let vk = &eff.virtual_keys[0];
        assert_eq!(vk.key, "scoped-key");
        assert_eq!(vk.name, "Team");
        assert_eq!(
            vk.allowed_models,
            vec!["free/*".to_string(), "test/ok".to_string()]
        );
        assert_eq!(vk.rpm, Some(5));
        assert_eq!(vk.tpm, Some(1000));
        assert!(vk.expires_at.is_some());
        assert!(vk.allows_model("free/auto"));
        assert!(vk.allows_model("free/groq"));
        assert!(vk.allows_model("test/ok"));
        assert!(!vk.allows_model("test/other"));
        assert!(!vk.allows_model("free"));
    }

    #[test]
    fn empty_allowlist_allows_every_model() {
        let cfg: GatewayConfig =
            serde_json::from_str(r#"{"virtualKeys": [{"key": "scoped-key"}]}"#).unwrap();
        let eff = EffectiveGatewayConfig::from_settings(&cfg, None).unwrap();
        assert!(eff.virtual_keys[0].allows_model("anything/model"));
    }

    #[test]
    fn rejects_invalid_virtual_keys() {
        for (json, want) in [
            (r#"{"virtualKeys": [{"key": "  "}]}"#, "must not be empty"),
            (
                r#"{"virtualKeys": [{"key": "k", "rpm": 0}]}"#,
                "rpm must be greater than 0",
            ),
            (
                r#"{"virtualKeys": [{"key": "k", "tpm": 0}]}"#,
                "tpm must be greater than 0",
            ),
            (
                r#"{"virtualKeys": [{"key": "k", "allowedModels": [" "]}]}"#,
                "must not contain empty entries",
            ),
            (
                r#"{"virtualKeys": [{"key": "k", "expiresAt": "tomorrow"}]}"#,
                "invalid expiresAt",
            ),
            (
                r#"{"virtualKeys": [{"key": "k"}, {"key": "k"}]}"#,
                "duplicates an earlier virtual key",
            ),
        ] {
            let cfg: GatewayConfig = serde_json::from_str(json).unwrap();
            let err = EffectiveGatewayConfig::from_settings(&cfg, None)
                .expect_err("invalid virtual key must fail");
            assert!(err.contains(want), "expected '{want}' in '{err}'");
        }
    }

    #[test]
    fn rejects_virtual_key_duplicating_an_allowed_key() {
        let cfg: GatewayConfig = serde_json::from_str(
            r#"{"allowed_keys": ["shared"], "virtualKeys": [{"key": "shared"}]}"#,
        )
        .unwrap();
        let err = EffectiveGatewayConfig::from_settings(&cfg, None)
            .expect_err("duplicate between allowed and virtual keys must fail");
        assert!(err.contains("duplicates an unrestricted gateway key"));
    }
}
