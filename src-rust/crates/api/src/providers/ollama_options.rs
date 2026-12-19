//! Centralized Ollama configuration helpers.
//!
//! One authoritative conversion point for Ollama request options (spec
//! `ollama-tui-centralization-spec.md` §Request option wire shape): the
//! settings layer persists raw values, the TUI consumes preset tables from
//! here, and the request pipeline builds the native `options` object from
//! the canonical keys via [`native_options_value`].
//!
//! Transport (2026-09): Ollama chat goes over the **native `/api/chat`**
//! endpoint (`OllamaNativeProvider`). Verified against Ollama 0.33: the
//! native endpoint honors every option below (`options.num_ctx`,
//! `options.num_predict`, top-level `keep_alive`, sampling controls),
//! whereas the OpenAI-compatible `/v1` shim silently drops nested
//! `options.*` — one reason `/v1` is no longer the chat transport.
//!
//! `keep_alive` is unload/residency semantics: on the wire it is a
//! top-level `/api/chat` field, not an `options` entry. [`native_options_value`]
//! still returns it (keyed by its canonical name); the provider splits it
//! out when shaping the request body.

use serde_json::{json, Value};

// The Go-style duration parser lives in clawde-core so the lifecycle
// machinery (preload/unload) can read the persisted `keep_alive` without a
// dependency on this crate (core has no clawde-api dependency). This module
// re-exports it as the single user-facing conversion point.
pub use clawde_core::config::{
    ollama_keep_alive_value_to_secs as keep_alive_value_to_secs,
    ollama_parse_keep_alive_str as parse_keep_alive_str,
};

// ---------------------------------------------------------------------------
// Preset tables (single source for the TUI screens)
// ---------------------------------------------------------------------------

/// Context-window presets offered by the Ollama UI. `0` = unset (the UI
/// shows "Ollama/model default").
pub const OLLAMA_CTX_PRESETS: &[(&str, u64)] = &[
    ("2K", 2_048),
    ("4K", 4_096),
    ("8K", 8_192),
    ("12K", 12_288),
    ("16K", 16_384),
    ("32K", 32_768),
    ("64K", 65_536),
    ("128K", 131_072),
];

/// Max-output-token presets. `0` = unset.
pub const OLLAMA_PREDICT_PRESETS: &[(&str, u64)] = &[
    ("512", 512),
    ("1K", 1_024),
    ("2K", 2_048),
    ("4K", 4_096),
    ("8K", 8_192),
    ("16K", 16_384),
];

/// Keep-alive presets in seconds. `-1` = keep loaded forever, `0` = unload
/// immediately after the request.
pub const OLLAMA_KEEP_ALIVE_PRESETS: &[(&str, i64)] = &[
    ("unload after request", 0),
    ("5 min", 300),
    ("10 min", 600),
    ("30 min", 1_800),
    ("1 hour", 3_600),
    ("forever", -1),
];

/// Sampling-temperature presets (f64; `None`-like sentinel handled by the
/// string layer). Labels are display strings; conversion helpers below map
/// both directions.
pub const OLLAMA_TEMPERATURE_PRESETS: &[(&str, f64)] = &[
    ("0 (deterministic)", 0.0),
    ("0.2 (precise)", 0.2),
    ("0.7 (balanced)", 0.7),
    ("1.0 (creative)", 1.0),
];

/// Top-p presets.
pub const OLLAMA_TOP_P_PRESETS: &[(&str, f64)] = &[
    ("0.5", 0.5),
    ("0.9 (typical)", 0.9),
    ("0.95", 0.95),
    ("1.0 (off)", 1.0),
];

/// Top-k presets. `0` disables the cutoff in Ollama.
pub const OLLAMA_TOP_K_PRESETS: &[(&str, i64)] = &[
    ("0 (off)", 0),
    ("20", 20),
    ("40", 40),
    ("64", 64),
    ("100", 100),
    ("200", 200),
];

/// Canonical Ollama option keys persisted under
/// `provider_configs["ollama"].options` (and mirrored to the top-level
/// `providers` map by the settings layer). Order is the display order in
/// `/ollama` and `/ollama options`.
pub const OLLAMA_OPTION_KEYS: &[&str] = &[
    "num_ctx",
    "num_predict",
    "keep_alive",
    "temperature",
    "top_p",
    "top_k",
    "seed",
    "stop",
    "repeat_penalty",
    "repeat_last_n",
    "num_keep",
    "presence_penalty",
    "frequency_penalty",
    "min_p",
    "typical_p",
    "tfs_z",
    "mirostat",
    "mirostat_tau",
    "mirostat_eta",
    "think",
];

/// Value shape for one canonical Ollama option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OllamaOptionKind {
    TokenCount,
    KeepAlive,
    Float,
    Integer,
    Stop,
    Toggle,
}

/// One canonical Ollama option with its human description and value shape.
pub struct OllamaOptionSpec {
    pub key: &'static str,
    pub description: &'static str,
    pub kind: OllamaOptionKind,
}

/// The complete schema of user-editable Ollama request and residency options.
pub const OLLAMA_OPTION_SPECS: &[OllamaOptionSpec] = &[
    OllamaOptionSpec {
        key: "num_ctx",
        description: "Context window in tokens (options.num_ctx).",
        kind: OllamaOptionKind::TokenCount,
    },
    OllamaOptionSpec {
        key: "num_predict",
        description: "Maximum output tokens per reply.",
        kind: OllamaOptionKind::TokenCount,
    },
    OllamaOptionSpec {
        key: "keep_alive",
        description: "How long Ollama keeps the model loaded.",
        kind: OllamaOptionKind::KeepAlive,
    },
    OllamaOptionSpec {
        key: "temperature",
        description: "Sampling temperature (0 = deterministic).",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "top_p",
        description: "Nucleus sampling probability cutoff (0-1).",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "top_k",
        description: "Keep only the top K token candidates (0 = off).",
        kind: OllamaOptionKind::Integer,
    },
    OllamaOptionSpec {
        key: "seed",
        description: "Random seed for reproducible output.",
        kind: OllamaOptionKind::Integer,
    },
    OllamaOptionSpec {
        key: "stop",
        description: "Stop sequences, separated by commas.",
        kind: OllamaOptionKind::Stop,
    },
    OllamaOptionSpec {
        key: "repeat_penalty",
        description: "Penalty applied to repeated tokens.",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "repeat_last_n",
        description: "Recent-token window for repeat_penalty (-1 = context).",
        kind: OllamaOptionKind::Integer,
    },
    OllamaOptionSpec {
        key: "num_keep",
        description: "Initial prompt tokens kept in the KV cache.",
        kind: OllamaOptionKind::Integer,
    },
    OllamaOptionSpec {
        key: "presence_penalty",
        description: "Penalty for tokens that already appeared.",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "frequency_penalty",
        description: "Penalty scaled by token frequency.",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "min_p",
        description: "Minimum probability relative to the top token (0-1).",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "typical_p",
        description: "Typical-sampling cumulative probability (0-1).",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "tfs_z",
        description: "Tail-free sampling z value (1 = off).",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "mirostat",
        description: "Mirostat sampling mode (0 off, 1, 2).",
        kind: OllamaOptionKind::Integer,
    },
    OllamaOptionSpec {
        key: "mirostat_tau",
        description: "Mirostat target entropy.",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "mirostat_eta",
        description: "Mirostat learning rate.",
        kind: OllamaOptionKind::Float,
    },
    OllamaOptionSpec {
        key: "think",
        description:
            "Enable or disable thinking for thinking-capable models (top-level /api/chat think).",
        kind: OllamaOptionKind::Toggle,
    },
];

/// Look up an option spec by key.
pub fn option_spec(key: &str) -> Option<&'static OllamaOptionSpec> {
    OLLAMA_OPTION_SPECS.iter().find(|spec| spec.key == key)
}

// ---------------------------------------------------------------------------
// Preset conversion helpers (display string <-> raw value)
// ---------------------------------------------------------------------------
// Round-trip rule: `*_to_label` output must always parse back through the
// matching `label_to_*`. Non-preset values render as `"<raw> (custom)"` and
// every parser strips that suffix, so a hand-set value survives a
// display-label round-trip instead of being treated as unset.

/// The five common options the `/ollama` screen edits, in display order
/// (mirrored by the TUI dialog's `OPTION_KEYS_ORDER`).
pub const COMMON_OPTION_KEYS: &[&str] = &[
    "num_ctx",
    "num_predict",
    "keep_alive",
    "temperature",
    "top_p",
];

// keep_alive parsing moved to `clawde_core::config` (re-exported above) so
// the preload/unload lifecycle in core shares the exact same wire-format
// semantics as the chat transport.

/// Human label for a raw num_ctx value, or `"Ollama/model default"` when
/// unset/zero.
pub fn num_ctx_to_label(n: u64) -> String {
    if n == 0 {
        return "Ollama/model default".to_string();
    }
    for (label, val) in OLLAMA_CTX_PRESETS {
        if *val == n {
            return (*label).to_string();
        }
    }
    // Raw token count, not a K approximation: integer division claimed e.g.
    // 49152 was "48K" (= 49152, fine) but 65537 was "64K" (= 65536, wrong).
    format!("{n} (custom)")
}

/// Parse a preset label (or custom integer string) into a raw num_ctx value.
/// `None` = unset.
pub fn label_to_num_ctx(label: &str) -> Option<u64> {
    for (name, val) in OLLAMA_CTX_PRESETS {
        if *name == label {
            return Some(*val);
        }
    }
    let trimmed = label.trim();
    let bare = trimmed.strip_suffix(" (custom)").unwrap_or(trimmed);
    bare.strip_suffix('K')
        .and_then(|s| s.parse::<u64>().ok())
        .map(|k| k * 1024)
        .or_else(|| bare.parse::<u64>().ok())
}

/// Human label for a raw num_predict value.
pub fn num_predict_to_label(n: u64) -> String {
    if n == 0 {
        return "Ollama/model default".to_string();
    }
    for (label, val) in OLLAMA_PREDICT_PRESETS {
        if *val == n {
            return (*label).to_string();
        }
    }
    format!("{n} (custom)")
}

/// Parse a preset label (or custom integer string) into raw num_predict.
pub fn label_to_num_predict(label: &str) -> Option<u64> {
    for (name, val) in OLLAMA_PREDICT_PRESETS {
        if *name == label {
            return Some(*val);
        }
    }
    let trimmed = label.trim();
    let bare = trimmed.strip_suffix(" (custom)").unwrap_or(trimmed);
    bare.strip_suffix('K')
        .and_then(|s| s.parse::<u64>().ok())
        .map(|k| k * 1024)
        .or_else(|| bare.parse::<u64>().ok())
}

/// Human label for a raw keep_alive value (seconds).
pub fn keep_alive_to_label(n: i64) -> String {
    for (label, val) in OLLAMA_KEEP_ALIVE_PRESETS {
        if *val == n {
            return (*label).to_string();
        }
    }
    if n < 0 {
        return "forever".to_string();
    }
    format!("{n} (custom)")
}

/// Parse a preset label into raw keep_alive seconds. Duration strings
/// ("5m", "1h30m", "90s") and bare integers are accepted.
pub fn label_to_keep_alive(label: &str) -> Option<i64> {
    for (name, val) in OLLAMA_KEEP_ALIVE_PRESETS {
        if *name == label {
            return Some(*val);
        }
    }
    let trimmed = label.trim();
    let bare = trimmed.strip_suffix(" (custom)").unwrap_or(trimmed);
    parse_keep_alive_str(bare)
}

/// Human label for a raw temperature value.
pub fn temperature_to_label(t: f64) -> String {
    for (label, val) in OLLAMA_TEMPERATURE_PRESETS {
        if (*val - t).abs() < 1e-9 {
            return (*label).to_string();
        }
    }
    format!("{t} (custom)")
}

/// Parse a preset label (or custom float string) into a temperature.
pub fn label_to_temperature(label: &str) -> Option<f64> {
    for (name, val) in OLLAMA_TEMPERATURE_PRESETS {
        if *name == label {
            return Some(*val);
        }
    }
    let trimmed = label.trim();
    let bare = trimmed.strip_suffix(" (custom)").unwrap_or(trimmed);
    bare.parse::<f64>().ok()
}

/// Human label for a raw top_p value.
pub fn top_p_to_label(t: f64) -> String {
    for (label, val) in OLLAMA_TOP_P_PRESETS {
        if (*val - t).abs() < 1e-9 {
            return (*label).to_string();
        }
    }
    format!("{t} (custom)")
}

/// Parse a preset label (or custom float string) into a top_p.
pub fn label_to_top_p(label: &str) -> Option<f64> {
    for (name, val) in OLLAMA_TOP_P_PRESETS {
        if *name == label {
            return Some(*val);
        }
    }
    let trimmed = label.trim();
    let bare = trimmed.strip_suffix(" (custom)").unwrap_or(trimmed);
    bare.parse::<f64>().ok()
}

// ---------------------------------------------------------------------------
// Canonical value normalization (settings raw value <-> canonical JSON)
// ---------------------------------------------------------------------------

/// Preset labels and canonical values for one option, in display order.
/// Empty means the option has presets disabled and must be typed with Enter.
pub fn option_presets(key: &str) -> Vec<(String, Value)> {
    match key {
        "num_ctx" => OLLAMA_CTX_PRESETS
            .iter()
            .map(|(label, value)| ((*label).to_string(), json!(value)))
            .collect(),
        "num_predict" => OLLAMA_PREDICT_PRESETS
            .iter()
            .map(|(label, value)| ((*label).to_string(), json!(value)))
            .collect(),
        "keep_alive" => OLLAMA_KEEP_ALIVE_PRESETS
            .iter()
            .map(|(label, value)| ((*label).to_string(), json!(value)))
            .collect(),
        "temperature" => OLLAMA_TEMPERATURE_PRESETS
            .iter()
            .map(|(label, value)| ((*label).to_string(), json!(value)))
            .collect(),
        "top_p" => OLLAMA_TOP_P_PRESETS
            .iter()
            .map(|(label, value)| ((*label).to_string(), json!(value)))
            .collect(),
        "top_k" => OLLAMA_TOP_K_PRESETS
            .iter()
            .map(|(label, value)| ((*label).to_string(), json!(value)))
            .collect(),
        "repeat_penalty" => vec![
            ("0.8".to_string(), json!(0.8)),
            ("1.0 (off)".to_string(), json!(1.0)),
            ("1.1".to_string(), json!(1.1)),
            ("1.2".to_string(), json!(1.2)),
        ],
        "repeat_last_n" => vec![
            ("64".to_string(), json!(64)),
            ("128".to_string(), json!(128)),
            ("512".to_string(), json!(512)),
            ("2048".to_string(), json!(2048)),
        ],
        "num_keep" => vec![
            ("0".to_string(), json!(0)),
            ("24".to_string(), json!(24)),
            ("64".to_string(), json!(64)),
        ],
        "presence_penalty" | "frequency_penalty" => vec![
            ("0 (off)".to_string(), json!(0.0)),
            ("0.5".to_string(), json!(0.5)),
            ("1.0".to_string(), json!(1.0)),
        ],
        "min_p" => vec![
            ("0 (off)".to_string(), json!(0.0)),
            ("0.05".to_string(), json!(0.05)),
            ("0.1".to_string(), json!(0.1)),
        ],
        "typical_p" => vec![
            ("0.9".to_string(), json!(0.9)),
            ("0.95".to_string(), json!(0.95)),
            ("1.0 (off)".to_string(), json!(1.0)),
        ],
        "tfs_z" => vec![
            ("0 (off)".to_string(), json!(0.0)),
            ("0.9".to_string(), json!(0.9)),
            ("1.0".to_string(), json!(1.0)),
        ],
        "mirostat" => vec![
            ("0 (off)".to_string(), json!(0)),
            ("1".to_string(), json!(1)),
            ("2".to_string(), json!(2)),
        ],
        "mirostat_tau" => vec![
            ("3.0".to_string(), json!(3.0)),
            ("5.0".to_string(), json!(5.0)),
            ("10.0".to_string(), json!(10.0)),
        ],
        "mirostat_eta" => vec![
            ("0.05".to_string(), json!(0.05)),
            ("0.1".to_string(), json!(0.1)),
            ("0.2".to_string(), json!(0.2)),
        ],
        "think" => vec![
            ("true".to_string(), json!(true)),
            ("false".to_string(), json!(false)),
        ],
        _ => Vec::new(),
    }
}

/// Normalize one persisted value into its canonical JSON shape. Numbers win
/// over numeric strings, keep_alive duration strings resolve to seconds,
/// zero token counts mean unset, and stop strings normalize to arrays.
/// Returns `None` for unset-shaped (null/empty) or invalid values so callers
/// omit the key instead of persisting a value that renders as unset.
pub fn normalize_option_value(key: &str, value: &Value) -> Option<Value> {
    if value.is_null() {
        return None;
    }
    if let Value::String(s) = value {
        if s.trim().is_empty() {
            return None;
        }
    }
    if option_spec(key).is_none() {
        return Some(value.clone());
    }
    if key == "think" {
        return match value {
            Value::Bool(flag) => Some(Value::Bool(*flag)),
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "true" | "on" | "yes" | "1" => Some(Value::Bool(true)),
                "false" | "off" | "no" | "0" => Some(Value::Bool(false)),
                _ => None,
            },
            _ => None,
        };
    }
    match key {
        "num_ctx" | "num_predict" => {
            let n = value
                .as_u64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                .or_else(|| {
                    value
                        .as_f64()
                        .filter(|f| *f >= 0.0 && f.fract() == 0.0)
                        .map(|f| f as u64)
                })?;
            (n > 0).then_some(json!(n))
        }
        "keep_alive" => keep_alive_value_to_secs(value).map(|n| json!(n)),
        "top_k" | "seed" | "repeat_last_n" | "num_keep" | "mirostat" => {
            let n = value
                .as_i64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<i64>().ok()))?;
            let valid = match key {
                "top_k" | "seed" | "num_keep" => n >= 0,
                "repeat_last_n" => n >= -1,
                "mirostat" => (0..=2).contains(&n),
                _ => false,
            };
            valid.then_some(json!(n))
        }
        "stop" => match normalize_stop(value) {
            Ok(Value::Array(items)) if !items.is_empty() => Some(Value::Array(items)),
            _ => None,
        },
        _ => {
            let n = value
                .as_f64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
            if !n.is_finite() {
                return None;
            }
            let valid = match key {
                "temperature" => n >= 0.0,
                "top_p" | "min_p" | "typical_p" => (0.0..=1.0).contains(&n),
                "tfs_z" => (0.0..=1.0).contains(&n),
                "repeat_penalty" | "presence_penalty" | "frequency_penalty" => n >= 0.0,
                "mirostat_tau" | "mirostat_eta" => n > 0.0,
                _ => true,
            };
            valid.then_some(json!(n))
        }
    }
}

/// Backward-compatible alias for the original common-option normalizer.
pub fn normalize_common_option(key: &str, value: &Value) -> Option<Value> {
    normalize_option_value(key, value)
}

/// Display label for one canonical raw option value. Callers representing
/// unset use an absent raw value, never an empty string; this helper is only
/// invoked for values that are actually set.
pub fn format_option_value(key: &str, value: &Value) -> String {
    let normalized = normalize_option_value(key, value).unwrap_or_else(|| value.clone());
    match key {
        "num_ctx" => num_ctx_to_label(normalized.as_u64().unwrap_or(0)),
        "num_predict" => num_predict_to_label(normalized.as_u64().unwrap_or(0)),
        "keep_alive" => keep_alive_to_label(normalized.as_i64().unwrap_or(-1)),
        "temperature" => normalized
            .as_f64()
            .map(temperature_to_label)
            .unwrap_or_else(|| normalized.to_string()),
        "top_p" => normalized
            .as_f64()
            .map(top_p_to_label)
            .unwrap_or_else(|| normalized.to_string()),
        _ => {
            if let Some((label, _)) = option_presets(key)
                .into_iter()
                .find(|(_, preset)| values_equal(preset, &normalized))
            {
                return label;
            }
            match key {
                "stop" => match normalize_stop(&normalized) {
                    Ok(Value::Array(items)) => items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    _ => normalized.to_string(),
                },
                _ => normalized.to_string(),
            }
        }
    }
}

/// Backward-compatible alias for the common-option display helper.
pub fn common_option_label(key: &str, value: &Value) -> String {
    format_option_value(key, value)
}

/// Compare two canonical JSON values by numeric value (so `1` and `1.0`
/// match when a preset stores `1.0`).
fn values_equal(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() < 1e-9,
        _ => a == b,
    }
}

/// Parse one user-entered option value (dialog text field or `/ollama set`).
/// Returns `Ok(None)` for an empty input (unset), `Ok(Some(value))` for a
/// canonical persisted value, or `Err(message)` for invalid input.
pub fn parse_option_input(key: &str, input: &str) -> Result<Option<Value>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if option_spec(key).is_none() {
        return Err(format!("Unknown Ollama option '{key}'"));
    }
    // Preset labels win before raw parsing so labels such as "0.2 (precise)"
    // or "unload after request" map to their canonical values.
    if let Some((_, value)) = option_presets(key)
        .into_iter()
        .find(|(label, _)| label.eq_ignore_ascii_case(trimmed))
    {
        return Ok(Some(value));
    }
    let bare = trimmed.strip_suffix(" (custom)").unwrap_or(trimmed);
    let value = match key {
        "num_ctx" => {
            let n = label_to_num_ctx(bare).filter(|n| *n > 0).ok_or_else(|| {
                "num_ctx must be a positive integer (or a K value like 32K)".to_string()
            })?;
            json!(n)
        }
        "num_predict" => {
            let n = label_to_num_predict(bare)
                .filter(|n| *n > 0)
                .ok_or_else(|| {
                    "num_predict must be a positive integer (or a K value like 2K)".to_string()
                })?;
            json!(n)
        }
        "keep_alive" => {
            let n = label_to_keep_alive(bare).ok_or_else(|| {
                "keep_alive must be seconds or a duration like 5m, 1h, or -1".to_string()
            })?;
            json!(n)
        }
        "stop" => {
            if bare.starts_with('[') {
                let parsed: Value = serde_json::from_str(bare).map_err(|_| {
                    "stop must be a JSON string array or comma-separated text".to_string()
                })?;
                let normalized = normalize_stop(&parsed)?;
                if normalized.as_array().is_none_or(Vec::is_empty) {
                    return Err("stop must contain at least one sequence".to_string());
                }
                normalized
            } else {
                let items: Vec<Value> = bare
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(|item| Value::String(item.to_string()))
                    .collect();
                if items.is_empty() {
                    return Err("stop must contain at least one sequence".to_string());
                }
                Value::Array(items)
            }
        }
        "top_k" => {
            let n = bare
                .parse::<i64>()
                .map_err(|_| "top_k must be an integer >= 0".to_string())?;
            if n < 0 {
                return Err("top_k must be >= 0".to_string());
            }
            json!(n)
        }
        "seed" => {
            let n = bare
                .parse::<i64>()
                .map_err(|_| "seed must be an integer >= 0".to_string())?;
            if n < 0 {
                return Err("seed must be >= 0".to_string());
            }
            json!(n)
        }
        "repeat_last_n" => {
            let n = bare
                .parse::<i64>()
                .map_err(|_| "repeat_last_n must be an integer >= -1".to_string())?;
            if n < -1 {
                return Err("repeat_last_n must be >= -1".to_string());
            }
            json!(n)
        }
        "num_keep" => {
            let n = bare
                .parse::<i64>()
                .map_err(|_| "num_keep must be an integer >= 0".to_string())?;
            if n < 0 {
                return Err("num_keep must be >= 0".to_string());
            }
            json!(n)
        }
        "mirostat" => {
            let n = bare
                .parse::<i64>()
                .map_err(|_| "mirostat must be 0, 1, or 2".to_string())?;
            if !(0..=2).contains(&n) {
                return Err("mirostat must be 0, 1, or 2".to_string());
            }
            json!(n)
        }
        "think" => match bare.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" => json!(true),
            "false" | "off" | "no" | "0" => json!(false),
            _ => return Err("think must be true or false".to_string()),
        },
        _ => {
            let n = bare
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("{key} must be a number"))?;
            let valid = match key {
                "temperature" => n >= 0.0,
                "top_p" | "min_p" | "typical_p" => (0.0..=1.0).contains(&n),
                "tfs_z" => (0.0..=1.0).contains(&n),
                "repeat_penalty" | "presence_penalty" | "frequency_penalty" => n >= 0.0,
                "mirostat_tau" | "mirostat_eta" => n > 0.0,
                _ => true,
            };
            if !valid {
                let range = match key {
                    "temperature" => ">= 0",
                    "top_p" | "min_p" | "typical_p" => "between 0 and 1",
                    "tfs_z" => "between 0 and 1",
                    "repeat_penalty" | "presence_penalty" | "frequency_penalty" => ">= 0",
                    "mirostat_tau" | "mirostat_eta" => "> 0",
                    _ => "a finite number",
                };
                return Err(format!("{key} must be {range}"));
            }
            json!(n)
        }
    };
    Ok(Some(value))
}

// ---------------------------------------------------------------------------
// Canonical option extraction + native wire mapping
// ---------------------------------------------------------------------------

/// Extract the canonical Ollama options object from the settings layer.
/// Reads the embedded config's `provider_configs["ollama"].options` (the
/// `/settings` UI write target) and the top-level `providers["ollama"].options`
/// (the documented location); the embedded config wins on collision, matching
/// `Settings::effective_config` semantics. Only the canonical keys are
/// returned — arbitrary other options are passed through verbatim by the
/// request pipeline and are not this module's concern.
pub fn canonical_options(
    settings: &clawde_core::config::Settings,
) -> serde_json::Map<String, Value> {
    let mut merged = serde_json::Map::new();
    if let Some(top) = settings.providers.get("ollama") {
        for key in OLLAMA_OPTION_KEYS {
            if let Some(value) = top.options.get(*key) {
                if let Some(canonical) = normalize_option_value(key, value) {
                    merged.insert((*key).to_string(), canonical);
                }
            }
        }
    }
    if let Some(embedded) = settings.config.provider_configs.get("ollama") {
        for key in OLLAMA_OPTION_KEYS {
            if let Some(value) = embedded.options.get(*key) {
                if let Some(canonical) = normalize_option_value(key, value) {
                    merged.insert((*key).to_string(), canonical);
                }
            }
        }
    }
    merged
}

/// Persist the canonical option map to BOTH settings locations so the
/// effective-config merge can never revive a stale top-level value after a
/// nested key is cleared. Non-option keys (`mode`, `default_host`, `model`,
/// `auto_unload`, …) in the provider option maps are left untouched.
pub fn persist_options(
    settings: &mut clawde_core::config::Settings,
    options: &serde_json::Map<String, Value>,
) {
    let apply = |target: &mut std::collections::HashMap<String, Value>| {
        for key in OLLAMA_OPTION_KEYS {
            match options.get(*key) {
                Some(value) => {
                    target.insert((*key).to_string(), value.clone());
                }
                None => {
                    target.remove(*key);
                }
            }
        }
    };
    apply(
        &mut settings
            .config
            .provider_configs
            .entry("ollama".to_string())
            .or_default()
            .options,
    );
    if let Some(provider) = settings.providers.get_mut("ollama") {
        apply(&mut provider.options);
    }
}

/// Effective configured context window from an Ollama option map.
pub fn options_num_ctx(options: &serde_json::Map<String, Value>) -> Option<u64> {
    options
        .get("num_ctx")
        .and_then(|value| normalize_option_value("num_ctx", value))
        .and_then(|value| value.as_u64())
}

/// Build the native-transport options payload for a dispatch from the
/// canonical persisted options.
///
/// Returns the JSON object carried in `ProviderRequest.provider_options`;
/// `OllamaNativeProvider` splits it into the `/api/chat` body (`options`
/// entries plus the top-level `keep_alive`). Omitted-unless-set semantics:
/// `null` and empty-string values are dropped. All-unset collapses to
/// `Value::Null` so nothing extra is sent.
///
/// `num_predict` participates with a precedence rule: the request pipeline
/// may already carry an effort-derived `max_tokens` as a typed request
/// field, and an explicitly persisted `num_predict` pins the cap on top —
/// the provider applies `request.max_tokens` first and lets an explicit
/// option override it (mirrors the old `/v1` "request field wins" rule).
pub fn native_options_value(options: &serde_json::Map<String, Value>) -> Value {
    let mut obj = serde_json::Map::new();
    for key in OLLAMA_OPTION_KEYS {
        let Some(value) = options.get(*key) else {
            continue;
        };
        let is_set = !(value.is_null()
            || value.is_string() && value.as_str().unwrap_or_default().is_empty());
        if !is_set {
            continue;
        }
        // Zero means "Ollama/model default" for the token-count options (the
        // UI preset tables map 0 to unset); other keys treat 0 as a real
        // value (keep_alive 0 = unload after request, temperature 0 = greedy).
        // Every canonical key canonicalizes here (numeric strings over
        // strings, keep_alive durations to seconds, stop strings to arrays)
        // so hand-edited settings values reach the wire in Ollama's expected
        // shape.
        let Some(canonical) = normalize_option_value(key, value) else {
            continue;
        };
        obj.insert((*key).to_string(), canonical);
    }
    if obj.is_empty() {
        Value::Null
    } else {
        Value::Object(obj)
    }
}

/// Human-readable summary of the effective configuration: each set option
/// with its display value and where it applies. On the native transport
/// every request-shaping option is applied for real; `keep_alive` is
/// labeled separately because it controls server residency, not the
/// request.
pub fn effective_preview(options: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for key in OLLAMA_OPTION_KEYS {
        let Some(value) = options.get(*key) else {
            continue;
        };
        if value.is_null() || (value.is_string() && value.as_str().unwrap_or_default().is_empty()) {
            continue;
        }
        let display = format_option_value(key, value);
        let status = if *key == "keep_alive" {
            "applied (unload timer)"
        } else if *key == "think" {
            "applied (thinking control)"
        } else {
            "applied"
        };
        rows.push((format!("{key}: {display}"), status.to_string()));
    }
    rows
}

/// Validate `stop`: accepted shapes are a string or an array of strings
/// (normalized to an array). Returns a normalized array or an error message.
pub fn normalize_stop(value: &Value) -> Result<Value, String> {
    match value {
        Value::String(s) => Ok(json!([s])),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(s) => out.push(Value::String(s.to_string())),
                    None => return Err("stop sequences must be strings".to_string()),
                }
            }
            Ok(Value::Array(out))
        }
        Value::Null => Ok(Value::Null),
        _ => Err("stop sequences must be a string or array of strings".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_round_trips() {
        assert_eq!(label_to_num_ctx("12K"), Some(12_288));
        assert_eq!(num_ctx_to_label(12_288), "12K");
        assert_eq!(label_to_num_ctx("48K"), Some(49_152));
        assert_eq!(label_to_num_ctx("Ollama/model default"), None);

        assert_eq!(label_to_num_predict("4K"), Some(4_096));
        assert_eq!(num_predict_to_label(2_048), "2K");

        assert_eq!(label_to_keep_alive("forever"), Some(-1));
        assert_eq!(label_to_keep_alive("5 min"), Some(300));
        assert_eq!(keep_alive_to_label(0), "unload after request");

        assert_eq!(label_to_temperature("0.2 (precise)"), Some(0.2));
        assert_eq!(temperature_to_label(0.7), "0.7 (balanced)");
        assert_eq!(label_to_top_p("0.9 (typical)"), Some(0.9));
    }

    #[test]
    fn custom_labels_round_trip_losslessly() {
        // Every custom label must parse back to the exact raw value — the
        // dialog round-trips persisted values through these labels, and a
        // lossy label used to delete the setting on save.
        for n in [65537u64, 49152, 5000] {
            let label = num_ctx_to_label(n);
            assert!(label.ends_with(" (custom)"), "{n}: {label}");
            assert_eq!(label_to_num_ctx(&label), Some(n));
        }
        // Raw token count, not the integer-division K approximation
        // (65537 was formerly rendered as "64K (custom)").
        assert_eq!(num_ctx_to_label(65537), "65537 (custom)");

        for n in [3000u64, 96, 1] {
            let label = num_predict_to_label(n);
            assert!(label.ends_with(" (custom)"), "{n}: {label}");
            assert_eq!(label_to_num_predict(&label), Some(n));
        }

        for n in [90i64, 7200, 1] {
            let label = keep_alive_to_label(n);
            assert!(label.ends_with(" (custom)"), "{n}: {label}");
            assert_eq!(label_to_keep_alive(&label), Some(n));
        }

        for t in [0.15f64, 1.3, 0.05] {
            let label = temperature_to_label(t);
            assert!(label.ends_with(" (custom)"), "{t}: {label}");
            assert_eq!(label_to_temperature(&label), Some(t));
            let label = top_p_to_label(t);
            assert!(label.ends_with(" (custom)"), "{t}: {label}");
            assert_eq!(label_to_top_p(&label), Some(t));
        }
    }

    #[test]
    fn keep_alive_parses_duration_strings() {
        assert_eq!(parse_keep_alive_str("5m"), Some(300));
        assert_eq!(parse_keep_alive_str("1h"), Some(3_600));
        assert_eq!(parse_keep_alive_str("1h30m"), Some(5_400));
        assert_eq!(parse_keep_alive_str("90s"), Some(90));
        assert_eq!(parse_keep_alive_str("600"), Some(600));
        assert_eq!(parse_keep_alive_str(""), None);
        assert_eq!(parse_keep_alive_str("abc"), None);
        assert_eq!(parse_keep_alive_str("5x"), None);
        assert_eq!(keep_alive_value_to_secs(&json!("10m")), Some(600));
        assert_eq!(keep_alive_value_to_secs(&json!(120)), Some(120));
        assert_eq!(keep_alive_value_to_secs(&json!(true)), None);
    }

    #[test]
    fn normalize_common_option_canonicalizes_shapes() {
        assert_eq!(
            normalize_common_option("num_ctx", &json!(32768)),
            Some(json!(32768))
        );
        assert_eq!(normalize_common_option("num_ctx", &json!(0)), None);
        assert_eq!(
            normalize_common_option("num_ctx", &json!("65536")),
            Some(json!(65536))
        );
        assert_eq!(normalize_common_option("num_ctx", &json!(null)), None);
        assert_eq!(normalize_common_option("num_ctx", &json!("")), None);
        assert_eq!(
            normalize_common_option("num_predict", &json!("4096")),
            Some(json!(4096))
        );
        assert_eq!(
            normalize_common_option("keep_alive", &json!("5m")),
            Some(json!(300))
        );
        assert_eq!(
            normalize_common_option("keep_alive", &json!(0)),
            Some(json!(0))
        );
        assert_eq!(
            normalize_common_option("keep_alive", &json!("forever")),
            None
        );
        assert_eq!(
            normalize_common_option("temperature", &json!("0.15")),
            Some(json!(0.15))
        );
        assert_eq!(
            normalize_common_option("temperature", &json!(0.2)),
            Some(json!(0.2))
        );
        assert_eq!(
            normalize_common_option("top_p", &json!("0.9")),
            Some(json!(0.9))
        );
        // Unknown keys pass through untouched (arbitrary passthrough options).
        let passthrough = json!({"a": 1});
        assert_eq!(
            normalize_common_option("other", &passthrough),
            Some(passthrough)
        );
    }

    #[test]
    fn native_options_carries_everything_set() {
        let options = serde_json::json!({
            "num_predict": 4_096,
            "temperature": 0.2,
            "num_ctx": 32_768,
            "keep_alive": 0,
        })
        .as_object()
        .expect("object")
        .clone();
        let value = native_options_value(&options);
        assert_eq!(
            value,
            json!({
                "num_predict": 4_096,
                "temperature": 0.2,
                "num_ctx": 32_768,
                "keep_alive": 0,
            })
        );
    }

    #[test]
    fn native_options_normalizes_stop_and_drops_unset() {
        let options = serde_json::json!({
            "stop": "END",
            "temperature": null,
            "top_p": "",
            "num_ctx": 0,
        })
        .as_object()
        .unwrap()
        .clone();
        let value = native_options_value(&options);
        assert_eq!(value, json!({ "stop": ["END"] }));
    }

    #[test]
    fn all_unset_collapses_to_null() {
        let empty = serde_json::Map::new();
        assert!(native_options_value(&empty).is_null());
        let unset = serde_json::json!({"temperature": null})
            .as_object()
            .unwrap()
            .clone();
        assert!(native_options_value(&unset).is_null());
    }

    #[test]
    fn effective_preview_labels_tiers() {
        let options = serde_json::json!({
            "num_ctx": 16_384,
            "temperature": 0.2,
            "num_predict": 4_096,
            "keep_alive": 300,
        })
        .as_object()
        .unwrap()
        .clone();
        let rows = effective_preview(&options);
        assert!(rows
            .iter()
            .any(|(label, status)| label.contains("num_ctx") && status == "applied"));
        assert!(rows
            .iter()
            .any(|(label, status)| label.contains("temperature") && status == "applied"));
        assert!(
            rows.iter()
                .any(|(label, status)| label.contains("keep_alive")
                    && status.contains("unload timer"))
        );
    }

    #[test]
    fn normalize_stop_shapes() {
        assert_eq!(normalize_stop(&json!("END")).unwrap(), json!(["END"]));
        assert_eq!(
            normalize_stop(&json!(["a", "b"])).unwrap(),
            json!(["a", "b"])
        );
        assert!(normalize_stop(&json!([1])).is_err());
        assert!(normalize_stop(&Value::Null).unwrap().is_null());
    }

    #[test]
    fn specs_match_canonical_keys_and_parse_round_trip() {
        let spec_keys: Vec<&str> = OLLAMA_OPTION_SPECS.iter().map(|spec| spec.key).collect();
        assert_eq!(spec_keys, OLLAMA_OPTION_KEYS);

        for (key, input, expected) in [
            ("num_ctx", "32K", json!(32_768)),
            ("num_predict", "2048", json!(2048)),
            ("keep_alive", "5m", json!(300)),
            ("temperature", "0.2", json!(0.2)),
            ("top_p", "0.95", json!(0.95)),
            ("top_k", "20", json!(20)),
            ("seed", "42", json!(42)),
            ("stop", "END, STOP", json!(["END", "STOP"])),
            ("repeat_penalty", "1.1", json!(1.1)),
            ("repeat_last_n", "-1", json!(-1)),
            ("num_keep", "24", json!(24)),
            ("presence_penalty", "0.5", json!(0.5)),
            ("frequency_penalty", "0.0", json!(0.0)),
            ("min_p", "0.05", json!(0.05)),
            ("typical_p", "0.9", json!(0.9)),
            ("tfs_z", "1.0", json!(1.0)),
            ("mirostat", "2", json!(2)),
            ("mirostat_tau", "5.0", json!(5.0)),
            ("mirostat_eta", "0.1", json!(0.1)),
            ("think", "false", json!(false)),
        ] {
            let parsed = parse_option_input(key, input).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(parsed, Some(expected), "{key}");
            let display = format_option_value(key, parsed.as_ref().unwrap());
            let reparsed = parse_option_input(key, &display)
                .unwrap_or_else(|e| panic!("{key} display {display}: {e}"));
            assert_eq!(reparsed, parsed, "{key} display round-trip");
        }
        assert!(parse_option_input("top_p", "1.5").is_err());
        assert!(parse_option_input("unknown", "1").is_err());
        assert_eq!(parse_option_input("num_ctx", "").unwrap(), None);
    }

    #[test]
    fn native_options_carries_advanced_keys() {
        let options = json!({
            "top_k": "20",
            "presence_penalty": 0.5,
            "repeat_last_n": "128"
        })
        .as_object()
        .expect("object")
        .clone();
        assert_eq!(
            native_options_value(&options),
            json!({"top_k": 20, "presence_penalty": 0.5, "repeat_last_n": 128})
        );
    }

    #[test]
    fn persist_options_clears_stale_top_level_keys() {
        let mut settings = clawde_core::config::Settings::default();
        settings
            .providers
            .entry("ollama".to_string())
            .or_default()
            .options
            .insert("num_ctx".to_string(), json!(4096));
        let mut options = serde_json::Map::new();
        options.insert("top_k".to_string(), json!(20));
        persist_options(&mut settings, &options);
        let nested = &settings.config.provider_configs["ollama"].options;
        assert_eq!(nested.get("top_k"), Some(&json!(20)));
        assert!(!nested.contains_key("num_ctx"));
        let top = &settings.providers["ollama"].options;
        assert_eq!(top.get("top_k"), Some(&json!(20)));
        assert!(!top.contains_key("num_ctx"));
        assert!(!nested.contains_key("num_ctx"));
    }
}
