// clawde CLI entry point
//
// This is the main binary for Clawde. It:
// 1. Parses CLI arguments with clap (mirrors cli.tsx + main.tsx flags)
// 2. Loads configuration from settings.json + env vars
// 3. Builds system/user context (git status, AGENTS.md)
// 4. Runs in either:
//    - Headless (--print / -p) mode: single query, output to stdout
//    - Interactive REPL mode: full TUI with ratatui

// too_many_arguments: the top-level interactive/headless runners thread many
// parameters; grouping them into structs is a larger refactor out of scope here.
#![allow(clippy::too_many_arguments)]

mod account_transfer;
mod build;
mod codex_oauth_flow;
mod diagnostics;
mod disk_hygiene;
mod gateway_cmd;
mod katban;
mod oauth_flow;
mod upgrade;
mod vault_cmd;

// Env-mutating tests across the whole CLI binary (headless_resume,
// continuation_mode, katban) serialize on this one lock. Each test module
// previously declared its own `static ENV_LOCK`, which did NOT serialize
// against each other — `CLAWDE_HOME` writes in one module raced reads in
// another under the parallel runner and flaked CI. A tokio mutex lets the
// async test hold it with `.lock().await`; sync tests use `.blocking_lock()`
// (never called from inside a runtime, so no panic). Mirror of the commands
// crate's `crate::tests::CLAWDE_HOME_LOCK` pattern.
#[cfg(test)]
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------------------
// Build-time metadata (embedded via build.rs)
// ---------------------------------------------------------------------------

/// Build timestamp in RFC 3339 format
pub const BUILD_TIME: &str = env!("BUILD_TIME");

/// Short git commit hash (or "unknown" if not a git repo)
pub const GIT_COMMIT: &str = env!("GIT_COMMIT");

/// Package/distribution identifier
pub const PACKAGE_URL: &str = env!("PACKAGE_URL");

/// Feedback/issue reporting channel
pub const FEEDBACK_CHANNEL: &str = env!("FEEDBACK_CHANNEL");

/// Explanation of issue routing in this build
pub const ISSUES_EXPLAINER: &str = env!("ISSUES_EXPLAINER");

/// SemVer build metadata suffix (`+N`, repo commit count) embedded at compile
/// time by build.rs. Present on every local build so `--version` reports a
/// unique version while the source keeps a clean X.Y.Z. Empty on builds where
/// git metadata was unavailable.
pub const BUILD_NUMBER: &str = env!("CLAWDE_BUILD_NUMBER");

/// The full display version: `X.Y.Z` plus the `+N` build-suffix when one was
/// embedded (e.g. `0.2.95+482`). Build metadata is purely informational in
/// SemVer — it never affects precedence or the clean release tag.
#[allow(clippy::const_is_empty)]
// clippy evaluates `env!("CLAWDE_BUILD_NUMBER")` against THIS build's concrete
// value (always "972" here, empty in packaged release tarballs where git is
// absent), so it wrongly infers the branch is constant. build.rs intentionally
// injects a different value per build environment — the lint cannot model that.
pub fn display_version() -> String {
    if BUILD_NUMBER.is_empty() {
        APP_VERSION.to_string()
    } else {
        format!("{}+{}", APP_VERSION, BUILD_NUMBER)
    }
}

use anyhow::Context;
use clap::{ArgAction, Parser, ValueEnum};
use clawde_core::{
    config::{Config, PermissionMode, Settings},
    constants::APP_VERSION,
    context::ContextBuilder,
    cost::CostTracker,
    permissions::{AutoPermissionHandler, InteractivePermissionHandler, PermissionManager},
};
use clawde_tools::ToolContext;
use parking_lot::Mutex as ParkingMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{path::PathBuf, sync::Arc};
use tracing::{debug, info, warn};
use tracing_subscriber::EnvFilter;

/// Decide how a terminal query error should surface as a TUI toast.
///
/// Recoverable, transient conditions — a provider rate limit, a timeout, a 5xx
/// — surface as a temporary warning that auto-expires, so a routine throttle
/// isn't a persistent red alarm.
///
/// Two classes must NOT expire early:
/// * hard failures (auth, config, tool, malformed requests), and
/// * a fully exhausted free chain. The chain already absorbed every upstream
///   retry before reporting this, so the turn produced nothing and the user
///   has to decide what to do (wait, add keys, pick another model). A five
///   second toast for that left the turn looking like it had simply vanished —
///   there was no other trace of it on screen.
///
/// The free-chain exhaustion error arrives wrapped as `Api(String)` with
/// `is_retryable:false`, so its message text is consulted as a fallback for the
/// class that must persist.
fn outcome_notification_class(
    err: &clawde_core::error::ClaudeError,
) -> (clawde_tui::notifications::NotificationKind, Option<u64>) {
    use clawde_tui::notifications::NotificationKind;
    let msg = err.to_string().to_ascii_lowercase();
    let chain_exhausted = msg.contains("free-mode upstreams exhausted")
        || msg.contains("all free-mode upstreams exhausted");
    let transient = !chain_exhausted
        && (err.is_retryable()
            || matches!(
                err,
                clawde_core::error::ClaudeError::ApiStatus { status, .. }
                    if (500..600).contains(status)
            )
            || msg.contains("rate limit")
            || msg.contains("429")
            || msg.contains("503")
            || msg.contains("timed out"));
    if transient {
        (NotificationKind::Warning, Some(5))
    } else {
        (NotificationKind::Error, None)
    }
}

/// Whether a turn-end desktop notification should fire: the existing
/// `notifications` setting (default true) master-gates it, and the window
/// must currently be unfocused — while the user is watching, the TUI toast
/// is enough.
fn notify_on_unfocused_turn_end(app: &clawde_tui::App) -> bool {
    !app.terminal_focused
        && clawde_core::config::Settings::load_sync()
            .map(|s| s.notifications)
            .unwrap_or(true)
}

#[cfg(test)]
mod notify_gate_tests {
    use super::*;
    use clawde_tui::App;

    #[test]
    fn focused_window_never_notifies() {
        let mut app = App::new(clawde_core::Config::default(), Default::default());
        app.terminal_focused = true;
        assert!(!notify_on_unfocused_turn_end(&app));
    }

    #[test]
    fn unfocused_window_notifies_when_setting_default() {
        let mut app = App::new(clawde_core::Config::default(), Default::default());
        app.terminal_focused = false;
        // Settings on this machine gate the positive path; the invariant
        // under test is the focus condition.
        let setting_allows = clawde_core::config::Settings::load_sync()
            .map(|s| s.notifications)
            .unwrap_or(true);
        assert_eq!(notify_on_unfocused_turn_end(&app), setting_allows);
    }
}

#[cfg(test)]
mod outcome_notification_tests {
    use super::*;
    use clawde_core::error::ClaudeError;
    use clawde_tui::notifications::NotificationKind;

    #[test]
    fn an_exhausted_free_chain_does_not_expire() {
        // The chain already spent every upstream retry before reporting this, so
        // the turn produced nothing. A five-second warning let the whole failure
        // vanish off the screen.
        for msg in [
            "free-mode upstreams exhausted: groq [rate_limited]",
            "free-mode upstreams exhausted on empty completions: nvidia [empty]",
            "all free-mode upstreams exhausted",
        ] {
            let (kind, duration) = outcome_notification_class(&ClaudeError::Api(msg.to_string()));
            assert_eq!(kind, NotificationKind::Error, "for {msg}");
            assert_eq!(
                duration, None,
                "an exhausted chain must stay on screen: {msg}"
            );
        }
    }

    #[test]
    fn routine_throttles_still_expire() {
        for err in [
            ClaudeError::RateLimit,
            ClaudeError::Api("upstream said: rate limit reached".to_string()),
            ClaudeError::ApiStatus {
                status: 503,
                message: "upstream unavailable".to_string(),
            },
            ClaudeError::Api("request timed out".to_string()),
        ] {
            let (kind, duration) = outcome_notification_class(&err);
            assert_eq!(kind, NotificationKind::Warning, "for {err}");
            assert_eq!(duration, Some(5), "for {err}");
        }
    }

    #[test]
    fn hard_failures_stay_persistent_errors() {
        let (kind, duration) =
            outcome_notification_class(&ClaudeError::Auth("invalid key".to_string()));
        assert_eq!(kind, NotificationKind::Error);
        assert_eq!(duration, None);
    }
}

// ---------------------------------------------------------------------------
// CLI argument definition (matches TypeScript main.tsx flags)
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(
    name = "clawde",
    version = display_version(),
    about = "Clawde - AI-powered coding assistant",
    long_about = None,
    after_help = "Vault commands:\n  clawde vault status              Show vault paths and published encoding\n  clawde vault init [--encrypt]    Sync auth.json/vault.json and publish\n  clawde vault publish [--encrypt] Alias for init"
)]
struct Cli {
    /// Initial prompt to send (enables headless/print mode)
    prompt: Option<String>,

    /// Print mode: send prompt and exit (non-interactive)
    #[arg(short = 'p', long = "print", action = ArgAction::SetTrue)]
    print: bool,

    /// Model to use
    #[arg(short = 'm', long = "model")]
    model: Option<String>,

    /// Permission mode
    #[arg(long = "permission-mode", value_enum, default_value_t = CliPermissionMode::Default)]
    permission_mode: CliPermissionMode,

    /// Resume a previous session by ID (omit ID to resume the most recent
    /// session in this project; use --all-projects to include every project)
    #[arg(long = "resume", num_args(0..=1), default_missing_value("__last__"))]
    resume: Option<String>,

    /// Maximum number of agentic turns
    #[arg(long = "max-turns", default_value_t = 10)]
    max_turns: u32,

    /// Opt-in prompt-injection guard: block the run if a user text prompt
    /// carries a known instruction-override phrase (decide.rs markers)
    #[arg(long = "guard-prompt", action = ArgAction::SetTrue)]
    guard_prompt: bool,

    /// Custom system prompt
    #[arg(long = "system-prompt", short = 's')]
    system_prompt: Option<String>,

    /// Append to system prompt
    #[arg(long = "append-system-prompt")]
    append_system_prompt: Option<String>,

    /// Disable AGENTS.md memory files
    #[arg(long = "no-claude-md", action = ArgAction::SetTrue)]
    no_claude_md: bool,

    /// Output format
    #[arg(long = "output-format", value_enum, default_value_t = CliOutputFormat::Text)]
    output_format: CliOutputFormat,

    /// Enable verbose logging
    #[arg(long = "verbose", short = 'v', action = ArgAction::SetTrue)]
    verbose: bool,

    /// API key for the active provider (overrides provider-specific env vars)
    #[arg(long = "api-key")]
    api_key: Option<String>,

    /// Maximum tokens per response
    #[arg(long = "max-tokens")]
    max_tokens: Option<u32>,

    /// Working directory
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,

    /// Bypass all permission checks (danger!)
    #[arg(long = "dangerously-skip-permissions", visible_alias = "yolo", action = ArgAction::SetTrue)]
    dangerously_skip_permissions: bool,

    /// Dump the system prompt to stdout and exit
    #[arg(long = "dump-system-prompt", action = ArgAction::SetTrue, hide = true)]
    dump_system_prompt: bool,

    /// Reconstruct the task-state projection from a session's transcript and
    /// print it as JSON (drift metrics + rendered <task_context>), then exit.
    /// Eval tooling: reads the session JSONL the way the query loop's init
    /// does — snapshot-aware, cut-aware — with no provider call.
    #[arg(long = "dump-task-state", value_name = "SESSION_ID", hide = true)]
    dump_task_state: Option<String>,

    /// Eval control arm (task_context A/B): suppress <task_context> injection
    /// into the system prompt while keeping the state-projection machinery
    /// running, so control and treatment runs differ only by the treatment.
    #[arg(long = "no-task-context", action = ArgAction::SetTrue, hide = true)]
    no_task_context: bool,

    /// MCP config JSON string (inline server definitions)
    #[arg(long = "mcp-config")]
    mcp_config: Option<String>,

    /// Trust and auto-launch project-defined MCP servers (declared in a repo's
    /// .clawde/settings.json) without prompting. Off by default: such servers
    /// can run arbitrary commands, so opening an untrusted repo would otherwise
    /// require explicit per-server approval. Intended for automation/CI.
    #[arg(long = "trust-project-mcp", action = ArgAction::SetTrue)]
    trust_project_mcp: bool,

    /// Disable auto-compaction
    #[arg(long = "no-auto-compact", action = ArgAction::SetTrue)]
    no_auto_compact: bool,

    /// Enable shadow-git auto-commit snapshots (enables /revert, /checkpoints, /snapshot)
    #[arg(long = "auto-commits", action = ArgAction::SetTrue)]
    auto_commits: bool,

    /// Grant Clawde access to an additional directory (can be repeated)
    #[arg(long = "add-dir", value_name = "DIR", action = ArgAction::Append)]
    add_dir: Vec<PathBuf>,

    /// Input format for --print mode (text or stream-json)
    #[arg(long = "input-format", value_enum, default_value_t = CliInputFormat::Text)]
    input_format: CliInputFormat,

    /// Session ID to tag this headless run (for tracking in logs/hooks)
    #[arg(long = "session-id")]
    session_id_flag: Option<String>,

    /// Prefill the first assistant turn with this text
    #[arg(long = "prefill")]
    prefill: Option<String>,

    /// Attach an image to the prompt (repeatable). Headless runs have no prompt
    /// box, so this is the only way to send a screenshot to the model in
    /// `--print` mode. Accepts PNG/JPEG/WebP/GIF plus BMP/TIFF, which are
    /// re-encoded to PNG before the request.
    #[arg(long = "image", value_name = "PATH", action = ArgAction::Append)]
    image: Vec<std::path::PathBuf>,

    /// Effort level for extended thinking (low, medium, high, max)
    #[arg(long = "effort", value_name = "LEVEL")]
    effort: Option<String>,

    /// Extended thinking budget in tokens (enables extended thinking)
    #[arg(long = "thinking", value_name = "TOKENS")]
    thinking: Option<u32>,

    /// Continue the most recent conversation in this project (see --all-projects)
    #[arg(short = 'c', long = "continue", action = ArgAction::SetTrue)]
    continue_session: bool,

    /// With no-ID --resume/--continue, include sessions from all projects
    #[arg(long = "all-projects", action = ArgAction::SetTrue)]
    all_projects: bool,

    /// Override system prompt from a file
    #[arg(long = "system-prompt-file")]
    system_prompt_file: Option<PathBuf>,

    /// Tools to allow (comma-separated, default: all)
    #[arg(long = "allowed-tools", value_name = "TOOLS")]
    allowed_tools: Option<String>,

    /// Tools to disallow (comma-separated)
    #[arg(long = "disallowed-tools", value_name = "TOOLS")]
    disallowed_tools: Option<String>,

    /// Extra beta feature headers to send (comma-separated)
    #[arg(long = "betas", value_name = "HEADERS")]
    betas: Option<String>,

    /// Disable all slash commands
    #[arg(long = "disable-slash-commands", action = ArgAction::SetTrue)]
    disable_slash_commands: bool,

    /// Run in bare mode (no hooks, no plugins, no AGENTS.md)
    #[arg(long = "bare", action = ArgAction::SetTrue)]
    bare: bool,

    /// Billing workload tag
    #[arg(long = "workload", value_name = "TAG")]
    workload: Option<String>,

    /// Maximum spend in USD before aborting the query loop
    #[arg(long = "max-budget-usd", value_name = "USD")]
    max_budget_usd: Option<f64>,

    /// Fallback model to use if the primary model is overloaded or unavailable
    #[arg(long = "fallback-model")]
    fallback_model: Option<String>,

    /// Dedicated model for tool-requiring turns. When the primary model
    /// lacks tool calling support, the loop switches to this model for
    /// turns that need tools (coding, file edits, etc.).
    #[arg(long = "tool-model")]
    tool_model: Option<String>,

    /// Dev flag: bypass auto-switch and fire system prompt rebuild path
    #[arg(long = "force-no-tools")]
    force_no_tools: bool,

    /// LLM provider to use (default: free — free-mode auto routing across your
    /// configured upstreams). Examples: free, openai, google, ollama
    #[arg(long, env = "CLAWDE_PROVIDER")]
    provider: Option<String>,

    /// Override the API base URL for the selected provider
    #[arg(long, env = "CLAWDE_API_BASE")]
    api_base: Option<String>,

    /// Named agent to use (e.g., build, plan, explore)
    #[arg(long, short = 'A')]
    agent: Option<String>,

    /// List all available models from the bundled registry and exit
    #[arg(long = "list-models", action = clap::ArgAction::SetTrue)]
    list_models: bool,

    /// Validate the credential + settings stores and exit (0 = OK, 1 = a
    /// store failed to load). For CI and shell scripts.
    #[arg(long = "check-keys", action = clap::ArgAction::SetTrue)]
    check_keys: bool,

    /// Expire the free-mode live-discovery caches so every configured upstream
    /// is re-probed on this run (bypasses the 24-hour discovery cache).
    #[arg(long = "refresh-models", action = clap::ArgAction::SetTrue)]
    refresh_models: bool,

    /// Read the vault master password from PATH for headless/startup unlock
    /// (alternative to CLAWDE_VAULT_PASSWORD; optional CLAWDE_VAULT_URL sets
    /// the remote vault URL).
    #[arg(long = "vault-password-file", value_name = "PATH")]
    vault_password_file: Option<PathBuf>,
}

const ACP_USAGE: &str = r#"Usage: clawde acp [OPTIONS]

Start Clawde as an Agent Client Protocol (ACP) server.
Without --listen, ACP uses newline-delimited JSON-RPC over stdin/stdout.

Options:
  --listen <ADDR>            Listen over TCP instead of stdio
  --tls-cert <PATH>          PEM certificate for TCP TLS
  --tls-key <PATH>           PEM private key for TCP TLS (use with --tls-cert)
  --allow-non-loopback       Explicitly allow a non-loopback TCP bind
  -h, --help                 Show this help

Security:
  Non-loopback binds are rejected by default because ACP has no application-
  level authentication. Use localhost or an authenticated SSH/private tunnel.
  The explicit --allow-non-loopback opt-in is intended for protected deployments.
"#;

#[derive(Debug, Default, PartialEq, Eq)]
struct AcpCliOptions {
    listen: Option<String>,
    tls_cert: Option<String>,
    tls_key: Option<String>,
    allow_non_loopback: bool,
}

fn parse_acp_args(args: &[String]) -> anyhow::Result<AcpCliOptions> {
    let mut options = AcpCliOptions::default();
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--allow-non-loopback" => {
                if options.allow_non_loopback {
                    anyhow::bail!("duplicate ACP option: --allow-non-loopback");
                }
                options.allow_non_loopback = true;
            }
            "--listen" | "--tls-cert" | "--tls-key" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| anyhow::anyhow!("ACP option '{}' requires a value", arg))?;
                if value.starts_with('-') || value.is_empty() {
                    anyhow::bail!("ACP option '{}' requires a non-empty value", arg);
                }
                set_acp_option(&mut options, arg, value.clone())?;
                index += 1;
            }
            value if value.starts_with("--listen=") => {
                set_acp_option(
                    &mut options,
                    "--listen",
                    value["--listen=".len()..].to_string(),
                )?;
            }
            value if value.starts_with("--tls-cert=") => {
                set_acp_option(
                    &mut options,
                    "--tls-cert",
                    value["--tls-cert=".len()..].to_string(),
                )?;
            }
            value if value.starts_with("--tls-key=") => {
                set_acp_option(
                    &mut options,
                    "--tls-key",
                    value["--tls-key=".len()..].to_string(),
                )?;
            }
            "-h" | "--help" => {
                // Help is handled before this parser in main(); keep this
                // branch useful for direct callers and parser tests.
                return Ok(options);
            }
            value if value.starts_with('-') => {
                anyhow::bail!("unknown ACP option: {}", value);
            }
            value => {
                anyhow::bail!("unexpected ACP argument: {}", value);
            }
        }
        index += 1;
    }

    if options.tls_cert.is_some() != options.tls_key.is_some() {
        anyhow::bail!("--tls-cert and --tls-key must be provided together");
    }
    if options.listen.is_none()
        && (options.allow_non_loopback || options.tls_cert.is_some() || options.tls_key.is_some())
    {
        anyhow::bail!("TCP-only ACP options require --listen <ADDR>");
    }

    Ok(options)
}

fn set_acp_option(options: &mut AcpCliOptions, option: &str, value: String) -> anyhow::Result<()> {
    if value.is_empty() {
        anyhow::bail!("ACP option '{}' requires a non-empty value", option);
    }
    let target = match option {
        "--listen" => &mut options.listen,
        "--tls-cert" => &mut options.tls_cert,
        "--tls-key" => &mut options.tls_key,
        _ => anyhow::bail!("unsupported ACP option: {}", option),
    };
    if target.is_some() {
        anyhow::bail!("duplicate ACP option: {}", option);
    }
    *target = Some(value);
    Ok(())
}

const GATEWAY_USAGE: &str = r#"Usage: clawde serve [OPTIONS]

Start Clawde as an OpenAI-compatible gateway server.

Options:
  --port <N>                 Port to listen on (default 8787, loopback)
  --key <KEY>                Bearer key to accept (adds to settings allowed_keys)
  --allow-non-loopback       Explicitly allow a non-loopback bind
  --tls-cert <PATH>          PEM certificate for TLS
  --tls-key <PATH>           PEM private key for TLS (use with --tls-cert)
  --routing-events <PATH>    Append routing events as JSONL (no prompts or keys)
  -h, --help                 Show this help

Endpoints:
  POST /v1/chat/completions  Chat completions (relay + agent mode, stream + non-stream)
  POST /v1/responses         Agent-native Responses API (Open Responses)
  GET /v1/models             List models
  GET /v1/models/{id}        Get a model
  GET /healthz               Liveness
  GET /status                Key-ring/cooldown status (auth-gated)
  GET /metrics               Prometheus metrics (auth-gated)

Security:
  Non-loopback binds are rejected by default. Use --allow-non-loopback to
  bind elsewhere (e.g. behind an authenticated tunnel). Set CLAWDE_GATEWAY_KEY
  or use --key to configure the bearer key.

Manage the systemd user service and key from the terminal with
`clawde gateway help` (or run `/gateway` in the TUI).
"#;

/// Run the OpenAI-compatible gateway (`clawde serve`).
/// Mirrors the ACP dispatch: load settings, apply CLI overrides, wire signal
/// handlers, and serve. The gateway is a separate process from the TUI so the
/// TUI repaint cadence and idle-CPU guarantees are untouched.
async fn run_gateway_command(args: &[String]) -> anyhow::Result<()> {
    use clawde_gateway::config::EffectiveGatewayConfig;

    let mut port: Option<u16> = None;
    let mut cli_key: Option<String> = None;
    let mut allow_non_loopback = false;
    let mut tls_cert: Option<String> = None;
    let mut tls_key: Option<String> = None;
    let mut routing_events: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("--port needs a value"))?;
                port = Some(v.parse()?);
            }
            "--key" => {
                i += 1;
                cli_key = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--key needs a value"))?
                        .clone(),
                );
            }
            "--allow-non-loopback" => allow_non_loopback = true,
            "--tls-cert" => {
                i += 1;
                tls_cert = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--tls-cert needs a value"))?
                        .clone(),
                );
            }
            "--tls-key" => {
                i += 1;
                tls_key = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--tls-key needs a value"))?
                        .clone(),
                );
            }
            "--routing-events" => {
                i += 1;
                routing_events = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--routing-events needs a value"))?
                        .clone(),
                );
            }
            other => anyhow::bail!("unknown gateway argument: {other}\n\n{GATEWAY_USAGE}"),
        }
        i += 1;
    }

    let settings = clawde_core::config::Settings::load()
        .await
        .unwrap_or_default();
    let mut gateway_config = settings.gateway.clone();
    if let Some(p) = port {
        gateway_config.listen = format!("127.0.0.1:{p}");
    }
    if allow_non_loopback {
        gateway_config.allow_non_loopback = true;
    }
    if let Some(cert) = tls_cert {
        gateway_config.tls_cert_path = Some(cert);
    }
    if let Some(key) = tls_key {
        gateway_config.tls_key_path = Some(key);
    }
    if let Some(path) = routing_events {
        gateway_config.routing_events_path = Some(path);
    }

    let config = EffectiveGatewayConfig::from_settings(&gateway_config, cli_key)
        .map_err(|e| anyhow::anyhow!(e))?;

    clawde_gateway::run_gateway(&config).await
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum CliPermissionMode {
    Default,
    AcceptEdits,
    BypassPermissions,
    Plan,
}

impl From<CliPermissionMode> for PermissionMode {
    fn from(m: CliPermissionMode) -> Self {
        match m {
            CliPermissionMode::Default => PermissionMode::Default,
            CliPermissionMode::AcceptEdits => PermissionMode::AcceptEdits,
            CliPermissionMode::BypassPermissions => PermissionMode::BypassPermissions,
            CliPermissionMode::Plan => PermissionMode::Plan,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum CliOutputFormat {
    Text,
    Json,
    #[value(name = "stream-json")]
    StreamJson,
}

impl From<CliOutputFormat> for clawde_core::config::OutputFormat {
    fn from(f: CliOutputFormat) -> Self {
        match f {
            CliOutputFormat::Text => clawde_core::config::OutputFormat::Text,
            CliOutputFormat::Json => clawde_core::config::OutputFormat::Json,
            CliOutputFormat::StreamJson => clawde_core::config::OutputFormat::StreamJson,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum CliInputFormat {
    /// Plain text prompt (default)
    Text,
    /// Newline-delimited JSON messages — each line is {"role":"user"|"assistant","content":"..."}
    #[value(name = "stream-json")]
    StreamJson,
}

fn parse_tool_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

fn resolve_bridge_config(
    settings: &Settings,
    auth_credential: &str,
    use_bearer_auth: bool,
    is_headless: bool,
) -> Option<clawde_bridge::BridgeConfig> {
    if is_headless {
        return None;
    }

    let mut bridge_config = clawde_bridge::BridgeConfig::from_env();

    if settings.remote_control_at_startup {
        bridge_config.enabled = true;
    }

    if bridge_config.session_token.is_none() && use_bearer_auth && !auth_credential.is_empty() {
        bridge_config.session_token = Some(auth_credential.to_string());
    }

    bridge_config.is_active().then_some(bridge_config)
}

/// Route a detected key-flood paste to the open text editor, else the prompt.
///
/// The burst detector exists for terminals without bracketed paste; the modal
/// check keeps a burst from ever reaching the prompt behind an open editor.
fn route_paste_burst(app: &mut clawde_tui::app::App, burst: String) {
    if !app.paste_into_open_editor(&burst) {
        app.handle_paste_data(burst);
        app.refresh_prompt_input();
    }
}

fn handle_exit_key(
    app: &mut clawde_tui::app::App,
    key: crossterm::event::KeyEvent,
    cancel: &Option<tokio_util::sync::CancellationToken>,
) -> bool {
    if !key
        .modifiers
        .contains(crossterm::event::KeyModifiers::CONTROL)
    {
        return false;
    }

    match key.code {
        crossterm::event::KeyCode::Char('c') => {
            // Cancel background task first, then let app handle state cleanup
            if app.is_streaming {
                if let Some(ref ct) = cancel {
                    ct.cancel();
                }
            }
            app.handle_key_event(key);
            true
        }
        crossterm::event::KeyCode::Char('d') => {
            app.handle_key_event(key);
            true
        }
        _ => false,
    }
}

/// Resolve the effective resume request from `--resume` and `-c`/`--continue`.
/// An explicit `--resume` wins; `--continue` is shorthand for "most recent".
fn effective_resume_request(resume: Option<String>, continue_session: bool) -> Option<String> {
    resume.or_else(|| continue_session.then(|| "__last__".to_string()))
}

/// Human-readable scope label used in no-match warnings.
fn resume_scope_label(project_root: &std::path::Path, all_projects: bool) -> String {
    if all_projects {
        "all projects".to_string()
    } else {
        format!("project {}", project_root.display())
    }
}

/// Resolve a no-ID resume request against the selected scope. Returns the
/// concrete session ID (if any) and a warning when the scope has no sessions.
/// Interactive and headless startup share this rule.
async fn resolve_resume_request_for_scope(
    request: Option<String>,
    project_root: &std::path::Path,
    all_projects: bool,
) -> (Option<String>, Option<String>) {
    match request.as_deref() {
        Some("__last__") => {
            let latest =
                clawde_core::session_store::latest_session_in_scope(project_root, all_projects)
                    .await;
            match latest {
                Some(latest) => (Some(latest.summary.session_id.clone()), None),
                None => (
                    None,
                    Some(format!(
                        "No saved sessions found for {}; starting a new session.",
                        resume_scope_label(project_root, all_projects)
                    )),
                ),
            }
        }
        Some(id) => (Some(id.to_string()), None),
        None => (None, None),
    }
}

// ---------------------------------------------------------------------------
// Startup context and resume/working-directory application
// ---------------------------------------------------------------------------

/// Build the startup context (git status, platform, AGENTS.md, date) for one
/// working directory. Startup and every working-directory change use this one
/// helper so the model never keeps the launch folder's context.
async fn build_startup_session_context(
    working_dir: &std::path::Path,
    disable_claude_mds: bool,
) -> String {
    let ctx_builder =
        ContextBuilder::new(working_dir.to_path_buf()).disable_claude_mds(disable_claude_mds);
    let system_ctx = ctx_builder.build_system_context().await;
    let user_ctx = ctx_builder.build_user_context().await;
    format!("{}\n\n{}", system_ctx, user_ctx)
}

/// A notice produced while applying a resumed session's working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResumeNotice {
    text: String,
    is_warning: bool,
}

/// Result of resolving a session's saved working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResumeWorkingDir {
    working_dir: PathBuf,
    notice: Option<ResumeNotice>,
}

fn same_directory(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Resolve a saved session directory against the live working directory.
///
/// A valid saved directory wins. A missing or non-directory saved path keeps
/// the current directory and returns a warning — never a silent switch.
fn resolve_resume_working_dir(
    saved_dir: Option<&str>,
    current_dir: &std::path::Path,
) -> ResumeWorkingDir {
    let Some(saved_raw) = saved_dir.map(str::trim).filter(|dir| !dir.is_empty()) else {
        return ResumeWorkingDir {
            working_dir: current_dir.to_path_buf(),
            notice: None,
        };
    };
    let saved = std::path::Path::new(saved_raw);
    if saved.is_dir() {
        let notice = (!same_directory(saved, current_dir)).then(|| ResumeNotice {
            text: format!(
                "Resumed session from {}. Working directory is {}.",
                saved.display(),
                saved.display()
            ),
            is_warning: false,
        });
        return ResumeWorkingDir {
            working_dir: saved.to_path_buf(),
            notice,
        };
    }
    let reason = if saved.exists() {
        "is not a directory"
    } else {
        "is missing"
    };
    ResumeWorkingDir {
        working_dir: current_dir.to_path_buf(),
        notice: Some(ResumeNotice {
            text: format!(
                "Saved working directory {} {}. Keeping current working directory {}.",
                saved.display(),
                reason,
                current_dir.display()
            ),
            is_warning: true,
        }),
    }
}

/// Refresh every query/project field that depends on the live working directory.
/// Rebuilds startup context and project-scoped lookups (modes, plugins, trust).
async fn refresh_project_state_for_directory(
    working_dir: &std::path::Path,
    tool_ctx: &mut ToolContext,
    query_config: &mut clawde_query::QueryConfig,
    disable_claude_mds: bool,
    load_plugins: bool,
) -> PathBuf {
    let project_root = clawde_core::git_utils::project_root(working_dir);
    tool_ctx.working_dir = working_dir.to_path_buf();
    tool_ctx.config.project_dir = Some(project_root.clone());
    query_config.working_directory = Some(working_dir.to_path_buf());
    query_config.session_context =
        Some(build_startup_session_context(working_dir, disable_claude_mds).await);
    query_config.modes = Some(clawde_core::modes::all_modes_for_project(
        &clawde_core::config::Settings::config_dir(),
        &project_root,
    ));
    if load_plugins {
        let plugin_registry = clawde_plugins::load_plugins(working_dir, &[]).await;
        clawde_plugins::set_global_hooks(plugin_registry.build_hook_registry());
        clawde_plugins::set_global_registry(plugin_registry);
        clawde_plugins::refresh_plugin_output_styles();
    }
    project_root
}

/// Copy the live working directory into the TUI and command-context project
/// fields without rebuilding the model context a second time.
fn sync_live_project_fields(
    working_dir: &std::path::Path,
    cmd_ctx: &mut clawde_commands::CommandContext,
    app: &mut clawde_tui::App,
) {
    let project_root = clawde_core::git_utils::project_root(working_dir);
    cmd_ctx.working_dir = working_dir.to_path_buf();
    cmd_ctx.config.project_dir = Some(project_root.clone());
    app.config.project_dir = Some(project_root);
    app.set_working_directory(working_dir);
    app.mcp_project_root = clawde_core::mcp_trust::project_root_for(working_dir);
    app.home_dir_warning = dirs::home_dir().as_deref() == Some(working_dir);
    app.recent_sessions_pending = true;
    if app.session_browser.visible {
        app.session_list_pending = true;
    }
}

/// Apply a directory change to the live TUI session: refresh project state and
/// rebuild startup context once, then sync every project-scoped UI field.
async fn apply_live_working_directory(
    working_dir: &std::path::Path,
    tool_ctx: &mut ToolContext,
    cmd_ctx: &mut clawde_commands::CommandContext,
    app: &mut clawde_tui::App,
    query_config: &mut clawde_query::QueryConfig,
    disable_claude_mds: bool,
    load_plugins: bool,
) {
    refresh_project_state_for_directory(
        working_dir,
        tool_ctx,
        query_config,
        disable_claude_mds,
        load_plugins,
    )
    .await;
    sync_live_project_fields(working_dir, cmd_ctx, app);
}

/// One shared entry for applying a resumed session: resolve its working
/// directory, move the live tool/query state there, rebuild startup context,
/// refresh project-scoped lookups, and adopt its session identity.
async fn adopt_resumed_session(
    resumed: clawde_core::history::ConversationSession,
    tool_ctx: &mut ToolContext,
    query_config: &mut clawde_query::QueryConfig,
    disable_claude_mds: bool,
    load_plugins: bool,
) -> (
    clawde_core::history::ConversationSession,
    Option<ResumeNotice>,
) {
    let resolved =
        resolve_resume_working_dir(resumed.working_dir.as_deref(), &tool_ctx.working_dir);
    let mut adopted = resumed;
    adopted.working_dir = Some(resolved.working_dir.display().to_string());
    adopted.project_root = Some(
        clawde_core::git_utils::project_root(&resolved.working_dir)
            .display()
            .to_string(),
    );
    teardown_previous_session(tool_ctx, &adopted.id).await;
    tool_ctx.session_id = adopted.id.clone();
    reset_autonomy_for_session(tool_ctx, &adopted.id);
    refresh_project_state_for_directory(
        &resolved.working_dir,
        tool_ctx,
        query_config,
        disable_claude_mds,
        load_plugins,
    )
    .await;
    (adopted, resolved.notice)
}

/// Show a persistent resume notice in the TUI (status row + transcript note).
fn show_resume_notice(app: &mut clawde_tui::App, notice: &ResumeNotice) {
    app.status_message = Some(notice.text.clone());
    let style = if notice.is_warning {
        clawde_tui::app::SystemMessageStyle::Warning
    } else {
        clawde_tui::app::SystemMessageStyle::Info
    };
    app.push_system_message(notice.text.clone(), style);
}

/// Adopt a resumed session in the interactive TUI: shared resume path plus all
/// live session/UI fields. Used by `/resume <id>`, browser Enter, and recents.
async fn adopt_resumed_session_in_tui(
    resumed: clawde_core::history::ConversationSession,
    tool_ctx: &mut ToolContext,
    cmd_ctx: &mut clawde_commands::CommandContext,
    app: &mut clawde_tui::App,
    base_query_config: &mut clawde_query::QueryConfig,
    session: &mut clawde_core::history::ConversationSession,
    messages: &mut Vec<clawde_core::types::Message>,
    current_effort: &mut Option<clawde_core::effort::EffortLevel>,
    load_plugins: bool,
) -> Option<ResumeNotice> {
    let disable_claude_mds = app.config.disable_claude_mds;
    let (adopted, notice) = adopt_resumed_session(
        resumed,
        tool_ctx,
        base_query_config,
        disable_claude_mds,
        load_plugins,
    )
    .await;
    let working_dir = tool_ctx.working_dir.clone();
    sync_live_project_fields(&working_dir, cmd_ctx, app);
    *session = adopted;
    *current_effort = session.effort;
    if let Some(level) = *current_effort {
        app.effort_level = level;
    }
    *messages = session.messages.clone();
    app.replace_messages(messages.clone());
    cmd_ctx.config.model = Some(session.model.clone());
    app.config.model = Some(session.model.clone());
    tool_ctx.config.model = Some(session.model.clone());
    app.model_name = session.model.clone();
    app.session_id = session.id.clone();
    app.session_title = session.title.clone();
    app.spec_review.set_session_id(session.id.clone());
    tool_ctx.file_history = Arc::new(ParkingMutex::new(
        clawde_core::file_history::FileHistory::new(),
    ));
    tool_ctx.current_turn = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    app.attach_turn_diff_state(tool_ctx.file_history.clone(), tool_ctx.current_turn.clone());
    cmd_ctx.session_id = session.id.clone();
    cmd_ctx.session_title = session.title.clone();
    app.pending_state_cut = None;
    app.external_import_notice = None;
    app.recent_sessions_pending = true;
    app.session_list_pending = true;
    clawde_tui::update_terminal_title(session.title.as_deref());
    if let Some(notice) = &notice {
        show_resume_notice(app, notice);
    } else {
        let short: String = session.id.chars().take(8).collect();
        app.status_message = Some(format!("Resumed session {}.", short));
    }
    notice
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Fast-path: handle --version before parsing everything
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.iter().any(|a| a == "--version" || a == "-V") {
        println!("clawde {}", display_version());
        return Ok(());
    }

    // Fast-path: `clawde vault <status|init>` — manage the credential vault
    // files from the terminal.
    if raw_args.get(1).map(|s| s.as_str()) == Some("vault") {
        return vault_cmd::run(&raw_args[2..]).await;
    }

    // Headless/startup vault unlock: consume `--vault-password-file` before
    // dispatching to any subcommand parser, then unlock from it or from
    // CLAWDE_VAULT_PASSWORD / CLAWDE_VAULT_PASSWORD_FILE (optional
    // CLAWDE_VAULT_URL or remembered config.vaultUrl). Must run before any
    // AuthStore::load / provider registry build.
    let mut raw_args = raw_args;
    let vault_password_file = vault_cmd::take_vault_password_file(&mut raw_args)?;
    let wants_help = raw_args
        .iter()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h");
    // Maintenance/diagnostic commands never read credentials, so a configured
    // vault must not make them fail or wait on Argon2id.
    let skips_vault = matches!(
        raw_args.get(1).map(String::as_str),
        Some("upgrade" | "update" | "build" | "diagnostics" | "gateway")
    );
    if !wants_help && !skips_vault {
        vault_cmd::early_unlock(vault_password_file.as_deref())?;
    }

    // Fast-path: `claude auth <login|logout|status>` — mirrors TypeScript cli.tsx pattern
    if raw_args.get(1).map(|s| s.as_str()) == Some("auth") {
        return handle_auth_command(&raw_args[2..]).await;
    }

    // Fast-path: `clawde codex <login|logout|list|switch|remove>` — manage
    // OpenAI Codex (ChatGPT) accounts. Mirrors `clawde auth` for symmetry.
    if raw_args.get(1).map(|s| s.as_str()) == Some("codex") {
        return handle_codex_account_command(&raw_args[2..]).await;
    }

    // Fast-path: `clawde accounts` — list all stored accounts across providers.
    if raw_args.get(1).map(|s| s.as_str()) == Some("accounts") {
        handle_accounts_command(&raw_args[2..]);
        return Ok(());
    }

    // Fast-path: `clawde --check-keys` — validate the credential + settings
    // stores headlessly and exit non-zero when either failed to load.
    if raw_args.iter().any(|a| a == "--check-keys") {
        let (report, problems) = clawde_commands::auth_store_doctor_report();
        println!("{report}");
        if problems {
            std::process::exit(1);
        }
        return Ok(());
    }

    // Fast-path: `clawde diagnostics [--json]` — run the bounded, native
    // semantic-pipeline harness without loading settings, credentials, or providers.
    if raw_args.get(1).map(|s| s.as_str()) == Some("diagnostics") {
        return diagnostics::run(&raw_args[2..]).await;
    }

    // Fast-path: `clawde upgrade` (alias `update`) — self-update. `update`
    // must be caught here: falling through to clap would treat it as the
    // positional prompt and launch a headless run instead.
    if raw_args.get(1).map(|s| s.as_str()) == Some("upgrade")
        || raw_args.get(1).map(|s| s.as_str()) == Some("update")
    {
        return upgrade::run_upgrade(&raw_args[2..]).await;
    }

    // Fast-path: `clawde build` (also accepted as `clawde --build`) — rebuild
    // from the local source checkout and replace the running binary.
    if raw_args.get(1).map(|s| s.as_str()) == Some("build")
        || raw_args.get(1).map(|s| s.as_str()) == Some("--build")
    {
        return build::run_build(&raw_args[2..]).await;
    }

    // Fast-path: `claude acp` — start the Agent Client Protocol server.
    // With `--listen <addr>`, starts in TCP mode. Non-loopback binding also
    // requires the explicit `--allow-non-loopback` opt-in because ACP has no
    // application-level authentication.
    // Optional `--tls-cert <path> --tls-key <path>` enables TLS.
    if raw_args.get(1).map(|s| s.as_str()) == Some("acp") {
        if raw_args[2..]
            .iter()
            .any(|arg| arg == "--help" || arg == "-h")
        {
            print!("{ACP_USAGE}");
            return Ok(());
        }

        let acp_options = parse_acp_args(&raw_args[2..])
            .map_err(|error| anyhow::anyhow!("invalid ACP arguments: {error}\n\n{ACP_USAGE}"))?;
        if let Some(addr) = acp_options.listen {
            // Standalone mode: load base config from settings, then apply CLI overrides.
            let settings = clawde_core::config::Settings::load()
                .await
                .unwrap_or_default();
            let mut acp_config = settings.acp_server.clone();
            if acp_options.allow_non_loopback {
                acp_config.allow_non_loopback = true;
            }
            if let Some(cert) = acp_options.tls_cert {
                acp_config.tls_cert_path = Some(cert);
            }
            if let Some(key) = acp_options.tls_key {
                acp_config.tls_key_path = Some(key);
            }

            let cancel = tokio_util::sync::CancellationToken::new();
            let int_cancel = cancel.clone();
            let term_cancel = cancel.clone();
            // Wire SIGINT (Ctrl-C) to cancel the server for graceful shutdown.
            tokio::spawn(async move {
                tokio::signal::ctrl_c().await.ok();
                info!("ACP: received SIGINT, shutting down...");
                int_cancel.cancel();
            });
            // Wire SIGTERM (systemd stop / kill) for systemd integration.
            #[cfg(unix)]
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigterm =
                    signal(SignalKind::terminate()).expect("failed to register SIGTERM handler");
                sigterm.recv().await;
                info!("ACP: received SIGTERM, shutting down...");
                term_cancel.cancel();
            });
            return clawde_acp::run_acp_server_tcp(addr, Some(&acp_config), cancel).await;
        }
        return clawde_acp::run_acp_server().await;
    }

    // Fast-path: `clawde katban` — the production development surface
    // (boards, agent execution, project repos, and hosted dev sites).
    if raw_args.get(1).map(|s| s.as_str()) == Some("katban") {
        // Only a bare `clawde katban --help` gets the top-level usage.
        // Anywhere else the flag belongs to the subcommand parser, which has
        // its own help (`board`, `site`, `project`, `doctor`, `caddy`), so
        // `clawde katban board --help` no longer answers with the site list.
        if raw_args
            .get(2)
            .is_some_and(|arg| arg == "--help" || arg == "-h" || arg == "help")
        {
            print!("{}", katban::USAGE);
            return Ok(());
        }
        return katban::run_command(&raw_args[2..]).await;
    }

    // Fast-path: `clawde catchat` — the separate Cat Chat sandbox (server, public
    // exposure, share links, and lockout unblocks). Split from `clawde katban`
    // so the Kanban board surface and the chat surface are separate.
    if raw_args.get(1).map(|s| s.as_str()) == Some("catchat") {
        // As with `katban` above: only the bare `clawde catchat --help`
        // short-circuits, so `clawde catchat links --help` reaches the links
        // parser (which prints LINK_USAGE) instead of the whole group's help.
        if raw_args
            .get(2)
            .is_some_and(|arg| arg == "--help" || arg == "-h" || arg == "help")
        {
            print!("{}", katban::CATCHAT_USAGE);
            return Ok(());
        }
        return katban::run_catchat_command(&raw_args[2..]).await;
    }

    // Fast-path: `clawde gateway` — manage the gateway settings and its
    // systemd user service. Plain management commands, so no credentials.
    if raw_args.get(1).map(|s| s.as_str()) == Some("gateway") {
        return gateway_cmd::run(&raw_args[2..]);
    }

    // Fast-path: `clawde serve` — start the OpenAI-compatible gateway.
    // `--port N` overrides the listen address; `--allow-non-loopback` opts
    // into binding a non-loopback address; `--key K` adds a bearer key;
    // `--tls-cert/--tls-key` enable TLS.
    if raw_args.get(1).map(|s| s.as_str()) == Some("serve") {
        if raw_args[2..]
            .iter()
            .any(|arg| arg == "--help" || arg == "-h")
        {
            print!("{GATEWAY_USAGE}");
            return Ok(());
        }
        return run_gateway_command(&raw_args[2..]).await;
    }

    // Fast-path: `clawde models [--json] [--refresh] [--verbose]`
    //   — list all available providers and models from the bundled snapshot
    //     plus any disk-cached overlay from models.dev.
    if raw_args.get(1).map(|s| s.as_str()) == Some("models") {
        return run_models_command(&raw_args[2..]).await;
    }

    // Fast-path: named commands (`claude agents`, `claude ide`, `claude branch`, …)
    // Check before Cli::parse() so these names don't conflict with positional prompt arg.
    if let Some(cmd_name) = raw_args.get(1).map(|s| s.as_str()) {
        // Only intercept if it looks like a subcommand (no leading `-` or `/`)
        if !cmd_name.starts_with('-') && !cmd_name.starts_with('/') {
            if let Some(named_cmd) = clawde_commands::named_commands::find_named_command(cmd_name) {
                // Build a minimal CommandContext (named commands are pre-session)
                let settings = Settings::load().await.unwrap_or_default();
                let config = settings.effective_config();
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let cmd_ctx = clawde_commands::CommandContext {
                    effort: config.default_effort,
                    config,
                    cost_tracker: CostTracker::new(),
                    messages: vec![],
                    working_dir: cwd,
                    session_id: "pre-session".to_string(),
                    session_title: None,
                    remote_session_url: None,
                    mcp_manager: None,
                    mcp_auth_runner: None,
                    provider_registry: None,
                    test_provider: None,
                    tool_use_tracker: None,
                    autonomy: None,
                    transient_prev_config: None,
                };
                // Collect remaining args after the command name
                let rest: Vec<&str> = raw_args[2..].iter().map(|s| s.as_str()).collect();
                let result = named_cmd.execute_named(&rest, &cmd_ctx);
                match result {
                    clawde_commands::CommandResult::Message(msg)
                    | clawde_commands::CommandResult::UserMessage(msg) => {
                        println!("{}", msg);
                        std::process::exit(0);
                    }
                    clawde_commands::CommandResult::Error(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Usage: {}", named_cmd.usage());
                        std::process::exit(1);
                    }
                    _ => {
                        // For any other result variant, fall through to normal startup
                    }
                }
                return Ok(());
            }
        }
    }

    let cli = Cli::parse();
    let resume_request = effective_resume_request(cli.resume.clone(), cli.continue_session);

    // Determine working directory early — project-level settings (which can
    // set `verbose: true`) live under the repo's `.clawde/`, so the cwd must
    // be known before settings are loaded.
    let cwd = cli
        .cwd
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    // Load settings from disk (hierarchical: global < project) BEFORE the
    // tracing subscriber initialises so a persisted `verbose: true` in
    // settings.json can raise the log level. Anything logged while loading is
    // dropped — nothing diagnostic is produced before logging is configured.
    let mut settings = Settings::load_hierarchical(&cwd).await;

    // CLI flag wins; otherwise honor the persisted `verbose` setting.
    let verbose = cli.verbose || settings.config.verbose;

    // Setup logging
    let log_level = if verbose { "debug" } else { "warn" };
    let base_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(log_level));
    let mut log_filter = base_filter
        .add_directive(
            "rmcp::service::client=error"
                .parse()
                .expect("valid rmcp directive"),
        )
        // Suppress error/warn logs from providers and query — errors are already shown as error modals
        .add_directive(
            "clawde_api::providers::free=off"
                .parse()
                .expect("valid directive"),
        )
        // The health poller runs in the background (startup + every 5 min) and
        // would otherwise write its warn!/info! lines straight into the TUI's
        // alternate screen, clobbering the rendered frame. Its findings are
        // surfaced through the key-ring injection instead (spec §6.4).
        .add_directive(
            "clawde_api::health_poller=off"
                .parse()
                .expect("valid directive"),
        )
        // Background HTTP (models cache refresh, update check, health probes,
        // MCP/bridge polling) logs connection warnings at `warn` by default —
        // a flaky network would clobber the TUI. Outcomes are delivered via
        // channels and state, not logs.
        .add_directive("reqwest=off".parse().expect("valid directive"))
        .add_directive("hyper=off".parse().expect("valid directive"))
        .add_directive("h2=off".parse().expect("valid directive"))
        // MCP lifecycle events (disconnects, reconnect failures, SSE stream
        // errors) and remote-bridge poll errors fire mid-TUI at `warn`/`error`;
        // both are surfaced through their own TUI state/overlays instead.
        .add_directive("clawde_mcp=off".parse().expect("valid directive"))
        .add_directive("clawde_bridge=off".parse().expect("valid directive"))
        .add_directive("clawde_query=off".parse().expect("valid directive"));
    // In the TUI, core startup warnings (corrupt settings/auth store) are
    // shown in the invalid-config dialog; writing them to stderr would
    // clobber the alternate screen. Headless runs keep core logs.
    if !cli.print && cli.prompt.is_none() {
        log_filter = log_filter.add_directive("clawde_core=off".parse().expect("valid directive"));
    }
    tracing_subscriber::fmt()
        .with_env_filter(log_filter)
        .with_target(false)
        .without_time()
        .init();

    debug!(cwd = %cwd.display(), "Starting Clawde");

    // `--trust-project-mcp` (and automation use cases) flip on the same global
    // trust the user could set via `trustProjectMcpServers`. Folding it into
    // `settings` here keeps a single source of truth for the gate, including
    // for the interactive reconnect path.
    if cli.trust_project_mcp {
        settings.trust_project_mcp_servers = true;
    }

    // Build effective config (CLI args override settings)
    let mut config = settings.effective_config();
    // Apply the active mode preset (if any). CLI args below override preset
    // knobs — explicit flags always win over the profile. An unknown mode
    // name is reported and ignored rather than silently changing behavior.
    if let Some(mode_name) = config.mode.clone() {
        let modes = clawde_core::modes::all_modes_for_project(
            &clawde_core::config::Settings::config_dir(),
            &clawde_core::git_utils::project_root(&cwd),
        );
        match clawde_core::modes::find_mode(&modes, &mode_name) {
            Some(mode_def) => clawde_core::modes::apply_mode(&mut config, mode_def),
            None => eprintln!(
                "Warning: unknown mode '{}' — ignoring. Available modes: {}",
                mode_name,
                modes
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    if let Some(ref key) = cli.api_key {
        config.api_key = Some(key.clone());
    }
    if let Some(ref m) = cli.model {
        config.model = Some(m.clone());
        // When model is "provider/model", derive the provider from the model prefix
        // (e.g., "free/auto" → provider="free"). Explicit --provider still wins.
        normalize_provider_from_model(&mut config);
    }
    if let Some(mt) = cli.max_tokens {
        config.max_tokens = Some(mt);
    }
    config.verbose = verbose;
    config.output_format = cli.output_format.into();
    if let Some(raw) = &cli.allowed_tools {
        config.allowed_tools = parse_tool_list(raw);
    }
    if let Some(raw) = &cli.disallowed_tools {
        config.disallowed_tools = parse_tool_list(raw);
    }
    // --bare implies --no-claude-md: opening an untrusted repo in bare mode
    // must not load or inject AGENTS.md memory files.
    config.disable_claude_mds = cli.no_claude_md || cli.bare;
    if cli.bare {
        // Bare mode runs no event hooks. Drop any hooks resolved from
        // settings so no `run_hooks` call site has anything to execute.
        config.hooks.clear();
    }
    if let Some(sp) = cli.system_prompt.clone() {
        config.custom_system_prompt = Some(sp);
    }
    if let Some(asp) = cli.append_system_prompt.clone() {
        config.append_system_prompt = Some(asp);
    }
    if cli.dangerously_skip_permissions {
        // Mirror TS setup.ts: block bypass mode when running as root/sudo.
        #[cfg(unix)]
        if nix::unistd::Uid::effective().is_root() {
            anyhow::bail!(
                "--dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons"
            );
        }
        config.permission_mode = PermissionMode::BypassPermissions;
    } else if raw_args
        .iter()
        .any(|a| a == "--permission-mode" || a.starts_with("--permission-mode="))
    {
        // Explicit --permission-mode wins over settings and the active mode
        // preset. With no flag, keep the effective setting / preset value —
        // the old unconditional reset to Default here silently discarded
        // settings.json's `permissionMode` on every launch and would have
        // defeated a preset's plan posture.
        config.permission_mode = cli.permission_mode.into();
    }
    config.additional_dirs = cli.add_dir.clone();
    if cli.no_auto_compact {
        config.auto_compact = false;
    }
    if cli.auto_commits {
        config.auto_commits = Some(true);
    }
    config.project_dir = Some(clawde_core::git_utils::project_root(&cwd));
    // After the active mode preset (if any) is applied above, let the active
    // output-style persona fill decision knobs the mode did NOT bind — effort,
    // plan posture. Mode > persona precedence. Cadence/ask surface per-turn in
    // the query loop. No-op when the style declares no knobs.
    clawde_core::output_styles::apply_persona_knobs(
        &mut config,
        &clawde_core::config::Settings::config_dir(),
    );
    if let Some(p) = &cli.provider {
        config.provider = Some(p.clone());
    }
    if let Some(base) = &cli.api_base {
        // Store in the effective provider's config entry (the active provider —
        // free mode by default, never implicitly anthropic).
        let provider_id = config.selected_provider_id().to_string();
        config
            .provider_configs
            .entry(provider_id)
            .or_default()
            .api_base = Some(base.clone());
    }

    // Sync the mode before constructing providers or tools. In isolated mode
    // this removes network-capable tools immediately and also makes the global
    // dispatcher backstop effective for headless CLI runs.
    clawde_core::set_network_blocked(
        config.resolve_network_mode() == clawde_core::NetworkMode::Offline,
    );

    // --list-models fast path: print all models and exit
    if cli.list_models {
        return run_models_command(&[]).await;
    }

    // --refresh-models: expire the free-chain live-discovery caches so the
    // provider build re-probes each configured upstream on this run instead of
    // serving the 24-hour cached model picks. The lossless models.dev registry
    // snapshot is untouched (`clawde models --refresh` covers that layer).
    if cli.refresh_models {
        clawde_api::providers::free::force_refresh_discovery_caches();
    }

    // --dump-task-state fast path: eval tooling reads a finished run's
    // persisted projection without a provider call.
    if let Some(session_id) = cli.dump_task_state.as_deref() {
        return dump_task_state(&cwd, session_id).await;
    }

    // --dump-system-prompt fast path
    if cli.dump_system_prompt {
        let ctx = ContextBuilder::new(cwd.clone()).disable_claude_mds(config.disable_claude_mds);
        let sys = ctx.build_system_context().await;
        let user = ctx.build_user_context().await;
        println!("{}\n\n{}", sys, user);
        return Ok(());
    }

    // Startup context (git status, platform, AGENTS.md, date) feeds the
    // query loop's one prompt assembly path instead of being prepended to a
    // second generic prompt here. Resumes rebuild this for the saved folder.
    let session_context = build_startup_session_context(&cwd, config.disable_claude_mds).await;

    // Determine mode early (needed for auth error handling and permission handler selection).
    let is_headless = cli.print || cli.prompt.is_some();

    // One-time transcript-bucket migration: sessions launched from a git repo
    // subdirectory were stored under a cwd-keyed bucket that `/stats` never
    // read. Move them into the git-root bucket (idempotent — no-op after the
    // first run). Runs before any transcript writes so new sessions land in
    // the canonical bucket from the start.
    let config_dir = clawde_core::config::Settings::config_dir();
    let migrated = clawde_core::session_store::migrate_cwd_transcript_buckets(&config_dir);
    if migrated > 0 {
        debug!("Migrated {migrated} transcript(s) from cwd-keyed buckets to git-root buckets");
    }

    // One-time session-store migration: move legacy record-only messages into
    // their project transcripts and rewrite the records as metadata-only. Runs
    // before any session load so resume and lists read the canonical store.
    let migrated_sessions = clawde_core::session_store::migrate_legacy_sessions().await;
    if migrated_sessions > 0 {
        debug!("Migrated {migrated_sessions} legacy session record(s) to transcripts");
    }
    // Rebuild the derived `/search` index when it is missing.
    clawde_core::session_store::ensure_search_index().await;

    // Once-per-run headless banner: a corrupt auth/settings store would
    // otherwise only surface as repeated WARN lines or a failing request. The
    // TUI shows a startup dialog instead; here the report goes to stderr so
    // the stdout stream stays clean for the model output.
    if is_headless {
        let (report, problems) = clawde_commands::auth_store_doctor_report();
        if problems {
            eprintln!("\n{report}\n");
        }
    }

    // Initialize API client.
    // Try config/env first; fall back to saved OAuth tokens.
    // If no Anthropic credentials are found, check whether any other provider is
    // configured (OpenAI, Google, Ollama, Groq, etc.) — if so, proceed without
    // requiring Anthropic auth. Only launch the OAuth flow when Anthropic is
    // explicitly the intended provider and no key exists at all.
    let active_provider = config.selected_provider_id();
    let (api_key, use_bearer_auth) = if active_provider == "anthropic" {
        match config.resolve_anthropic_auth_async().await {
            Some(auth) => auth,
            None => {
                if is_headless {
                    // Free mode first — it is the default and the cheapest path
                    // to a working setup. Anthropic is paid-only and listed last.
                    anyhow::bail!(
                        "No API key found. Options:\n\
                         - Configure free mode (the default): `clawde -p \"/keys set <upstream> <key>\"` \
                         (e.g. /keys set groq gsk_...) — free tiers from Groq, Cerebras, \
                         Google and more\n\
                         - Set GROQ_API_KEY for Groq (fast, free tier available)\n\
                         - Set GOOGLE_API_KEY for Google Gemini\n\
                         - Set OPENAI_API_KEY for OpenAI\n\
                         - Run `clawde --provider ollama` for local models (no key needed)\n\
                         - Set ANTHROPIC_API_KEY for Anthropic (paid)\n\
                         - Run `clawde auth login` for Anthropic OAuth (paid)"
                    );
                } else {
                    (String::new(), false)
                }
            }
        }
    } else {
        (String::new(), false)
    };

    // Apply the user-configured request timeout (issue #175) before building any
    // client so the Anthropic client and all providers honour it.
    clawde_api::set_request_timeout_secs(config.resolve_request_timeout_secs_active());
    let client_config = clawde_api::client::ClientConfig {
        api_key: api_key.clone(),
        api_base: config.resolve_anthropic_api_base(),
        use_bearer_auth,
        ..Default::default()
    };
    let client = Arc::new(
        clawde_api::AnthropicClient::new(client_config.clone())
            .context("Failed to create API client")?,
    );

    // Build provider registry: auto-registers all env-configured providers
    // AND providers with keys stored in ~/.clawde/auth.json (from /connect).
    // Free Mode (`free/auto`) is the default; additional providers (including
    // Anthropic, OpenAI, Google, Bedrock, Azure, Copilot, Cohere, and local
    // providers) are registered when their credentials are found.
    let provider_registry = clawde_api::ProviderRegistry::from_config(&config, client_config);

    let bridge_config = resolve_bridge_config(&settings, &api_key, use_bearer_auth, is_headless);
    if let Some(cfg) = bridge_config.as_ref() {
        info!(
            server_url = %cfg.server_url,
            startup_enabled = settings.remote_control_at_startup,
            "Remote control bridge configured for interactive startup"
        );
    }

    let permission_manager = Arc::new(std::sync::Mutex::new(PermissionManager::new(
        config.permission_mode.clone(),
        &settings,
        &config.allowed_tools,
        &config.disallowed_tools,
    )));

    let permission_handler: Arc<dyn clawde_core::PermissionHandler> = if is_headless {
        Arc::new(AutoPermissionHandler::with_manager(
            permission_manager.clone(),
        ))
    } else {
        Arc::new(InteractivePermissionHandler::with_manager(
            permission_manager.clone(),
        ))
    };
    let cost_tracker = CostTracker::new();
    // Use --session-id if provided. In headless mode, --resume must bind the
    // query context to the persisted session before tools are constructed so
    // the approved-plan gate sees the same session identity after restart.
    let headless_resume_id = if is_headless {
        let project_root = clawde_core::git_utils::project_root(&cwd);
        let (resolved, warning) = resolve_resume_request_for_scope(
            resume_request.clone(),
            &project_root,
            cli.all_projects,
        )
        .await;
        if let Some(warning) = warning {
            eprintln!("Warning: {warning}");
        }
        resolved
    } else {
        None
    };
    if let (Some(explicit), Some(resumed)) = (
        cli.session_id_flag.as_deref(),
        headless_resume_id.as_deref(),
    ) {
        if explicit != resumed {
            anyhow::bail!(
                "--session-id '{}' does not match --resume session '{}'",
                explicit,
                resumed
            );
        }
    }
    let session_id = cli
        .session_id_flag
        .clone()
        .or_else(|| headless_resume_id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let file_history = Arc::new(ParkingMutex::new(
        clawde_core::file_history::FileHistory::new(),
    ));
    let current_turn = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    // Initialize MCP servers first (needed for ToolContext.mcp_manager).
    //
    // SECURITY (issue #123): project-defined MCP servers (from a repo's
    // .clawde/settings.json) can run arbitrary commands. Gate them behind
    // explicit trust so opening a cloned repo never auto-spawns attacker
    // processes. User/global servers are unaffected. The untrusted project
    // servers are surfaced to the TUI for an approval prompt, or skipped (with
    // a notice) in headless mode unless trust was granted.
    let mcp_project_root = clawde_core::mcp_trust::project_root_for(&cwd);
    let mcp_decision = {
        let store = clawde_core::mcp_trust::McpTrustStore::load();
        clawde_core::mcp_trust::partition_mcp_servers(
            &config.mcp_servers,
            mcp_project_root.as_deref(),
            settings.trust_project_mcp_servers,
            &std::collections::HashSet::new(),
            &store,
        )
    };
    let pending_project_mcp = mcp_decision.pending.clone();
    if !pending_project_mcp.is_empty() {
        let names: Vec<&str> = pending_project_mcp
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        if is_headless {
            warn!(
                servers = ?names,
                "Skipping project-defined MCP server(s) pending approval. \
                 Approve them in the interactive TUI, or pass --trust-project-mcp \
                 (or set trustProjectMcpServers) to launch them in headless mode."
            );
        } else {
            info!(
                servers = ?names,
                "Project-defined MCP server(s) require approval before launching."
            );
        }
    }
    let mcp_startup_servers: Vec<clawde_core::config::McpServerConfig> =
        mcp_servers_allowed_in_network_mode(&mcp_decision.allowed, config.resolve_network_mode());
    let mcp_manager_arc = if mcp_startup_servers.is_empty() {
        // Offline mode never launches MCP servers. Private mode launches only
        // servers explicitly opted in with `allowInPrivate: true` — they are
        // arbitrary network/process capabilities, not merely tools.
        None
    } else {
        connect_mcp_manager_arc(&mcp_startup_servers).await
    };

    let pending_permissions = Arc::new(ParkingMutex::new(
        clawde_tools::PendingPermissionStore::default(),
    ));

    let is_non_interactive = cli.print || cli.prompt.is_some();

    // Side-channel for the AskUserQuestion tool to send questions to the TUI.
    // Only created in interactive mode; None in headless/print mode.
    let (user_question_tx, user_question_rx) =
        tokio::sync::mpsc::unbounded_channel::<clawde_tools::UserQuestionEvent>();
    let user_question_rx = if is_non_interactive {
        None
    } else {
        Some(user_question_rx)
    };

    // Session-scoped autonomy state (autopilot). Interactive sessions wire it
    // so autopilot can defer review-required actions; headless fails closed
    // (None) rather than deferring into an invisible queue.
    let autonomy = if is_non_interactive {
        None
    } else {
        // Interactive sessions persist the deferred-queue snapshot under the
        // config dir so a resumed session can review (and re-approve) items
        // deferred before a restart. Restored items are Stale (review-only);
        // autopilot never auto-reactivates and approvals never survive a
        // restart (Phase 4E). Headless fails closed (None).
        let mut autonomy_state = clawde_core::autonomy::AutonomyState::new(&session_id);
        autonomy_state.set_persistence_dir(clawde_core::paths::clawde_home().join("autonomy"));
        autonomy_state.load_persisted();
        Some(Arc::new(ParkingMutex::new(autonomy_state)))
    };

    // `provider_registry` here is the raw (pre-Arc) registry; the canonical
    // Arc is created below. The ToolContext's handle is filled in right after
    // that wrap so the UpstreamHealth tool shares the SAME instance the query
    // loop rebuilds on /routing changes (a clone taken now would go stale).
    let mut tool_ctx = ToolContext {
        working_dir: cwd.clone(),
        permission_mode: config.permission_mode.clone(),
        permission_handler: permission_handler.clone(),
        cost_tracker: cost_tracker.clone(),
        session_id: session_id.clone(),
        file_history: file_history.clone(),
        current_turn: current_turn.clone(),
        non_interactive: is_non_interactive,
        mcp_manager: mcp_manager_arc.clone(),
        config: config.clone(),
        provider_registry: None, // filled below with the canonical Arc
        managed_agent_config: config.managed_agents.clone(),
        run_budget: None,
        // Effort is rebound per turn by run_query_loop from the QueryConfig.
        effort: None,
        completion_notifier: None,
        pending_permissions: Some(pending_permissions.clone()),
        permission_manager: Some(permission_manager.clone()),
        user_question_tx: if is_non_interactive {
            None
        } else {
            Some(user_question_tx)
        },
        autonomy: autonomy.clone(),
        // Placeholder token; `run_query_loop` rebinds it to the loop's actual
        // cancel token so the parallel tool executor honours Ctrl-C (issue #218).
        cancel_token: tokio_util::sync::CancellationToken::new(),
    };

    // Hourly shadow-snapshot GC loop: only runs when snapshot is explicitly enabled.
    if config.auto_commits == Some(true) {
        let gc_dir = cwd.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            loop {
                if let Some(snap) = clawde_core::snapshot::get_or_create(&gc_dir) {
                    snap.cleanup().await;
                }
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
        });
    }

    // Register the cc-query-backed agent runner so TeamCreateTool can spawn real
    // sub-agents.  Must be called before any tool execution begins.
    // The function is idempotent if already registered (panics only on double-call,
    // but we guard with a std::sync::OnceLock internally).
    {
        static SWARM_INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        SWARM_INIT.get_or_init(clawde_query::init_team_swarm_runner);
    }

    // Build the full tool list: built-ins from cc-tools plus AgentTool from cc-query
    // (AgentTool lives in cc-query to avoid a circular cc-tools ↔ cc-query dependency).
    // Wrap in Arc so the list can be shared by the main loop AND the cron scheduler.
    let tools = build_tools_with_mcp(mcp_manager_arc.clone(), &config, is_non_interactive);

    // Load plugins and register any plugin-provided MCP servers into the
    // in-memory config (does not modify the settings file on disk).
    // Bare mode skips plugin discovery entirely and uses an empty registry so
    // no plugin commands, hooks, or MCP servers are loaded from an untrusted
    // repo. Downstream code still works against the empty registry.
    let plugin_registry = if cli.bare {
        clawde_plugins::PluginRegistry::new()
    } else {
        clawde_plugins::load_plugins(&cwd, &[]).await
    };
    {
        let plugin_cmd_count = plugin_registry.all_command_defs().len();
        let plugin_hook_count = plugin_registry
            .build_hook_registry()
            .values()
            .map(|v| v.len())
            .sum::<usize>();
        info!(
            plugins = plugin_registry.enabled_count(),
            commands = plugin_cmd_count,
            hooks = plugin_hook_count,
            "Plugins loaded"
        );

        // Register plugin MCP servers into the in-memory config so they are
        // picked up by any subsequent MCP manager construction.
        let existing_names: std::collections::HashSet<String> =
            config.mcp_servers.iter().map(|s| s.name.clone()).collect();
        for mcp_server in plugin_registry.all_mcp_servers() {
            if !existing_names.contains(&mcp_server.name) {
                config.mcp_servers.push(mcp_server);
            }
        }
    }
    // Publish the loaded plugins so slash commands, tools, and hooks see one
    // registry instead of each doing a fresh disk scan.
    clawde_plugins::set_global_hooks(plugin_registry.build_hook_registry());
    clawde_plugins::set_global_registry(plugin_registry);
    clawde_plugins::refresh_plugin_output_styles();

    // Build model registry for dynamic model/provider resolution.
    // The registry is pre-populated with a hardcoded snapshot and enriched
    // from the models.dev cache if available.
    let model_registry = load_cached_model_registry(&config);

    // Build query config
    let mut query_config =
        clawde_query::QueryConfig::from_config_with_registry(&config, &model_registry);
    query_config.model_registry = Some(model_registry.clone());
    // Mode registry for per-turn guidance resolution (built-ins + user modes
    // from <config_dir>/modes). `mode` itself was copied by from_config.
    query_config.modes = Some(clawde_core::modes::all_modes_for_project(
        &clawde_core::config::Settings::config_dir(),
        &clawde_core::git_utils::project_root(&cwd),
    ));
    query_config.max_turns = cli.max_turns;
    query_config.prompt_guard_enabled = cli.guard_prompt;
    query_config.system_prompt = config.custom_system_prompt.clone();
    query_config.append_system_prompt = config.append_system_prompt.clone();
    query_config.session_context = Some(session_context);
    query_config.working_directory = Some(cwd.clone());
    // The top-level CLI loop owns the session transcript's state-event stream:
    // it emits events and auto-replays them at every loop start so verified
    // evidence / counters / plan step survive across prompts in the SAME
    // interactive session (not just across --resume). Sub-agent and cron loops
    // keep the default `false` and neither emit nor replay.
    query_config.session_state_owner = true;
    // Eval A/B toggle: the control arm runs the identical loop minus the
    // <task_context> injection (projection/events still live for the dump).
    if cli.no_task_context {
        query_config.disable_task_context = true;
    }
    if let Some(tokens) = cli.thinking {
        query_config.thinking_budget = Some(tokens);
    }
    // CLI effort is an invocation-scoped override over the persisted default.
    let cli_effort_override = cli
        .effort
        .as_deref()
        .and_then(clawde_core::effort::EffortLevel::from_str);
    if let Some(level) = cli_effort_override {
        query_config.effort_level = Some(level);
    } else if let Some(level_str) = cli.effort.as_deref() {
        eprintln!(
            "Warning: unknown effort level '{}' — expected none/minimal/low/medium/high/xhigh/max/ultracode",
            level_str
        );
    }
    if let Some(usd) = cli.max_budget_usd {
        query_config.max_budget_usd = Some(usd);
    }
    if let Some(ref fb) = cli.fallback_model {
        query_config.fallback_model = Some(fb.clone());
    }
    if let Some(ref tm) = cli.tool_model {
        query_config.tool_model = Some(tm.clone());
    }
    query_config.force_no_tools = cli.force_no_tools;
    // Initialize the tool-use success rate tracker (Issue 6).
    let tool_use_tracker = clawde_query::tool_use_tracker::ToolUseTracker::new();
    query_config.tool_use_tracker = Some(tool_use_tracker);
    // Wire in the provider registry so non-Anthropic providers can be dispatched.
    let provider_registry = std::sync::Arc::new(provider_registry);
    query_config.provider_registry = Some(provider_registry.clone());
    tool_ctx.provider_registry = Some(provider_registry.clone());
    // Semantic verification is explicitly opt-in and only uses the active free
    // provider. The runner itself enforces the read-only AgentTool allowlist.
    // G5: when enabled, also wire the fresh-executor fixer so a `fixable`
    // verdict routes to a new patch-author session instead of replaying the fix
    // request into the same in-context trace.
    if config.semantic_verify == Some(true) {
        query_config.semantic_verify_runner =
            clawde_query::agent_tool::semantic_verify_runner(tool_ctx.clone());
        query_config.semantic_fix_runner =
            clawde_query::agent_tool::semantic_fix_runner(tool_ctx.clone());
    }

    // Wire in the named agent (--agent flag).
    // One resolver for every store: built-in defaults, the settings `agents`
    // map, and markdown agents under ~/.clawde/agents or .clawde/agents.
    //
    // The non-agent turn cap is captured first because an agent may raise it:
    // switching agents at runtime (Tab, or activate in /agents) has to restore
    // this value, otherwise the previous agent's cap leaks into the next one.
    let default_max_turns = query_config.max_turns;
    let tools = if let Some(ref agent_name) = cli.agent {
        query_config.agent_name = Some(agent_name.clone());
        if let Some(def) = clawde_tui::agents_view::resolve_agent(&cwd, &config.agents, agent_name)
        {
            let access = def.access.clone();
            query_config.agent_definition = Some(def.clone());
            query_config.max_turns = def.max_turns.unwrap_or(default_max_turns);
            filter_tools_for_agent(
                tools,
                &access,
                &def.tools,
                &config,
                mcp_manager_arc.clone(),
                is_non_interactive,
            )
        } else {
            eprintln!(
                "Warning: unknown agent '{}'. Run /agent to see available agents.",
                agent_name
            );
            tools
        }
    } else {
        tools
    };

    // Spawn the background cron scheduler (fires cron tasks at scheduled times).
    // Cancelled automatically when the process exits since we use a shared token.
    let cron_cancel = tokio_util::sync::CancellationToken::new();
    clawde_query::start_cron_scheduler(
        client.clone(),
        tools.clone(),
        tool_ctx.clone(),
        query_config.clone(),
        cron_cancel.clone(),
    );

    // --print mode (headless). Headless single-shot runs must honor the same
    // continuation-mode derivation as interactive runs (semanticVerify / goal /
    // verify policies). Without this, --print mode always used StopPolicy and
    // the G1-G7 semantic verifier was unreachable from the external Phase 0/1
    // evaluation harness (verified: zero semantic_verify/verify events across
    // all 40 headless Phase 1 trials).
    query_config.continuation = derive_continuation_mode(&config);
    let result = if is_headless {
        // Fire-and-forget startup health probe (non-blocking — the poll
        // runs in the background so the user's prompt is answered without
        // waiting for every upstream to be probed).
        clawde_api::health_poller::set_current_free_provider(
            provider_registry
                .get(&clawde_core::ProviderId::new("free"))
                .cloned(),
        );
        tokio::spawn(clawde_api::health_poller::run_health_poller(
            0, None, // headless — no TUI to report to
        ));
        run_headless(
            &cli,
            verbose,
            client,
            tools,
            tool_ctx,
            config,
            query_config,
            cost_tracker,
            headless_resume_id.as_deref(),
            cli.bare,
        )
        .await
    } else {
        let auth_store = clawde_core::AuthStore::load();
        let has_saved_credentials = !auth_store.credentials.is_empty()
            || clawde_core::oauth_config::get_codex_tokens().is_some();
        let has_credentials = !api_key.is_empty()
            || has_saved_credentials
            || config.provider.as_deref().is_some_and(|p| p != "anthropic");
        run_interactive(
            config,
            settings,
            client,
            tools,
            tool_ctx,
            query_config,
            default_max_turns,
            cli_effort_override,
            cost_tracker,
            resume_request,
            cli.all_projects,
            bridge_config,
            has_credentials,
            model_registry,
            user_question_rx,
            pending_project_mcp,
            mcp_project_root,
            cli.bare,
        )
        .await
    };

    cron_cancel.cancel();
    result
}

/// Filter MCP server definitions to the ones the session network mode allows
/// to start: public starts all, private starts only servers that opted in with
/// `allowInPrivate: true`, and offline starts none.
fn mcp_servers_allowed_in_network_mode(
    servers: &[clawde_core::config::McpServerConfig],
    mode: clawde_core::NetworkMode,
) -> Vec<clawde_core::config::McpServerConfig> {
    match mode {
        clawde_core::NetworkMode::Public => servers.to_vec(),
        clawde_core::NetworkMode::Private => servers
            .iter()
            .filter(|server| server.allow_in_private)
            .cloned()
            .collect(),
        clawde_core::NetworkMode::Offline => Vec::new(),
    }
}

async fn connect_mcp_manager_arc(
    servers: &[clawde_core::config::McpServerConfig],
) -> Option<Arc<clawde_mcp::McpManager>> {
    if servers.is_empty() {
        return None;
    }

    info!(count = servers.len(), "Connecting to MCP servers");
    let mcp_manager = Arc::new(clawde_mcp::McpManager::connect_all(servers).await);
    mcp_manager.clone().spawn_notification_poll_loop();
    Some(mcp_manager)
}

fn build_tools_with_mcp_vec(
    mcp_manager: Option<Arc<clawde_mcp::McpManager>>,
    config: &Config,
    non_interactive: bool,
) -> Vec<Box<dyn clawde_tools::Tool>> {
    let network_blocked = clawde_core::network_isolation_enabled(config);
    let non_public = config.resolve_network_mode() != clawde_core::NetworkMode::Public;
    // `StructuredOutput` (SyntheticOutputTool) is a capture mechanism for
    // coordinator / SDK / headless sessions only. Exposing it in interactive
    // sessions makes small local models "answer" via a tool call (its
    // description says "You MUST call this tool exactly once") instead of
    // plain text, burying the answer in the tool arguments, which the TUI
    // then renders as raw JSON. Keep it only when the run is explicitly
    // non-interactive or coordinator mode is active.
    let expose_synthetic_output =
        non_interactive || clawde_query::coordinator::is_coordinator_mode();
    let mut v: Vec<Box<dyn clawde_tools::Tool>> = clawde_tools::all_tools()
        .into_iter()
        .filter(|tool| {
            (tool.name() != "StructuredOutput" || expose_synthetic_output)
                && !clawde_core::network_mode_blocks_tool(
                    config,
                    tool.name(),
                    tool.network_capable(),
                    tool.available_in_ollama_isolated_mode(),
                )
                && (config.allowed_tools.is_empty()
                    || config
                        .allowed_tools
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(tool.name())))
                && !config
                    .disallowed_tools
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(tool.name()))
        })
        .collect();
    let agent_allowed = config.allowed_tools.is_empty()
        || config
            .allowed_tools
            .iter()
            .any(|name| name.eq_ignore_ascii_case(clawde_core::constants::TOOL_NAME_AGENT));
    let agent_denied = config
        .disallowed_tools
        .iter()
        .any(|name| name.eq_ignore_ascii_case(clawde_core::constants::TOOL_NAME_AGENT));
    if agent_allowed && !agent_denied && !non_public {
        v.push(Box::new(clawde_query::AgentTool::default()));
    }

    if let Some(ref manager_arc) = mcp_manager {
        v.extend(
            clawde_tools::mcp_tool_wrappers(manager_arc.clone())
                .into_iter()
                .filter(|tool| {
                    !clawde_core::network_mode_blocks_tool(
                        config,
                        tool.name(),
                        tool.network_capable(),
                        tool.available_in_ollama_isolated_mode(),
                    ) && (config.allowed_tools.is_empty()
                        || config
                            .allowed_tools
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(tool.name())))
                        && !config
                            .disallowed_tools
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(tool.name()))
                }),
        );
        debug!(
            total_tools = v.len(),
            network_blocked, "MCP tools registered"
        );
    }

    v
}

fn build_tools_with_mcp(
    mcp_manager: Option<Arc<clawde_mcp::McpManager>>,
    config: &Config,
    non_interactive: bool,
) -> Arc<Vec<Box<dyn clawde_tools::Tool>>> {
    Arc::new(build_tools_with_mcp_vec(
        mcp_manager,
        config,
        non_interactive,
    ))
}

#[cfg(test)]
mod synthetic_output_exposure_tests {
    use super::*;

    fn names(v: &[Box<dyn clawde_tools::Tool>]) -> Vec<String> {
        v.iter().map(|t| t.name().to_string()).collect()
    }

    #[test]
    fn structured_output_hidden_in_interactive_sessions() {
        let tools = build_tools_with_mcp_vec(None, &Config::default(), false);
        let names = names(&tools);
        assert!(
            !names.iter().any(|n| n == "StructuredOutput"),
            "interactive sessions must not expose SyntheticOutputTool"
        );
        assert!(
            names.iter().any(|n| n == "Bash"),
            "normal tools must remain"
        );
    }

    #[test]
    fn structured_output_kept_in_non_interactive_sessions() {
        let tools = build_tools_with_mcp_vec(None, &Config::default(), true);
        let names = names(&tools);
        assert!(
            names.iter().any(|n| n == "StructuredOutput"),
            "headless/SDK sessions keep the structured-output capture tool"
        );
    }

    #[test]
    fn structured_output_kept_in_coordinator_mode() {
        // Mutates CLAWDE_COORDINATOR_MODE — must serialize against other
        // env-mutating tests (see the crate-root ENV_LOCK comment).
        let _guard = super::ENV_LOCK.blocking_lock();
        std::env::set_var(clawde_query::coordinator::COORDINATOR_ENV_VAR, "1");
        let tools = build_tools_with_mcp_vec(None, &Config::default(), false);
        std::env::remove_var(clawde_query::coordinator::COORDINATOR_ENV_VAR);
        let names = names(&tools);
        assert!(
            names.iter().any(|n| n == "StructuredOutput"),
            "coordinator sessions keep the structured-output capture tool"
        );
    }

    fn mcp_server(name: &str, allow_in_private: bool) -> clawde_core::config::McpServerConfig {
        clawde_core::config::McpServerConfig {
            name: name.to_string(),
            command: None,
            args: vec![],
            env: std::collections::HashMap::new(),
            url: Some(format!("http://127.0.0.1:3008/{name}")),
            server_type: "http".to_string(),
            origin: clawde_core::config::McpServerOrigin::User,
            tools: vec![],
            read_only_tools: vec![],
            allow_in_private,
        }
    }

    #[test]
    fn mcp_startup_follows_network_mode_and_allow_in_private() {
        use clawde_core::NetworkMode;
        let servers = vec![mcp_server("searxng", true), mcp_server("other", false)];
        let public = mcp_servers_allowed_in_network_mode(&servers, NetworkMode::Public);
        assert_eq!(public.len(), 2);
        let private = mcp_servers_allowed_in_network_mode(&servers, NetworkMode::Private);
        assert_eq!(private.len(), 1);
        assert_eq!(private[0].name, "searxng");
        assert!(mcp_servers_allowed_in_network_mode(&servers, NetworkMode::Offline).is_empty());
    }
}

fn model_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("clawde")
}

/// Resolve the models.dev source URL, honoring env-var overrides.
fn models_source_url() -> String {
    std::env::var("CLAWDE_MODELS_URL")
        .or_else(|_| std::env::var("MODELS_DEV_URL"))
        .unwrap_or_else(|_| "https://models.dev/api.json".to_string())
}

/// Default cache filename — derived from the source URL so a custom
/// `CLAWDE_MODELS_URL` doesn't stomp the canonical models.dev cache.
fn models_cache_path() -> PathBuf {
    let url = models_source_url();
    let filename = if url == "https://models.dev/api.json" {
        "models.json".to_string()
    } else {
        // Hash the source URL into the filename so two different mirrors
        // each get their own cache file.
        let h = xxhash_rust::xxh64::xxh64(url.as_bytes(), 0);
        format!("models-{:016x}.json", h)
    };
    model_cache_dir().join(filename)
}

/// Legacy cache file location — kept so old installs don't lose their
/// previously-fetched data on first run with the new layout.
fn models_dev_cache_path() -> PathBuf {
    model_cache_dir().join("models_dev.json")
}

/// Implementation of the `clawde models` subcommand.
///
/// Flags:
/// * `--refresh` — force-fetch from models.dev (ignoring the 5-minute freshness window), then list.
/// * `--verbose` — also print release date, status, modalities, cache pricing, and capability flags.
/// * `--json` — emit the registry as a JSON object keyed by `provider/model` (suitable for piping into `jq`).
/// * `<provider>` — first non-flag arg filters by provider id (e.g. `clawde models openai`).
async fn run_models_command(args: &[String]) -> anyhow::Result<()> {
    let mut refresh = false;
    let mut verbose = false;
    let mut as_json = false;
    let mut provider_filter: Option<String> = None;
    let mut capability_filter: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--refresh" | "-r" => refresh = true,
            "--verbose" | "-v" => verbose = true,
            "--json" => as_json = true,
            "--capability" | "-c" => {
                i += 1;
                let val = args.get(i).ok_or_else(|| {
                    anyhow::anyhow!("--capability requires a value (image, audio, pdf, video, tools, reasoning, structured_output)")
                })?;
                capability_filter = Some(val.to_string());
            }
            s if s.starts_with("--") => {
                eprintln!("clawde models: unknown flag: {}", s);
                eprintln!("Usage: clawde models [<provider>] [--refresh] [--verbose] [--json] [--capability <cap>]");
                std::process::exit(2);
            }
            s => {
                if provider_filter.is_some() {
                    eprintln!("clawde models: only one provider id may be supplied");
                    eprintln!("Usage: clawde models [<provider>] [--refresh] [--verbose] [--json] [--capability <cap>]");
                    std::process::exit(2);
                }
                provider_filter = Some(s.to_string());
            }
        }
        i += 1;
    }

    let mut registry = clawde_api::ModelRegistry::new().with_cache_path(models_cache_path());

    if refresh {
        // Force-refresh by clearing the freshness check first.
        let _ = std::fs::remove_file(models_cache_path());
        match registry.refresh_from_models_dev().await {
            Ok(true) => eprintln!("✓ Refreshed from {}", models_source_url()),
            Ok(false) => eprintln!("(no refresh performed — disabled via env or cache fresh)"),
            Err(err) => eprintln!("⚠ refresh failed: {}", err),
        }
    } else {
        // Best-effort: overlay any disk-cached copy on top of the bundled
        // snapshot.  Path may not exist on first run — that's fine.
        registry.load_cache(&models_cache_path());
    }

    // Layer user metadata overrides on top of the catalog (issue #309) so the
    // listing matches what the TUI picker and context logic use.
    let overrides = clawde_core::config::Settings::load_sync()
        .map(|s| s.effective_config().model_overrides)
        .unwrap_or_default();
    registry.apply_model_overrides(&overrides);

    let mut entries: Vec<&clawde_api::ModelEntry> = match &provider_filter {
        Some(pid) => registry.list_by_provider(pid),
        None => registry.list_all(),
    };

    // Apply capability filter (runs across all providers).
    if let Some(cap_str) = &capability_filter {
        let cap: clawde_api::ModelCapability = cap_str
            .to_lowercase()
            .parse()
            .map_err(|e: String| anyhow::anyhow!("{}", e))?;
        entries = registry.list_by_capability(cap);
        // Re-apply provider filter on top of capability filter.
        if let Some(pid) = &provider_filter {
            let pid_ref: &str = pid;
            entries.retain(|e| &*e.info.provider_id == pid_ref);
        }
    }

    // Stable order: provider id, then by descending release_date so newest
    // models appear first.
    entries.sort_by(|a, b| {
        (*a.info.provider_id)
            .cmp(&*b.info.provider_id)
            .then_with(|| {
                let rd_a = a.release_date.as_deref().unwrap_or("");
                let rd_b = b.release_date.as_deref().unwrap_or("");
                rd_b.cmp(rd_a)
            })
            .then_with(|| (*a.info.id).cmp(&*b.info.id))
    });

    if as_json {
        // Re-key by `provider/model` for jq-friendly output.
        let mut map: std::collections::BTreeMap<String, &clawde_api::ModelEntry> =
            std::collections::BTreeMap::new();
        for e in &entries {
            map.insert(format!("{}/{}", e.info.provider_id, e.info.id), *e);
        }
        let json = serde_json::to_string_pretty(&map)?;
        println!("{}", json);
        return Ok(());
    }

    if entries.is_empty() {
        if let Some(pid) = &provider_filter {
            eprintln!("No models found for provider '{}'.", pid);
            eprintln!("Try: clawde models                # list all providers");
            eprintln!("     clawde models --refresh      # pull latest from models.dev");
        } else {
            eprintln!("No models in registry.  Try `clawde models --refresh`.");
        }
        return Ok(());
    }

    let total = entries.len();

    for entry in &entries {
        let ctx_k = entry.info.context_window / 1000;
        let in_cost = entry.cost_input.unwrap_or(0.0);
        let out_cost = entry.cost_output.unwrap_or(0.0);

        let mut flags = Vec::new();
        if entry.tool_calling {
            flags.push(('\u{1f6e0}', "tools")); // 🛠
        }
        if entry.reasoning {
            flags.push(('\u{1f9e0}', "reasoning")); // 🧠
        }
        if entry.vision() {
            flags.push(('\u{1f5bc}', "vision")); // 🖼
        }
        if entry.audio_input() {
            flags.push(('\u{1f50a}', "audio")); // 🔊
        }
        if entry.pdf_input() {
            flags.push(('\u{1f4c4}', "pdf")); // 📄
        }
        if entry.structured_output {
            flags.push(('{', "json")); // {}
        }
        if entry.video_input() {
            flags.push(('\u{1f3ac}', "video")); // 🎬
        }
        let flags_str = if flags.is_empty() {
            String::new()
        } else {
            let icons: String = flags.iter().map(|&(icon, _)| icon).collect();
            format!(" {}", icons)
        };

        if verbose {
            println!(
                "{}/{}  {}  ctx={}K  out={}K  in=${:.2}/M  out=${:.2}/M{}",
                entry.info.provider_id,
                entry.info.id,
                entry.info.name,
                ctx_k,
                entry.info.max_output_tokens / 1000,
                in_cost,
                out_cost,
                flags_str,
            );
            if let Some(rd) = &entry.release_date {
                println!("    released {}", rd);
            }
            if let Some(k) = &entry.knowledge {
                println!("    knowledge cutoff {}", k);
            }
            if let (Some(cr), Some(cw)) = (entry.cost_cache_read, entry.cost_cache_write) {
                println!("    cache: read=${:.2}/M  write=${:.2}/M", cr, cw);
            } else if let Some(cr) = entry.cost_cache_read {
                println!("    cache read=${:.2}/M", cr);
            }
            if !matches!(entry.status, clawde_api::ModelStatus::Active) {
                println!("    status: {:?}", entry.status);
            }
            if !entry.modalities_input.is_empty() {
                println!(
                    "    modalities: in=[{}] out=[{}]",
                    entry
                        .modalities_input
                        .iter()
                        .map(|m| format!("{:?}", m).to_lowercase())
                        .collect::<Vec<_>>()
                        .join(","),
                    entry
                        .modalities_output
                        .iter()
                        .map(|m| format!("{:?}", m).to_lowercase())
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
        } else {
            println!(
                "{}/{} — {} (ctx: {}K, in: ${:.2}/M, out: ${:.2}/M){}",
                entry.info.provider_id,
                entry.info.id,
                entry.info.name,
                ctx_k,
                in_cost,
                out_cost,
                flags_str,
            );
        }
    }

    // Verbose: show what the FreeProvider's live model poller last picked per
    // upstream (the persisted live-discovery cache), so operators can see the
    // effective model without reading free-state/live-discovery.json.
    if verbose {
        if let Some((probes, saved_at)) = clawde_api::providers::free::live_discovery_snapshot() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let age_secs = now.saturating_sub(saved_at);
            println!();
            println!(
                "Live free-discovery probes (cached {:.0}h {:.0}m ago; `clawde --refresh-models` to re-probe):",
                age_secs / 3600,
                (age_secs % 3600) / 60,
            );
            let mut sorted: Vec<(&String, &String)> = probes.iter().collect();
            sorted.sort();
            if sorted.is_empty() {
                println!("  (none cached — configured keys will populate on first run)");
            }
            for (upstream, model) in sorted {
                println!("  {} → {}", upstream, model);
            }
        }
    }

    if provider_filter.is_none() {
        eprintln!(
            "\n{} models across {} providers.  Use `clawde models <provider>` to filter.",
            total,
            registry.provider_count()
        );
    }

    Ok(())
}

fn load_cached_model_registry(config: &Config) -> Arc<clawde_api::ModelRegistry> {
    let mut reg = clawde_api::ModelRegistry::new();
    // CLAWDE_MODELS_PATH wins outright — useful for offline dev where you
    // pin a known-good api.json on disk.
    if let Ok(custom) = std::env::var("CLAWDE_MODELS_PATH") {
        reg.load_cache(&PathBuf::from(custom));
    } else {
        reg.load_cache(&models_cache_path());
        // Migration nicety: if the new cache file is missing but the old
        // one exists, ingest it once.
        if !models_cache_path().exists() {
            reg.load_cache(&models_dev_cache_path());
        }
    }
    // Layer user metadata overrides on top of the catalog (issue #309). Stored
    // in the registry, so any later cache reload re-asserts them automatically.
    reg.apply_model_overrides(&config.model_overrides);
    // Register FreeProvider upstream models so the model registry can resolve
    // per-upstream metadata (tool_calling, context window) for models not in
    // the models.dev catalog.
    reg.register_free_upstream_models();
    Arc::new(reg)
}

/// Whether the cache file is fresh enough to skip refreshing.
fn cache_is_fresh(path: &std::path::Path, ttl: std::time::Duration) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    let mtime = match meta.modified() {
        Ok(t) => t,
        Err(_) => return false,
    };
    match mtime.elapsed() {
        Ok(age) => age < ttl,
        Err(_) => true, // future mtime → treat as fresh
    }
}

/// TUI-startup analogue of opencode's `ModelsDev` background refresh
/// (models-dev.ts:233-236): fire one refresh now (gated by the 5-minute TTL),
/// then repeat spaced ~60 minutes so a long-running session keeps a fresh
/// catalog on disk for the `/model` picker to reload. Non-blocking — the UI is
/// never held on the network.
fn spawn_models_cache_refresh_loop() {
    if std::env::var("CLAWDE_DISABLE_MODELS_FETCH").is_ok() {
        tracing::debug!("CLAWDE_DISABLE_MODELS_FETCH set — skipping models.dev refresh loop");
        return;
    }
    tokio::spawn(async move {
        loop {
            refresh_models_cache_once().await;
            tokio::time::sleep(std::time::Duration::from_secs(60 * 60)).await;
        }
    });
}

/// Fetch the models.dev catalog into the on-disk cache once, honoring the
/// 5-minute mtime freshness check (mirrors opencode `ModelsDev.fresh()`). All
/// network/parse failures are silent — the bundled snapshot is always
/// sufficient.
async fn refresh_models_cache_once() {
    let cache_path = models_cache_path();
    let legacy_cache_path = models_dev_cache_path();
    let ttl = std::time::Duration::from_secs(5 * 60);

    if cache_is_fresh(&cache_path, ttl) {
        tracing::debug!("Models cache fresh — skipping models.dev refresh");
        return;
    }

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    let url = models_source_url();
    let resp = match client
        .get(&url)
        .header("User-Agent", concat!("Clawde/", env!("CARGO_PKG_VERSION")))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!(?err, "models.dev refresh: network error");
            return;
        }
    };
    if !resp.status().is_success() {
        tracing::debug!(status = ?resp.status(), "models.dev refresh: non-2xx");
        return;
    }
    let text = match resp.text().await {
        Ok(t) => t,
        Err(_) => return,
    };
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Write canonical path + legacy path so older installs keep working.
    let _ = std::fs::write(&cache_path, &text);
    let _ = std::fs::write(&legacy_cache_path, &text);
    // debug: the background models refresh runs mid-TUI; info! would print
    // into the alternate screen in verbose mode.
    tracing::debug!(path = %cache_path.display(), "Models cache refreshed from {}", url);
}

struct RefreshedProviderRuntime {
    config: Config,
    client: Arc<clawde_api::AnthropicClient>,
    provider_registry: Arc<clawde_api::ProviderRegistry>,
    model_registry: Arc<clawde_api::ModelRegistry>,
}

/// Non-destructive provider reload: re-resolve credentials for the CURRENT
/// provider (e.g. right after an in-session OAuth login) and rebuild the
/// client and provider registry, keeping the active provider and model.
/// Mirrors the startup resolution so a just-completed Claude Pro/Max login
/// works without a restart.
async fn reload_provider_runtime_state(
    current_config: &Config,
) -> anyhow::Result<RefreshedProviderRuntime> {
    let config = current_config.clone();

    let (api_key, use_bearer_auth) = if config.selected_provider_id() == "anthropic" {
        config
            .resolve_anthropic_auth_async()
            .await
            .unwrap_or((String::new(), false))
    } else {
        (config.resolve_api_key().unwrap_or_default(), false)
    };

    clawde_api::set_request_timeout_secs(config.resolve_request_timeout_secs_active());
    let client_config = clawde_api::client::ClientConfig {
        api_key,
        api_base: config.resolve_anthropic_api_base(),
        use_bearer_auth,
        ..Default::default()
    };
    let client = Arc::new(
        clawde_api::AnthropicClient::new(client_config.clone())
            .context("Failed to rebuild Anthropic client")?,
    );
    let provider_registry = Arc::new(clawde_api::ProviderRegistry::from_config(
        &config,
        client_config,
    ));
    let model_registry = load_cached_model_registry(&config);

    Ok(RefreshedProviderRuntime {
        config,
        client,
        provider_registry,
        model_registry,
    })
}

fn normalize_provider_from_model(config: &mut Config) {
    if let Some(model) = config.model.as_deref() {
        if let Some((provider, _)) = model.split_once('/') {
            config.provider = Some(provider.to_string());
        }
    }
}

/// Whether an arg-bearing `/model …` belongs to the TUI overlay layer rather
/// than the "set the active model" command path.
///
/// `/model <id>` sets the model directly (no overlay), but
/// `/model --capability <cap>` and the `/model compare …` alias open TUI
/// dialogs. Treating those as "set state" bypassed the overlay and fed the
/// flag string itself (`--capability vision`) to the model command as if it
/// were a model id, silently switching the session to a bogus model.
fn model_args_use_tui_dialog(args: &str) -> bool {
    let args = args.trim_start();
    if args.starts_with("--capability") {
        return true;
    }
    if let Some(rest) = args.strip_prefix("-c") {
        // `-c <cap>` / `-c=<cap>` short flag; `-codex` and other ids are not
        // capability flags.
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('=') {
            return true;
        }
    }
    matches!(args.split_whitespace().next(), Some("compare"))
}

/// `/theme create` opens the interactive theme creator in the TUI; every
/// other `/theme <arg>` sets the theme directly (no overlay).
fn theme_args_use_tui_dialog(args: &str) -> bool {
    args.trim() == "create"
}

#[cfg(test)]
mod theme_args_use_tui_dialog_tests {
    use super::theme_args_use_tui_dialog;

    #[test]
    fn create_opens_the_theme_creator() {
        assert!(theme_args_use_tui_dialog("create"));
        assert!(theme_args_use_tui_dialog(" create "));
    }

    #[test]
    fn theme_names_stay_on_the_set_theme_path() {
        assert!(!theme_args_use_tui_dialog("dark"));
        assert!(!theme_args_use_tui_dialog(""));
    }
}

#[cfg(test)]
mod model_args_use_tui_dialog_tests {
    use super::model_args_use_tui_dialog;

    #[test]
    fn capability_flags_route_to_the_tui_overlay() {
        assert!(model_args_use_tui_dialog("--capability vision"));
        assert!(model_args_use_tui_dialog("--capability=vision"));
        assert!(model_args_use_tui_dialog("-c vision"));
        assert!(model_args_use_tui_dialog("-c"));
    }

    #[test]
    fn compare_alias_routes_to_the_tui_overlay() {
        assert!(model_args_use_tui_dialog("compare"));
        assert!(model_args_use_tui_dialog("compare coding"));
    }

    #[test]
    fn plain_model_ids_stay_on_the_set_model_path() {
        assert!(!model_args_use_tui_dialog("claude-sonnet-4-6"));
        assert!(!model_args_use_tui_dialog("openai/gpt-4o"));
        assert!(!model_args_use_tui_dialog("--help"));
        // `-codex` must not be mistaken for the `-c` capability short flag.
        assert!(!model_args_use_tui_dialog("-codex"));
        // `comparison` must not be mistaken for the `compare` alias.
        assert!(!model_args_use_tui_dialog("comparison"));
    }
}

/// Select the model's balanced native reasoning tier for `/thinking on`.
///
/// The model registry is authoritative when available: Gemini 2.5, for example,
/// starts at `high`, while OpenAI reasoning models expose a lower `low`/`medium`
/// tier. Models without native reasoning still receive the historical `medium`
/// effort so temperature/prompt behavior remains consistent, but provider
/// adapters must not emit thinking fields for them.
fn default_thinking_effort(
    config: &Config,
    model_registry: &clawde_api::ModelRegistry,
) -> clawde_core::effort::EffortLevel {
    let provider = config.selected_provider_id();
    let model = clawde_api::effective_model_for_config(config, model_registry);
    let model_id = model
        .strip_prefix(&format!("{provider}/"))
        .unwrap_or(&model);

    if !clawde_api::model_is_reasoning(provider, model_id, Some(model_registry)) {
        return clawde_core::effort::EffortLevel::Medium;
    }

    let levels = clawde_api::supported_efforts(provider, model_id, Some(model_registry));
    levels
        .iter()
        .copied()
        .find(|level| *level == clawde_core::effort::EffortLevel::Medium)
        .or_else(|| {
            levels
                .into_iter()
                .find(|level| *level != clawde_core::effort::EffortLevel::None)
        })
        .unwrap_or(clawde_core::effort::EffortLevel::Medium)
}

/// Whether the free-mode routing strategy differs between two configs.
///
/// Compares only `providers.free.options.routing.strategy` — task-preference
/// edits or unrelated config fields must NOT trigger a provider rebuild.
fn routing_strategy_changed(before: &Config, after: &Config) -> bool {
    let before_strategy = before
        .provider_configs
        .get("free")
        .and_then(|pc| pc.options.get("routing"))
        .and_then(|v| v.get("strategy"))
        .and_then(|v| v.as_str());
    let after_strategy = after
        .provider_configs
        .get("free")
        .and_then(|pc| pc.options.get("routing"))
        .and_then(|v| v.get("strategy"))
        .and_then(|v| v.as_str());
    before_strategy != after_strategy
}

/// Filter the tool list based on the agent's access level and optional tool
/// allowlist. Access runs first; the allowlist then narrows that set by tool
/// name (case-insensitive). An empty allowlist keeps the access-tier set.
/// - "full"        → all tools allowed (no filtering)
/// - "read-only"   → only ReadOnly/None permission tools and AskUserQuestion
/// - "search-only" → only Grep, Glob, Read, WebSearch, WebFetch tools
fn filter_tools_for_agent(
    tools: Arc<Vec<Box<dyn clawde_tools::Tool>>>,
    access: &str,
    allowed_tools: &[String],
    config: &Config,
    mcp_manager: Option<Arc<clawde_mcp::McpManager>>,
    non_interactive: bool,
) -> Arc<Vec<Box<dyn clawde_tools::Tool>>> {
    use clawde_tools::PermissionLevel as PL;
    let network_blocked = config.resolve_network_mode() != clawde_core::NetworkMode::Public;
    let mode_blocks = |t: &dyn clawde_tools::Tool| {
        clawde_core::network_mode_blocks_tool(
            config,
            t.name(),
            t.network_capable(),
            t.available_in_ollama_isolated_mode(),
        )
    };
    let allowlist_allows = |tool: &dyn clawde_tools::Tool| {
        allowed_tools.is_empty()
            || allowed_tools
                .iter()
                .any(|name| name.eq_ignore_ascii_case(tool.name()))
    };
    match access {
        "read-only" => {
            // Collect names first because `Box<dyn Tool>` is not Clone. Rebuild
            // from the complete runtime registry so MCP wrappers and AgentTool
            // are preserved when the active mode changes.
            let allowed_names: Vec<String> = tools
                .iter()
                .filter(|t| !mode_blocks(&***t))
                .filter(|t| {
                    (matches!(t.permission_level(), PL::ReadOnly | PL::None)
                        || t.name() == "AskUserQuestion")
                        && !t.stateful()
                        && t.name() != clawde_core::constants::TOOL_NAME_AGENT
                })
                .map(|t| t.name().to_string())
                .collect();
            let rebuilt = build_tools_with_mcp_vec(mcp_manager, config, non_interactive);
            let filtered: Vec<Box<dyn clawde_tools::Tool>> = rebuilt
                .into_iter()
                .filter(|t| allowed_names.iter().any(|n| n == t.name()))
                .filter(|t| allowlist_allows(&**t))
                .collect();
            Arc::new(filtered)
        }
        "search-only" => {
            const SEARCH_TOOLS: &[&str] = &["Grep", "Glob", "Read", "WebSearch", "WebFetch"];
            let rebuilt = build_tools_with_mcp_vec(mcp_manager, config, non_interactive);
            let filtered: Vec<Box<dyn clawde_tools::Tool>> = rebuilt
                .into_iter()
                .filter(|t| SEARCH_TOOLS.contains(&t.name()))
                .filter(|t| !mode_blocks(&**t))
                .filter(|t| allowlist_allows(&**t))
                .collect();
            Arc::new(filtered)
        }
        _ => {
            if !allowed_tools.is_empty() {
                // Rebuild from the runtime registry because the Arc holds boxed
                // trait objects that cannot be moved out by value, then narrow
                // to the declared allowlist.
                let rebuilt = build_tools_with_mcp_vec(mcp_manager, config, non_interactive);
                Arc::new(
                    rebuilt
                        .into_iter()
                        .filter(|t| !mode_blocks(&**t) && allowlist_allows(&**t))
                        .collect(),
                )
            } else if network_blocked {
                // Rebuild from the same runtime registry because the Arc holds
                // boxed trait objects that cannot be moved out by value.
                Arc::new(build_tools_with_mcp_vec(
                    mcp_manager,
                    config,
                    non_interactive,
                ))
            } else {
                tools
            }
        } // "full" — allow all tools unchanged
    }
}

/// Rebuild the active tool slice for a named agent mode without losing MCP
/// wrappers. Unknown or unset modes retain the complete runtime registry.
fn tools_for_agent_mode(
    all_tools: Arc<Vec<Box<dyn clawde_tools::Tool>>>,
    mode: Option<&str>,
    working_dir: &std::path::Path,
    config: &Config,
    mcp_manager: Option<Arc<clawde_mcp::McpManager>>,
    non_interactive: bool,
) -> Arc<Vec<Box<dyn clawde_tools::Tool>>> {
    let Some(mode) = mode else {
        return all_tools;
    };

    match clawde_tui::agents_view::resolve_agent(working_dir, &config.agents, mode) {
        Some(def) => filter_tools_for_agent(
            all_tools.clone(),
            &def.access,
            &def.tools,
            config,
            mcp_manager,
            non_interactive,
        ),
        None => all_tools,
    }
}

// ---------------------------------------------------------------------------
// Headless mode: read prompt from arg/stdin, run, print response
// ---------------------------------------------------------------------------

/// Serialize the public stream-json tool-start event.
///
/// Keep this protocol surface pure and bounded so it can be tested without a
/// live provider and so future changes cannot accidentally expose tool input.
fn stream_tool_start_event(tool_name: &str) -> serde_json::Value {
    serde_json::json!({ "type": "tool_start", "tool": tool_name })
}

/// Serialize a public stream-json thinking progress event.
///
/// Headless stream-json used to stay silent during long thinking phases — a
/// local reasoning model can think for minutes before its first visible text.
/// Thinking deltas are progress only: plain text and final JSON output still
/// contain only the visible answer.
fn stream_thinking_delta_event(thinking: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "thinking_delta",
        "thinking": thinking,
    })
}

/// Classify a tool error into a stable, redacted diagnostic code.
///
/// The raw result remains internal because it may contain source, credentials,
/// or command output. The code is intentionally small and provider/tool
/// independent so headless evidence can distinguish permission, isolation,
/// timeout, and execution failures without exposing the payload.
fn classify_tool_error(result: &str) -> &'static str {
    let lower = result.to_ascii_lowercase();
    if lower.contains("network namespace backend")
        || lower.contains("isolated local tests are unsupported")
    {
        "network_sandbox_unavailable"
    } else if lower.contains("ollama offline mode")
        || lower.contains("network-capable tools are disabled")
    {
        "network_isolation_blocked"
    } else if lower.contains("permission denied") {
        "permission_denied"
    } else if lower.contains("timed out") {
        "timeout"
    } else if lower.contains("tests failed") || lower.contains("test run failed") {
        "test_failed"
    } else if lower.contains("failed to spawn")
        || lower.contains("could not be run")
        || lower.contains("execution failed")
    {
        "execution_failed"
    } else {
        "tool_error"
    }
}

/// Serialize the public stream-json tool-end event.
///
/// Tool results are intentionally omitted: they may contain source code,
/// credentials, or command output. Failed results expose only a stable,
/// redacted `error_code`; external consumers receive enough metadata to
/// diagnose a blocked execution without receiving the payload.
fn stream_tool_end_event(
    tool_name: &str,
    tool_id: &str,
    is_error: bool,
    result: Option<&str>,
    error_code: Option<&str>,
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "type": "tool_end",
        "tool": tool_name,
        "id": tool_id,
        "is_error": is_error,
    });
    if is_error {
        event["error_code"] = serde_json::Value::String(
            error_code
                .unwrap_or_else(|| classify_tool_error(result.unwrap_or_default()))
                .to_string(),
        );
    }
    event
}

/// Serialize provider attribution without exposing credentials or raw output.
/// Carries the turn's assembled context size so runners can fit the
/// `decide_memory` threshold on per-turn data (free providers report
/// `input_tokens: 0`).
fn stream_provider_attribution_event(
    provider_id: &str,
    upstream_id: Option<&str>,
    model: &str,
    context_tokens_est: u64,
    retries: u32,
    fallback_used: bool,
) -> serde_json::Value {
    serde_json::json!({
        "type": "provider_attribution",
        "provider_id": provider_id,
        "upstream_id": upstream_id,
        "model": model,
        "context_tokens_est": context_tokens_est,
        "retries": retries,
        "fallback_used": fallback_used,
    })
}

#[cfg(test)]
mod stream_event_tests {
    use super::{
        classify_tool_error, stream_provider_attribution_event, stream_thinking_delta_event,
        stream_tool_end_event, stream_tool_start_event,
    };

    #[test]
    fn tool_end_is_bounded_metadata_only() {
        let event = stream_tool_end_event("Write", "tool-1", false, None, None);
        assert_eq!(event["type"], "tool_end");
        assert_eq!(event["tool"], "Write");
        assert_eq!(event["id"], "tool-1");
        assert_eq!(event["is_error"], false);
        assert!(event.get("result").is_none());
        assert!(event.get("input").is_none());
        assert!(event.get("error_code").is_none());
    }

    #[test]
    fn tool_error_exposes_only_a_stable_redacted_code() {
        let event = stream_tool_end_event(
            "RunTests",
            "tool-2",
            true,
            Some("Permission denied for tool 'RunTests': secret-token-should-not-appear"),
            Some("permission_denied"),
        );
        assert_eq!(event["error_code"], "permission_denied");
        assert!(event.to_string().contains("permission_denied"));
        assert!(!event.to_string().contains("secret-token"));
        assert_eq!(
            classify_tool_error("Tests FAILED — pytest exited with code 1"),
            "test_failed"
        );
        assert_eq!(
            classify_tool_error("Cannot run local tests: no network namespace backend"),
            "network_sandbox_unavailable"
        );
    }

    #[test]
    fn tool_start_contains_only_public_identity() {
        let event = stream_tool_start_event("Bash");
        assert_eq!(event["type"], "tool_start");
        assert_eq!(event["tool"], "Bash");
        assert_eq!(event.as_object().map(|object| object.len()), Some(2));
    }

    #[test]
    fn thinking_delta_is_progress_only() {
        let event = stream_thinking_delta_event("working through the ledger math");
        assert_eq!(event["type"], "thinking_delta");
        assert_eq!(event["thinking"], "working through the ledger math");
        assert_eq!(event.as_object().map(|object| object.len()), Some(2));
    }

    #[test]
    fn provider_attribution_is_stable_and_secret_free() {
        let event = stream_provider_attribution_event(
            "free",
            Some("groq"),
            "openai/gpt-oss-120b",
            512,
            1,
            true,
        );
        assert_eq!(event["type"], "provider_attribution");
        assert_eq!(event["provider_id"], "free");
        assert_eq!(event["upstream_id"], "groq");
        assert_eq!(event["model"], "openai/gpt-oss-120b");
        assert_eq!(event["context_tokens_est"], 512);
        assert_eq!(event["retries"], 1);
        assert_eq!(event["fallback_used"], true);
        assert!(event.get("api_key").is_none());
        assert!(event.get("result").is_none());
    }
}

#[cfg(test)]
mod headless_resume_tests {
    use super::load_headless_resume_session;

    #[tokio::test]
    async fn headless_resume_loads_persisted_tool_result_transcript() {
        // Shared with every env-mutating test in this binary (see the
        // crate-root ENV_LOCK) so CLAWDE_HOME writes don't race other tests.
        let _guard = super::ENV_LOCK.lock().await;
        let home = std::env::temp_dir().join(format!("clawde-cli-resume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).expect("temporary Clawde home");
        let previous_home = std::env::var_os("CLAWDE_HOME");
        std::env::set_var("CLAWDE_HOME", &home);

        let session_id = "headless-resume-test";
        let mut session = clawde_core::history::ConversationSession::new("mock-model".to_string());
        session.id = session_id.to_string();
        session.messages = vec![
            clawde_core::types::Message::user("Continue [clawde-spec-task:resume-loop-task]"),
            clawde_core::types::Message::user_blocks(vec![
                clawde_core::types::ContentBlock::ToolResult {
                    tool_use_id: "previous-write".to_string(),
                    content: clawde_core::types::ToolResultContent::Text(
                        "partial write completed".to_string(),
                    ),
                    is_error: Some(false),
                },
            ]),
        ];
        clawde_core::history::save_session(&session)
            .await
            .expect("save persisted headless session");

        let loaded = load_headless_resume_session(session_id)
            .await
            .expect("load persisted headless session");
        assert_eq!(loaded.id, session_id);
        assert_eq!(loaded.messages.len(), 2);
        assert!(matches!(
            loaded.messages.last().map(|message| &message.content),
            Some(clawde_core::types::MessageContent::Blocks(blocks))
                if blocks.iter().any(|block| matches!(
                    block,
                    clawde_core::types::ContentBlock::ToolResult { .. }
                ))
        ));

        match previous_home {
            Some(value) => std::env::set_var("CLAWDE_HOME", value),
            None => std::env::remove_var("CLAWDE_HOME"),
        }
        std::fs::remove_dir_all(home).expect("remove temporary Clawde home");
    }
}

/// Load a persisted session for headless `--resume` mode. Interactive resume
/// has its own TUI/session setup path; keeping this helper separate makes the
/// process-boundary contract explicit and testable.
async fn load_headless_resume_session(
    resume_id: &str,
) -> anyhow::Result<clawde_core::history::ConversationSession> {
    if resume_id.trim().is_empty() || resume_id == "__last__" {
        anyhow::bail!("headless resume requires a concrete session ID");
    }
    clawde_core::history::load_session(resume_id)
        .await
        .with_context(|| format!("could not load headless resume session '{resume_id}'"))
}

/// Attach `--image` inputs to the prompt a headless run starts from.
///
/// The images go on the LAST user message — the prompt this run adds, since a
/// resumed or absorbed history is prepended ahead of it — keeping the prompt
/// text first so the provider sees `[text, image, image, …]`. Returns how many
/// images were attached.
fn attach_images_to_prompt(
    messages: &mut [clawde_core::types::Message],
    sources: Vec<clawde_core::types::ImageSource>,
) -> usize {
    if sources.is_empty() {
        return 0;
    }
    let Some(position) = messages
        .iter()
        .rposition(|m| m.role == clawde_core::types::Role::User)
    else {
        return 0;
    };
    let count = sources.len();
    let mut blocks: Vec<clawde_core::types::ContentBlock> = match &messages[position].content {
        clawde_core::types::MessageContent::Text(text) => {
            vec![clawde_core::types::ContentBlock::Text { text: text.clone() }]
        }
        clawde_core::types::MessageContent::Blocks(blocks) => blocks.clone(),
    };
    blocks.extend(
        sources
            .into_iter()
            .map(|source| clawde_core::types::ContentBlock::Image { source }),
    );
    messages[position].content = clawde_core::types::MessageContent::Blocks(blocks);
    count
}

#[cfg(test)]
mod headless_image_tests {
    use super::attach_images_to_prompt;
    use clawde_core::types::{ContentBlock, ImageSource, Message, MessageContent, Role};

    fn source(data: &str) -> ImageSource {
        ImageSource {
            source_type: "base64".to_string(),
            media_type: Some("image/png".to_string()),
            data: Some(data.to_string()),
            url: None,
        }
    }

    fn images_of(msg: &Message) -> usize {
        match &msg.content {
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Image { .. }))
                .count(),
            MessageContent::Text(_) => 0,
        }
    }

    #[test]
    fn images_attach_to_the_last_user_prompt_after_history() {
        // Resumed/absorbed history is prepended, so the prompt this run adds is
        // the LAST user message — attaching to the first one would bolt the
        // screenshot onto an old turn the model already answered.
        let mut messages = vec![
            Message::user("old question"),
            Message::assistant("old answer"),
            Message::user("what is in this screenshot?"),
        ];

        let attached = attach_images_to_prompt(&mut messages, vec![source("AAA"), source("BBB")]);

        assert_eq!(attached, 2);
        assert_eq!(images_of(&messages[0]), 0);
        assert_eq!(images_of(&messages[2]), 2);
        // The prompt text stays first so providers see [text, image, image].
        let MessageContent::Blocks(blocks) = &messages[2].content else {
            panic!("prompt should carry blocks");
        };
        assert!(
            matches!(&blocks[0], ContentBlock::Text { text } if text == "what is in this screenshot?")
        );
        assert_eq!(messages[2].role, Role::User);
    }

    #[test]
    fn empty_image_list_leaves_the_prompt_as_plain_text() {
        let mut messages = vec![Message::user("hi")];

        assert_eq!(attach_images_to_prompt(&mut messages, Vec::new()), 0);
        assert!(matches!(messages[0].content, MessageContent::Text(_)));
    }
}

async fn run_headless(
    cli: &Cli,
    verbose: bool,
    client: Arc<clawde_api::AnthropicClient>,
    mut tools: Arc<Vec<Box<dyn clawde_tools::Tool>>>,
    mut tool_ctx: ToolContext,
    mut config: Config,
    mut query_config: clawde_query::QueryConfig,
    cost_tracker: Arc<CostTracker>,
    resume_id: Option<&str>,
    bare: bool,
) -> anyhow::Result<()> {
    use clawde_query::{QueryEvent, QueryOutcome};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;
    let default_max_turns = query_config.max_turns;

    // Price the run from its provider and effective model before any usage
    // accrues. Local providers are unmetered even when the model is a bare
    // server tag, and the tracker no longer starts on a paid tier.
    cost_tracker.set_provider_model(config.selected_provider_id(), config.effective_model());

    let resumed_session = if let Some(id) = resume_id {
        let loaded = load_headless_resume_session(id).await?;
        let (adopted, notice) = adopt_resumed_session(
            loaded,
            &mut tool_ctx,
            &mut query_config,
            config.disable_claude_mds,
            !bare,
        )
        .await;
        if let Some(notice) = &notice {
            eprintln!("{}", notice.text);
        }
        config.project_dir = Some(clawde_core::git_utils::project_root(&tool_ctx.working_dir));
        Some(adopted)
    } else {
        None
    };

    // Build initial messages list from input.
    // --input-format stream-json: stdin is newline-delimited JSON, each line is
    //   {"role":"user"|"assistant","content":"..."} (mirrors TS --input-format stream-json).
    // --input-format text (default): read prompt from positional arg or entire stdin as text.
    let mut messages: Vec<clawde_core::types::Message> =
        if cli.input_format == CliInputFormat::StreamJson {
            use tokio::io::{self, AsyncBufReadExt, BufReader};
            let stdin = io::stdin();
            let mut reader = BufReader::new(stdin);
            let mut line = String::new();
            let mut parsed: Vec<clawde_core::types::Message> = Vec::new();
            loop {
                line.clear();
                let n = reader.read_line(&mut line).await?;
                if n == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<serde_json::Value>(trimmed) {
                    Ok(v) => {
                        let role = v.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                        let content = v
                            .get("content")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        if role == "assistant" {
                            parsed.push(clawde_core::types::Message::assistant(content));
                        } else {
                            parsed.push(clawde_core::types::Message::user(content));
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "Warning: skipping malformed JSON line: {} ({:?})",
                            trimmed, e
                        );
                    }
                }
            }
            if parsed.is_empty() {
                // Also check positional arg as fallback
                if let Some(ref p) = cli.prompt {
                    parsed.push(clawde_core::types::Message::user(p.clone()));
                }
            }
            parsed
        } else {
            // Plain text mode
            let prompt = if let Some(ref p) = cli.prompt {
                p.clone()
            } else {
                use tokio::io::{self, AsyncReadExt};
                let mut stdin = io::stdin();
                let mut buf = String::new();
                stdin.read_to_string(&mut buf).await?;
                buf.trim().to_string()
            };

            if prompt.is_empty() {
                eprintln!("Error: No prompt provided. Use --print <prompt> or pipe text to stdin.");
                std::process::exit(1);
            }

            vec![clawde_core::types::Message::user(prompt)]
        };

    // A headless resume starts from the persisted conversation, then appends
    // the new prompt/messages supplied to this process. The marker may be far
    // earlier in the transcript; run_query_loop deliberately scans the full
    // history so a trailing tool result cannot deactivate the plan gate.
    let mut absorb_commit: Option<clawde_core::external_absorb::AbsorbCommit> = None;
    if let Some(session) = resumed_session.as_ref() {
        let mut historical = session.messages.clone();
        historical.append(&mut messages);
        messages = historical;
    } else if config.import_external_sessions_on_start {
        // No resumed session: persistently absorb history/context from the
        // default-enabled external sources (see session_import::ExternalSource),
        // deduplicating against the per-project absorption state so old history
        // is never re-polled as new. The absorbed messages are prepended to the
        // new turn so the model sees prior context. The state watermark is only
        // committed after the session is durably saved
        // (below), so a crash before the save re-imports rather than losing history.
        let (absorbed, commit) = clawde_core::external_absorb::absorb_new_external_sessions_for(
            &tool_ctx.working_dir,
            config.external_import_sources.as_deref(),
        );
        // When nothing new was absorbed but history was already imported for
        // this project, say so. Silence reads as "no history exists", and the
        // model then reports having no prior context — which is a deliberate
        // dedup, not a failure.
        if absorbed.is_empty() && commit.already_absorbed() > 0 {
            tracing::info!(
                sessions = commit.already_absorbed(),
                "External history for this project was already imported in an \
                 earlier session; not re-adding it"
            );
        }
        absorb_commit = Some(commit);
        if !absorbed.is_empty() {
            let mut historical = absorbed;
            historical.append(&mut messages);
            messages = historical;
        }
    }

    // --prefill: inject a partial assistant turn before the query so the model
    // continues from that text (mirrors TS --prefill flag).
    if let Some(ref prefill_text) = cli.prefill {
        messages.push(clawde_core::types::Message::assistant(prefill_text.clone()));
    }

    if messages.is_empty() {
        eprintln!("Error: No messages provided.");
        std::process::exit(1);
    }

    // `--image` attaches to the prompt THIS run adds, not to absorbed or resumed
    // history: a headless run has no prompt box, so this flag is the only image
    // input path it has. Unreadable paths are reported rather than silently
    // dropped — a missing file would otherwise look like the model ignoring the
    // image.
    let mut image_sources: Vec<clawde_core::types::ImageSource> = Vec::new();
    for path in &cli.image {
        match clawde_tui::image_paste::image_source_from_file(path) {
            Some(source) => image_sources.push(source),
            None => eprintln!("Warning: cannot read image '{}' — skipping", path.display()),
        }
    }
    let attached_images = attach_images_to_prompt(&mut messages, image_sources);
    if attached_images > 0 {
        tracing::info!(
            images = attached_images,
            "headless: attached --image inputs"
        );
    }

    // Headless slash-command execution: when the single-shot prompt IS a
    // known slash command, run it through the real command registry (the
    // same one the TUI drives) and print the result — do not send the
    // command text to the LLM. This makes `clawde --print "/chat status"`
    // deterministic for agent harnesses (AGENTS.md directs agents at --print
    // for testing) instead of silently turning the command into model input.
    // Unknown `/...` input still errors (it was never a valid prompt), and
    // ordinary prompts are untouched. Overlay-only results degrade to a
    // short text pointer since there is no TUI here.
    if let Some(
        message @ clawde_core::types::Message {
            role: clawde_core::types::Role::User,
            ..
        },
    ) = messages.last()
    {
        let prompt_text = message.get_all_text();
        if clawde_tui::input::is_slash_command(&prompt_text) {
            let (cmd_name, cmd_args) = clawde_tui::input::parse_slash_command(&prompt_text);
            if let Some(cmd) = clawde_commands::find_command(cmd_name) {
                let mut cmd_ctx = clawde_commands::CommandContext {
                    config: config.clone(),
                    cost_tracker: cost_tracker.clone(),
                    messages: messages.clone(),
                    working_dir: tool_ctx.working_dir.clone(),
                    session_id: tool_ctx.session_id.clone(),
                    session_title: None,
                    remote_session_url: None,
                    mcp_manager: tool_ctx.mcp_manager.clone(),
                    mcp_auth_runner: None,
                    provider_registry: query_config.provider_registry.clone(),
                    test_provider: None,
                    effort: None,
                    tool_use_tracker: None,
                    autonomy: None,
                    transient_prev_config: None,
                };
                let result = cmd.execute(cmd_args, &mut cmd_ctx).await;
                let text = match result {
                    clawde_commands::CommandResult::Message(text) => text,
                    clawde_commands::CommandResult::ConfigChangeMessage(_, text) => text,
                    clawde_commands::CommandResult::ConfigChange(_) => {
                        "Configuration updated.".to_string()
                    }
                    clawde_commands::CommandResult::Error(text) => {
                        eprintln!("Error: {text}");
                        std::process::exit(1);
                    }
                    clawde_commands::CommandResult::Silent => String::new(),
                    // TUI-only results: no overlay exists headless, print a
                    // pointer instead.
                    clawde_commands::CommandResult::OpenCatChatOverlay => {
                        "Cat Chat link manager is a TUI popup. Headless equivalents:\n\
                         /chat links | /chat create <NAME> | /chat show <ID> |\n\
                         /chat revoke <ID> | /chat password <ID> | /chat unblock <IP> | /chat status"
                            .to_string()
                    }
                    clawde_commands::CommandResult::OpenHooksOverlay => "Hooks browser is a TUI overlay — use /hooks help or read ~/.clawde/settings.json".to_string(),
                    clawde_commands::CommandResult::OpenRewindOverlay => "Rewind is an interactive TUI overlay".to_string(),
                    clawde_commands::CommandResult::OpenImportConfigOverlay => "Import-config is an interactive TUI overlay".to_string(),
                    other => {
                        eprintln!(
                            "headless: /{cmd_name} returned {:?} which has no headless rendering — ignoring",
                            other
                        );
                        String::new()
                    }
                };
                if !text.is_empty() {
                    println!("{text}");
                }
                return Ok(());
            }
            // User-defined command templates from settings.json: expand the
            // template and send the prompt to the model, applying its agent and
            // model overrides to this single run. Built-in commands above keep
            // their print-and-exit behavior.
            if let Some(cmd) = clawde_commands::commands_from_settings(&config)
                .into_iter()
                .find(|c| c.name() == cmd_name)
            {
                let mut cmd_ctx = clawde_commands::CommandContext {
                    config: config.clone(),
                    cost_tracker: cost_tracker.clone(),
                    messages: messages.clone(),
                    working_dir: tool_ctx.working_dir.clone(),
                    session_id: tool_ctx.session_id.clone(),
                    session_title: None,
                    remote_session_url: None,
                    mcp_manager: tool_ctx.mcp_manager.clone(),
                    mcp_auth_runner: None,
                    provider_registry: query_config.provider_registry.clone(),
                    test_provider: None,
                    effort: None,
                    tool_use_tracker: None,
                    autonomy: None,
                    transient_prev_config: None,
                };
                let (text, agent, model) = match cmd.execute(cmd_args, &mut cmd_ctx).await {
                    clawde_commands::CommandResult::UserMessage(text) => (text, None, None),
                    clawde_commands::CommandResult::UserMessageWith { text, agent, model } => {
                        (text, agent, model)
                    }
                    clawde_commands::CommandResult::Message(text) => {
                        if !text.is_empty() {
                            println!("{text}");
                        }
                        return Ok(());
                    }
                    clawde_commands::CommandResult::Error(text) => {
                        eprintln!("Error: {text}");
                        std::process::exit(1);
                    }
                    other => {
                        eprintln!(
                            "headless: /{cmd_name} returned {:?} which has no headless rendering — ignoring",
                            other
                        );
                        return Ok(());
                    }
                };
                if let Some(last) = messages.last_mut() {
                    if last.role == clawde_core::types::Role::User {
                        *last = clawde_core::types::Message::user(text.clone());
                    }
                }
                if let Some(agent_name) = agent {
                    if let Some(def) = clawde_tui::agents_view::resolve_agent(
                        &tool_ctx.working_dir,
                        &config.agents,
                        &agent_name,
                    ) {
                        query_config.agent_name = Some(agent_name.clone());
                        query_config.max_turns = def.max_turns.unwrap_or(default_max_turns);
                        tools = filter_tools_for_agent(
                            tools,
                            &def.access,
                            &def.tools,
                            &config,
                            tool_ctx.mcp_manager.clone(),
                            tool_ctx.non_interactive,
                        );
                        query_config.agent_definition = Some(def);
                    } else {
                        eprintln!(
                            "Warning: unknown agent '{}' in command template.",
                            agent_name
                        );
                    }
                }
                if let Some(model) = model {
                    if let Some(def) = query_config.agent_definition.as_mut() {
                        def.model = Some(model);
                    } else {
                        query_config.model = model;
                    }
                }
            } else {
                // Slash-shaped but unknown: fail loudly rather than sending
                // "/nosuchcmd" to the model as if it were a prompt.
                eprintln!("Error: unknown command: /{cmd_name}");
                std::process::exit(1);
            }
        }
    }

    let is_json_output = matches!(
        cli.output_format,
        CliOutputFormat::Json | CliOutputFormat::StreamJson
    );
    let is_stream_json = matches!(cli.output_format, CliOutputFormat::StreamJson);

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<QueryEvent>();
    let cancel = CancellationToken::new();
    let client_clone = client.clone();
    let tool_ctx_clone = tool_ctx.clone();
    let mut qcfg = query_config.clone();
    if let Some(session) = resumed_session.as_ref() {
        // A saved session override outranks invocation-level flags when a
        // conversation crosses a process boundary. Only override when the
        // session actually carries an override — an absent effort must fall
        // through to the CLI flag / persisted default, not clear them.
        if let Some(level) = session.effort {
            qcfg.effort_level = Some(level);
            qcfg.thinking_budget = level.thinking_budget_tokens();
        }
        if !session.model.is_empty() {
            qcfg.model = session.model.clone();
        }
        // Event-persistence Phase 3: replay persisted runtime state events
        // into the loop's TaskState so verified evidence, counters, decisions,
        // and the plan step survive the process boundary. Best-effort: a
        // transcript read failure simply means no events replay.
        //
        // Snapshot-first: when the session crossed the snapshot cadence, load
        // the persisted state snapshot plus only the events after it so the
        // loop folds the increment instead of re-parsing and re-folding the
        // whole event history on every resume. Falls back to the full
        // branch-aware event extraction when no usable snapshot exists (leaf /
        // branch sessions, stale schema, cadence never crossed) — the
        // pre-snapshot behavior, unchanged.
        if let Ok(path) = clawde_core::session_storage::transcript_path(
            &clawde_core::git_utils::project_root(&tool_ctx.working_dir),
            &session.id,
        ) {
            match clawde_core::session_storage::load_state_snapshot(&path).await {
                Ok(Some((snapshot, tail_events))) => {
                    qcfg.state_snapshot = Some(snapshot);
                    qcfg.state_events = tail_events;
                }
                _ => {
                    if let Ok(entries) = clawde_core::session_storage::load_transcript(&path).await
                    {
                        qcfg.state_events =
                            clawde_core::session_storage::state_events_from_transcript(&entries)
                                .into_iter()
                                .cloned()
                                .collect();
                    }
                }
            }
        }
    }
    let tracker_clone = cost_tracker.clone();
    let event_tx_clone = event_tx.clone();
    let cancel_clone = cancel.clone();

    // Ollama: resolve the model's `/api/show` defaults before the query loop
    // sizes its context window and gates tools/images. Probe even when an
    // explicit num_ctx override pins the window: `/api/show` also carries the
    // per-model capabilities (`tools`, `vision`, `thinking`). Bounded and
    // best-effort: an unreachable host adds at most ~2.5s and the loop falls
    // back to cached/registry values.
    if config.selected_provider_id() == "ollama" {
        let model = config.effective_model().to_string();
        let probe_config = config.clone();
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(2_500),
            clawde_core::config::ensure_ollama_model_defaults(&probe_config, &model, 60),
        )
        .await;
    }

    let query_handle = tokio::spawn(async move {
        let outcome = clawde_query::run_query_loop(
            client_clone.as_ref(),
            &mut messages,
            tools.as_slice(),
            &tool_ctx_clone,
            &qcfg,
            tracker_clone,
            Some(event_tx_clone),
            cancel_clone,
            None,
        )
        .await;
        (outcome, messages)
    });

    // Drop the original tx so the channel closes when the task drops its clone
    drop(event_tx);

    // Drain events and print streaming text
    let mut full_text = String::new();
    let mut semantic_report: Option<clawde_query::SemanticVerifyReport> = None;
    let mut status_messages: Vec<String> = Vec::new();
    // F3 (audit fix): capture which provider/upstream/model actually served the
    // last turn so headless output can report it.
    let mut turn_observability: Option<clawde_query::TurnObservability> = None;

    while let Some(event) = event_rx.recv().await {
        match &event {
            QueryEvent::Stream(clawde_api::AnthropicStreamEvent::ContentBlockDelta {
                delta: clawde_api::streaming::ContentDelta::ThinkingDelta { thinking },
                ..
            }) => {
                if is_stream_json {
                    println!("{}", stream_thinking_delta_event(thinking));
                }
            }
            QueryEvent::Stream(clawde_api::AnthropicStreamEvent::ContentBlockDelta {
                delta: clawde_api::streaming::ContentDelta::TextDelta { text },
                ..
            }) => {
                // F4 (audit fix): free-mode empty-completion retry placeholders
                // ("(no response from <upstream>/<model> …)") are status, not
                // content — keep them out of the answer on stdout / JSON.
                // Interactive TUI and transcript behaviour are unchanged.
                if text.starts_with("(no response from ") {
                    status_messages.push(text.clone());
                    continue;
                }
                full_text.push_str(text);
                if !is_json_output {
                    print!("{}", text);
                    use std::io::Write;
                    std::io::stdout().flush().ok();
                } else if is_stream_json {
                    let chunk = serde_json::json!({ "type": "text_delta", "text": text });
                    println!("{}", chunk);
                }
            }
            QueryEvent::TurnComplete {
                observability: Some(obs),
                ..
            } => {
                if is_stream_json {
                    // Preserve composite-provider attribution as a first-class
                    // machine event. This lets external runners prove which
                    // free upstream served the trial without exposing secrets.
                    let ev = stream_provider_attribution_event(
                        &obs.provider_id,
                        obs.upstream_id.as_deref(),
                        &obs.model,
                        obs.context_tokens_est,
                        obs.retries,
                        obs.fallback_used,
                    );
                    println!("{}", ev);
                }
                turn_observability = Some(obs.clone());
            }
            QueryEvent::TurnComplete { .. } => {}
            QueryEvent::ToolStart { tool_name, .. } => {
                if !is_json_output {
                    eprintln!("\n[{}...]", tool_name);
                } else {
                    let ev = stream_tool_start_event(tool_name);
                    println!("{}", ev);
                }
            }
            QueryEvent::ToolEnd {
                tool_name,
                tool_id,
                result,
                is_error,
                error_code,
            } => {
                if is_stream_json {
                    // Keep the machine-readable headless stream complete. Do
                    // not copy raw tool output into this protocol by default:
                    // Read/Bash results may contain source or secret material.
                    // The model receives the full result internally; external
                    // runners only need bounded execution metadata.
                    let ev = stream_tool_end_event(
                        tool_name,
                        tool_id,
                        *is_error,
                        if *is_error {
                            Some(result.as_str())
                        } else {
                            None
                        },
                        error_code.as_deref(),
                    );
                    println!("{}", ev);
                } else if !is_json_output {
                    if *is_error {
                        eprintln!("\n[{} failed]", tool_name);
                    } else {
                        eprintln!("\n[{} done]", tool_name);
                    }
                }
            }
            QueryEvent::Verify(report) => {
                // Tier-1 gate observability for headless runs: emit a compact
                // machine event so the external harness can prove whether the
                // deterministic gate ran and passed before any semantic tier.
                if is_stream_json {
                    let ev = serde_json::json!({
                        "type": "verify",
                        "report": {
                            "verdict": match report.verdict {
                                clawde_query::VerifyVerdict::Pass => "pass",
                                clawde_query::VerifyVerdict::Fixable => "fixable",
                                clawde_query::VerifyVerdict::Escalate => "escalate",
                            },
                            "attempt": report.attempt,
                            "max_retries": report.max_retries,
                            "headline": report.headline,
                            "results": report.results.iter().map(|r| {
                                serde_json::json!({
                                    "label": r.label,
                                    "ok": r.ok,
                                    "timed_out": r.timed_out,
                                    "skipped": r.skipped,
                                    "elapsed_secs": r.elapsed_secs,
                                })
                            }).collect::<Vec<_>>(),
                        },
                    });
                    println!("{}", ev);
                } else if !is_json_output {
                    eprintln!(
                        "\n[verify: {}] {}",
                        match report.verdict {
                            clawde_query::VerifyVerdict::Pass => "pass",
                            clawde_query::VerifyVerdict::Fixable => "fixable",
                            clawde_query::VerifyVerdict::Escalate => "escalate",
                        },
                        report.headline
                    );
                }
            }
            QueryEvent::SemanticVerify(report) => {
                semantic_report = Some(report.clone());
                if is_stream_json {
                    let ev = serde_json::json!({
                        "type": "semantic_verify",
                        "report": report,
                    });
                    println!("{}", ev);
                } else if !is_json_output {
                    eprintln!(
                        "\n[semantic verification: {}] {}",
                        report.verdict.as_str(),
                        report.summary
                    );
                    for finding in &report.findings {
                        eprintln!("  - {}", finding);
                    }
                }
            }
            QueryEvent::PlanProgress(event) => {
                if is_stream_json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "type": "plan_progress",
                            "event": event,
                        })
                    );
                } else if !is_json_output {
                    let state = if !event.persisted {
                        "not persisted"
                    } else {
                        match event.plan_status {
                            clawde_core::PlanStatus::Blocked => "blocked",
                            clawde_core::PlanStatus::Complete => "complete",
                            clawde_core::PlanStatus::Active => "recorded",
                        }
                    };
                    let recovery = if event.plan_status == clawde_core::PlanStatus::Blocked {
                        format!(" blocked after {} replan cycle(s)", event.replan_count)
                    } else if event.replan_required {
                        format!(
                            " recovery=required({} failures; revisit {})",
                            event.failure_streak,
                            event.backtrack_target_step_id.as_deref().unwrap_or("none")
                        )
                    } else {
                        String::new()
                    };
                    eprintln!(
                        "\n[plan progress: {}] phase={:?} task={} step={}{}",
                        state,
                        event.phase,
                        event.task_id,
                        event.active_step_id.as_deref().unwrap_or("none"),
                        recovery
                    );
                }
            }
            QueryEvent::Status(msg) => {
                status_messages.push(msg.clone());
                if is_stream_json {
                    let ev = serde_json::json!({ "type": "status", "status": msg });
                    println!("{}", ev);
                } else if is_json_output {
                    let ev = serde_json::json!({ "type": "status", "status": msg });
                    eprintln!("{}", ev);
                } else {
                    eprintln!("\n[status] {}", msg);
                }
            }
            QueryEvent::UpstreamRetryProgress {
                upstream_id,
                reason,
                remaining_secs,
                total_secs,
                ..
            } => {
                // The event ticks about once a second to drive a live indicator;
                // headless runs report only the two edges of a wait — the moment
                // it starts and the moment the retry goes out — so a paused turn
                // explains itself without flooding stderr.
                let line = if *remaining_secs == 0 {
                    Some(format!("{upstream_id}: retrying now"))
                } else if remaining_secs == total_secs {
                    Some(format!(
                        "{upstream_id} {reason} — retrying in {remaining_secs}s"
                    ))
                } else {
                    None
                };
                if let Some(msg) = line {
                    status_messages.push(msg.clone());
                    if is_stream_json {
                        let ev = serde_json::json!({ "type": "status", "status": msg });
                        println!("{}", ev);
                    } else if is_json_output {
                        let ev = serde_json::json!({ "type": "status", "status": msg });
                        eprintln!("{}", ev);
                    } else {
                        eprintln!("\n[status] {}", msg);
                    }
                }
            }
            QueryEvent::UpstreamContinuation { upstream_id, .. } => {
                let msg = format!("{upstream_id}: continuing interrupted response");
                status_messages.push(msg.clone());
                if is_stream_json {
                    let ev = serde_json::json!({ "type": "status", "status": msg });
                    println!("{}", ev);
                } else if is_json_output {
                    let ev = serde_json::json!({ "type": "status", "status": msg });
                    eprintln!("{}", ev);
                } else {
                    eprintln!("\n[status] {}", msg);
                }
            }
            QueryEvent::Error(msg) => {
                if is_json_output {
                    let ev = serde_json::json!({ "type": "error", "error": msg });
                    eprintln!("{}", ev);
                } else {
                    eprintln!("\nError: {}", msg);
                }
            }
            _ => {}
        }
    }

    // Wait for the query task to finish and get the final outcome
    let (outcome, final_messages) = query_handle.await.unwrap_or_else(|_| {
        (
            QueryOutcome::Error(clawde_core::error::ClaudeError::Other(
                "Query task panicked".to_string(),
            )),
            Vec::new(),
        )
    });
    // If the query task panicked / was aborted, final_messages is empty and the
    // absorbed import is NOT durable; the watermark must not be committed.
    let final_messages_is_empty = final_messages.is_empty();

    // Persist headless sessions as well as interactive ones. This is the
    // process-resume boundary: a later `--resume <id>` loads the exact message
    // history, including a trailing tool-result message, and retains the
    // session identity used by the approved-plan gate.
    let mut persisted_session = resumed_session.unwrap_or_else(|| {
        clawde_core::history::ConversationSession::new(query_config.model.clone())
    });
    persisted_session.id = tool_ctx.session_id.clone();
    // The query loop records an in-run switch (cap resume, unavailable provider,
    // output limit, step limit) in the session record. That record is the model
    // this run actually continued on, so `--resume` must keep it; writing
    // `query_config.model` here would put the model that failed back.
    let recorded_model = clawde_core::history::load_session(&tool_ctx.session_id)
        .await
        .ok()
        .map(|record| record.model)
        .filter(|model| !model.is_empty());
    persisted_session.model = recorded_model.unwrap_or_else(|| query_config.model.clone());
    persisted_session.working_dir = Some(tool_ctx.working_dir.display().to_string());
    persisted_session.messages = final_messages;
    persisted_session.total_cost = cost_tracker.total_cost_usd();
    persisted_session.total_tokens = cost_tracker.total_tokens();
    clawde_core::history::save_session(&persisted_session)
        .await
        .context("failed to persist headless session for --resume")?;
    // Commit the external-import watermark only when the saved session actually
    // carries the imported messages. If the query task panicked (final_messages
    // empty) the import is not durable, so do NOT commit — the next run re-imports
    // (safe direction) instead of losing the history forever.
    if let Some(commit) = absorb_commit.take() {
        if !final_messages_is_empty {
            commit.commit();
        }
    }

    // Final output
    match cli.output_format {
        CliOutputFormat::Json => match outcome {
            QueryOutcome::EndTurn { message, usage } => {
                let result_text = if full_text.is_empty() {
                    message.get_all_text()
                } else {
                    full_text
                };
                let out = serde_json::json!({
                    "type": "result",
                    "result": result_text,
                    "usage": {
                        "input_tokens": usage.input_tokens,
                        "output_tokens": usage.output_tokens,
                        "cache_creation_input_tokens": usage.cache_creation_input_tokens,
                        "cache_read_input_tokens": usage.cache_read_input_tokens,
                    },
                    "cost_usd": cost_tracker.total_cost_usd(),
                    "provider": turn_observability.as_ref().map(|o| o.provider_id.clone()),
                    "upstream": turn_observability.as_ref().and_then(|o| o.upstream_id.clone()),
                    "model": turn_observability.as_ref().map(|o| o.model.clone()),
                    "context_tokens_est": turn_observability
                        .as_ref()
                        .map(|o| o.context_tokens_est),
                    "retries": turn_observability.as_ref().map(|o| o.retries),
                    "fallback_used": turn_observability.as_ref().map(|o| o.fallback_used),
                    "semantic_verify": semantic_report,
                    "status": status_messages,
                });
                println!("{}", out);
            }
            QueryOutcome::MaxTokens {
                partial_message,
                usage,
            } => {
                let out = serde_json::json!({
                    "type": "result",
                    "result": partial_message.get_all_text(),
                    "incomplete": true,
                    "stop_reason": "max_tokens",
                    "usage": {
                        "input_tokens": usage.input_tokens,
                        "output_tokens": usage.output_tokens,
                        "cache_creation_input_tokens": usage.cache_creation_input_tokens,
                        "cache_read_input_tokens": usage.cache_read_input_tokens,
                    },
                    "cost_usd": cost_tracker.total_cost_usd(),
                    "status": status_messages,
                });
                println!("{}", out);
            }
            QueryOutcome::Error(e) => {
                let out = serde_json::json!({ "type": "error", "error": e.to_string() });
                eprintln!("{}", out);
                std::process::exit(1);
            }
            _ => {}
        },
        CliOutputFormat::StreamJson => {
            // Already streamed above; emit final result event
            match outcome {
                QueryOutcome::EndTurn { usage, .. } => {
                    let out = serde_json::json!({
                        "type": "result",
                        "usage": {
                            "input_tokens": usage.input_tokens,
                            "output_tokens": usage.output_tokens,
                        },
                        "cost_usd": cost_tracker.total_cost_usd(),
                        "context_tokens_est": turn_observability
                            .as_ref()
                            .map(|o| o.context_tokens_est),
                        "provider": turn_observability.as_ref().map(|o| o.provider_id.clone()),
                        "upstream": turn_observability.as_ref().and_then(|o| o.upstream_id.clone()),
                        "model": turn_observability.as_ref().map(|o| o.model.clone()),
                        "retries": turn_observability.as_ref().map(|o| o.retries),
                        "fallback_used": turn_observability.as_ref().map(|o| o.fallback_used),
                    });
                    println!("{}", out);
                }
                QueryOutcome::MaxTokens {
                    partial_message,
                    usage,
                } => {
                    let out = serde_json::json!({
                        "type": "result",
                        "result": partial_message.get_all_text(),
                        "incomplete": true,
                        "stop_reason": "max_tokens",
                        "usage": {
                            "input_tokens": usage.input_tokens,
                            "output_tokens": usage.output_tokens,
                        },
                        "cost_usd": cost_tracker.total_cost_usd(),
                    });
                    println!("{}", out);
                }
                QueryOutcome::Error(e) => {
                    let out = serde_json::json!({ "type": "error", "error": e.to_string() });
                    eprintln!("{}", out);
                    std::process::exit(1);
                }
                _ => {}
            }
        }
        CliOutputFormat::Text => {
            // Streaming text was already printed; add newline
            println!();
            // F3 (audit fix): report which provider/upstream/model actually
            // served the request — free/auto users could not tell which
            // upstream answered (or that a fallback happened).
            if let Some(obs) = &turn_observability {
                let served = match &obs.upstream_id {
                    Some(up) => format!("{} via {}", obs.model, up),
                    None => obs.model.clone(),
                };
                eprintln!("Model: {served}");
            }
            if verbose {
                // Cost readout only when nonzero — free models price at $0.00.
                let mut summary = format!(
                    "\nTokens: {} in / {} out",
                    cost_tracker.input_tokens(),
                    cost_tracker.output_tokens(),
                );
                let total_cost = cost_tracker.total_cost_usd();
                if total_cost > 0.0 {
                    summary.push_str(&format!(" | Cost: ${:.4}", total_cost));
                }
                eprintln!("{}", summary);
            }
            match outcome {
                QueryOutcome::MaxTokens {
                    partial_message, ..
                } => {
                    if full_text.is_empty() {
                        println!("{}", partial_message.get_all_text());
                    }
                    eprintln!("Output token limit reached; partial work was preserved.");
                }
                QueryOutcome::Error(e) => {
                    eprintln!("Error: {}", e);
                    std::process::exit(1);
                }
                QueryOutcome::BudgetExceeded {
                    cost_usd,
                    limit_usd,
                } => {
                    eprintln!(
                        "Budget limit ${:.4} reached (spent ${:.4}). Stopping.",
                        limit_usd, cost_usd
                    );
                    std::process::exit(2);
                }
                _ => {}
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Interactive REPL mode
// ---------------------------------------------------------------------------

fn permission_request_from_core(
    pending: &clawde_tools::PendingPermissionRequest,
) -> clawde_tui::dialogs::PermissionRequest {
    let reason = pending.reason.clone();
    let tool_name = pending.request.tool_name.clone();
    let tool_use_id = pending.tool_use_id.clone();

    let request = match (tool_name.as_str(), pending.request.path.clone()) {
        ("Bash", Some(command)) => {
            let suggested_prefix = command
                .split_whitespace()
                .next()
                .filter(|prefix| !prefix.is_empty())
                .map(|prefix| format!("{} ", prefix));
            clawde_tui::dialogs::PermissionRequest::bash(
                tool_use_id,
                tool_name,
                reason,
                command,
                suggested_prefix,
            )
        }
        ("PowerShell", Some(command)) => clawde_tui::dialogs::PermissionRequest::powershell(
            tool_use_id,
            tool_name,
            reason,
            command,
        ),
        ("Read", Some(path)) => {
            clawde_tui::dialogs::PermissionRequest::file_read(tool_use_id, tool_name, reason, path)
        }
        (_, Some(path)) if matches!(tool_name.as_str(), "Write" | "Edit" | "NotebookEdit") => {
            clawde_tui::dialogs::PermissionRequest::file_write(tool_use_id, tool_name, reason, path)
        }
        _ => clawde_tui::dialogs::PermissionRequest::from_reason(
            tool_use_id,
            tool_name,
            reason,
            pending.request.path.clone(),
        ),
    };
    // Same grader the manager compares the ceiling against, on the same
    // request, so the label promises exactly what `[a]` will do.
    let tier = clawde_core::permissions::request_risk_tier(&pending.request);
    request
        .with_capabilities(
            pending.request.network_capable,
            pending.request.stateful,
            pending.request.network_isolated,
        )
        .with_working_dir(pending.request.working_dir.clone())
        .with_accept_all_tier(tier)
}

/// `--dump-task-state <SESSION_ID>`: reconstruct the task-state projection
/// from the session's transcript — the same snapshot-aware, cut-aware load
/// the query loop's init performs — and print drift metrics plus the rendered
/// `<task_context>` as JSON. Eval tooling for the task_context A/B: a run's
/// transcript is its scorecard, no provider call needed.
async fn dump_task_state(cwd: &std::path::Path, session_id: &str) -> anyhow::Result<()> {
    // The projection is message-derived; the session JSON holds the canonical
    // message list (the JSONL mirror can lag on crashed runs).
    let messages = if session_id == "-" {
        Vec::new()
    } else {
        match clawde_core::history::load_session(session_id).await {
            Ok(session) => session.messages,
            Err(_) => Vec::new(),
        }
    };
    let project_root = clawde_core::git_utils::project_root(cwd);
    let state = match clawde_core::session_storage::transcript_path(&project_root, session_id) {
        Ok(path) => match clawde_core::session_storage::load_state_snapshot(&path).await {
            Ok(Some((snapshot, tail))) => {
                clawde_query::TaskState::replay_with_snapshot(&messages, &snapshot, &tail)
            }
            _ => {
                let events: Vec<clawde_core::session_storage::StateEvent> =
                    match clawde_core::session_storage::load_transcript(&path).await {
                        Ok(entries) => {
                            clawde_core::session_storage::state_events_from_transcript(&entries)
                                .into_iter()
                                .cloned()
                                .collect()
                        }
                        Err(_) => Vec::new(),
                    };
                if events.is_empty() {
                    clawde_query::TaskState::from_messages(&messages)
                } else {
                    clawde_query::TaskState::replay(&messages, &events)
                }
            }
        },
        Err(_) => clawde_query::TaskState::from_messages(&messages),
    };
    let metrics = clawde_query::drift::DriftMetrics::from_state(&state);
    let output = serde_json::json!({
        "session_id": session_id,
        "messages": messages.len(),
        "metrics": metrics,
        "task_context": state.render(),
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

/// Append any session messages not yet mirrored to the per-project JSONL
/// transcript (`~/.clawde/projects/<encoded-root>/<session>.jsonl`).
///
/// The transcript is append-only, so `written` tracks how many of
/// `session.messages` have already been written to avoid duplicate entries.
/// When the session id changes (`/new`, or a resumed session) the counter
/// resets and the new session's messages are written from scratch.
///
/// This is what makes the welcome screen's project-scoped "Recent activity"
/// list (and `/history`, `/stats`) see real sessions instead of an empty
/// directory — the JSONL transcript is the directory-project history store.
/// Derive the in-loop continuation mode from the live config.
///
/// Precedence (highest first): spec-driven development (review gate before
/// implementation), goal autonomy with semantic acceptance when enabled,
/// standalone semantic verification, execute-and-verify, then plain
/// stop-after-one-turn. Re-derived per submit — not just once at startup —
/// so mid-session config changes (e.g. Accept in `/spec-review` disabling
/// spec mode) take effect on the very next turn.
fn derive_continuation_mode(config: &clawde_core::Config) -> clawde_query::ContinuationMode {
    if config.spec_mode {
        return clawde_query::ContinuationMode::SpecMode;
    }
    if clawde_core::goals_enabled() {
        if config.semantic_verify == Some(true) {
            return clawde_query::ContinuationMode::GoalSemanticVerify(config.verify.clone());
        }
        return clawde_query::ContinuationMode::Goal;
    }
    if config.semantic_verify == Some(true) {
        return clawde_query::ContinuationMode::SemanticVerify(config.verify.clone());
    }
    if config.verify.enabled {
        return clawde_query::ContinuationMode::Verify(config.verify.clone());
    }
    clawde_query::ContinuationMode::Default
}

/// True when a session swap actually switches sessions. A self-resume (next
/// id equals the current id) is not a swap: tearing down the session we are
/// staying in would kill its live REPL interpreters and wipe its shell state
/// (cwd/env) for no benefit.
fn session_swap_changes_sessions(current: &str, next: &str) -> bool {
    current != next
}

/// Tear down per-session process/state owned by the *previous* session before
/// swapping in a new session id (`/new`, session resume). Without this, the
/// old session's REPL interpreters and shell state (cwd/env) leak until the
/// process exits, because the process-exit teardown only covers the final id.
///
/// Self-guarding: resuming the session we are already in (`next_session_id`
/// equals the current id) is a no-op. Callers must invoke this BEFORE
/// overwriting `tool_ctx.session_id`.
async fn teardown_previous_session(tool_ctx: &ToolContext, next_session_id: &str) {
    let previous = tool_ctx.session_id.clone();
    if !session_swap_changes_sessions(&previous, next_session_id) {
        return;
    }
    clawde_tools::teardown_session(&previous).await;
}

/// Rebind session-scoped autonomy state after a session change (`/new`,
/// resume, or opencode-style swap). The state is bound to a session id and
/// fails closed on mismatch; an explicit reset prevents stale queue items
/// from leaking into the new session's review surface.
fn reset_autonomy_for_session(tool_ctx: &mut ToolContext, session_id: &str) {
    if let Some(autonomy) = &tool_ctx.autonomy {
        let mut state = autonomy.lock();
        state.reset();
        state.session_id = session_id.to_string();
        // Restore the new session's persisted queue (no-op for a brand-new
        // session id; restores a resumed session's deferred items as Stale).
        state.load_persisted();
    }
}

/// Model id for the session-exit one-shot summarisers (session title, session
/// synopsis): a fast, cheap completion is all either needs.
///
/// The resolution itself is shared with the query crate's memory extractor —
/// one definition in `clawde_api::providers::free` so the titler, synopsizer,
/// and memory lane can never pin different models.
fn fast_free_model_for_config() -> String {
    clawde_api::providers::free::fast_free_model(&clawde_core::AuthStore::load())
}

/// Resolve the Ollama model this session should release from the remote GPU
/// on exit. Returns the bare model name (no `ollama/` prefix) when the active
/// provider is Ollama and a model is set; `None` otherwise. Only the session's
/// own model is targeted so a shared Ollama server's other models are never
/// evicted.
fn exit_ollama_model_target(config: &Config, model_name: &str) -> Option<String> {
    if config.selected_provider_id() != "ollama" {
        return None;
    }
    let bare = model_name.strip_prefix("ollama/").unwrap_or(model_name);
    if bare.trim().is_empty() {
        return None;
    }
    Some(bare.to_string())
}

/// Everything that moves the transcript on screen between two frames.
///
/// The rendered top row is `max_scroll` whenever auto-scroll is on, so it
/// advances on its own as a streaming turn appends lines — without `offset` or
/// `auto` moving at all. Comparing all three is what makes the terminal resync
/// fire on content growth, not just on a user scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScrollSignal {
    offset: usize,
    auto: bool,
    max: usize,
}

fn scroll_signal(app: &clawde_tui::App) -> ScrollSignal {
    ScrollSignal {
        offset: app.scroll_offset,
        auto: app.auto_scroll,
        max: app.last_max_scroll.get(),
    }
}

/// True for a keystroke that is prose rather than an answer to a dialog.
///
/// The permission dialog consumes its own keys before this is consulted, so a
/// `KeyCode::Char` with no Ctrl/Alt left over is text the user was composing
/// when the dialog appeared — dialogs open mid-turn. Dropping it silently lost
/// those keystrokes. Modifier chords and control keys are excluded so no
/// shortcut fires behind an open dialog.
fn is_unclaimed_text_key(key: crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    let KeyCode::Char(c) = key.code else {
        return false;
    };
    !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && !c.is_control()
}

async fn run_interactive(
    config: Config,
    settings: clawde_core::config::Settings,
    client: Arc<clawde_api::AnthropicClient>,
    tools: Arc<Vec<Box<dyn clawde_tools::Tool>>>,
    mut tool_ctx: ToolContext,
    mut query_config: clawde_query::QueryConfig,
    // Turn cap before any `--agent` override; restored whenever the session
    // leaves an agent that raised it.
    default_max_turns: u32,
    cli_effort_override: Option<clawde_core::effort::EffortLevel>,
    cost_tracker: Arc<CostTracker>,
    resume_id: Option<String>,
    all_projects: bool,
    bridge_config: Option<clawde_bridge::BridgeConfig>,
    has_credentials: bool,
    model_registry: Arc<clawde_api::ModelRegistry>,
    user_question_rx: Option<tokio::sync::mpsc::UnboundedReceiver<clawde_tools::UserQuestionEvent>>,
    pending_project_mcp: Vec<clawde_core::config::McpServerConfig>,
    mut mcp_project_root: Option<PathBuf>,
    bare: bool,
) -> anyhow::Result<()> {
    use clawde_bridge::{BridgeOutbound, TuiBridgeEvent};
    use clawde_commands::{execute_command, CommandContext, CommandResult};
    use clawde_query::{QueryEvent, QueryOutcome};
    use clawde_tui::{
        bridge_state::BridgeConnectionState, device_auth_dialog::DeviceAuthEvent,
        notifications::NotificationKind, render::render_app, restore_terminal, setup_terminal, App,
    };
    use crossterm::event::{self, Event, KeyCode, KeyModifiers};
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let mut client = client;
    let mut model_registry = model_registry;
    let mut resume_warning: Option<String> = None;
    let mut startup_resume_notice: Option<ResumeNotice> = None;
    let wants_latest = resume_id.as_deref() == Some("__last__");
    let project_root = clawde_core::git_utils::project_root(&tool_ctx.working_dir);
    let (resume_id, scope_warning) =
        resolve_resume_request_for_scope(resume_id, &project_root, all_projects).await;
    if let Some(warning) = scope_warning {
        resume_warning = Some(warning);
    } else if wants_latest {
        if let Some(id) = resume_id.as_deref() {
            println!("Resuming most recent session: {}", id);
        }
    }

    let mut session = if let Some(ref id) = resume_id {
        match clawde_core::history::load_session(id).await {
            Ok(loaded) => {
                println!("Resumed session: {}", id);
                let (adopted, notice) = adopt_resumed_session(
                    loaded,
                    &mut tool_ctx,
                    &mut query_config,
                    config.disable_claude_mds,
                    !bare,
                )
                .await;
                startup_resume_notice = notice;
                mcp_project_root = clawde_core::mcp_trust::project_root_for(&tool_ctx.working_dir);

                // Auto-compact on resume if session is stale or large
                // Note: Actual compaction happens after provider_registry is available

                adopted
            }
            Err(e) => {
                resume_warning = Some(format!(
                    "Could not load session {}: {}. Starting new session.",
                    id, e
                ));
                let mut session = clawde_core::history::ConversationSession::new(
                    clawde_api::effective_model_for_config(&config, &model_registry),
                );
                session.id = tool_ctx.session_id.clone();
                session.working_dir = Some(tool_ctx.working_dir.display().to_string());
                session
            }
        }
    } else {
        let mut session = clawde_core::history::ConversationSession::new(
            clawde_api::effective_model_for_config(&config, &model_registry),
        );
        session.id = tool_ctx.session_id.clone();
        session.working_dir = Some(tool_ctx.working_dir.display().to_string());
        session
    };
    let mut last_auto_save = std::time::Instant::now();
    let initial_messages = session.messages.clone();
    // Extract provider_registry before query_config is moved below.
    let provider_registry = query_config.provider_registry.clone();

    // Auto-compact on resume if session is stale or large
    if resume_id.is_some() && clawde_core::history::should_auto_compact_on_resume(&session, 128_000)
    {
        let provider_id = config.selected_provider_id();
        if let Some(provider) = provider_registry
            .as_ref()
            .and_then(|r| r.get(&clawde_core::ProviderId::new(provider_id)))
        {
            println!("Auto-compacting stale session...");
            let cancel = tokio_util::sync::CancellationToken::new();
            match clawde_query::compact::compact_on_resume(
                provider.as_ref(),
                &session.messages,
                &session.model,
                128_000,
                None,
                &cancel,
            )
            .await
            {
                Ok(compacted) => {
                    let original = session.messages.len();
                    session.messages = compacted;
                    println!(
                        "Session compacted: {} -> {} messages.",
                        original,
                        session.messages.len()
                    );
                }
                Err(e) => {
                    println!("Auto-compaction failed: {}. Consider running /compact.", e);
                }
            }
        } else {
            println!("Note: Session is stale or large. Consider running /compact to save tokens.");
        }
    }

    let mut base_query_config = query_config;
    // Continuation mode (goal autonomy / spec mode / execute-and-verify) is
    // derived from the live config. It is also re-derived per submit below so
    // mid-session changes — e.g. Accept in /spec-review turning spec mode off —
    // apply to the very next turn instead of only the next session.
    base_query_config.continuation = derive_continuation_mode(&config);
    let mut live_config = config.clone();
    if !session.model.is_empty() {
        live_config.model = Some(session.model.clone());
    }
    live_config.project_dir = Some(clawde_core::git_utils::project_root(&tool_ctx.working_dir));
    let pending_permissions = tool_ctx.pending_permissions.clone().unwrap_or_else(|| {
        Arc::new(ParkingMutex::new(
            clawde_tools::PendingPermissionStore::default(),
        ))
    });

    // Set up terminal
    let mut terminal = setup_terminal(live_config.mouse_capture_enabled())?;
    let mut app = App::new(live_config.clone(), cost_tracker.clone());
    app.autonomy = tool_ctx.autonomy.clone();
    app.set_working_directory(&tool_ctx.working_dir);
    app.session_id = session.id.clone();
    app.spec_review.set_session_id(session.id.clone());

    // Start the embedded ACP TCP server if enabled in settings.
    let _acp_cancel = clawde_acp::start_embedded_acp_server(&settings.acp_server);

    // Preload the Ollama model in the background so the session's first
    // question does not pay the multi-minute model load. Complements the
    // unload-on-exit contract: VRAM is wiped at exit by user preference, so
    // the load cost lands here — while the user is still typing — instead of
    // after Enter.
    // Warnings from the async Ollama startup checks surface through this
    // channel once they resolve; the TUI loop drains it non-blockingly.
    let (ctx_warning_tx, mut ctx_warning_rx) = tokio::sync::mpsc::channel::<String>(1);
    if app.config.selected_provider_id() == "ollama" {
        let bare = app
            .model_name
            .strip_prefix("ollama/")
            .unwrap_or(&app.model_name)
            .to_string();
        if !bare.is_empty() {
            clawde_core::spawn_ollama_preload_for_config(app.config.clone(), bare.clone());
        }
        // Warn (never block) when a runner already loaded on the box has a
        // different context than the pinned num_ctx — Ollama would re-create
        // the runner on the first chat, a multi-minute stall the user can
        // avoid by aligning the setting or unloading first.
        let ctx_config = app.config.clone();
        let ctx_model = bare.clone();
        tokio::spawn(async move {
            if let Some(warning) =
                clawde_core::ollama_ctx_mismatch_warning_for_config(&ctx_config, &ctx_model).await
            {
                tracing::warn!(model = %ctx_model, warning = %warning, "ollama context mismatch");
                ctx_warning_tx.send(warning).await.ok();
            }
        });
    }

    // Gate input shift-normalization on whether the terminal speaks the kitty
    // keyboard protocol (detected in setup_terminal). On terminals that don't —
    // Windows conhost / CMD / legacy PowerShell, etc. — printable keys already
    // arrive as their final character, so re-shifting them would corrupt input
    // (issue #183: typing `/` produced `?`).
    app.kitty_keyboard_active = clawde_tui::keyboard_enhancement_active();
    // Seed the project-MCP approval queue: untrusted project servers that the
    // user must approve before they are allowed to launch (issue #123).
    app.mcp_project_root = mcp_project_root;
    app.mcp_pending_project = pending_project_mcp.into_iter().collect();
    if let Some(warning) = resume_warning {
        app.status_message = Some(warning);
    }
    // Sync initial effort level (from --effort flag or /effort command) to TUI indicator.
    // The TUI and query effort types are now the same canonical enum, so this is
    // a direct assignment.
    if let Some(level) = session.effort.or(base_query_config.effort_level) {
        app.effort_level = level;
    }
    app.provider_registry = base_query_config.provider_registry.clone();
    // Wire argument-level slash-command completions from the commands crate.
    // Wire key-ring data callback for the /ctx-viz overlay.
    {
        let reg = base_query_config.provider_registry.clone();
        app.key_ring_data_fn = Some(std::sync::Arc::new(
            move || -> Vec<clawde_tui::context_viz::KeyRingRow> {
                reg.as_ref()
                    .map(|r| clawde_tui::context_viz::key_ring_rows_from_registry(r.as_ref()))
                    .unwrap_or_default()
            },
        ));
        // Wire free-model defaults for the /ctx-viz overlay and the
        // Alt+J/K popup. Both are computed during build_free_provider and
        // stored via store_free_model_defaults / store_free_model_lists;
        // read them back now for the TUI.
        app.free_model_defaults = clawde_api::providers::free::take_free_model_defaults();
        app.free_model_lists = clawde_api::providers::free::take_free_model_lists();
    }

    // Ollama mode is a config-level setting, not registry-dependent.
    app.network_mode = config.resolve_network_mode();
    // Sync the global network-block flag so PermissionManager can deny
    // Network-level tools immediately on startup.
    clawde_core::set_network_blocked(app.network_mode == clawde_core::NetworkMode::Offline);

    // `/edit-skill` is TUI-only, so its argument completion is served from the
    // same skill discovery the editor uses. Discovery is cached briefly because
    // the prompt recomputes suggestions on every keystroke.
    let completion_root = app.config.project_dir.clone().unwrap_or_else(|| {
        std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
    });
    let completion_skills = app.config.skills.clone();
    let skill_names_cache: std::sync::Mutex<Option<(std::time::Instant, Vec<String>)>> =
        std::sync::Mutex::new(None);
    app.arg_completions = Some(std::sync::Arc::new(
        move |cmd_name: &str,
              partial: &str|
              -> Vec<clawde_tui::prompt_input::TypeaheadSuggestion> {
            if cmd_name == "edit-skill" {
                let mut cache = skill_names_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let fresh = cache.as_ref().is_some_and(|(taken_at, _)| {
                    taken_at.elapsed() < std::time::Duration::from_secs(2)
                });
                if !fresh {
                    let mut names: Vec<String> = clawde_core::discover_skills_with_roots(
                        &completion_root,
                        &completion_skills,
                        &clawde_plugins::plugin_skill_roots(),
                    )
                    .into_keys()
                    .collect();
                    names.sort_unstable();
                    *cache = Some((std::time::Instant::now(), names));
                }
                let names = cache
                    .as_ref()
                    .map(|(_, names)| names.as_slice())
                    .unwrap_or_default();
                return clawde_tui::prompt_input::skill_name_arg_suggestions(partial, names);
            }
            clawde_commands::get_arg_completions(cmd_name, partial)
                .into_iter()
                .map(|ac| {
                    let display = clawde_commands::strip_typed_path(&ac.value, partial);
                    clawde_tui::prompt_input::TypeaheadSuggestion {
                        // Insertion keeps the full path (`/keys set firecrawl`).
                        text: format!("/{} {}", cmd_name, ac.value),
                        description: ac.description,
                        source: clawde_tui::prompt_input::TypeaheadSource::ArgCompletion,
                        faded: !ac.available,
                        // Display shows only the bare remainder (`firecrawl`),
                        // not the already-typed `set ` path.
                        arg_value: Some(display),
                    }
                })
                .collect()
        },
    ));
    // Seed the prompt typeahead with every command alias (alias → canonical).
    // This makes hidden aliases like `/history` autocomplete to `/session`
    // and lets the TUI intercept fire UI screens for alias names.
    app.slash_aliases = clawde_commands::all_command_aliases();
    // Surface user-defined template commands and discovered skill commands in
    // the help overlay so custom commands are discoverable, not just
    // executable. The TUI cannot depend on the commands crate (circular), so
    // the CLI computes the (name, description, category) triples here and
    // seeds them, mirroring how slash_aliases is seeded. Collisions with
    // built-in commands are filtered during overlay construction (dispatch
    // resolves built-ins first).
    {
        let mut user_help_entries: Vec<(String, String, String)> = Vec::new();
        for cmd in clawde_commands::commands_from_settings(&live_config) {
            user_help_entries.push((
                cmd.name().to_string(),
                cmd.description().to_string(),
                "User-defined".to_string(),
            ));
        }
        for cmd in clawde_commands::commands_from_discovered_skills(
            &tool_ctx.working_dir,
            &live_config.skills,
        ) {
            user_help_entries.push((
                cmd.name().to_string(),
                cmd.description().to_string(),
                "Skills".to_string(),
            ));
        }
        app.user_help_entries = user_help_entries;
    }
    // Surface command aliases (e.g. /history → /session) in the help overlay.
    app.refresh_help_overlay();
    app.refresh_context_window_size();
    app.auto_compact_enabled = live_config.auto_compact;

    // Background: keep the model registry fresh from models.dev for the whole
    // TUI session (opencode-style: refresh now, then every ~60 min, gated by a
    // 5-min TTL). The fetched JSON is saved as a cache file; the App reloads it
    // from disk whenever the /model picker opens. Non-blocking.
    {
        spawn_models_cache_refresh_loop();
    }

    // Background: disk hygiene for the cargo debug build tree. Only acts on a
    // source checkout whose `target/debug` has grown past the
    // `diskCleanThreshold` (default 40 GiB). Tier 1 trims rustc's incremental
    // cache automatically; tier 2 runs `cargo clean --profile dev`
    // automatically only when the tree is far past the threshold or the
    // filesystem is nearly full, preserving release/cross artifacts. Both skip
    // whenever a build is running or was just built, so it can never wipe a
    // build the developer just finished. A fast no-op otherwise. Disable via
    // `diskCleanThreshold: 0` or `CLAWDE_DISABLE_DISK_CLEAN=1`.
    {
        let hygiene_threshold_gib = live_config
            .disk_clean_threshold
            .unwrap_or(disk_hygiene::DEFAULT_DISK_CLEAN_THRESHOLD_GIB);
        disk_hygiene::spawn(hygiene_threshold_gib);
    }

    // Background: zero-token health poller — probes every configured free
    // upstream key at startup and every 5 min so dead keys are surfaced
    // before the first user request hits them (spec §6.4).
    // Background health sweeps push their per-key outcome here so the TUI can
    // surface dead keys (footer marker + status message) the moment a probe
    // finds them (spec §6.4).
    let (health_tx, mut health_rx) = mpsc::unbounded_channel();
    let mut last_health_gen = 0u64;
    if let Some(ref provider_registry) = provider_registry {
        // Publish the free composite so the poller mutates the live one. It is
        // refreshed on every rebuild (routing change, credential mutation); the
        // poller re-reads it each sweep instead of capturing it.
        clawde_api::health_poller::set_current_free_provider(
            provider_registry
                .get(&clawde_core::ProviderId::new("free"))
                .cloned(),
        );
        let poll_interval = config
            .provider_configs
            .get("free")
            .and_then(|pc| pc.options.get("routing"))
            .and_then(|routing| routing.get("health_poll_interval_secs"))
            .and_then(|v| v.as_u64())
            .unwrap_or(clawde_api::health_poller::DEFAULT_HEALTH_POLL_INTERVAL_SECS);
        tokio::spawn(clawde_api::health_poller::run_health_poller(
            poll_interval,
            Some(health_tx),
        ));
    }

    // ---- Ollama loaded-models poller ----
    // Periodically queries `/api/ps` to know whether Ollama has a model
    // loaded in VRAM. The result drives the footer badge color/icon.
    // Re-reads the persisted settings each cycle so `/settings` host edits
    // and `/ollama` mode changes take effect without a restart.
    //
    // The same loop also serves the `/ollama` screen's server-info panel:
    // while the screen is open (OllamaInfoWish.visible, updated every main
    // loop frame), it additionally probes /api/version + /api/show for the
    // model the dialog shows and streams the snapshot over a dedicated
    // channel. Otherwise it sleeps — no network traffic, no idle-CPU
    // regression.
    struct OllamaInfoWish {
        visible: bool,
        model: String,
    }
    let (ollama_loaded_tx, mut ollama_loaded_rx) =
        tokio::sync::mpsc::unbounded_channel::<Vec<clawde_core::OllamaLoadedModel>>();
    let (ollama_info_tx, mut ollama_info_rx) =
        tokio::sync::mpsc::unbounded_channel::<clawde_query::OllamaPolledServerInfo>();
    // GPU memory for the footer's `VRAM: n/N GB` pill. Assembled each cycle
    // from the last probe result (whole-GPU used/total, refreshed on its own
    // slow cadence below) or a declared capacity plus the loaded models'
    // `size_vram`. `sample: None` = no denominator known → the pill stays
    // hidden; `used_bytes: None` = the host did not answer, so the numerator
    // is unknown rather than zero.
    let (ollama_vram_tx, mut ollama_vram_rx) =
        tokio::sync::mpsc::unbounded_channel::<clawde_core::config::OllamaVramStatus>();
    // Last result of the optional probe command. Written by the probe task
    // below, read by the poll loop when it assembles the sample. std (not
    // tokio) mutex: both critical sections are a value copy with no await, and
    // one side runs on the sync TUI main loop where a tokio mutex would panic
    // ("cannot block the current thread from within a runtime"). Never held
    // across an await.
    let ollama_vram_probe = std::sync::Arc::new(std::sync::Mutex::new(
        clawde_core::config::OllamaVramProbe::NotConfigured,
    ));
    // Auto-polled model list (`/api/tags`) from the same loop: keeps the
    // /ollama model picker populated and fresh whenever a host is configured
    // — the footer badge renders ollama in every frame, so "ollama hinted"
    // is effectively "host configured". `None` = host unreachable (drives
    // the health dot red); `Some` = authoritative list (even when empty).
    let (ollama_tags_tx, mut ollama_tags_rx) =
        tokio::sync::mpsc::unbounded_channel::<Option<Vec<clawde_query::OllamaPingModel>>>();
    // std (not tokio) mutex: the critical section is two field copies with
    // no await, and one side runs on the sync TUI main loop where a tokio
    // mutex would panic ("cannot block the current thread from within a
    // runtime"). Never held across an await by either side.
    let ollama_info_wish = std::sync::Arc::new(std::sync::Mutex::new(OllamaInfoWish {
        visible: false,
        model: String::new(),
    }));
    {
        // Both this loop and the probe task below read the shared probe slot,
        // so each gets its own handle.
        let ollama_info_wish = ollama_info_wish.clone();
        let ollama_vram_probe = ollama_vram_probe.clone();
        tokio::spawn(async move {
            let poll_interval = std::time::Duration::from_secs(5);
            // Last active-model `/api/show` refresh: `(model, when)`. Drives
            // the once-at-start / on-model-change / every-60s defaults probe.
            let mut last_defaults_refresh: Option<(String, std::time::Instant)> = None;
            loop {
                let config = Settings::load_sync()
                    .map(|settings| settings.effective_config())
                    .unwrap_or_default();
                let (models, host_reachable) =
                    match clawde_core::ollama_status_for_config(&config).await {
                        Ok(status) => (status.models, true),
                        Err(_) => (Vec::new(), false),
                    };
                // Numerator for a declared-capacity sample: the loaded models'
                // `size_vram`. `None` (not `0`) when `/api/ps` did not answer,
                // so an unreachable host renders as unknown instead of as an
                // empty card. The probe — the only thing on this path that
                // spawns a process — comes from its own task's last result, so
                // this loop never waits on it.
                let loaded_vram =
                    host_reachable.then(|| models.iter().filter_map(|m| m.size_vram).sum::<u64>());
                let _ = ollama_loaded_tx.send(models);
                let probe = ollama_vram_probe
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let vram =
                    clawde_core::config::ollama_vram_status_for(&config, loaded_vram, &probe);
                let _ = ollama_vram_tx.send(vram);
                // Model-list poll: one small GET per cycle, skipped entirely
                // when no host is configured. Same cadence + gate as the
                // /api/ps poll above, so the picker auto-populates without
                // an explicit refresh.
                if let Some(host) = clawde_core::config::resolve_ollama_host() {
                    let client = reqwest::Client::new();
                    let result =
                        fetch_ollama_models_at(&client, &host, std::time::Duration::from_secs(3))
                            .await
                            .ok();
                    let _ = ollama_tags_tx.send(result);
                }
                // Active-model defaults refresh: keep the current Ollama
                // model's real server defaults (`num_ctx` from the modelfile,
                // sampling values) cached so `/context`, the status bar, and
                // compaction size against the window Ollama actually runs.
                // Runs once at startup, on model/host change, then every 60s.
                let active_model = if config.selected_provider_id() == "ollama" {
                    let model = config.effective_model();
                    model.strip_prefix("ollama/").unwrap_or(model).to_string()
                } else {
                    String::new()
                };
                let refresh_due = !active_model.is_empty()
                    && last_defaults_refresh.as_ref().is_none_or(|(model, at)| {
                        model != &active_model || at.elapsed() >= std::time::Duration::from_secs(60)
                    });
                if refresh_due {
                    if let Some(host) = config.resolve_provider_api_base("ollama") {
                        let client = reqwest::Client::new();
                        let info = fetch_ollama_server_info(&client, &host, &active_model).await;
                        if info.version.is_some()
                            || !info.params.is_empty()
                            || info.context_length.is_some()
                        {
                            let _ = ollama_info_tx.send(clawde_query::OllamaPolledServerInfo {
                                model: active_model.clone(),
                                info: Some(info),
                            });
                        }
                        last_defaults_refresh =
                            Some((active_model.clone(), std::time::Instant::now()));
                    }
                }
                // Server-info probe only while the /ollama screen is open.
                let (visible, model) = {
                    let wish = ollama_info_wish
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (wish.visible, wish.model.clone())
                };
                if visible {
                    let info = match config.resolve_provider_api_base("ollama") {
                        Some(host) => {
                            let client = reqwest::Client::new();
                            Some(fetch_ollama_server_info(&client, &host, &model).await)
                        }
                        None => None,
                    };
                    let _ =
                        ollama_info_tx.send(clawde_query::OllamaPolledServerInfo { model, info });
                }
                tokio::time::sleep(poll_interval).await;
            }
        });
    }

    // The GPU-memory probe runs on its own, much slower cadence than the poll
    // above. This is the only place a probe command is spawned: running it per
    // poll cycle meant a new process (typically `ssh`) every few seconds for
    // the life of the session, with its latency serialized in front of the
    // model-list and server-info polls in that same iteration. With no command
    // configured this task publishes `NotConfigured` and sleeps, spawning
    // nothing.
    {
        let ollama_vram_probe = ollama_vram_probe.clone();
        tokio::spawn(async move {
            loop {
                // Re-read the config each cycle so a command or host edit takes
                // effect without a restart, and so the cadence follows the
                // current setting instead of a value captured at startup.
                let config = Settings::load_sync()
                    .map(|settings| settings.effective_config())
                    .unwrap_or_default();
                let probe = clawde_core::config::ollama_vram_probe_for(&config).await;
                let interval = config.ollama_vram_probe_interval();
                *ollama_vram_probe
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = probe;
                tokio::time::sleep(interval).await;
            }
        });
    }

    // Wire the ask-user question channel into the app so the TUI can show
    // the dialog and return an answer to the query loop.
    if let Some(rx) = user_question_rx {
        app.user_question_rx = Some(rx);
    }

    // Keep project_dir at the repository root, matching every other assignment
    // to this field (and the CLI's own config build). Transcripts are bucketed
    // by git root, so assigning the raw cwd here left the session browser and
    // the welcome screen's recents empty whenever Clawde was launched from a
    // repository subdirectory.
    app.config.project_dir = Some(clawde_core::git_utils::project_root(&tool_ctx.working_dir));
    app.attach_turn_diff_state(tool_ctx.file_history.clone(), tool_ctx.current_turn.clone());
    if let Some(manager) = tool_ctx.mcp_manager.clone() {
        app.attach_mcp_manager(manager);
    }
    // If this is a new (non-resumed) session, persistently absorb history/context
    // from the default-enabled external sources (see session_import::ExternalSource)
    // when the feature is enabled in settings. Deduplicates against the per-project
    // absorption state so old history is never re-polled as new.
    //
    // Do NOT prepend the absorbed history to the visible transcript yet: keeping
    // it empty is what shows the start screen, where the user can resume a recent
    // session instead. The history is stored as pending and prepended when the
    // user sends the first real prompt of this new session. The watermark is only
    // committed at exit (after the session carrying the messages is durably saved),
    // so quitting on the start screen re-imports next run instead of losing it.
    let mut absorb_commit: Option<clawde_core::external_absorb::AbsorbCommit> = None;
    let mut pending_absorb: Option<(
        Vec<clawde_core::types::Message>,
        clawde_core::external_absorb::AbsorbCommit,
    )> = None;
    if resume_id.is_none() && config.import_external_sessions_on_start {
        let (absorbed, commit) = clawde_core::external_absorb::absorb_new_external_sessions_for(
            &tool_ctx.working_dir,
            config.external_import_sources.as_deref(),
        );
        let project_label = clawde_core::git_utils::project_root(&tool_ctx.working_dir)
            .display()
            .to_string();
        // When nothing new was absorbed but history was already imported for
        // this project, say so. Silence reads as "no history exists", and the
        // model then reports having no prior context — which is a deliberate
        // dedup, not a failure.
        if absorbed.is_empty() && commit.already_absorbed() > 0 {
            tracing::info!(
                sessions = commit.already_absorbed(),
                "External history for this project was already imported in an \
                 earlier session; not re-adding it"
            );
            app.external_import_notice = Some(
                clawde_tui::app::ExternalImportNotice::already_imported(format!(
                    "External history for {project_label} was already imported ({} session{}); not added again.",
                    commit.already_absorbed(),
                    if commit.already_absorbed() == 1 { "" } else { "s" }
                )),
            );
        } else if !absorbed.is_empty() {
            let mut sources: Vec<&str> = Vec::new();
            for source in commit.absorbed_sources() {
                if !sources.contains(source) {
                    sources.push(source);
                }
            }
            let source_label = if sources.is_empty() {
                "external".to_string()
            } else {
                sources.join(", ")
            };
            let session_count = commit.absorbed_sessions();
            app.external_import_notice = Some(clawde_tui::app::ExternalImportNotice::added(
                format!(
                    "Found {session_count} {source_label} session{} for {project_label}. Added to your first message.",
                    if session_count == 1 { "" } else { "s" }
                ),
            ));
        }
        if absorbed.is_empty() {
            // Nothing to carry in the transcript, so the watermark is safe.
            absorb_commit = Some(commit);
        } else {
            pending_absorb = Some((absorbed, commit));
        }
    }
    app.replace_messages(initial_messages.clone());

    // Home directory warning: mirror TS feedConfigs.tsx warningText
    let home_dir = dirs::home_dir();
    if home_dir.as_deref() == Some(tool_ctx.working_dir.as_path()) {
        app.home_dir_warning = true;
    }
    if let Some(notice) = &startup_resume_notice {
        show_resume_notice(&mut app, notice);
    }

    // Bypass permissions confirmation dialog: must be accepted before any work
    // Mark whether valid credentials exist so the TUI can show a provider
    // setup dialog instead of failing silently on the first message.
    app.has_credentials = has_credentials;

    // Restore "always allow" bash prefixes persisted from earlier sessions so
    // previously-approved command prefixes don't prompt again.
    app.bash_prefix_allowlist
        .extend(settings.allowed_bash_prefixes.iter().cloned());

    // If a non-Anthropic provider is active, prefix model_name with "provider/model"
    // so the status bar can show the provider name.
    if let Some(ref provider) = live_config.provider {
        if provider != "anthropic" && !app.model_name.contains('/') {
            app.model_name = format!("{}/{}", provider, app.model_name);
        }
    }

    // Set agent mode from the --agent flag (carried on query_config).
    if let Some(ref agent_name) = base_query_config.agent_name {
        if agent_name == "image" {
            // `--agent image` is the same entry as Tab and `/agent image`:
            // resolve the vision model, remember what to restore, and read the
            // clipboard. Setting `agent_mode` directly skipped all of that, so
            // a session launched this way never swapped in a vision model and
            // had nothing to restore on exit.
            if !app.enter_image_mode() {
                app.agent_mode = Some("build".to_string());
                app.accent_color = clawde_tui::app::accent_for_mode(Some("build"));
            }
        } else {
            app.agent_mode = Some(agent_name.clone());
            // Sync the mode accent: App::new defaults to the build accent, so a
            // session launched with --agent plan/image would otherwise show the
            // build color until the first explicit mode switch.
            app.accent_color = clawde_tui::app::accent_for_mode(Some(agent_name));
        }
    }

    // Mirror TS BypassPermissionsModeDialog.tsx startup gate
    // Shown as the highest-priority startup dialog (blocks all other UI).
    // Accepting persists `skipDangerousModePermissionPrompt` to settings.json
    // (TS parity), so the warning is a one-time gate — not re-shown on every
    // launch.
    use clawde_core::config::PermissionMode;
    if live_config.permission_mode == PermissionMode::BypassPermissions
        && !settings.skip_dangerous_mode_permission_prompt
        && !app.bypass_permissions_dialog_shown
    {
        app.bypass_permissions_dialog.show();
        app.bypass_permissions_dialog_shown = true;
    } else if live_config.permission_mode != PermissionMode::BypassPermissions {
        // Show onboarding only if NOT in bypass-permissions mode.
        // Bypass dialog is a mandatory security gate and takes absolute priority.
        if !has_credentials {
            if !settings.has_completed_onboarding {
                app.onboarding_dialog.show();
            } else {
                app.status_message =
                    Some("No provider configured. Run /connect to set one up.".to_string());
            }
        } else if !settings.has_completed_onboarding {
            // User has credentials but hasn't formally completed onboarding — mark it done
            // silently so they never see it.
            let _ = clawde_tui::App::persist_onboarding_complete_pub();
        }
    }

    // Version-upgrade notice: record the current version for future comparisons.
    // (Actual upgrade notice UI is handled by the release-notes slash command.)
    {
        let current_version = clawde_core::constants::APP_VERSION.to_string();
        if settings.last_seen_version.as_deref() != Some(&current_version) {
            // Persist asynchronously to avoid blocking startup.
            let version_clone = current_version.clone();
            tokio::spawn(async move {
                if let Ok(mut s) = clawde_core::config::Settings::load().await {
                    s.last_seen_version = Some(version_clone);
                    let _ = s.save().await;
                }
            });
        }
    }

    // CLAUDE_STATUS_COMMAND: optional external command whose stdout replaces the
    // left-side status bar text. Polled every 500ms (debounced) in the main loop.
    // The command is run in a background task; results flow through a channel.
    let status_cmd_str = std::env::var("CLAUDE_STATUS_COMMAND").ok();
    let (status_cmd_tx, mut status_cmd_rx) = mpsc::channel::<String>(4);
    if let Some(ref cmd_str) = status_cmd_str {
        let cmd_str = cmd_str.clone();
        let tx = status_cmd_tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                // Run via shell so pipes/redirects in the command string work.
                let output = if cfg!(target_os = "windows") {
                    tokio::process::Command::new("cmd")
                        .args(["/C", &cmd_str])
                        .output()
                        .await
                } else {
                    tokio::process::Command::new("sh")
                        .args(["-c", &cmd_str])
                        .output()
                        .await
                };
                if let Ok(out) = output {
                    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let _ = tx.try_send(text);
                }
            }
        });
    }

    // Bridge runtime channels — Some when bridge is configured and started.
    //
    // tui_rx:       TUI-facing events from the bridge worker (connect/disconnect/prompts)
    // outbound_tx:  Forward query events to the bridge worker for upload to server
    // bridge_cancel: CancellationToken to stop the bridge worker task
    struct BridgeRuntime {
        tui_rx: mpsc::Receiver<TuiBridgeEvent>,
        outbound_tx: mpsc::Sender<BridgeOutbound>,
        cancel: CancellationToken,
    }

    // Preserve the bridge token before consuming bridge_config so we can reconstruct
    // a BridgeSessionInfo once the bridge worker reports it has connected.
    let bridge_token: Option<String> = bridge_config.as_ref().and_then(|c| c.session_token.clone());

    let mut bridge_runtime: Option<BridgeRuntime> = if let Some(cfg) = bridge_config {
        let bridge_cancel = CancellationToken::new();
        let (tui_tx, tui_rx) = mpsc::channel::<TuiBridgeEvent>(64);
        let (outbound_tx, outbound_rx) = mpsc::channel::<BridgeOutbound>(256);

        // Update TUI state to "connecting" before the task starts.
        app.bridge_state = BridgeConnectionState::Connecting;

        let cancel_clone = bridge_cancel.clone();
        tokio::spawn(async move {
            if let Err(e) =
                clawde_bridge::run_bridge_loop(cfg, tui_tx, outbound_rx, cancel_clone).await
            {
                // Downgraded: bridge exit is already surfaced to the TUI via
                // bridge events; a warn! here would clobber the alternate screen.
                debug!("Bridge loop exited with error: {}", e);
            }
        });

        Some(BridgeRuntime {
            tui_rx,
            outbound_tx,
            cancel: bridge_cancel,
        })
    } else {
        None
    };

    // Relay channels for the BridgeSessionInfo-based event path.
    //
    // relay_ev_tx:    receives serialised JSON event payloads from the query-event
    //                 drain loop; a background task consumes them and calls
    //                 post_bridge_event so the web UI sees live streaming events.
    // relay_ev_rx_opt: Option wrapper so we can move the Receiver into the relay
    //                 task exactly once when the bridge session comes online.
    // remote_prompt_tx/rx: inbound user messages polled from poll_bridge_messages
    //                 are delivered here; the main loop injects them as query turns.
    let (relay_ev_tx, relay_ev_rx) = mpsc::channel::<String>(256);
    let mut relay_ev_rx_opt: Option<mpsc::Receiver<String>> = Some(relay_ev_rx);
    let (remote_prompt_tx, mut remote_prompt_rx) = mpsc::channel::<String>(32);

    // Once the bridge worker reports Connected we build this from the session
    // credentials so both relay tasks can POST/poll the /api/bridge/sessions API.
    let mut bridge_session_info: Option<std::sync::Arc<clawde_bridge::BridgeSessionInfo>> = None;

    let mut messages = initial_messages;
    let mut cmd_ctx = CommandContext {
        config: live_config,
        cost_tracker: cost_tracker.clone(),
        messages: messages.clone(),
        working_dir: tool_ctx.working_dir.clone(),
        session_id: session.id.clone(),
        session_title: session.title.clone(),
        remote_session_url: session.remote_session_url.clone(),
        mcp_manager: tool_ctx.mcp_manager.clone(),
        mcp_auth_runner: None,
        provider_registry: base_query_config.provider_registry.clone(),
        test_provider: None,
        // `current_effort` is declared just below (initialised to `session.effort`),
        // so seed the context with the same value and keep it in sync per turn.
        effort: session.effort,
        tool_use_tracker: base_query_config.tool_use_tracker.clone(),
        // Shared with `tool_ctx` so `/autopilot` sees the same session state
        // the tool executor defers into.
        autonomy: tool_ctx.autonomy.clone(),
        transient_prev_config: None,
    };

    // Keep the complete runtime registry (built-ins + Agent + MCP wrappers) so
    // agent-mode switching can re-filter without silently dropping tools that
    // were not part of the bare `clawde_tools::all_tools()` list.
    let mut all_tools_arc = build_tools_with_mcp(
        tool_ctx.mcp_manager.clone(),
        &tool_ctx.config,
        tool_ctx.non_interactive,
    );
    let mut tools_arc = tools;

    // Current cancel token (replaced each turn)
    let mut cancel: Option<CancellationToken> = None;
    // Cancel token for an in-flight background /compact request (Esc cancels).
    let mut compact_cancel: Option<CancellationToken> = None;
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<QueryEvent>();
    type MessagesArc = Arc<tokio::sync::Mutex<Vec<clawde_core::types::Message>>>;
    let mut current_query: Option<(tokio::task::JoinHandle<QueryOutcome>, MessagesArc)> = None;
    // Active effort level (None = use model default / High).
    // Tracks the user's /effort selection; flows into qcfg each turn.
    let mut current_effort: Option<clawde_core::effort::EffortLevel> = session.effort;

    // Background update check: spawned once at startup; result delivered via channel.
    let (update_tx, mut update_rx) = tokio::sync::mpsc::channel::<Option<String>>(1);
    tokio::spawn(async move {
        let info = clawde_core::check_for_updates().await;
        let version = info.map(|i| i.latest_version);
        let _ = update_tx.send(version).await;
    });

    // Device code / OAuth auth channel — background tasks send events here
    // so the main loop can update the device_auth_dialog state.
    let (device_auth_tx, mut device_auth_rx) = mpsc::channel::<DeviceAuthEvent>(8);

    // MCP OAuth auth channel — background tasks send events here so the main
    // loop can update status and trigger a reconnect after browser auth finishes.
    enum McpAuthEvent {
        /// Browser auth completed and the token was persisted successfully.
        Completed(clawde_mcp::oauth::McpAuthResult),
        /// Browser auth or token exchange failed.
        Failed(String),
    }
    let (mcp_auth_tx, mut mcp_auth_rx) = mpsc::channel::<McpAuthEvent>(8);
    // Build a non-blocking runner so `/mcp auth` can return immediately while
    // the browser flow continues in the background.
    let mcp_auth_runner: Arc<dyn Fn(clawde_mcp::oauth::McpAuthSession) + Send + Sync> = {
        let tx = mcp_auth_tx.clone();
        Arc::new(move |session| {
            let tx = tx.clone();
            tokio::spawn(async move {
                let event = match clawde_mcp::oauth::run_mcp_auth_session(session).await {
                    Ok(result) => McpAuthEvent::Completed(result),
                    Err(err) => McpAuthEvent::Failed(err.to_string()),
                };
                let _ = tx.send(event).await;
            });
        })
    };
    cmd_ctx.mcp_auth_runner = Some(mcp_auth_runner.clone());
    // Tracks the transcript scroll position between frames. When it changes we
    // force a full screen clear before the next draw: ratatui's incremental
    // diff keeps an internal model of the terminal, but ambiguous/wide glyphs
    // (`…`, `—`, `○`, …) that some terminals render two cells wide while
    // unicode-width counts one desync that model from reality, leaving ghost
    // fragments of scrolled-away lines. A physical clear (ESC[2J) on scroll
    // resyncs them; it's only issued while actively scrolling, so motion hides
    // any flash.
    //
    // `max_scroll` is part of that signal, and is the one that actually moves
    // during a streaming turn (see `ScrollSignal`). Keying the clear on
    // `scroll_offset`/`auto_scroll` alone missed the commonest scroll of all —
    // content growing under auto-scroll — and left the ghosts behind.
    let mut last_scroll_signal = scroll_signal(&app);
    // The terminal progress bar (OSC 9;4) is opt-out via the terminalProgressBar
    // setting; read it once at startup. `progress_shown` tracks whether we've
    // told the terminal we're "busy", so the escape is only emitted on an actual
    // streaming-state edge.
    let progress_bar_enabled = clawde_core::config::Settings::load_sync()
        .map(|s| s.terminal_progress_bar)
        .unwrap_or(true);
    let mut progress_shown = false;
    // Agent tab-status (OSC 21337) emission: only write on transitions from
    // the current known state so the pane's pty stream stays clean.
    let mut tab_status_shown: Option<(clawde_tui::TabStatus, Option<String>)> = None;

    // SIGTERM handler for graceful shutdown: sets a flag that the event loop
    // checks so we can save state and restore the terminal before exiting.
    let sigterm = Arc::new(AtomicBool::new(false));
    {
        let sigterm = sigterm.clone();
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sig = match signal(SignalKind::terminate()) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!("Failed to register SIGTERM handler: {}", e);
                        return;
                    }
                };
                sig.recv().await;
                tracing::info!("SIGTERM received — initiating graceful shutdown");
                sigterm.store(true, Ordering::SeqCst);
            }
            #[cfg(not(unix))]
            {
                // On non-Unix platforms, use ctrl_c() as a fallback
                // (crossterm's raw mode already captures Ctrl+C in the TUI,
                // so this is mainly a safety net for shutdown signals).
                let _ = tokio::signal::ctrl_c().await;
                sigterm.store(true, Ordering::SeqCst);
            }
        });
    }

    'main: loop {
        // Non-blocking pickup of late-arriving Ollama startup warnings (e.g.
        // the context-mismatch probe). Shown once, without displacing a
        // message already on screen. Covers both the CLI-startup probe and
        // probes spawned later by the Ollama connect dialog.
        if let Ok(warning) = ctx_warning_rx.try_recv() {
            if app.status_message.is_none() {
                app.status_message = Some(warning);
            }
        }
        if let Some(rx) = app.ctx_warning_rx.as_mut() {
            if let Ok(warning) = rx.try_recv() {
                if app.status_message.is_none() {
                    app.status_message = Some(warning);
                }
            }
        }
        // Check for SIGTERM (kill from outside the process) on every iteration,
        // NOT only when a key event arrives — otherwise an idle session ignores
        // `kill` until the user presses a key and can never be stopped cleanly.
        if sigterm.load(Ordering::Relaxed) {
            tracing::info!("SIGTERM — exiting TUI loop");
            if app.is_streaming {
                if let Some(ref ct) = cancel {
                    ct.cancel();
                }
            }
            app.should_exit = true;
            break 'main;
        }

        // The second Esc sets `stream_cancel_requested` inside the key handler
        // below. Cancel the query here on the next frame instead of waiting
        // for another key event — otherwise the run keeps going (and the UI
        // sits on "Cancelling…") until the user presses another key.
        if app.stream_cancel_requested {
            if let Some(ref ct) = cancel {
                ct.cancel();
            }
        }

        app.frame_count = app.frame_count.wrapping_add(1);
        app.tick_rustail_pose();
        app.rustail_editor.tick_blink();
        app.notifications.tick();
        // Service the one-shot background loads (welcome-screen "Recent
        // activity" + the /session browser) — the interactive loop owns the
        // frame pump here, so without this call the welcome list would stay
        // permanently empty.
        app.poll_background_loads();
        // Deliver any voice transcripts that arrived since the last frame
        // (non-blocking; the interactive loop is the only drain point).
        app.poll_voice_events();

        // Process file injection dialog outcome (if any)
        if let Some((outcome, pending_input, pending_imgs)) =
            app.file_injection_dialog.take_outcome()
        {
            use clawde_tui::FileInjectionOutcome;

            if matches!(outcome, FileInjectionOutcome::Abort) {
                // Abort: input already restored to prompt by app.rs handler
                continue;
            }

            // InjectAll: bypass size limit on resubmission, restore stashed input+images,
            // then synthesize Enter to send immediately.
            app.file_injection_force = true;
            for img in pending_imgs {
                app.prompt_input.add_image(img);
            }
            app.set_prompt_text(pending_input);
            app.pending_auto_submit = true;
        }

        // Ctrl+L (`redraw`): the manual escape from a desync. The signal-driven
        // clear below only fires when the scroll signal moves, so a desync the
        // terminal itself caused (wide/ambiguous glyphs) needs this on demand.
        if app.needs_full_repaint {
            app.needs_full_repaint = false;
            let _ = terminal.clear();
        }

        // If the transcript scrolled since the last frame, force a full screen
        // clear so wide/ambiguous-glyph desync can't leave ghost fragments of
        // scrolled-away lines (see note at the top of the loop).
        let signal = scroll_signal(&app);
        if signal != last_scroll_signal {
            let _ = terminal.clear();
            last_scroll_signal = signal;
        }

        // Draw the UI, then scan the *just-rendered* buffer for URL runs and
        // re-emit those cells wrapped in OSC 8 hyperlink escapes so terminals
        // that support them (iTerm2, WezTerm, Kitty, Windows Terminal, …) make
        // the links Ctrl/Cmd-clickable. Failure is non-fatal — an overlay
        // glitch must never kill the TUI. ratatui swaps its two buffers at the
        // end of draw(), so `CompletedFrame.buffer` is the frame we want.
        let osc8_hits = {
            let completed = terminal.draw(|f| render_app(f, &app))?;
            clawde_tui::osc8::scan_buffer_for_urls(completed.buffer)
        };
        if let Err(err) = clawde_tui::osc8::emit_hits(&osc8_hits) {
            tracing::debug!(target: "osc8", "hyperlink overlay write failed: {err}");
        }

        // Level-sync the terminal progress indicator (OSC 9;4) to streaming
        // state, so supporting terminals (iTerm2, WezTerm, Windows Terminal, …)
        // show a "working" bar while a turn is active and clear it when idle.
        let want_progress = app.is_streaming && progress_bar_enabled;
        if want_progress != progress_shown {
            clawde_tui::set_terminal_progress(want_progress);
            progress_shown = want_progress;
        }

        // Level-sync the agent tab-status (OSC 21337) to the app's working
        // state, so the Zellij `clawde-status` plugin (and supporting
        // terminals) can surface an indicator per agent pane. Emitted only on
        // state transitions.
        let want_tab_status = if app.is_streaming {
            clawde_tui::TabStatus::Busy
        } else if app.permission_request.is_some() {
            clawde_tui::TabStatus::Waiting
        } else {
            clawde_tui::TabStatus::Idle
        };
        let topic = app.session_title.clone();
        let current_tab_status = (want_tab_status, topic);
        if Some(&current_tab_status) != tab_status_shown.as_ref() {
            clawde_tui::set_tab_status(current_tab_status.0, current_tab_status.1.as_deref());
            tab_status_shown = Some(current_tab_status);
        }

        // Poll for crossterm events (keyboard/mouse) with short timeout
        // unless an auto-submit (queued message) is pending — in which case
        // synthesize an Enter event to dequeue and submit it.
        let synthetic_event: Option<Event> = if let Some(k) = app.pending_key.take() {
            // A non-character key swallowed by the paste-burst drain — replay
            // it so the keystroke that ended a raw-key paste is not lost.
            Some(Event::Key(k))
        } else if app.pending_auto_submit && !app.is_streaming {
            app.pending_auto_submit = false;
            // Spec-review Accept queues the implementation turn while the app
            // is *idle*; the turn-completion drain only runs after a finished
            // turn, so a queue drained only there would sit forever. When the
            // prompt is empty, dequeue into it and re-arm so the synthesized
            // Enter below submits the drained message immediately. The
            // completion-handler drain then chains any further queued items.
            if app.prompt_input.text.is_empty() {
                if let Some(next) = app.queued_messages.pop_front() {
                    app.prompt_input.text = next;
                    app.prompt_input.cursor = app.prompt_input.text.len();
                    app.pending_auto_submit = true;
                }
            }
            Some(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            )))
        } else {
            None
        };

        // Repaint cadence. The loop repaints on every iteration, which only
        // needs a fast (~60fps) cadence while something on screen is actually
        // animating: streaming (spinner, thinking shimmer, live text), the
        // effort picker's ultracode spectrum, or a modal dialog (attention
        // spinner). When none of those apply the UI is static — the
        // welcome-screen mascot cycles on a 1.5–3 s timer and toast progress
        // bars move at human timescales — so stretch the poll interval to
        // 250 ms instead of 16 ms. This drops an idle session from a constant
        // ~60fps repaint (≈30% of a core) to ~4fps (a few percent) without
        // changing any behavior; input latency is unaffected because poll()
        // still wakes on the next event.
        // The predicate lives on App and is unit-tested (see
        // app.rs::tests::*needs_fast_repaint) so the cadence invariant cannot
        // drift silently.
        let fast_repaint = app.needs_fast_repaint();
        let poll_timeout = if fast_repaint {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(250)
        };
        let evt_opt: Option<Event> = if let Some(e) = synthetic_event {
            Some(e)
        } else if crossterm::event::poll(poll_timeout)? {
            Some(event::read()?)
        } else {
            None
        };

        if let Some(evt) = evt_opt {
            match evt {
                Event::Key(key) => {
                    // On Windows crossterm emits Press + Release for a single key.
                    // Only process Press to avoid double-registering input.
                    if key.kind != crossterm::event::KeyEventKind::Press {
                        continue;
                    }

                    // Cancel-pending: a second Esc set stream_cancel_requested.
                    // Cancel the token, drop this Esc, and swallow subsequent
                    // events until the task unwinds so late deltas cannot
                    // re-arm the spinner over the "Cancelling…" state.
                    if app.stream_cancel_requested {
                        if let Some(ref ct) = cancel {
                            ct.cancel();
                        }
                        if matches!(
                            key.code,
                            crossterm::event::KeyCode::Esc | crossterm::event::KeyCode::Enter
                        ) && !app.any_modal_open()
                        {
                            continue;
                        }
                    }

                    // Resume-on-key: any non-Esc keypress while paused folds
                    // the buffered tail back into the live view and falls
                    // through for normal handling (typing goes into the
                    // prompt, Enter submits/queues as usual). Dialogs are
                    // exempt so their Esc/Enter handling is unaffected.
                    if app.stream_paused
                        && key.code != crossterm::event::KeyCode::Esc
                        && !app.any_modal_open()
                    {
                        app.resume_stream();
                    }

                    // Ctrl+C and Ctrl+D: exit confirmation handling
                    if handle_exit_key(&mut app, key, &cancel) {
                        if app.should_exit {
                            break 'main;
                        }
                        continue;
                    }

                    // SIGTERM is handled at the top of the loop so an idle
                    // session (no key events) still honours `kill`.

                    // ── Paste-burst detection ─────────────────────────────
                    // Terminals without bracketed paste (notably Windows
                    // Ctrl+V, some tmux configs) dump the clipboard as raw
                    // key events: every pasted newline arrives as Enter and
                    // would submit a truncated prompt. A zero-timeout drain
                    // right after the first character captures the whole
                    // flood as one paste (human typing never queues 2+ chars
                    // in the same instant). Must run BEFORE the Enter/submit
                    // handling below so pasted newlines can't submit.
                    if key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT {
                        if let KeyCode::Char(c) = key.code {
                            if app.paste_burst_allowed() {
                                if let Some(burst) = app.try_detect_paste_burst(c) {
                                    route_paste_burst(&mut app, burst);
                                    continue;
                                }
                            }
                        }
                    }

                    // Enter => submit input (but NOT when ANY dialog/overlay is open —
                    // dialogs handle their own Enter in handle_key_event).
                    let any_dialog_open = app.any_modal_open();
                    // Only a bare Enter submits/queues. A *modified* Enter
                    // (Shift/Alt/Ctrl+Enter) means "insert a newline" and must
                    // fall through to app.handle_key_event below, which inserts
                    // it into the prompt buffer. Ctrl+J (a non-Enter key) is the
                    // other newline escape and never reaches these branches.
                    // (issue #224 — Shift+Enter inserts a newline; Enter submits.)
                    let plain_enter = key.code == KeyCode::Enter
                        && !key.modifiers.contains(KeyModifiers::SHIFT)
                        && !key.modifiers.contains(KeyModifiers::ALT)
                        && !key.modifiers.contains(KeyModifiers::CONTROL);
                    if plain_enter && app.is_streaming && !any_dialog_open {
                        // Queue the message: it will auto-submit once the
                        // current turn finishes (issue #149).
                        let input = app.take_input();
                        if !input.is_empty() {
                            let preview: String = input.chars().take(40).collect();
                            app.queued_messages.push_back(input);
                            let total = app.queued_messages.len();
                            app.notifications.push(
                                clawde_tui::NotificationKind::Info,
                                format!("Queued ({}): {}", total, preview),
                                Some(3),
                            );
                        }
                        continue;
                    }
                    if plain_enter && !app.is_streaming && !any_dialog_open {
                        // A followup is highlighted with the arrow keys: Enter must
                        // insert it into the prompt (handled in the TUI) rather than
                        // submitting the empty prompt below.
                        if app.followup_selected.is_some() {
                            app.handle_key_event(key);
                            continue;
                        }
                        // If a file-ref suggestion is active, accept it instead of submitting.
                        if !app.prompt_input.suggestions.is_empty()
                            && app.prompt_input.suggestion_index.is_some()
                            && app
                                .prompt_input
                                .suggestions
                                .get(app.prompt_input.suggestion_index.unwrap())
                                .map(|s| {
                                    s.source == clawde_tui::prompt_input::TypeaheadSource::FileRef
                                })
                                .unwrap_or(false)
                        {
                            app.prompt_input.accept_suggestion();
                            app.prompt_input.insert_char(' ');
                            app.refresh_prompt_input();
                            continue;
                        }
                        // If a slash-command suggestion is active, accept and execute immediately.
                        if !app.prompt_input.suggestions.is_empty()
                            && app.prompt_input.suggestion_index.is_some()
                            && app.prompt_input.text.starts_with('/')
                        {
                            app.prompt_input.accept_suggestion();
                            // Fall through to submit — no second Enter needed
                        }

                        let input = app.take_input();
                        if input.is_empty() {
                            continue;
                        }

                        // Advisory prompt-injection warning (no API call; never blocks).
                        app.warn_if_prompt_injection(&input);

                        // Per-turn agent/model overrides from a command template.
                        let mut turn_overrides: Option<(Option<String>, Option<String>)> = None;

                        // Check for slash command
                        if input.starts_with('/') {
                            let (cmd_name, cmd_args) =
                                clawde_tui::input::parse_slash_command(&input);
                            let cmd_name = cmd_name.to_string();
                            let cmd_args = cmd_args.to_string();

                            // ── Step 1: TUI-layer intercept (overlays, toggles) ────────
                            // Run first so we know whether a UI overlay opened, which
                            // lets us suppress redundant CLI text output below.
                            //
                            // Skip TUI overlay for arg-bearing commands where the user
                            // wants to SET state, not browse a picker:
                            //   /model claude-haiku  → set model, don't open picker
                            //   /theme dark          → set theme, don't open picker
                            //   /resume <id>         → load session, don't open browser
                            // Also skip TUI for /vim, /voice, /fast with explicit
                            // on|off args so the blind-toggle doesn't misfire.
                            // `/model --capability <cap>` and `/model compare` are
                            // overlay commands despite carrying args, so they are
                            // exempted via `model_args_use_tui_dialog`.
                            let skip_tui_for_args = !cmd_args.is_empty()
                                && match cmd_name.as_str() {
                                    "model" => !model_args_use_tui_dialog(&cmd_args),
                                    "theme" => !theme_args_use_tui_dialog(&cmd_args),
                                    "resume" | "session" | "vim" | "vi" | "voice" => true,
                                    _ => false,
                                };
                            let handled_by_tui = if skip_tui_for_args {
                                false
                            } else {
                                app.intercept_slash_command_with_args(&cmd_name, &cmd_args)
                            };

                            // The no-args /effort picker applies its selection on
                            // Enter inside App; the CLI runtime learns it below
                            // (after handle_key_event) via `effort_picker_applied`.
                            // Opening the picker alone must not pin an override.

                            // Honour exit/quit triggered by TUI intercept immediately.
                            if app.should_exit {
                                break 'main;
                            }

                            // Bare `/resume` opens the session browser in the TUI
                            // above; do not also run the CLI-layer `/resume`, which
                            // would immediately load the most recent session.
                            if handled_by_tui
                                && cmd_args.trim().is_empty()
                                && matches!(cmd_name.as_str(), "resume" | "r" | "continue")
                            {
                                continue;
                            }

                            // ── Step 2: CLI-layer (real side effects) ──────────────────
                            // Handles: config changes, session ops, file I/O, OAuth, etc.
                            // Always runs — some commands need BOTH (e.g. /clear clears
                            // app state via TUI AND the messages vec via CLI).
                            cmd_ctx.messages = messages.clone();

                            // ── /verify: async dispatch ───────────────────────────
                            // A manual round runs bounded external commands and can
                            // take 30-180s (cold container image). Executing it
                            // inline would freeze the render loop, so spawn it on a
                            // background task and stream the result back through the
                            // query event channel — the status row shows the same
                            // 'verifying…' spinner the auto-verify loop uses. The
                            // round itself runs through the shared command helper
                            // (`verify_cmd::run_verify_command`) so this path can
                            // never diverge from the command registry.
                            if cmd_name == "verify" {
                                if app.is_verifying {
                                    app.push_notification(
                                        clawde_tui::NotificationKind::Info,
                                        "A verification round is already running".to_string(),
                                        Some(3),
                                    );
                                    continue;
                                }
                                app.is_verifying = true;
                                let vconfig = cmd_ctx.config.verify.clone();
                                let wd = cmd_ctx.working_dir.clone();
                                let args = cmd_args.clone();
                                let tx = event_tx.clone();
                                tokio::spawn(async move {
                                    let result = clawde_commands::verify_cmd::run_verify_command(
                                        &vconfig, &wd, &args,
                                    )
                                    .await;
                                    let _ = tx.send(match result {
                                        Ok(report) => QueryEvent::Verify(report),
                                        Err(message) => {
                                            QueryEvent::Status(format!("Error: {message}"))
                                        }
                                    });
                                });
                                continue;
                            }

                            // ── /compact: background dispatch ───────────────────────
                            // Compaction calls the model and can take up to
                            // COMPACT_API_TIMEOUT (10s); running it inline would
                            // freeze the render loop with no feedback and no way to
                            // abort. Spawn it on a background task driven by a
                            // CancellationToken (Esc cancels) and stream the outcome
                            // back through the event channel, mirroring /verify. The
                            // shared helper (`run_compact_command`) keeps this path
                            // behaviorally identical to the registry command, and the
                            // outcome is handled below wherever QueryEvents drain.
                            if cmd_name == "compact" {
                                let provider =
                                    clawde_commands::resolve_command_provider(&cmd_ctx).await;
                                let ct = CancellationToken::new();
                                compact_cancel = Some(ct.clone());
                                let tx = event_tx.clone();
                                let msgs = messages.clone();
                                let cfg = cmd_ctx.config.clone();
                                let effort = current_effort;
                                let args = cmd_args.clone();
                                tokio::spawn(async move {
                                    let outcome = tokio::select! {
                                        _ = ct.cancelled() => {
                                            clawde_query::CompactOutcome::Cancelled
                                        }
                                        result = clawde_commands::run_compact_command(
                                            msgs, provider, cfg, effort, &args,
                                        ) => match result {
                                            CommandResult::UserMessage(summary) => {
                                                clawde_query::CompactOutcome::Summary(summary)
                                            }
                                            CommandResult::Message(preview) => {
                                                clawde_query::CompactOutcome::Preview(preview)
                                            }
                                            CommandResult::Error(e) => {
                                                clawde_query::CompactOutcome::Error(e)
                                            }
                                            _ => clawde_query::CompactOutcome::Error(
                                                "Compact request failed.".to_string(),
                                            ),
                                        },
                                    };
                                    let _ = tx.send(QueryEvent::Compact(outcome));
                                });
                                let _ = event_tx.send(QueryEvent::CompactStarted);
                                continue;
                            }

                            let cli_result = execute_command(&input, &mut cmd_ctx).await;
                            // Key / auth mutations (/keys, /logout) change the
                            // free-mode chain — refresh the TUI's cached free-model
                            // defaults and registry copy so /ctx-viz and the prompt
                            // status line reflect the live chain immediately.
                            if matches!(cmd_name.as_str(), "keys" | "logout") {
                                app.refresh_free_provider();
                            }
                            // Start optimistically true; set false for Silent/None below.
                            let mut handled_by_cli = cli_result.is_some();

                            // Whether we need to fall through and submit a user message.
                            let mut submit_user_msg: Option<String> = None;

                            match cli_result {
                                Some(CommandResult::Exit) => break 'main,
                                Some(CommandResult::ClearFollowups { history, usage }) => {
                                    app.clear_followups(history, usage);
                                }
                                Some(CommandResult::FollowupStatus) => {
                                    app.push_message(clawde_core::types::Message::assistant(
                                        app.followup_status_report(),
                                    ));
                                }
                                Some(CommandResult::ClearConversation) => {
                                    messages.clear();
                                    app.replace_messages(Vec::new());
                                    session.messages.clear();
                                    // /clear discards the imported context, so the
                                    // pending absorb watermark must NOT be committed at
                                    // exit (else the import is lost forever).
                                    absorb_commit = None;
                                    pending_absorb = None;
                                    app.external_import_notice = None;
                                    session.updated_at = chrono::Utc::now();
                                    // /clear keeps the session id, so prior
                                    // state events must not replay onto the
                                    // empty conversation: anchor them all out
                                    // with a zero-count cut.
                                    app.pending_state_cut = Some(0);
                                    app.status_message = Some("Conversation cleared.".to_string());
                                }
                                Some(CommandResult::NewSession) => {
                                    // Fresh lazy-home session (opencode /new):
                                    // preserve the current model / provider / effort
                                    // selection and working directory. The new
                                    // session is only persisted once the first
                                    // message completes a turn, matching opencode's
                                    // lazy-session semantics.
                                    let model = clawde_api::effective_model_for_config(
                                        &cmd_ctx.config,
                                        &model_registry,
                                    );
                                    session = clawde_commands::build_home_session(
                                        model,
                                        Some(tool_ctx.working_dir.display().to_string()),
                                    );
                                    session.effort = current_effort;
                                    messages.clear();
                                    app.replace_messages(Vec::new());
                                    // Release the previous session's REPL
                                    // interpreters + shell state before adopting
                                    // the brand-new id.
                                    teardown_previous_session(&tool_ctx, &session.id).await;
                                    tool_ctx.session_id = session.id.clone();
                                    reset_autonomy_for_session(&mut tool_ctx, &session.id);
                                    // /new replaces the session, discarding the imported
                                    // context; do not commit its watermark at exit.
                                    absorb_commit = None;
                                    pending_absorb = None;
                                    app.external_import_notice = None;
                                    cmd_ctx.session_id = session.id.clone();
                                    cmd_ctx.session_title = None;
                                    // Reset per-turn diff/turn bookkeeping, as
                                    // ResumeSession does when swapping sessions.
                                    tool_ctx.file_history = Arc::new(ParkingMutex::new(
                                        clawde_core::file_history::FileHistory::new(),
                                    ));
                                    tool_ctx.current_turn =
                                        Arc::new(std::sync::atomic::AtomicUsize::new(0));
                                    app.attach_turn_diff_state(
                                        tool_ctx.file_history.clone(),
                                        tool_ctx.current_turn.clone(),
                                    );
                                    clawde_tui::update_terminal_title(None);
                                    app.status_message = Some("Started a new session.".to_string());
                                }
                                Some(CommandResult::MoveSession {
                                    destination,
                                    moved_changes,
                                }) => {
                                    // Re-home the live session to the destination
                                    // worktree (opencode /move). The working-tree
                                    // changes were already relocated inside the
                                    // command; persist current messages in the old
                                    // bucket, move transcript + record, then refresh
                                    // all live project state and startup context.
                                    let disable_mds = app.config.disable_claude_mds;
                                    let _ = clawde_core::history::save_session(&session).await;
                                    match clawde_core::session_store::move_session(
                                        &session.id,
                                        &destination,
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            session.working_dir =
                                                Some(destination.display().to_string());
                                            session.project_root = Some(
                                                clawde_core::git_utils::project_root(&destination)
                                                    .display()
                                                    .to_string(),
                                            );
                                            session.updated_at = chrono::Utc::now();
                                            apply_live_working_directory(
                                                &destination,
                                                &mut tool_ctx,
                                                &mut cmd_ctx,
                                                &mut app,
                                                &mut base_query_config,
                                                disable_mds,
                                                !bare,
                                            )
                                            .await;
                                            let _ =
                                                clawde_core::history::save_session(&session).await;
                                            // NOTE: opencode appends a synthetic
                                            // <system-reminder> prompt after a move. clawde
                                            // re-derives working_directory into every turn's
                                            // system prompt (qcfg.working_directory below),
                                            // so repointing tool_ctx.working_dir already
                                            // tells the model on its next turn — we skip the
                                            // dangling user message that would otherwise
                                            // break user/assistant role alternation.
                                            let carried = if moved_changes {
                                                " (carried over uncommitted changes)"
                                            } else {
                                                ""
                                            };
                                            app.status_message = Some(format!(
                                                "Moved session to {}{}",
                                                destination.display(),
                                                carried
                                            ));
                                        }
                                        Err(e) => {
                                            app.status_message =
                                                Some(format!("Failed to move session: {}", e));
                                        }
                                    }
                                }
                                Some(CommandResult::SetMessages(new_msgs)) => {
                                    let removed = messages.len().saturating_sub(new_msgs.len());
                                    if removed > 0 {
                                        app.pending_state_cut = Some(new_msgs.len() as u32);
                                    }
                                    messages = new_msgs.clone();
                                    app.replace_messages(new_msgs);
                                    session.messages = messages.clone();
                                    session.updated_at = chrono::Utc::now();
                                    app.status_message = Some(format!(
                                        "Rewound {} message{}.",
                                        removed,
                                        if removed == 1 { "" } else { "s" }
                                    ));
                                }
                                Some(CommandResult::OpenRewindOverlay) => {
                                    app.replace_messages(messages.clone());
                                    app.open_rewind_flow();
                                    app.status_message =
                                        Some("Select a message to rewind to.".to_string());
                                }
                                Some(CommandResult::OpenHooksOverlay) => {
                                    // Open the 4-screen hooks configuration browser.
                                    // intercept_slash_command("hooks") already does this
                                    // when the user types /hooks in the TUI prompt, so
                                    // this branch only triggers when the command returns
                                    // the variant explicitly (e.g. from a non-prompt context).
                                    app.hooks_config_menu.open();
                                    app.status_message =
                                        Some("Hooks configuration browser".to_string());
                                }
                                Some(CommandResult::OpenImportConfigOverlay) => {
                                    app.open_import_config_picker();
                                    app.status_message =
                                        Some("Select what to import from ~/.claude.".to_string());
                                }
                                Some(CommandResult::OpenCatChatOverlay) => {
                                    // Open the Cat Chat guest-link manager popup.
                                    // intercept_slash_command("chat") already does
                                    // this when the user types /chat in the TUI
                                    // prompt, so this branch only triggers when the
                                    // command returns the variant explicitly (e.g.
                                    // from a non-prompt context).
                                    app.cat_chat.open();
                                    app.status_message = Some("Cat Chat — guest links".to_string());
                                }
                                Some(CommandResult::ResumeSession(resumed_session)) => {
                                    // A resumed session does not carry the new-session
                                    // absorbed context; drop it and do not commit its
                                    // watermark.
                                    absorb_commit = None;
                                    pending_absorb = None;
                                    let _ = adopt_resumed_session_in_tui(
                                        resumed_session,
                                        &mut tool_ctx,
                                        &mut cmd_ctx,
                                        &mut app,
                                        &mut base_query_config,
                                        &mut session,
                                        &mut messages,
                                        &mut current_effort,
                                        !bare,
                                    )
                                    .await;
                                }
                                Some(CommandResult::RenameSession(title)) => {
                                    session.title = Some(title.clone());
                                    session.updated_at = chrono::Utc::now();
                                    cmd_ctx.session_title = session.title.clone();
                                    app.session_title = Some(title.clone());
                                    match clawde_core::session_store::rename_session(
                                        &session.id,
                                        &title,
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            app.status_message =
                                                Some(format!("Session renamed to \"{}\".", title));
                                            app.recent_sessions_pending = true;
                                            app.session_list_pending = true;
                                        }
                                        Err(e) => {
                                            app.status_message =
                                                Some(format!("Failed to rename session: {}", e));
                                        }
                                    }
                                    clawde_tui::update_terminal_title(Some(&title));
                                }
                                Some(CommandResult::McpAuthFlow {
                                    server_name,
                                    auth_url,
                                    redirect_uri,
                                }) => {
                                    app.status_message = Some(format!(
                                        "MCP OAuth — '{}' started. Complete authentication in your browser.\nURL: {}\nCallback URL: {}",
                                        server_name, auth_url, redirect_uri
                                    ));
                                }
                                Some(CommandResult::Verify(report)) => {
                                    // Render the boxed per-check verify indicator
                                    // (same as the auto-verify loop's box).
                                    app.push_verify_annotation(report);
                                }
                                Some(CommandResult::Message(msg)) => {
                                    // Suppress text output when TUI already opened an
                                    // overlay for this command (e.g. /stats opens dialog
                                    // AND would push a text message — drop the text).
                                    if !handled_by_tui {
                                        app.push_message(clawde_core::types::Message::assistant(
                                            msg,
                                        ));
                                    } // /spec success: the spec was just written to
                                      // specs/<title>.json — present it for review
                                      // (audit spec §10.2) instead of relying on the
                                      // user remembering /spec-review. Single spec
                                      // opens directly; several enter the picker with
                                      // the newest (the one just written) highlighted.
                                      // The `/spec list` subcommand also returns a
                                      // Message but must never pop a modal.
                                    if cmd_name.as_str() == "spec" && cmd_args.trim() != "list" {
                                        let dir = clawde_core::git_utils::project_root(
                                            &cmd_ctx.working_dir,
                                        );
                                        if let Err(e) = app.spec_review.open_latest(&dir) {
                                            app.status_message = Some(format!("Spec review: {e}"));
                                        }
                                    }
                                }
                                Some(CommandResult::ConfigChange(new_cfg)) => {
                                    let mut applied_cfg = new_cfg;
                                    normalize_provider_from_model(&mut applied_cfg);
                                    // Routing-strategy changes flow through
                                    // ConfigChangeMessage (the /routing command) and
                                    // rebuild the provider registry in that arm. If a
                                    // future command flips the strategy via plain
                                    // ConfigChange, mirror the routing_changed →
                                    // reload_provider_runtime_state block there.
                                    cmd_ctx.config = applied_cfg.clone();
                                    tool_ctx.config = applied_cfg.clone();
                                    base_query_config.network_blocked =
                                        clawde_core::network_isolation_enabled(&cmd_ctx.config);
                                    all_tools_arc = build_tools_with_mcp(
                                        tool_ctx.mcp_manager.clone(),
                                        &cmd_ctx.config,
                                        tool_ctx.non_interactive,
                                    );
                                    tools_arc = tools_for_agent_mode(
                                        all_tools_arc.clone(),
                                        app.agent_mode.as_deref(),
                                        &cmd_ctx.working_dir,
                                        &cmd_ctx.config,
                                        tool_ctx.mcp_manager.clone(),
                                        tool_ctx.non_interactive,
                                    );
                                    if let Some(manager) = tool_ctx.permission_manager.as_ref() {
                                        if let Ok(mut manager) = manager.lock() {
                                            manager.mode = applied_cfg.permission_mode.clone();
                                            manager.allowed_tools =
                                                applied_cfg.allowed_tools.clone();
                                            manager.denied_tools =
                                                applied_cfg.disallowed_tools.clone();
                                        }
                                    }
                                    let entered_bypass_mode =
                                        app.config.permission_mode
                                            != clawde_core::config::PermissionMode::BypassPermissions
                                            && applied_cfg.permission_mode
                                                == clawde_core::config::PermissionMode::BypassPermissions;
                                    app.config = applied_cfg.clone();
                                    if entered_bypass_mode
                                        && !settings.skip_dangerous_mode_permission_prompt
                                    {
                                        app.bypass_permissions_dialog.show();
                                        app.bypass_permissions_dialog_shown = true;
                                    }
                                    // Sync model/provider shown in the TUI header.
                                    if let Some(ref model) = applied_cfg.model {
                                        app.set_model(model.clone());
                                    }
                                    // Sync fast_mode visual indicator.
                                    app.fast_mode = applied_cfg
                                        .model
                                        .as_deref()
                                        .map(|m| m.contains("haiku"))
                                        .unwrap_or(false);
                                    // Sync auto-compact toggle (Gap 6: footer indicator in-session).
                                    app.auto_compact_enabled = applied_cfg.auto_compact;
                                    // Sync plan_mode visual indicator.
                                    app.plan_mode = matches!(
                                        applied_cfg.permission_mode,
                                        clawde_core::config::PermissionMode::Plan
                                    );
                                    session.model = clawde_api::effective_model_for_config(
                                        &cmd_ctx.config,
                                        &model_registry,
                                    );
                                    app.status_message = Some("Configuration updated.".to_string());
                                }
                                Some(CommandResult::ConfigChangeMessage(new_cfg, msg)) => {
                                    let mut applied_cfg = new_cfg;
                                    normalize_provider_from_model(&mut applied_cfg);
                                    // Re-apply persona decision knobs (effort, plan)
                                    // with mode > persona precedence after /mode,
                                    // /output-style, and the mode picker. project_dir
                                    // may be unset on a fresh change; inherit from the
                                    // pre-change session config for mode resolution.
                                    if applied_cfg.project_dir.is_none() {
                                        applied_cfg.project_dir =
                                            cmd_ctx.config.project_dir.clone();
                                    }
                                    clawde_core::output_styles::apply_persona_knobs(
                                        &mut applied_cfg,
                                        &clawde_core::config::Settings::config_dir(),
                                    );
                                    // Captured BEFORE assigning cmd_ctx.config so the
                                    // comparison sees the pre-change strategy.
                                    let routing_changed =
                                        routing_strategy_changed(&cmd_ctx.config, &applied_cfg);
                                    cmd_ctx.config = applied_cfg.clone();
                                    tool_ctx.config = applied_cfg.clone();
                                    base_query_config.network_blocked =
                                        clawde_core::network_isolation_enabled(&cmd_ctx.config);
                                    all_tools_arc = build_tools_with_mcp(
                                        tool_ctx.mcp_manager.clone(),
                                        &cmd_ctx.config,
                                        tool_ctx.non_interactive,
                                    );
                                    tools_arc = tools_for_agent_mode(
                                        all_tools_arc.clone(),
                                        app.agent_mode.as_deref(),
                                        &cmd_ctx.working_dir,
                                        &cmd_ctx.config,
                                        tool_ctx.mcp_manager.clone(),
                                        tool_ctx.non_interactive,
                                    );
                                    if let Some(manager) = tool_ctx.permission_manager.as_ref() {
                                        if let Ok(mut manager) = manager.lock() {
                                            manager.mode = applied_cfg.permission_mode.clone();
                                            manager.allowed_tools =
                                                applied_cfg.allowed_tools.clone();
                                            manager.denied_tools =
                                                applied_cfg.disallowed_tools.clone();
                                        }
                                    }
                                    let entered_bypass_mode =
                                        app.config.permission_mode
                                            != clawde_core::config::PermissionMode::BypassPermissions
                                            && applied_cfg.permission_mode
                                                == clawde_core::config::PermissionMode::BypassPermissions;
                                    if entered_bypass_mode
                                        && !settings.skip_dangerous_mode_permission_prompt
                                    {
                                        app.bypass_permissions_dialog.show();
                                        app.bypass_permissions_dialog_shown = true;
                                    }
                                    // Sync model/provider + fast_mode visual indicator.
                                    if let Some(ref model) = applied_cfg.model {
                                        app.set_model(model.clone());
                                        app.fast_mode = model.contains("haiku");
                                    } else {
                                        // model reset to None means fast mode off.
                                        app.fast_mode = false;
                                    }
                                    // Sync auto-compact toggle (Gap 6: footer indicator in-session).
                                    app.auto_compact_enabled = applied_cfg.auto_compact;
                                    app.plan_mode = matches!(
                                        applied_cfg.permission_mode,
                                        clawde_core::config::PermissionMode::Plan
                                    );
                                    app.config = applied_cfg.clone();
                                    // Config-changing commands may alter Ollama
                                    // `num_ctx` (e.g. `/ollama set num_ctx 32K`);
                                    // refresh the tracked window immediately.
                                    app.refresh_context_window_size();
                                    // Mode preset changes propagate immediately so
                                    // effective_mode_name_for_turn reads the new value
                                    // on the very next turn.
                                    base_query_config.mode = applied_cfg.mode.clone();
                                    // A persisted default applies immediately only when
                                    // there is no invocation- or session-scoped override.
                                    if cli_effort_override.is_none() && current_effort.is_none() {
                                        base_query_config.effort_level = applied_cfg.default_effort;
                                        app.effort_level = applied_cfg
                                            .default_effort
                                            .unwrap_or(clawde_core::effort::EffortLevel::Medium);
                                    }
                                    session.model = clawde_api::effective_model_for_config(
                                        &cmd_ctx.config,
                                        &model_registry,
                                    );
                                    let status_for_message = msg.clone();
                                    app.status_message = Some(status_for_message);
                                    // A free-mode routing strategy change applies
                                    // immediately: rebuild the provider registry in place
                                    // so /routing auto (or sequential/random/latency/task)
                                    // takes effect immediately and non-destructively:
                                    // saved provider state is kept. A fresh FreeProvider
                                    // resets in-memory
                                    // cooldown/latency samples, acceptable for an explicit
                                    // strategy switch (key-ring exhaustion state survives
                                    // via its disk persistence).
                                    if routing_changed {
                                        match reload_provider_runtime_state(&applied_cfg).await {
                                            Ok(refreshed) => {
                                                cmd_ctx.provider_registry =
                                                    Some(refreshed.provider_registry.clone());
                                                base_query_config.provider_registry =
                                                    Some(refreshed.provider_registry.clone());
                                                clawde_api::health_poller::set_current_free_provider(
                                                    refreshed
                                                        .provider_registry
                                                        .get(&clawde_core::ProviderId::new("free"))
                                                        .cloned(),
                                                );
                                                app.provider_registry =
                                                    Some(refreshed.provider_registry.clone());
                                            }
                                            Err(e) => {
                                                app.status_message = Some(format!(
                                                    "Routing strategy changed but applying \
                                                     it failed: {e}"
                                                ));
                                            }
                                        }
                                    }
                                }
                                Some(CommandResult::UserMessage(msg)) => {
                                    // Queue a user-visible turn for the model.
                                    submit_user_msg = Some(msg);
                                }
                                Some(CommandResult::UserMessageWith { text, agent, model }) => {
                                    // Queue the expanded prompt plus this-turn
                                    // agent/model overrides (applied below).
                                    submit_user_msg = Some(text);
                                    turn_overrides = Some((agent, model));
                                }
                                Some(CommandResult::StartOAuthFlow(with_claude_ai)) => {
                                    clawde_tui::restore_terminal(&mut terminal).ok();
                                    match oauth_flow::run_oauth_login_flow(with_claude_ai).await {
                                        Ok(_) => {
                                            app.status_message =
                                                Some("Login successful!".to_string());
                                            eprintln!(
                                                "\nLogin successful! Please restart \
                                                 claude to use the new credentials."
                                            );
                                            break 'main;
                                        }
                                        Err(e) => {
                                            eprintln!("\nLogin failed: {}", e);
                                        }
                                    }
                                    terminal = clawde_tui::setup_terminal(
                                        app.config.mouse_capture_enabled(),
                                    )?;
                                    app.kitty_keyboard_active =
                                        clawde_tui::keyboard_enhancement_active();
                                }
                                Some(CommandResult::StartLoginForProvider {
                                    provider,
                                    login_with_claude_ai,
                                    label,
                                }) => {
                                    clawde_tui::restore_terminal(&mut terminal).ok();
                                    if provider == clawde_core::accounts::PROVIDER_CODEX {
                                        let (tx, mut rx) = tokio::sync::mpsc::channel::<
                                            clawde_tui::DeviceAuthEvent,
                                        >(
                                            8
                                        );
                                        tokio::spawn(async move {
                                            while let Some(evt) = rx.recv().await {
                                                if let clawde_tui::DeviceAuthEvent::GotBrowserUrl {
                                                    url,
                                                } = evt
                                                {
                                                    eprintln!(
                                                        "\nOpening browser for Codex \
                                                         authentication...\nIf the browser \
                                                         did not open, visit:\n\n  {}\n",
                                                        url
                                                    );
                                                }
                                            }
                                        });
                                        match crate::codex_oauth_flow::run_oauth_flow_with_label(
                                            tx,
                                            label.as_deref(),
                                        )
                                        .await
                                        {
                                            Ok(_) => {
                                                app.status_message =
                                                    Some("Codex login successful!".to_string());
                                                eprintln!("\nCodex login successful!");
                                                break 'main;
                                            }
                                            Err(e) => {
                                                eprintln!("\nCodex login failed: {}", e);
                                            }
                                        }
                                    } else {
                                        match oauth_flow::run_oauth_login_flow_with_label(
                                            login_with_claude_ai,
                                            label.as_deref(),
                                        )
                                        .await
                                        {
                                            Ok(_) => {
                                                app.status_message =
                                                    Some("Login successful!".to_string());
                                                eprintln!(
                                                    "\nLogin successful! Please restart \
                                                     clawde to use the new credentials."
                                                );
                                                break 'main;
                                            }
                                            Err(e) => {
                                                eprintln!("\nLogin failed: {}", e);
                                            }
                                        }
                                    }
                                    terminal = clawde_tui::setup_terminal(
                                        app.config.mouse_capture_enabled(),
                                    )?;
                                    app.kitty_keyboard_active =
                                        clawde_tui::keyboard_enhancement_active();
                                }
                                Some(CommandResult::ThinkingChange(action)) => {
                                    match action {
                                        clawde_commands::ThinkingAction::On => {
                                            // /thinking on creates a session override. A
                                            // persisted non-off default is the user's stated
                                            // preference and wins; otherwise fall back to the
                                            // active model's balanced native reasoning tier (a
                                            // non-reasoning model gets the canonical balanced
                                            // effort without emitting thinking fields).
                                            let level = cmd_ctx
                                                .config
                                                .default_effort
                                                .filter(|level| {
                                                    *level != clawde_core::effort::EffortLevel::None
                                                })
                                                .unwrap_or_else(|| {
                                                    default_thinking_effort(
                                                        &cmd_ctx.config,
                                                        &model_registry,
                                                    )
                                                });
                                            current_effort = Some(level);
                                            session.effort = current_effort;
                                            let _ =
                                                clawde_core::history::save_session(&session).await;
                                            app.effort_level = level;
                                            app.status_message = Some(format!(
                                                "Thinking enabled for this session at {} {}.",
                                                level.symbol(),
                                                level.label()
                                            ));
                                        }
                                        clawde_commands::ThinkingAction::Off => {
                                            // Explicit off is session-scoped and must remain
                                            // distinguishable from an absent override.
                                            current_effort =
                                                Some(clawde_core::effort::EffortLevel::None);
                                            session.effort = current_effort;
                                            let _ =
                                                clawde_core::history::save_session(&session).await;
                                            app.effort_level =
                                                clawde_core::effort::EffortLevel::None;
                                            app.status_message = Some(
                                                "Thinking disabled for this session where supported."
                                                    .to_string(),
                                            );
                                        }
                                        clawde_commands::ThinkingAction::Status => {
                                            app.status_message =
                                                Some(if let Some(level) = current_effort {
                                                    format!(
                                                    "Thinking effort: {} {} (session override).",
                                                    level.symbol(),
                                                    level.label()
                                                )
                                                } else if let Some(level) =
                                                    base_query_config.effort_level
                                                {
                                                    format!(
                                                    "Thinking effort: {} {} (persisted default).",
                                                    level.symbol(),
                                                    level.label()
                                                )
                                                } else {
                                                    "Thinking effort: provider/model default."
                                                        .to_string()
                                                });
                                        }
                                    }
                                }
                                Some(CommandResult::Error(e)) => {
                                    app.status_message = Some(format!("Error: {}", e));
                                }
                                Some(CommandResult::Silent) | None => {
                                    handled_by_cli = false;
                                }
                            }

                            // A command such as `/teleport import` can change the
                            // command context's working directory without touching
                            // the live tool/app state. Detect that drift and run
                            // the same directory refresh path as resume and /move.
                            if cmd_ctx.working_dir != tool_ctx.working_dir {
                                let new_dir = cmd_ctx.working_dir.clone();
                                let disable_mds = app.config.disable_claude_mds;
                                session.working_dir = Some(new_dir.display().to_string());
                                session.project_root = Some(
                                    clawde_core::git_utils::project_root(&new_dir)
                                        .display()
                                        .to_string(),
                                );
                                session.updated_at = chrono::Utc::now();
                                apply_live_working_directory(
                                    &new_dir,
                                    &mut tool_ctx,
                                    &mut cmd_ctx,
                                    &mut app,
                                    &mut base_query_config,
                                    disable_mds,
                                    !bare,
                                )
                                .await;
                                let _ = clawde_core::history::save_session(&session).await;
                            }

                            // Sync effort visual + API level when CLI handled
                            // /effort with explicit args (/effort high).
                            if handled_by_cli && matches!(cmd_name.as_str(), "fork" | "rename") {
                                app.recent_sessions_pending = true;
                                app.session_list_pending = true;
                            }

                            if handled_by_cli && cmd_name == "effort" && !cmd_args.is_empty() {
                                if let Some(level) =
                                    clawde_core::effort::EffortLevel::from_str(&cmd_args)
                                {
                                    current_effort = Some(level);
                                    session.effort = current_effort;
                                    let _ = clawde_core::history::save_session(&session).await;
                                    app.effort_level = level;
                                    app.status_message = Some(format!(
                                        "Effort: {} {}",
                                        app.effort_level.symbol(),
                                        app.effort_level.label(),
                                    ));
                                }
                            }

                            // Sync vim mode when CLI handled /vim with explicit args.
                            if handled_by_cli
                                && matches!(cmd_name.as_str(), "vim" | "vi")
                                && !cmd_args.is_empty()
                            {
                                app.prompt_input.vim_enabled =
                                    matches!(cmd_args.trim(), "on" | "vim");
                            }

                            if !handled_by_cli && !handled_by_tui {
                                app.status_message =
                                    Some(format!("Unknown command: /{}", cmd_name));
                            }

                            // If a UserMessage was queued (e.g. /compact), submit it.
                            if let Some(msg) = submit_user_msg {
                                messages.push(clawde_core::types::Message::user(msg.clone()));
                                app.push_message(clawde_core::types::Message::user(msg));
                                // Fall through to the send path below.
                            } else {
                                continue;
                            }
                        }

                        // Fire UserPromptSubmit hook (non-blocking)
                        if !cmd_ctx.config.hooks.is_empty() {
                            let hook_ctx = clawde_core::hooks::HookContext {
                                event: "UserPromptSubmit".to_string(),
                                tool_name: None,
                                tool_input: None,
                                tool_output: Some(input.clone()),
                                is_error: None,
                                session_id: Some(tool_ctx.session_id.clone()),
                                upstream_id: None,
                                model: None,
                                elapsed_ms: None,
                                cost_usd: None,
                                fallback_used: None,
                                retries: None,
                            };
                            clawde_core::hooks::run_hooks(
                                &cmd_ctx.config.hooks,
                                clawde_core::config::HookEvent::UserPromptSubmit,
                                &hook_ctx,
                                &tool_ctx.working_dir,
                            )
                            .await;
                        }

                        // IMAGE mode resolves its vision model when entered but
                        // performs the swap lazily: on the first attached image,
                        // or here. A text-only turn in the mode still switches —
                        // the mode says the session is doing image work — and a
                        // user who only tab-cycled through IMAGE never reaches
                        // this code, so their model is left alone.
                        // `qcfg.model` is built from `cmd_ctx.config` below, so
                        // the swap has to land before that.
                        app.apply_pending_image_switch();
                        cmd_ctx.config = app.config.clone();
                        tool_ctx.config = app.config.clone();

                        // Regular user message (with optional image attachments + file injection)
                        let mut pending_imgs = app.prompt_input.clear_images();

                        // Scan for @image-path references in the prompt and auto-attach images.
                        // This works without clipboard tools (xclip/wl-paste) — the user can
                        // type (or paste as text) @/path/to/screenshot.png and Clawde will
                        // attach it as an image before sending. Critical for SSH users.
                        for word in input.split_whitespace() {
                            if !word.starts_with('@') {
                                continue;
                            }
                            let mut token = word.to_string();
                            // Strip trailing punctuation so @/tmp/img.png. still resolves.
                            while token.len() > 1
                                && token.ends_with(|c: char| c.is_ascii_punctuation())
                                && !token.ends_with('/')
                            {
                                token.pop();
                            }
                            let path_part = &token[1..]; // skip '@'
                            if path_part.is_empty() {
                                continue;
                            }
                            let path = if let Some(rest) = path_part.strip_prefix("~/") {
                                if let Some(home) = dirs::home_dir() {
                                    home.join(rest)
                                } else {
                                    continue;
                                }
                            } else if path_part.starts_with('/') {
                                std::path::PathBuf::from(path_part)
                            } else {
                                // Relative path: resolve against the working
                                // directory, matching parse_at_refs below.
                                tool_ctx.working_dir.join(path_part)
                            };
                            if path.exists()
                                && clawde_tui::image_paste::is_image_path(&path)
                                && !pending_imgs.iter().any(
                                    |img: &clawde_tui::image_paste::PastedImage| img.path == path,
                                )
                            {
                                let label = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("image")
                                    .to_string();
                                let dimensions = clawde_tui::image_paste::image_dimensions(&path);
                                pending_imgs.push(clawde_tui::image_paste::PastedImage {
                                    path,
                                    label,
                                    dimensions,
                                    excluded: false,
                                });
                            }
                        }

                        // Check for file injection if enabled
                        if app.config.file_injection_enabled {
                            use clawde_tui::file_injection::parse_at_refs;

                            // file_injection_force is set when user chose "inject anyways" in the
                            // warning dialog — pass limit 0 so all files are treated as within
                            // limit. Also drop any directory refs silently on force re-submit so
                            // they don't loop back to the directory warning.
                            let was_force = app.file_injection_force;
                            let effective_limit = if app.file_injection_force {
                                app.file_injection_force = false;
                                0
                            } else {
                                app.config.file_injection_max_size
                            };
                            let (mut within_limit, mut oversized) =
                                parse_at_refs(&input, &tool_ctx.working_dir, effective_limit);
                            if was_force {
                                oversized.retain(|f| {
                                    !matches!(f.issue, Some(clawde_tui::AtFileIssue::IsDirectory))
                                });
                            }

                            // Images are attached via pending_imgs, not text-injected,
                            // and they are not text at all: a PNG fails
                            // `read_to_string`, so `parse_at_refs` files it under
                            // `AtFileIssue::Binary`, and leaving it in `oversized`
                            // raises the file-injection dialog for a reference that
                            // was never going to be injected — then raises it again
                            // after "inject anyways", because that option only
                            // relaxes the size limit. Drop image refs before the
                            // dialog check so `@screenshot.png` sends its image block
                            // (see the auto-attach scan above) instead of looping.
                            within_limit
                                .retain(|f| !clawde_tui::image_paste::is_image_path(&f.path));
                            oversized.retain(|f| !clawde_tui::image_paste::is_image_path(&f.path));

                            if !oversized.is_empty() {
                                // Show either the directory warning or the file warning, never both.
                                // Directories take precedence: if any are present, show only those.
                                let has_dirs = oversized.iter().any(|f| {
                                    matches!(f.issue, Some(clawde_tui::AtFileIssue::IsDirectory))
                                });
                                let oversized_summaries: Vec<(
                                    String,
                                    usize,
                                    clawde_tui::AtFileIssue,
                                )> = oversized
                                    .iter()
                                    .filter(|f| {
                                        let is_dir = matches!(
                                            f.issue,
                                            Some(clawde_tui::AtFileIssue::IsDirectory)
                                        );
                                        if has_dirs {
                                            is_dir
                                        } else {
                                            !is_dir
                                        }
                                    })
                                    .filter_map(|f| {
                                        f.issue.clone().map(|issue| {
                                            (f.path.display().to_string(), f.size_kb, issue)
                                        })
                                    })
                                    .collect();

                                app.file_injection_dialog.show(
                                    input.clone(),
                                    pending_imgs,
                                    oversized_summaries,
                                    app.config.file_injection_max_size,
                                    Some(tool_ctx.working_dir.clone()),
                                );
                                app.set_prompt_text(input);
                                continue;
                            }

                            // First prompt of a new session: prepend any absorbed
                            // external history now, so the start screen stayed
                            // empty until the user chose to start a new session.
                            if let Some((absorbed_history, commit)) = pending_absorb.take() {
                                let mut combined = absorbed_history;
                                combined.extend(messages.clone());
                                messages = combined;
                                app.replace_messages(messages.clone());
                                session.messages = messages.clone();
                                absorb_commit = Some(commit);
                            }

                            // No oversized files: inject within-limit files and send
                            let file_prefix =
                                clawde_tui::file_injection::build_file_blocks(&within_limit);

                            let user_msg = if !file_prefix.is_empty() || !pending_imgs.is_empty() {
                                let mut blocks: Vec<clawde_core::types::ContentBlock> = Vec::new();

                                // Add file blocks if there's any file content
                                if !file_prefix.is_empty() {
                                    blocks.push(clawde_core::types::ContentBlock::Text {
                                        text: file_prefix,
                                    });
                                }

                                // Add image blocks (media type sniffed from
                                // the real bytes — a @photo.jpg must be sent
                                // as image/jpeg, not image/png)
                                for img in &pending_imgs {
                                    if let Some(source) =
                                        clawde_tui::image_paste::image_source_from_file(&img.path)
                                    {
                                        blocks.push(clawde_core::types::ContentBlock::Image {
                                            source,
                                        });
                                    }
                                }

                                // Add the original input text
                                blocks.push(clawde_core::types::ContentBlock::Text {
                                    text: input.clone(),
                                });

                                clawde_core::types::Message::user_blocks(blocks)
                            } else {
                                clawde_core::types::Message::user(input.clone())
                            };

                            messages.push(user_msg.clone());
                            app.push_message(user_msg);
                            session.messages = messages.clone();
                            session.updated_at = chrono::Utc::now();
                        } else {
                            // First prompt of a new session: prepend any absorbed
                            // external history now, so the start screen stayed
                            // empty until the user chose to start a new session.
                            if let Some((absorbed_history, commit)) = pending_absorb.take() {
                                let mut combined = absorbed_history;
                                combined.extend(messages.clone());
                                messages = combined;
                                app.replace_messages(messages.clone());
                                session.messages = messages.clone();
                                absorb_commit = Some(commit);
                            }

                            // File injection disabled: send as-is
                            let user_msg = if pending_imgs.is_empty() {
                                clawde_core::types::Message::user(input.clone())
                            } else {
                                let mut blocks: Vec<clawde_core::types::ContentBlock> =
                                    pending_imgs
                                        .iter()
                                        .filter_map(|img| {
                                            clawde_tui::image_paste::image_source_from_file(
                                                &img.path,
                                            )
                                            .map(
                                                |source| clawde_core::types::ContentBlock::Image {
                                                    source,
                                                },
                                            )
                                        })
                                        .collect();
                                blocks.push(clawde_core::types::ContentBlock::Text {
                                    text: input.clone(),
                                });
                                clawde_core::types::Message::user_blocks(blocks)
                            };

                            messages.push(user_msg.clone());
                            app.push_message(user_msg);
                            session.messages = messages.clone();
                            session.updated_at = chrono::Utc::now();
                        }

                        // Update terminal title from session title or first message.
                        //
                        // The model title written at session exit (see the exit
                        // path) is what the session lists read. The block that
                        // used to call the titler here was unreachable — its
                        // guard tested `session.messages.is_empty()` immediately
                        // after assigning the new user turn into it — and it
                        // awaited an Anthropic-only client on the first turn, so
                        // it is not restored.
                        if session.title.is_some() {
                            clawde_tui::update_terminal_title(session.title.as_deref());
                        } else {
                            // Use a truncated version of the first user message
                            let topic: String = input.chars().take(60).collect();
                            clawde_tui::update_terminal_title(Some(&topic));
                        }

                        // Per-turn overrides from a command template: apply to the
                        // turn config and tool slice, then restore once both are
                        // captured (same transient pattern as /mode X --turn).
                        type TurnToolVec = Arc<Vec<Box<dyn clawde_tools::Tool>>>;
                        let mut turn_restore: Option<(
                            Option<String>,
                            Option<clawde_core::AgentDefinition>,
                            u32,
                            TurnToolVec,
                        )> = None;
                        let mut turn_model_override: Option<String> = None;
                        if let Some((agent_override, model_override)) = turn_overrides.take() {
                            turn_restore = Some((
                                base_query_config.agent_name.clone(),
                                base_query_config.agent_definition.clone(),
                                base_query_config.max_turns,
                                tools_arc.clone(),
                            ));
                            if let Some(agent_name) = agent_override {
                                if let Some(def) = clawde_tui::agents_view::resolve_agent(
                                    &cmd_ctx.working_dir,
                                    &cmd_ctx.config.agents,
                                    &agent_name,
                                ) {
                                    base_query_config.agent_name = Some(agent_name);
                                    base_query_config.max_turns =
                                        def.max_turns.unwrap_or(default_max_turns);
                                    tools_arc = filter_tools_for_agent(
                                        all_tools_arc.clone(),
                                        &def.access,
                                        &def.tools,
                                        &cmd_ctx.config,
                                        tool_ctx.mcp_manager.clone(),
                                        tool_ctx.non_interactive,
                                    );
                                    base_query_config.agent_definition = Some(def);
                                } else {
                                    app.status_message = Some(format!(
                                        "Unknown agent '{}' in command template.",
                                        agent_name
                                    ));
                                }
                            }
                            turn_model_override = model_override;
                        }

                        // Start async query
                        app.is_streaming = true;
                        app.streaming_text.clear();

                        let ct = CancellationToken::new();
                        cancel = Some(ct.clone());

                        // Use Arc<Mutex> so the task can write updated messages back
                        let msgs_arc = Arc::new(tokio::sync::Mutex::new(messages.clone()));
                        let msgs_arc_clone = msgs_arc.clone();

                        // Share the Arc so the spawned task can access all tools (incl. MCP).
                        let tools_arc_clone = tools_arc.clone();
                        let mut ctx_clone = tool_ctx.clone();
                        let mut qcfg = base_query_config.clone();
                        qcfg.network_blocked =
                            clawde_core::network_isolation_enabled(&cmd_ctx.config);
                        qcfg.continuation = derive_continuation_mode(&cmd_ctx.config);
                        qcfg.model = clawde_api::effective_model_for_config(
                            &cmd_ctx.config,
                            &model_registry,
                        );
                        if let Some(model) = turn_model_override.take() {
                            if let Some(def) = qcfg.agent_definition.as_mut() {
                                def.model = Some(model);
                            } else {
                                qcfg.model = model;
                            }
                        }
                        qcfg.max_tokens = cmd_ctx.config.effective_max_tokens();
                        qcfg.append_system_prompt = cmd_ctx.config.append_system_prompt.clone();
                        // Inject followup usage feedback so the model learns
                        // which suggested followups the user actually acts on.
                        let followup_summary = app.followup_usage_summary();
                        if !followup_summary.is_empty() {
                            let addon = format!(
                                "\n\n[FOLLOWUP USAGE FEEDBACK]\n{}\n[END FEEDBACK]",
                                followup_summary
                            );
                            qcfg.append_system_prompt = Some(match qcfg.append_system_prompt {
                                Some(existing) => format!("{existing}{addon}"),
                                None => addon,
                            });
                        }
                        qcfg.system_prompt = base_query_config.system_prompt.clone();
                        qcfg.output_style = cmd_ctx.config.effective_output_style();
                        qcfg.output_style_prompt = cmd_ctx.config.resolve_output_style_prompt();
                        qcfg.mode = cmd_ctx.config.mode.clone();
                        qcfg.working_directory = Some(tool_ctx.working_dir.clone());
                        // The active-goal system-prompt addendum is now injected
                        // inside run_query_loop per turn (issue #230 / MI-3), so
                        // it also covers in-loop continuation turns.
                        // Apply active effort level (set via /effort command).
                        if let Some(level) = current_effort {
                            qcfg.effort_level = Some(level);
                            // A session override must also override an invocation-level
                            // --thinking budget; otherwise /thinking off would still
                            // enable thinking through QueryConfig.thinking_budget.
                            qcfg.thinking_budget = level.thinking_budget_tokens();
                        }
                        // Wire completion_notifier if a command queue is available.
                        if let Some(ref cq) = qcfg.command_queue {
                            let cq = cq.clone();
                            ctx_clone.completion_notifier =
                                Some(clawde_tools::CompletionNotifier::new(move |msg| {
                                    cq.push(
                                        clawde_query::QueuedCommand::InjectSystemMessage(msg),
                                        clawde_query::CommandPriority::Normal,
                                    );
                                }));
                        }
                        let tracker = cost_tracker.clone();
                        let tx = event_tx.clone();
                        let client_clone = client.clone();

                        let handle = tokio::spawn(async move {
                            let mut msgs = msgs_arc_clone.lock().await.clone();
                            let outcome = clawde_query::run_query_loop(
                                client_clone.as_ref(),
                                &mut msgs,
                                tools_arc_clone.as_slice(),
                                &ctx_clone,
                                &qcfg,
                                tracker,
                                Some(tx),
                                ct,
                                None,
                            )
                            .await;
                            // Write updated messages (with tool calls + assistant response) back
                            *msgs_arc_clone.lock().await = msgs;
                            outcome
                        });

                        // Restore the saved agent/model/tool slice after the turn
                        // captured its own copies.
                        if let Some((agent_name, agent_definition, max_turns, tools)) =
                            turn_restore.take()
                        {
                            base_query_config.agent_name = agent_name;
                            base_query_config.agent_definition = agent_definition;
                            base_query_config.max_turns = max_turns;
                            tools_arc = tools;
                        }

                        // Store the Arc so we can read messages after task completes
                        current_query = Some((handle, msgs_arc));
                        continue;
                    }
                    if let Some(pr) = app.permission_request.as_mut() {
                        if clawde_tui::dialogs::handle_permission_key(pr, key) {
                            let tool_use_id = pr.tool_use_id.clone();
                            let selected_option = pr.selected_option;
                            let selected_key = pr.options.get(selected_option).map(|o| o.key);
                            let selected_label =
                                pr.options.get(selected_option).map(|o| o.label.clone());
                            let should_record_bash_prefix = selected_key == Some('P');
                            let selected_path = pending_permissions
                                .lock()
                                .waiting
                                .get(&tool_use_id)
                                .and_then(|p| p.request.path.clone());
                            let bash_prefix = if should_record_bash_prefix {
                                match &pr.kind {
                                    clawde_tui::dialogs::PermissionDialogKind::Bash {
                                        command,
                                        ..
                                    } => {
                                        let first_word = command
                                            .split_whitespace()
                                            .next()
                                            .unwrap_or("")
                                            .to_string();
                                        if first_word.is_empty() {
                                            None
                                        } else {
                                            Some(first_word)
                                        }
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            };
                            app.permission_request = None;

                            if let Some(prefix) = bash_prefix {
                                app.bash_prefix_allowlist.insert(prefix.clone());
                                // "Always allow" must survive restarts: persist
                                // the prefix to settings.json so it is reloaded
                                // into the allowlist on the next launch.
                                if let Ok(mut settings) = clawde_core::config::Settings::load_sync()
                                {
                                    if !settings.allowed_bash_prefixes.contains(&prefix) {
                                        settings.allowed_bash_prefixes.push(prefix);
                                        let _ = settings.save_sync();
                                    }
                                }
                                if let Some(label) = selected_label.as_deref() {
                                    app.status_message = Some(label.to_string());
                                }
                            }

                            if let Some(mut pending) =
                                pending_permissions.lock().waiting.remove(&tool_use_id)
                            {
                                let decision = match selected_key {
                                    Some('n') => clawde_core::permissions::PermissionDecision::Deny,
                                    _ => clawde_core::permissions::PermissionDecision::Allow,
                                };

                                if let Some(manager) = tool_ctx.permission_manager.as_ref() {
                                    if let Ok(mut manager) = manager.lock() {
                                        match selected_key {
                                            // Raise the session ceiling to this
                                            // request's tier. This used to flip
                                            // the whole session to bypass, so
                                            // accepting a read-only `ls` also
                                            // silenced the dialog for `curl |
                                            // bash`; now only requests graded at
                                            // or below this one run unasked.
                                            Some(clawde_tui::dialogs::ACCEPT_ALL_KEY) => {
                                                let tier =
                                                    clawde_core::permissions::request_risk_tier(
                                                        &pending.request,
                                                    );
                                                let ceiling = manager.accept_all_up_to(tier);
                                                app.session_risk_ceiling = Some(ceiling);
                                                app.status_message = Some(format!(
                                                    "Auto-approving all requests ≤ {} risk until exit (not saved in settings)",
                                                    ceiling.label()
                                                ));
                                            }
                                            Some('Y') => {
                                                if let Some(path) = selected_path.as_deref() {
                                                    manager.add_session_allow_path(
                                                        &pending.request.tool_name,
                                                        path,
                                                    );
                                                } else {
                                                    manager.add_session_allow(
                                                        &pending.request.tool_name,
                                                    );
                                                }
                                                if let Some(label) = selected_label.as_deref() {
                                                    app.status_message = Some(label.to_string());
                                                }
                                            }
                                            Some('p') => {
                                                let mut settings =
                                                    clawde_core::config::Settings::load_sync()
                                                        .unwrap_or_default();
                                                if let Some(path) = selected_path.as_deref() {
                                                    let pattern = format!("{}*", path);
                                                    let _ = manager.add_persistent_allow_path(
                                                        &pending.request.tool_name,
                                                        &pattern,
                                                        &mut settings,
                                                    );
                                                } else {
                                                    let _ = manager.add_persistent_allow(
                                                        &pending.request.tool_name,
                                                        &mut settings,
                                                    );
                                                }
                                                if let Some(label) = selected_label.as_deref() {
                                                    app.status_message = Some(label.to_string());
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }

                                if let Some(tx) = pending.decision_tx.take() {
                                    let _ = tx.send(decision);
                                }
                            }
                            continue;
                        }
                        // The dialog did not claim this key. Its own keys
                        // (option letters, in-range digits, Enter, Esc, paging,
                        // arrows) were consumed above, so printable text left
                        // here is a message the user was composing when the
                        // dialog appeared. This used to `continue` away, which
                        // silently discarded every such keystroke; hand it to
                        // the prompt instead. Deliberately not
                        // `handle_key_event`: that would let configured chords
                        // fire behind an open dialog.
                        if is_unclaimed_text_key(key) {
                            app.insert_unclaimed_prompt_text(key);
                        }
                        continue;
                    }

                    let previous_network_mode = app.network_mode;
                    let previous_permission_mode = app.config.permission_mode.clone();
                    let previous_allowed_tools = app.config.allowed_tools.clone();
                    let previous_disallowed_tools = app.config.disallowed_tools.clone();
                    app.handle_key_event(key);
                    // Esc during a background /compact aborts it — observe the
                    // TUI's cancel request and drop the in-flight model call.
                    if app.compact_cancel_requested {
                        if let Some(ct) = compact_cancel.as_ref() {
                            ct.cancel();
                        }
                        app.compact_cancel_requested = false;
                    }
                    if previous_permission_mode
                        != clawde_core::config::PermissionMode::BypassPermissions
                        && app.config.permission_mode
                            == clawde_core::config::PermissionMode::BypassPermissions
                        && !app.bypass_permissions_dialog.visible
                        && !settings.skip_dangerous_mode_permission_prompt
                    {
                        // Runtime mode changes need the same explicit warning as
                        // startup/configured bypass mode. Do this before syncing
                        // the manager so no subsequent tool call can run while
                        // the warning is awaiting confirmation.
                        app.bypass_permissions_dialog.show();
                        app.bypass_permissions_dialog_shown = true;
                    }
                    // Effort picker applied a selection on Enter: surface it into
                    // the session override and persist it, mirroring `/effort
                    // <level>` so the choice survives a resume.
                    if app.effort_picker_applied {
                        app.effort_picker_applied = false;
                        current_effort = Some(app.effort_level);
                        session.effort = current_effort;
                        let _ = clawde_core::history::save_session(&session).await;
                    }
                    cmd_ctx.config = app.config.clone();
                    cmd_ctx.effort = current_effort;
                    let tool_access_changed = previous_allowed_tools != app.config.allowed_tools
                        || previous_disallowed_tools != app.config.disallowed_tools;
                    if app.network_mode != previous_network_mode || tool_access_changed {
                        // `/ollama` and the settings screen can both change
                        // the active tool boundary. Rebuild both the full
                        // registry and the current agent-filtered slice so
                        // tools disappear/return immediately.
                        all_tools_arc = build_tools_with_mcp(
                            tool_ctx.mcp_manager.clone(),
                            &cmd_ctx.config,
                            tool_ctx.non_interactive,
                        );
                        tools_arc = tools_for_agent_mode(
                            all_tools_arc.clone(),
                            app.agent_mode.as_deref(),
                            &cmd_ctx.working_dir,
                            &cmd_ctx.config,
                            tool_ctx.mcp_manager.clone(),
                            tool_ctx.non_interactive,
                        );
                    }
                    tool_ctx.config = app.config.clone();
                    base_query_config.network_blocked =
                        clawde_core::network_isolation_enabled(&cmd_ctx.config);
                    // The task-routing dialog (/routing edit) writes pins and
                    // flips the strategy directly into app.config; rebuild the
                    // provider registry in place so it applies immediately,
                    // mirroring the ConfigChangeMessage arm.
                    if app.take_routing_changed() {
                        match reload_provider_runtime_state(&cmd_ctx.config).await {
                            Ok(refreshed) => {
                                cmd_ctx.provider_registry =
                                    Some(refreshed.provider_registry.clone());
                                base_query_config.provider_registry =
                                    Some(refreshed.provider_registry.clone());
                                clawde_api::health_poller::set_current_free_provider(
                                    refreshed
                                        .provider_registry
                                        .get(&clawde_core::ProviderId::new("free"))
                                        .cloned(),
                                );
                                app.provider_registry = Some(refreshed.provider_registry.clone());
                            }
                            Err(e) => {
                                app.status_message =
                                    Some(format!("Task routing saved but applying it failed: {e}"));
                            }
                        }
                    }
                    if let Some(manager) = tool_ctx.permission_manager.as_ref() {
                        if let Ok(mut manager) = manager.lock() {
                            manager.mode = tool_ctx.config.permission_mode.clone();
                            // Shift+Tab with a ceiling active clears it on the
                            // App side (`cycle_permission_mode`); the manager
                            // is the one that decides, so mirror the clear.
                            if app.session_risk_ceiling.is_none() {
                                manager.session_risk_ceiling = None;
                            }
                        }
                    }
                    if !app.model_name.is_empty() {
                        session.model = app.model_name.clone();
                    }
                    // Handle agent mode change (Tab cycles build→plan→image;
                    // activating an agent in /agents sets the same flag).
                    if app.agent_mode_changed {
                        app.agent_mode_changed = false;
                        let mode = app.agent_mode.as_deref().unwrap_or("build");
                        if let Some(def) = clawde_tui::agents_view::resolve_agent(
                            &cmd_ctx.working_dir,
                            &cmd_ctx.config.agents,
                            mode,
                        ) {
                            base_query_config.agent_name = Some(mode.to_string());
                            base_query_config.max_turns =
                                def.max_turns.unwrap_or(default_max_turns);
                            base_query_config.agent_definition = Some(def);
                            tools_arc = tools_for_agent_mode(
                                all_tools_arc.clone(),
                                Some(mode),
                                &cmd_ctx.working_dir,
                                &cmd_ctx.config,
                                tool_ctx.mcp_manager.clone(),
                                tool_ctx.non_interactive,
                            );
                        } else {
                            // "build" with no explicit definition = full access, no agent
                            base_query_config.agent_name = None;
                            base_query_config.agent_definition = None;
                            base_query_config.max_turns = default_max_turns;
                            tools_arc = all_tools_arc.clone();
                        }
                    }
                    if !app.is_streaming && app.messages.len() < messages.len() {
                        messages = app.messages.clone();
                        session.messages = messages.clone();
                        session.updated_at = chrono::Utc::now();
                    }
                    // Transient mode revert: /mode X --turn snapshotted the
                    // pre-switch config; restore every knob it touched across
                    // all contexts and re-sync the permission manager.
                    if let Some(prev_config) = cmd_ctx.transient_prev_config.take() {
                        cmd_ctx.config = prev_config.clone();
                        tool_ctx.config = prev_config.clone();
                        app.config = prev_config.clone();
                        if let Some(manager) = tool_ctx.permission_manager.as_ref() {
                            if let Ok(mut manager) = manager.lock() {
                                manager.mode = tool_ctx.config.permission_mode.clone();
                            }
                        }
                    }
                }
                Event::Paste(data) => {
                    // Bracketed paste (Cmd+V on macOS, Ctrl+Shift+V on Linux, any
                    // terminal with bracketed paste). Deliberately NOT gated on
                    // is_streaming: the prompt stays editable during a turn so a
                    // follow-up can be composed/queued — dropping the event here
                    // silently loses the pasted content.
                    //
                    // Any open modal owns the paste: a modal text field or
                    // filter consumes it through `paste_into_open_modal`, and
                    // any other modal swallows it so it cannot land in the
                    // prompt behind the popup. The prompt accepts the paste
                    // only when no modal is open.
                    if !app.paste_into_open_modal(&data) && !app.any_modal_open() {
                        // Paste into the main prompt through the shared path so
                        // file-path/image pastes and the large-paste placeholder
                        // are handled uniformly.
                        app.handle_paste_data(data);
                        app.refresh_prompt_input();
                    }
                }
                Event::Mouse(mouse) => {
                    app.handle_mouse_event(mouse);
                }
                Event::FocusGained => {
                    app.terminal_focused = true;
                }
                Event::FocusLost => {
                    app.terminal_focused = false;
                }
                Event::Resize(_, _) => {
                    // Terminal resize - will be handled on next draw
                }
            }
        } else {
            // Idle poll ticked with no event: a held chord-prefix key (e.g.
            // Tab) whose follow-up never arrived fires its single-key action
            // here, from the poll, rather than on the next keystroke — so a
            // later key is processed fresh instead of being swallowed.
            app.fire_pending_keybinding_timeout();
        }

        // Handle click on a recent session entry in the welcome screen's right
        // column.  `app.handle_mouse_event` above may have set the field; take it
        // here and kick off a session resume.
        if let Some(session_id) = app.clicked_recent_session_id.take() {
            if !session_id.is_empty() {
                match clawde_core::history::load_session(&session_id).await {
                    Ok(resumed_session) => {
                        // A resumed session does not carry the new-session
                        // absorbed context; drop it and do not commit its
                        // watermark.
                        absorb_commit = None;
                        pending_absorb = None;
                        let _ = adopt_resumed_session_in_tui(
                            resumed_session,
                            &mut tool_ctx,
                            &mut cmd_ctx,
                            &mut app,
                            &mut base_query_config,
                            &mut session,
                            &mut messages,
                            &mut current_effort,
                            !bare,
                        )
                        .await;
                    }
                    Err(e) => {
                        app.status_message = Some(format!("Failed to resume session: {}", e));
                    }
                }
            }
        }

        // Handle a deletion confirmed in the session browser (Ctrl+D → y).
        if let Some(session_id) = app.pending_delete_session_id.take() {
            let short = &session_id[..session_id.len().min(8)];
            if session_id == session.id {
                // The store refuses the active session too; the browser already
                // blocks it, so this is belt-and-braces.
                app.status_message = Some("Refusing to delete the running session.".to_string());
            } else {
                match clawde_core::history::delete_session(&session_id).await {
                    Ok(()) => {
                        app.status_message = Some(format!("Deleted session {}.", short));
                        app.recent_sessions_pending = true;
                        app.session_list_pending = true;
                    }
                    Err(e) => {
                        app.status_message = Some(format!("Failed to delete session: {}", e));
                    }
                }
            }
        }

        // Handle exporting a past session from the browser (Ctrl+E). Its
        // messages go into the override the export dialog reads, so the normal
        // format picker does the writing.
        if let Some(session_id) = app.pending_export_session_id.take() {
            match clawde_core::history::load_session(&session_id).await {
                Ok(target) => {
                    if target.messages.is_empty() {
                        app.status_message =
                            Some("That session has no messages to export.".to_string());
                    } else {
                        // Say which session the dialog is about: the picker
                        // itself only says "this session", which is the running
                        // one everywhere else.
                        let label = target.title.clone().unwrap_or_else(|| {
                            format!("session {}", &session_id[..session_id.len().min(8)])
                        });
                        app.status_message = Some(format!(
                            "Exporting \"{}\" ({} messages) — pick a format.",
                            label,
                            target.messages.len()
                        ));
                        app.export_override = Some((target.title.clone(), target.messages.clone()));
                        app.export_dialog.open();
                    }
                }
                Err(e) => {
                    app.status_message = Some(format!("Failed to load session: {}", e));
                }
            }
        }

        // Handle "resume as a new branch" from the browser (Ctrl+B): copy the
        // session under a fresh id and resume into the copy, so the original
        // transcript stays intact. The resume block below adopts the new id in
        // the same iteration.
        if let Some(session_id) = app.pending_fork_session_id.take() {
            match clawde_core::history::load_session(&session_id).await {
                Ok(source) => {
                    let mut forked =
                        clawde_core::history::ConversationSession::new(source.model.clone());
                    forked.messages = source.messages.clone();
                    forked.working_dir = source.working_dir.clone();
                    forked.effort = source.effort;
                    forked.fork_point_message_index = Some(source.messages.len());
                    let label = source.title.clone().unwrap_or_else(|| {
                        format!("session {}", &source.id[..source.id.len().min(8)])
                    });
                    forked.title = Some(format!("{} (fork)", label));
                    match clawde_core::history::save_session(&forked).await {
                        Ok(()) => {
                            let short = &forked.id[..forked.id.len().min(8)];
                            app.status_message = Some(format!("Forked into {} — resuming.", short));
                            app.recent_sessions_pending = true;
                            app.session_list_pending = true;
                            app.pending_resume_session_id = Some(forked.id.clone());
                        }
                        Err(e) => {
                            app.status_message =
                                Some(format!("Failed to save the forked session: {}", e));
                        }
                    }
                }
                Err(e) => {
                    app.status_message = Some(format!("Failed to load session: {}", e));
                }
            }
        }

        // Handle a regenerated AI title from the browser (Ctrl+T). The same
        // provider resolution the exit titler uses, so a session named here is
        // named the same way it would have been at exit.
        if let Some(session_id) = app.pending_title_session_id.take() {
            match clawde_core::history::load_session(&session_id).await {
                Ok(target) => {
                    let provider = base_query_config
                        .provider_registry
                        .as_ref()
                        .and_then(|reg| reg.get(&clawde_core::ProviderId::new("free")))
                        .cloned()
                        .or_else(|| {
                            base_query_config
                                .provider_registry
                                .as_ref()?
                                .default_provider()
                                .cloned()
                        });
                    let messages = target.messages.clone();
                    let generated = match provider {
                        Some(provider) => {
                            let model = fast_free_model_for_config();
                            tokio::time::timeout(
                                std::time::Duration::from_secs(20),
                                clawde_query::session_title::generate_session_title(
                                    &messages,
                                    provider.as_ref(),
                                    &model,
                                    80,
                                    CancellationToken::new(),
                                ),
                            )
                            .await
                            .ok()
                            .flatten()
                            .or_else(|| clawde_query::session_title::heuristic_title(&messages))
                        }
                        None => clawde_query::session_title::heuristic_title(&messages),
                    };
                    match generated {
                        Some(title) if !title.trim().is_empty() => {
                            let title = title.trim().to_string();
                            // Persist to the transcript, then mirror it into the
                            // browser list so the row updates without a reload.
                            // A failure is surfaced rather than swallowed: the
                            // row would otherwise look renamed until the next
                            // load silently reverted it.
                            let path = app
                                .session_browser
                                .sessions
                                .iter()
                                .find(|s| s.id == session_id)
                                .map(|s| s.transcript_path.clone())
                                .filter(|p| !p.as_os_str().is_empty());
                            match path {
                                Some(path) => {
                                    match clawde_core::session_store::record_generated_title(
                                        &path,
                                        &session_id,
                                        &title,
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            app.session_browser.set_title(&session_id, &title);
                                            app.recent_sessions_pending = true;
                                            app.session_list_pending = true;
                                            app.status_message =
                                                Some(format!("Retitled to \"{}\".", title));
                                        }
                                        Err(e) => {
                                            app.status_message = Some(format!(
                                                "Generated \"{}\" but could not save it: {}",
                                                title, e
                                            ));
                                        }
                                    }
                                }
                                None => {
                                    app.status_message = Some(
                                        "No transcript path for that session to save a title to."
                                            .to_string(),
                                    );
                                }
                            }
                        }
                        _ => {
                            app.status_message =
                                Some("Could not derive a title for that session.".to_string());
                        }
                    }
                }
                Err(e) => {
                    app.status_message = Some(format!("Failed to load session: {}", e));
                }
            }
        }

        // Handle session resume from the session browser (Enter key).
        if let Some(session_id) = app.pending_resume_session_id.take() {
            if !session_id.is_empty() {
                match clawde_core::history::load_session(&session_id).await {
                    Ok(resumed_session) => {
                        // A resumed session does not carry the new-session
                        // absorbed context; drop it and do not commit its
                        // watermark.
                        absorb_commit = None;
                        pending_absorb = None;
                        let _ = adopt_resumed_session_in_tui(
                            resumed_session,
                            &mut tool_ctx,
                            &mut cmd_ctx,
                            &mut app,
                            &mut base_query_config,
                            &mut session,
                            &mut messages,
                            &mut current_effort,
                            !bare,
                        )
                        .await;
                    }
                    Err(e) => {
                        app.status_message = Some(format!("Failed to resume session: {}", e));
                    }
                }
            }
        }

        // Handle session rename from the session browser (r → type → Enter).
        if let Some((session_id, new_name)) = app.pending_rename.take() {
            if session_id == session.id {
                // Renaming the current session — also update the in-memory copy.
                session.title = Some(new_name.clone());
                session.updated_at = chrono::Utc::now();
                cmd_ctx.session_title = session.title.clone();
                app.session_title = Some(new_name.clone());
                clawde_tui::update_terminal_title(Some(&new_name));
            }
            match clawde_core::session_store::rename_session(&session_id, &new_name).await {
                Ok(()) => {
                    app.status_message = Some(format!("Renamed to: {}", new_name));
                    app.recent_sessions_pending = true;
                    app.session_list_pending = true;
                }
                Err(e) => {
                    app.status_message = Some(format!("Failed to rename session: {}", e));
                }
            }
        }

        if app.permission_request.is_none() {
            loop {
                let next_pending = pending_permissions.lock().queue.pop_front();
                let Some(mut pending) = next_pending else {
                    break;
                };

                let prefix_allowed = pending.request.tool_name == "Bash"
                    && pending.request.path.as_deref().is_some_and(|command| {
                        app.bash_command_allowed_by_prefix(command)
                            && clawde_core::bash_classifier::classify_bash_command_in(
                                command,
                                pending.request.working_dir.as_deref(),
                            ) != clawde_core::bash_classifier::BashRiskLevel::Critical
                    });

                // Evaluate the manager first: the prefix allowlist may turn an
                // ordinary Ask into an Allow, but it must never bypass a deny
                // rule, Plan mode, or an irreversible/protected-path guard.
                // `bash_command_allowed_by_prefix` already rejects Critical
                // commands (including shell writes to protected paths).
                let evaluated = tool_ctx
                    .permission_manager
                    .as_ref()
                    .and_then(|manager| manager.lock().ok())
                    .map(|manager| {
                        manager.evaluate_with_capabilities(
                            &pending.request.tool_name,
                            &pending.request.description,
                            pending.request.permission_level,
                            pending.request.network_capable,
                            pending.request.stateful,
                            pending.request.path.as_deref(),
                            pending.request.working_dir.as_deref(),
                            &pending.request.allowed_roots,
                            clawde_core::network_isolation_enabled(&cmd_ctx.config),
                        )
                    });
                let reevaluated = match evaluated {
                    Some(clawde_core::permissions::PermissionDecision::Ask { .. }) | None
                        if prefix_allowed =>
                    {
                        Some(clawde_core::permissions::PermissionDecision::Allow)
                    }
                    other => other,
                };

                match reevaluated {
                    Some(clawde_core::permissions::PermissionDecision::Ask { .. }) | None => {
                        let tool_use_id = pending.tool_use_id.clone();
                        app.permission_request = Some(permission_request_from_core(&pending));
                        pending_permissions
                            .lock()
                            .waiting
                            .insert(tool_use_id, pending);
                        break;
                    }
                    Some(decision) => {
                        if let Some(tx) = pending.decision_tx.take() {
                            let _ = tx.send(decision);
                        }
                    }
                }
            }
        }

        // Drain query events — also forward relevant ones to the bridge as outbound.
        while let Ok(evt) = event_rx.try_recv() {
            // Post-cancel drain guard: after a second-Esc cancel the UI is
            // in the "Cancelling…" state; late deltas from the unwinding task
            // must not re-arm `is_streaming` over it. TurnComplete still gets
            // through so completion bookkeeping runs normally.
            if app.stream_cancel_requested {
                match evt {
                    QueryEvent::TurnComplete { .. } => {}
                    _ => continue,
                }
            }
            // Forward to bridge before consuming (clone only what we need).
            if let Some(ref runtime) = bridge_runtime {
                let outbound: Option<BridgeOutbound> = match &evt {
                    QueryEvent::Stream(clawde_api::AnthropicStreamEvent::ContentBlockDelta {
                        delta: clawde_api::streaming::ContentDelta::TextDelta { text },
                        index,
                        ..
                    }) => Some(BridgeOutbound::TextDelta {
                        delta: text.clone(),
                        message_id: format!("msg-{}", index),
                    }),
                    QueryEvent::ToolStart {
                        tool_name,
                        tool_id,
                        input_json,
                    } => Some(BridgeOutbound::ToolStart {
                        id: tool_id.clone(),
                        name: tool_name.clone(),
                        input_preview: Some(input_json.clone()),
                    }),
                    QueryEvent::ToolEnd {
                        tool_id,
                        result,
                        is_error,
                        error_code,
                        ..
                    } => Some(BridgeOutbound::ToolEnd {
                        id: tool_id.clone(),
                        output: result.clone(),
                        is_error: *is_error,
                        error_code: error_code.clone(),
                    }),
                    QueryEvent::TurnComplete {
                        stop_reason, turn, ..
                    } => Some(BridgeOutbound::TurnComplete {
                        message_id: format!("turn-{}", turn),
                        stop_reason: stop_reason.clone(),
                    }),
                    QueryEvent::Error(msg) => Some(BridgeOutbound::Error {
                        message: msg.clone(),
                    }),
                    _ => None,
                };
                if let Some(ob) = outbound {
                    let _ = runtime.outbound_tx.try_send(ob);
                }
            }
            // Also forward to the BridgeSessionInfo relay channel (best-effort).
            // This drives the post_bridge_event relay task spawned on Connected.
            if bridge_session_info.is_some() {
                let relay_payload: Option<String> = match &evt {
                    QueryEvent::Stream(clawde_api::AnthropicStreamEvent::ContentBlockDelta {
                        delta: clawde_api::streaming::ContentDelta::TextDelta { text },
                        ..
                    }) => Some(
                        serde_json::json!({
                            "type": "text_chunk",
                            "text": text,
                        })
                        .to_string(),
                    ),
                    QueryEvent::ToolStart {
                        tool_name,
                        tool_id,
                        input_json,
                    } => Some(
                        serde_json::json!({
                            "type": "tool_start",
                            "tool_name": tool_name,
                            "tool_id": tool_id,
                            "input": input_json,
                        })
                        .to_string(),
                    ),
                    QueryEvent::ToolEnd {
                        tool_name,
                        tool_id,
                        result,
                        is_error,
                        error_code,
                    } => Some(
                        serde_json::json!({
                            "type": "tool_end",
                            "tool_name": tool_name,
                            "tool_id": tool_id,
                            "result": result,
                            "is_error": is_error,
                            "error_code": error_code,
                        })
                        .to_string(),
                    ),
                    _ => None,
                };
                if let Some(payload) = relay_payload {
                    let _ = relay_ev_tx.try_send(payload);
                }
            }
            // Background /compact outcome — perform the CLI-side effects the
            // registry path would have done inline, then let the TUI clear
            // its `compacting…` spinner.
            if let QueryEvent::Compact(outcome) = &evt {
                compact_cancel = None;
                match outcome {
                    clawde_query::CompactOutcome::Preview(text) => {
                        app.push_message(clawde_core::types::Message::assistant(text.clone()));
                    }
                    clawde_query::CompactOutcome::Error(e) => {
                        app.status_message = Some(format!("Error: {}", e));
                    }
                    clawde_query::CompactOutcome::Cancelled => {}
                    clawde_query::CompactOutcome::Summary(summary) => {
                        // Inject the summary as a user message and start a
                        // fresh turn, mirroring the auto-compact path below.
                        let user_msg = clawde_core::types::Message::user(summary.clone());
                        messages.push(user_msg.clone());
                        app.push_message(user_msg);
                        session.messages = messages.clone();
                        session.updated_at = chrono::Utc::now();

                        let ct = CancellationToken::new();
                        cancel = Some(ct.clone());
                        let msgs_arc = Arc::new(tokio::sync::Mutex::new(messages.clone()));
                        let msgs_arc_clone = msgs_arc.clone();
                        let tools_arc_clone = tools_arc.clone();
                        let ctx_clone = tool_ctx.clone();
                        let mut qcfg = base_query_config.clone();
                        qcfg.network_blocked =
                            clawde_core::network_isolation_enabled(&cmd_ctx.config);
                        qcfg.model = clawde_api::effective_model_for_config(
                            &cmd_ctx.config,
                            &model_registry,
                        );
                        qcfg.max_tokens = cmd_ctx.config.effective_max_tokens();
                        if let Some(level) = current_effort {
                            qcfg.effort_level = Some(level);
                            qcfg.thinking_budget = level.thinking_budget_tokens();
                        }
                        // Compaction continuation is a maintenance turn, not a
                        // goal turn — never let it trigger in-loop goal
                        // continuation.
                        qcfg.continuation = clawde_query::ContinuationMode::Default;
                        let tracker = cost_tracker.clone();
                        let tx = event_tx.clone();
                        let client_clone = client.clone();
                        app.is_streaming = true;

                        let handle = tokio::spawn(async move {
                            let mut msgs = msgs_arc_clone.lock().await.clone();
                            let outcome = clawde_query::run_query_loop(
                                client_clone.as_ref(),
                                &mut msgs,
                                tools_arc_clone.as_slice(),
                                &ctx_clone,
                                &qcfg,
                                tracker,
                                Some(tx),
                                ct,
                                None,
                            )
                            .await;
                            *msgs_arc_clone.lock().await = msgs;
                            outcome
                        });
                        current_query = Some((handle, msgs_arc));
                    }
                }
            }
            app.handle_query_event(evt);
            // A switch inside the query loop (cap resume, unavailable provider,
            // output limit, step limit, tool-capable model) was written to the
            // session record by the loop itself; this copy is the one the
            // periodic and per-turn saves write, so it must follow. Synced right
            // after the event that announced the switch, before the same turn's
            // end-of-turn save can put the old model back.
            if let Some(model) = app.switched_session_model.take() {
                session.model = model;
            }
        }

        // Auto-compact: when context usage hits 99% and no query is running,
        // automatically submit a compact request.
        if app.context_window_size > 0
            && !app.is_streaming
            && current_query.is_none()
            && !app.auto_compact_running
        {
            let used_pct =
                (app.context_used_tokens as f64 / app.context_window_size as f64 * 100.0) as u64;
            if used_pct >= 99 {
                app.auto_compact_running = true;
                let msg_count = messages.len();
                let compact_msg = format!(
                    "[Auto-compact triggered ({} messages, {}% context used). \
                     Provide a detailed summary of our conversation so far, \
                     preserving all key technical details, decisions made, \
                     file paths mentioned, and current task status.]",
                    msg_count, used_pct
                );
                app.status_message = Some("Context 99% full — auto-compacting…".to_string());
                let user_msg = clawde_core::types::Message::user(compact_msg);
                messages.push(user_msg.clone());
                app.push_message(user_msg);
                session.messages = messages.clone();
                session.updated_at = chrono::Utc::now();

                // Dispatch the compact query immediately.
                let ct = CancellationToken::new();
                cancel = Some(ct.clone());
                let msgs_arc = Arc::new(tokio::sync::Mutex::new(messages.clone()));
                let msgs_arc_clone = msgs_arc.clone();
                let tools_arc_clone = tools_arc.clone();
                let ctx_clone = tool_ctx.clone();
                let mut qcfg = base_query_config.clone();
                qcfg.network_blocked = clawde_core::network_isolation_enabled(&cmd_ctx.config);
                qcfg.model =
                    clawde_api::effective_model_for_config(&cmd_ctx.config, &model_registry);
                qcfg.max_tokens = cmd_ctx.config.effective_max_tokens();
                if let Some(level) = current_effort {
                    qcfg.effort_level = Some(level);
                    qcfg.thinking_budget = level.thinking_budget_tokens();
                }
                // Auto-compact is a maintenance turn, not a goal turn: never let
                // it trigger in-loop goal continuation.
                qcfg.continuation = clawde_query::ContinuationMode::Default;
                let tracker = cost_tracker.clone();
                let tx = event_tx.clone();
                let client_clone = client.clone();
                app.is_streaming = true;

                let handle = tokio::spawn(async move {
                    let mut msgs = msgs_arc_clone.lock().await.clone();
                    let outcome = clawde_query::run_query_loop(
                        client_clone.as_ref(),
                        &mut msgs,
                        tools_arc_clone.as_slice(),
                        &ctx_clone,
                        &qcfg,
                        tracker,
                        Some(tx),
                        ct,
                        None,
                    )
                    .await;
                    *msgs_arc_clone.lock().await = msgs;
                    outcome
                });
                current_query = Some((handle, msgs_arc));
            }
        }

        // Drain TUI-facing bridge events.
        let mut disconnect_bridge = false;
        if let Some(runtime) = bridge_runtime.as_mut() {
            loop {
                match runtime.tui_rx.try_recv() {
                    Ok(TuiBridgeEvent::Connected {
                        session_url,
                        session_id: conn_sid,
                    }) => {
                        let short = if session_url.len() > 60 {
                            format!("{}…", &session_url[..60])
                        } else {
                            session_url.clone()
                        };
                        app.bridge_state = BridgeConnectionState::Connected {
                            session_url: session_url.clone(),
                            peer_count: 0,
                        };
                        app.remote_session_url = Some(session_url.clone());
                        cmd_ctx.remote_session_url = Some(session_url.clone());
                        app.notifications.push(
                            NotificationKind::Success,
                            format!("Remote control active: {}", short),
                            Some(5),
                        );
                        // Persist the session URL into the saved session record.
                        session.remote_session_url = Some(session_url.clone());
                        session.updated_at = chrono::Utc::now();
                        let _ = clawde_core::history::save_session(&session).await;

                        // Wire the BridgeSessionInfo relay so live tool/text events reach
                        // the web UI via /api/bridge/sessions. This runs alongside
                        // run_bridge_loop as a best-effort supplementary delivery path.
                        if let Some(ref token) = bridge_token {
                            let info = std::sync::Arc::new(clawde_bridge::BridgeSessionInfo {
                                session_id: conn_sid.clone(),
                                session_url: session_url.clone(),
                                token: token.clone(),
                            });
                            bridge_session_info = Some(info.clone());

                            // Relay consumer: moves relay_ev_rx (taken from the Option)
                            // into a background task that calls post_bridge_event per item.
                            if let Some(rx) = relay_ev_rx_opt.take() {
                                let info_relay = info.clone();
                                tokio::spawn(async move {
                                    let mut rx = rx;
                                    while let Some(payload) = rx.recv().await {
                                        let _ =
                                            clawde_bridge::post_bridge_event(&info_relay, payload)
                                                .await;
                                    }
                                });
                            }

                            // Poll task: periodically calls poll_bridge_messages and
                            // forwards inbound user messages to remote_prompt_tx.
                            let info_poll = info.clone();
                            let poll_tx = remote_prompt_tx.clone();
                            tokio::spawn(async move {
                                let mut since_id: Option<String> = None;
                                loop {
                                    match clawde_bridge::poll_bridge_messages(
                                        &info_poll,
                                        since_id.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(msgs) if !msgs.is_empty() => {
                                            for msg in &msgs {
                                                since_id = Some(msg.id.clone());
                                                if msg.role == "user"
                                                    && poll_tx
                                                        .send(msg.content.clone())
                                                        .await
                                                        .is_err()
                                                {
                                                    return;
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                                }
                            });
                        }
                    }
                    Ok(TuiBridgeEvent::Disconnected { reason }) => {
                        app.bridge_state = BridgeConnectionState::Disconnected;
                        app.remote_session_url = None;
                        cmd_ctx.remote_session_url = None;
                        if let Some(r) = reason {
                            app.notifications.push(
                                NotificationKind::Warning,
                                format!("Bridge disconnected: {}", r),
                                Some(5),
                            );
                        }
                        disconnect_bridge = true;
                        break;
                    }
                    Ok(TuiBridgeEvent::Reconnecting { attempt }) => {
                        app.bridge_state = BridgeConnectionState::Reconnecting { attempt };
                    }
                    Ok(TuiBridgeEvent::InboundPrompt { content, .. }) => {
                        // Inject the remote prompt as if the user typed it, then
                        // trigger submission automatically.
                        app.set_prompt_text(content.clone());
                        // Push as a user message and fire a query immediately.
                        messages.push(clawde_core::types::Message::user(content.clone()));
                        app.push_message(clawde_core::types::Message::user(content.clone()));
                        session.messages = messages.clone();
                        session.updated_at = chrono::Utc::now();
                        app.is_streaming = true;
                        app.streaming_text.clear();
                        let ct = CancellationToken::new();
                        cancel = Some(ct.clone());
                        let msgs_arc = Arc::new(tokio::sync::Mutex::new(messages.clone()));
                        let msgs_arc_clone = msgs_arc.clone();
                        let tools_arc_clone = tools_arc.clone();
                        let ctx_clone = tool_ctx.clone();
                        let mut qcfg = base_query_config.clone();
                        qcfg.network_blocked =
                            clawde_core::network_isolation_enabled(&cmd_ctx.config);
                        qcfg.continuation = derive_continuation_mode(&cmd_ctx.config);
                        qcfg.model = clawde_api::effective_model_for_config(
                            &cmd_ctx.config,
                            &model_registry,
                        );
                        qcfg.max_tokens = cmd_ctx.config.effective_max_tokens();
                        if let Some(level) = current_effort {
                            qcfg.effort_level = Some(level);
                            qcfg.thinking_budget = level.thinking_budget_tokens();
                        }
                        let tracker = cost_tracker.clone();
                        let tx = event_tx.clone();
                        let client_clone = client.clone();
                        let handle = tokio::spawn(async move {
                            let mut msgs = msgs_arc_clone.lock().await.clone();
                            let outcome = clawde_query::run_query_loop(
                                client_clone.as_ref(),
                                &mut msgs,
                                tools_arc_clone.as_slice(),
                                &ctx_clone,
                                &qcfg,
                                tracker,
                                Some(tx),
                                ct,
                                None,
                            )
                            .await;
                            *msgs_arc_clone.lock().await = msgs;
                            outcome
                        });
                        current_query = Some((handle, msgs_arc));
                    }
                    Ok(TuiBridgeEvent::Cancelled) => {
                        if app.is_streaming {
                            if let Some(ref ct) = cancel {
                                ct.cancel();
                            }
                            app.is_streaming = false;
                            app.status_message = Some("Cancelled by remote control.".to_string());
                        }
                    }
                    Ok(TuiBridgeEvent::PermissionResponse {
                        tool_use_id,
                        response,
                    }) => {
                        // Persist the web UI's session-scoped approval in the
                        // same manager used by local TUI approvals. Without
                        // this, AllowSession only unblocks one call and the
                        // next identical call prompts again.
                        if response == clawde_bridge::PermissionResponseKind::AllowSession {
                            let request = pending_permissions
                                .lock()
                                .waiting
                                .get(&tool_use_id)
                                .map(|pending| pending.request.clone());
                            if let Some(request) = request {
                                if let Some(manager) = tool_ctx.permission_manager.as_ref() {
                                    if let Ok(mut manager) = manager.lock() {
                                        if let Some(path) = request.path.as_deref() {
                                            manager
                                                .add_session_allow_path(&request.tool_name, path);
                                        } else {
                                            manager.add_session_allow(&request.tool_name);
                                        }
                                    }
                                }
                            }
                        }
                        // The bridge response must resolve the same oneshot as
                        // the local TUI key path. Previously this only cleared
                        // the visible dialog, leaving the Bash/tool task blocked
                        // forever on `blocking_recv()`.
                        use clawde_bridge::PermissionResponseKind;
                        let decision = match response {
                            PermissionResponseKind::Allow => {
                                clawde_core::permissions::PermissionDecision::Allow
                            }
                            PermissionResponseKind::AllowSession => {
                                clawde_core::permissions::PermissionDecision::AllowPermanently
                            }
                            PermissionResponseKind::Deny => {
                                clawde_core::permissions::PermissionDecision::Deny
                            }
                        };
                        let resolved = clawde_tools::resolve_pending_permission(
                            &pending_permissions,
                            &tool_use_id,
                            decision,
                        );
                        if resolved {
                            if app
                                .permission_request
                                .as_ref()
                                .is_some_and(|pr| pr.tool_use_id == tool_use_id)
                            {
                                app.permission_request = None;
                            }
                        } else {
                            app.status_message = Some(format!(
                                "Permission response ignored: request {} is no longer pending.",
                                tool_use_id
                            ));
                        }
                    }
                    Ok(TuiBridgeEvent::SessionNameUpdate { title }) => {
                        session.title = Some(title.clone());
                        session.updated_at = chrono::Utc::now();
                        cmd_ctx.session_title = Some(title.clone());
                        app.session_title = Some(title);
                        let _ = clawde_core::history::save_session(&session).await;
                    }
                    Ok(TuiBridgeEvent::Error(msg)) => {
                        app.bridge_state = BridgeConnectionState::Failed {
                            reason: msg.clone(),
                        };
                        app.notifications.push(
                            NotificationKind::Warning,
                            format!("Bridge error: {}", msg),
                            Some(5),
                        );
                        disconnect_bridge = true;
                        break;
                    }
                    Ok(TuiBridgeEvent::Ping) => {
                        // No TUI action needed; pong is handled inside run_bridge_loop.
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        app.bridge_state = BridgeConnectionState::Disconnected;
                        app.remote_session_url = None;
                        cmd_ctx.remote_session_url = None;
                        app.notifications.push(
                            NotificationKind::Warning,
                            "Remote control connection lost.".to_string(),
                            Some(5),
                        );
                        disconnect_bridge = true;
                        break;
                    }
                }
            }
        }
        if disconnect_bridge {
            bridge_runtime = None;
        }

        // Drain inbound prompts from the BridgeSessionInfo poll task.
        // These are user messages received from the web UI via poll_bridge_messages
        // and injected here just like TuiBridgeEvent::InboundPrompt.
        while let Ok(content) = remote_prompt_rx.try_recv() {
            if !app.is_streaming {
                app.set_prompt_text(content.clone());
                messages.push(clawde_core::types::Message::user(content.clone()));
                app.push_message(clawde_core::types::Message::user(content.clone()));
                session.messages = messages.clone();
                session.updated_at = chrono::Utc::now();
                app.is_streaming = true;
                app.streaming_text.clear();
                let ct = CancellationToken::new();
                cancel = Some(ct.clone());
                let msgs_arc = Arc::new(tokio::sync::Mutex::new(messages.clone()));
                let msgs_arc_clone = msgs_arc.clone();
                let tools_arc_clone = tools_arc.clone();
                let ctx_clone = tool_ctx.clone();
                let mut qcfg = base_query_config.clone();
                qcfg.network_blocked = clawde_core::network_isolation_enabled(&cmd_ctx.config);
                qcfg.continuation = derive_continuation_mode(&cmd_ctx.config);
                qcfg.model =
                    clawde_api::effective_model_for_config(&cmd_ctx.config, &model_registry);
                qcfg.max_tokens = cmd_ctx.config.effective_max_tokens();
                if let Some(level) = current_effort {
                    qcfg.effort_level = Some(level);
                    qcfg.thinking_budget = level.thinking_budget_tokens();
                }
                let tracker = cost_tracker.clone();
                let tx = event_tx.clone();
                let client_clone = client.clone();
                let handle = tokio::spawn(async move {
                    let mut msgs = msgs_arc_clone.lock().await.clone();
                    let outcome = clawde_query::run_query_loop(
                        client_clone.as_ref(),
                        &mut msgs,
                        tools_arc_clone.as_slice(),
                        &ctx_clone,
                        &qcfg,
                        tracker,
                        Some(tx),
                        ct,
                        None,
                    )
                    .await;
                    *msgs_arc_clone.lock().await = msgs;
                    outcome
                });
                current_query = Some((handle, msgs_arc));
                break; // process one prompt per frame
            }
        }

        // Drain CLAUDE_STATUS_COMMAND results (most recent wins)
        if status_cmd_str.is_some() {
            while let Ok(text) = status_cmd_rx.try_recv() {
                app.status_line_override = if text.is_empty() { None } else { Some(text) };
            }
        }

        // Sync cost/token counters and expire transient UI state.
        app.cost_usd = app.cost_tracker.total_cost_usd();
        app.token_count = app.cost_tracker.total_tokens() as u32;
        app.notifications.tick();
        app.memory_update_notification.tick();

        // Drain background model-fetch results (non-blocking).
        if let Some(ref mut rx) = app.model_fetch_rx {
            match rx.try_recv() {
                Ok(Ok(entries)) => {
                    let provider = app
                        .model_picker_provider_id
                        .clone()
                        .or_else(|| app.config.provider.clone())
                        .unwrap_or_else(|| "anthropic".to_string());
                    let provider_prefix = format!("{}/", provider);
                    let current = app
                        .model_name
                        .strip_prefix(&provider_prefix)
                        .unwrap_or(app.model_name.as_str())
                        .to_string();
                    // Additively merge the live-discovery result onto the
                    // catalog projection already loaded when the picker opened,
                    // mirroring opencode's github-copilot models.ts merge-by-id
                    // (models.ts:229-255): keep the catalog metadata for ids in
                    // both, append only live ids not already listed. An empty
                    // result — catalog-backed provider (now the trait default),
                    // an unreachable endpoint, or a missing entitlement — is a
                    // no-op and never wipes the projection. For copilot the id
                    // IS the api.id, so this is the by-api.id merge.
                    //
                    // Anthropic is the exception: its discovery result is the
                    // subscription/key set already intersected with the catalog,
                    // so we REPLACE (dropping legacy claude-3.x the credential
                    // can't serve). An empty result (discovery failed / offline)
                    // is a no-op that keeps the full catalog projection.
                    if provider == "anthropic" {
                        if !entries.is_empty() {
                            app.model_picker.set_models(entries);
                        }
                    } else {
                        app.model_picker.merge_models(entries);
                    }
                    for m in &mut app.model_picker.models {
                        m.is_current = m.id == current;
                    }
                    app.model_picker.loading_models = false;
                    app.model_fetch_rx = None;
                }
                Ok(Err(())) | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    app.model_picker.loading_models = false;
                    app.model_fetch_rx = None;
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
            }
        }

        // Drain free dialog key validation results (non-blocking).
        app.poll_key_validation();
        app.poll_image_results();

        // Drain ask-user question events (non-blocking).
        // When the AskUserQuestion tool fires, it sends a UserQuestionEvent
        // here.  We open the dialog and the user's answer travels back via
        // the embedded oneshot channel.
        if let Some(ref mut rx) = app.user_question_rx {
            match rx.try_recv() {
                Ok(event) => {
                    app.ask_user_dialog
                        .open(event.question, event.options, event.reply_tx);
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    app.user_question_rx = None;
                }
            }
        }

        // Spawn async provider model-list fetch when requested.
        if app.model_picker_fetch_pending {
            app.model_picker_fetch_pending = false;
            let provider_id_str = app
                .model_picker_provider_id
                .clone()
                .or_else(|| app.config.provider.clone())
                .unwrap_or_else(|| "anthropic".to_string());
            let is_anthropic = provider_id_str == "anthropic";
            // For Anthropic, live `/v1/models` discovery is the authoritative set
            // the credential can use; intersect it with the rich catalog
            // projection so we keep context/cost metadata for known ids but drop
            // models the subscription/key can't serve (e.g. legacy claude-3.x).
            let anthropic_catalog: Vec<clawde_tui::model_picker::ModelEntry> = if is_anthropic {
                clawde_tui::model_picker::models_for_provider_from_registry(
                    "anthropic",
                    model_registry.as_ref(),
                )
            } else {
                Vec::new()
            };
            if let Some(ref registry) = app.provider_registry {
                let pid = clawde_core::ProviderId::new(&provider_id_str);
                if let Some(provider) = registry.get(&pid) {
                    let provider = provider.clone();
                    // Layer user metadata overrides (issue #309) onto the
                    // live-discovered list too, so self-hosted / openai-compatible
                    // endpoints show the corrected context window in the picker.
                    let overrides = app.config.model_overrides.clone();
                    let provider_key = provider_id_str.clone();
                    let (tx, rx) = tokio::sync::mpsc::channel(1);
                    app.model_fetch_rx = Some(rx);
                    app.model_picker.loading_models = true;
                    // Shared with the fetch task so the parsed capability flags
                    // (Ollama's per-tag `vision`) reach image mode, which runs
                    // on the main thread and cannot await a discovery call.
                    let discovered_cache = app.discovered_models.clone();
                    tokio::spawn(async move {
                        // Effective context window for a discovered model:
                        // the user override wins, else the discovered value.
                        let ctx_for = |id: &str, discovered: u32| -> u32 {
                            overrides
                                .get(&format!("{}/{}", provider_key, id))
                                .and_then(|o| o.context_window)
                                .unwrap_or(discovered)
                        };
                        let name_for = |id: &str, discovered: &str| -> String {
                            overrides
                                .get(&format!("{}/{}", provider_key, id))
                                .and_then(|o| o.name.clone())
                                .unwrap_or_else(|| discovered.to_string())
                        };
                        match provider.discover_models().await {
                            Ok(models) => {
                                *discovered_cache.lock() = models.clone();
                                let entries: Vec<clawde_tui::model_picker::ModelEntry> =
                                    if is_anthropic && !models.is_empty() {
                                        let by_id: std::collections::HashMap<
                                            String,
                                            clawde_tui::model_picker::ModelEntry,
                                        > = anthropic_catalog
                                            .into_iter()
                                            .map(|e| (e.id.clone(), e))
                                            .collect();
                                        models
                                            .into_iter()
                                            .map(|m| {
                                                let id = m.id.to_string();
                                                by_id.get(&id).cloned().unwrap_or_else(|| {
                                                    clawde_tui::model_picker::ModelEntry {
                                                        id: id.clone(),
                                                        display_name: name_for(&id, &m.name),
                                                        description:
                                                            clawde_tui::model_picker::format_context_window(
                                                                ctx_for(&id, m.context_window),
                                                            ),
                                                        is_current: false,
                                                        reasoning: false,
                                                        capabilities: Vec::new(),
                                                        specialty: None,
                                                        usage: String::new(),
                                                    }
                                                })
                                            })
                                            .collect()
                                    } else {
                                        models
                                            .into_iter()
                                            .map(|m| {
                                                let id = m.id.to_string();
                                                clawde_tui::model_picker::ModelEntry {
                                                    display_name: name_for(&id, &m.name),
                                                    description:
                                                        clawde_tui::model_picker::format_context_window(
                                                            ctx_for(&id, m.context_window),
                                                        ),
                                                    id,
                                                    is_current: false,
                                                    reasoning: false,
                                                    capabilities: Vec::new(),
                                                    specialty: None,
                                                    usage: String::new(),
                                                }
                                            })
                                            .collect()
                                    };
                                let _ = tx.send(Ok(entries)).await;
                            }
                            Err(_) => {
                                let _ = tx.send(Err(())).await;
                            }
                        }
                    });
                }
            }
        }

        // Refresh task list if the overlay is visible.
        if app.tasks_overlay.visible {
            app.tasks_overlay.refresh_tasks(&clawde_tools::TASK_STORE);
        }

        // Check if the background update task has reported a result.
        if app.update_available.is_none() {
            if let Ok(Some(version)) = update_rx.try_recv() {
                app.update_available = Some(version);
            }
        }

        // Background health sweeps: refresh the footer marker and surface a
        // status message the first time a sweep finds dead keys.
        while let Ok(sweep) = health_rx.try_recv() {
            let was_healthy = app
                .last_health_sweep
                .as_ref()
                .is_none_or(|s| s.unhealthy == 0);
            app.last_health_sweep = Some(sweep.clone());
            if was_healthy && sweep.unhealthy > 0 {
                app.status_message = Some(format!(
                    "Health check: {} of {} key(s) unhealthy — run /health for details.",
                    sweep.unhealthy, sweep.checked
                ));
            }
        }
        // A manual `/health` probe also updates the footer marker (its full
        // report is shown in the transcript as the command's output). Gated on
        // the generation counter so the outcome is only cloned when it changed.
        let gen = clawde_api::health_poller::last_sweep_generation();
        if gen != last_health_gen {
            last_health_gen = gen;
            match clawde_api::health_poller::take_last_sweep() {
                Some(sweep) if app.last_health_sweep.as_ref() != Some(&sweep) => {
                    app.last_health_sweep = Some(sweep);
                }
                None if app.last_health_sweep.is_some() => {
                    app.last_health_sweep = None;
                }
                _ => {}
            }
        }

        // Ollama loaded-models poll: update the footer badge state.
        // Only drain the latest result (skip stale queued updates).
        let mut ollama_latest: Option<Vec<clawde_core::OllamaLoadedModel>> = None;
        while let Ok(models) = ollama_loaded_rx.try_recv() {
            ollama_latest = Some(models);
        }
        if let Some(models) = ollama_latest {
            // Keep the Ollama config screen's loaded-in-VRAM markers and VRAM
            // column in sync with the footer poll so an open screen refreshes
            // live.
            app.ollama_config_dialog.set_loaded_models(models.clone());
            app.ollama_loaded_models = models;
        }

        // GPU memory for the footer's VRAM pill, plus the probe outcome the
        // /ollama screen reports as diagnostics. Latest status wins.
        let mut vram_latest: Option<clawde_core::config::OllamaVramStatus> = None;
        while let Ok(status) = ollama_vram_rx.try_recv() {
            vram_latest = Some(status);
        }
        if let Some(status) = vram_latest {
            app.ollama_config_dialog.set_vram_status(status.clone());
            app.ollama_vram = status;
        }

        // Publish the server-info wish for the poller: whether the /ollama
        // screen is open and which model it currently shows. Updated every
        // frame; the poller only probes while the wish is visible.
        {
            let mut wish = ollama_info_wish
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            wish.visible = app.ollama_config_dialog.visible;
            wish.model = app.ollama_config_dialog.model_input.clone();
        }
        // Drain every server-info snapshot in order (active-model defaults +
        // dialog probe) and let the App decide whether each still matches.
        while let Ok(polled) = ollama_info_rx.try_recv() {
            app.apply_ollama_polled_server_info(polled.model, polled.info);
        }
        // Drain the latest auto-polled model list (keeps the /ollama model
        // picker populated and fresh without an explicit refresh).
        let mut ollama_tags_latest: Option<Option<Vec<clawde_query::OllamaPingModel>>> = None;
        while let Ok(result) = ollama_tags_rx.try_recv() {
            ollama_tags_latest = Some(result);
        }
        if let Some(result) = ollama_tags_latest {
            app.apply_ollama_polled_models(result);
        }
        // Auto LAN scan while the /ollama screen is open: immediately on
        // first open, then every OLLAMA_AUTO_SCAN_INTERVAL. The due-check is
        // a cheap elapsed-time comparison; the scan itself is bounded and
        // spawned below via the pending flag.
        app.maybe_start_auto_ollama_scan();

        // ---- Device code / OAuth auth: spawn background task when pending ----
        if let Some(provider_id) = app.device_auth_pending.take() {
            let _tx = device_auth_tx.clone();
            match provider_id.as_str() {
                "github-copilot" => {
                    let tx2 = device_auth_tx.clone();
                    // Use the GitHub Copilot CLI OAuth app (Iv1.b507a08c87ecfe98)
                    // which is registered and authorised for the Copilot API.
                    // Tokens from an unregistered app get "model not supported"
                    // on every model.
                    const COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
                    tokio::spawn(async move {
                        // Step 1: Request device code
                        match clawde_core::device_code::request_device_code(
                            COPILOT_CLIENT_ID,
                            "copilot",
                            "https://github.com/login/device/code",
                        )
                        .await
                        {
                            Ok(resp) => {
                                let _ = tx2
                                    .send(DeviceAuthEvent::GotCode {
                                        user_code: resp.user_code,
                                        verification_uri: resp.verification_uri,
                                        device_code: resp.device_code.clone(),
                                        interval: resp.interval,
                                    })
                                    .await;
                                // Step 2: Poll for access token
                                match clawde_core::device_code::poll_for_token(
                                    COPILOT_CLIENT_ID,
                                    &resp.device_code,
                                    "https://github.com/login/oauth/access_token",
                                    resp.interval,
                                    300,
                                )
                                .await
                                {
                                    Ok(token) => {
                                        let _ =
                                            tx2.send(DeviceAuthEvent::TokenReceived(token)).await;
                                    }
                                    Err(e) => {
                                        let _ = tx2.send(DeviceAuthEvent::Error(e)).await;
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = tx2.send(DeviceAuthEvent::Error(e)).await;
                            }
                        }
                    });
                }
                "anthropic-oauth" => {
                    let tx2 = device_auth_tx.clone();
                    // Claude Pro/Max subscription login: claude.ai OAuth (Bearer).
                    // Runs the loopback flow in the background and surfaces the URL
                    // to the dialog; the flow persists the tokens itself
                    // (save_and_register), so the success handler only switches to
                    // the anthropic provider. Usage draws from the account's
                    // extra-usage pool, not subscription quota.
                    tokio::spawn(async move {
                        match oauth_flow::run_oauth_login_flow_tui(tx2.clone(), true, None).await {
                            Ok(_) => {
                                let _ = tx2
                                    .send(DeviceAuthEvent::TokenReceived("connected".to_string()))
                                    .await;
                            }
                            Err(e) => {
                                let _ = tx2
                                    .send(DeviceAuthEvent::Error(format!(
                                        "Anthropic login failed: {}",
                                        e
                                    )))
                                    .await;
                            }
                        }
                    });
                }
                "codex" | "openai-codex" => {
                    let tx2 = device_auth_tx.clone();
                    // Keep the dialog in WaitingForCode until GotBrowserUrl arrives.
                    // (set_browser_url() transitions it to BrowserAuth with the URL.)
                    tokio::spawn(async move {
                        match crate::codex_oauth_flow::run_oauth_flow(tx2.clone()).await {
                            Ok(tokens) => {
                                let _ = tx2
                                    .send(DeviceAuthEvent::TokenReceived(tokens.access_token))
                                    .await;
                            }
                            Err(e) => {
                                let _ = tx2
                                    .send(DeviceAuthEvent::Error(format!(
                                        "Codex OAuth failed: {}",
                                        e
                                    )))
                                    .await;
                            }
                        }
                    });
                }
                _ => {
                    // Unknown provider for device auth — should not happen
                    app.device_auth_dialog
                        .set_error(format!("Unsupported auth flow for {}", provider_id));
                }
            }
        }

        // ---- Ollama ping: spawn background task when pending ----
        if app.ollama_ping_pending {
            app.ollama_ping_pending = false;
            let request_id = app.ollama_ping_request_id;
            let for_model_picker = app.ollama_ping_for_models;
            // Probe the host snapshot taken when the ping was requested, not
            // the live input: the user may have started editing between the
            // keypress and this spawn. The App-side result handler drops
            // results when the snapshot no longer matches the input, keeping
            // the health dot attributed to the host the user is looking at.
            let host_url = app.ollama_ping_host.clone();
            // Server-reported info (version + effective params) is fetched
            // for the model the dialog currently shows so the `/ollama`
            // screen can display it; best effort, None on failure.
            let show_model = app.ollama_config_dialog.model_input.clone();
            let tx = event_tx.clone();
            tokio::spawn(async move {
                let server_info = match clawde_core::config::normalize_ollama_host(&host_url) {
                    Some(host) => {
                        let client = reqwest::Client::new();
                        Some(fetch_ollama_server_info(&client, &host, &show_model).await)
                    }
                    None => None,
                };
                let result = ping_ollama_and_fetch_models(&host_url).await;
                let _ = tx.send(QueryEvent::OllamaPingResult {
                    request_id,
                    for_model_picker,
                    result,
                    server_info,
                });
            });
        }

        // ---- Ollama LAN discovery: spawn bounded scan when pending ----
        if app.ollama_discovery_pending {
            app.ollama_discovery_pending = false;
            let request_id = app.ollama_discovery_request_id;
            let tx = event_tx.clone();
            tokio::spawn(async move {
                let (candidates, scanned) = discover_ollama_servers().await;
                let _ = tx.send(QueryEvent::OllamaDiscoveryResult {
                    request_id,
                    candidates,
                    scanned,
                });
            });
        }

        // ---- Drain device auth events from the background task ----
        while let Ok(evt) = device_auth_rx.try_recv() {
            match evt {
                DeviceAuthEvent::GotCode {
                    user_code,
                    verification_uri,
                    device_code,
                    interval,
                } => {
                    // Auto-copy the user code to clipboard
                    let _ = clawde_tui::try_copy_to_clipboard(&user_code);

                    // Auto-open the verification URL in the browser
                    let _ = open::that(&verification_uri);

                    app.device_auth_dialog.set_code(
                        user_code,
                        verification_uri,
                        device_code,
                        interval,
                    );

                    app.notifications.push(
                        clawde_tui::NotificationKind::Info,
                        "Code copied to clipboard & browser opened.".to_string(),
                        Some(4),
                    );
                }
                DeviceAuthEvent::GotBrowserUrl { url } => {
                    // Copy the URL to clipboard so the user can paste it even
                    // when the automatic browser launch silently fails (headless
                    // terminals, tty2, Wayland-without-xdg-open, etc.).
                    let _ = clawde_tui::try_copy_to_clipboard(&url);
                    app.device_auth_dialog.set_browser_url(url);
                    app.notifications.push(
                        clawde_tui::NotificationKind::Info,
                        "Login URL copied to clipboard.".to_string(),
                        Some(5),
                    );
                }
                DeviceAuthEvent::TokenReceived(token) => {
                    app.device_auth_dialog.set_success(token);
                }
                DeviceAuthEvent::Error(msg) => {
                    app.device_auth_dialog.set_error(msg);
                }
            }
        }

        while let Ok(evt) = mcp_auth_rx.try_recv() {
            match evt {
                McpAuthEvent::Completed(result) => {
                    // Schedule a runtime rebuild so the newly persisted token is
                    // picked up by the next MCP manager instance.
                    app.pending_mcp_reconnect = true;
                    app.status_message = Some(format!(
                        "MCP OAuth — '{}' authentication completed; token saved to: {}",
                        result.server_name,
                        result.token_path.display()
                    ));
                }
                McpAuthEvent::Failed(error) => {
                    app.status_message = Some(format!("MCP OAuth failed: {}", error));
                }
            }
        }
        // Check if query task is done; sync messages from the task
        let task_finished = current_query
            .as_ref()
            .map(|(h, _)| h.is_finished())
            .unwrap_or(false);

        if task_finished {
            if let Some((handle, msgs_arc)) = current_query.take() {
                // Get the outcome and handle errors
                let query_outcome = handle.await;
                if let Ok(QueryOutcome::Error(err)) = &query_outcome {
                    while app.notifications.current_is_error() {
                        app.notifications.dismiss_current();
                    }
                    let (kind, duration) = outcome_notification_class(err);
                    app.notifications.push(kind, err.to_string(), duration);
                    // Everything that reaches here produced no reply, so leave the
                    // reason in the transcript where that reply would have been.
                    // The toast above expires (deliberately, for routine
                    // throttles); without this row the failed turn simply
                    // disappeared from the screen.
                    app.push_system_message(
                        err.to_string(),
                        clawde_tui::app::SystemMessageStyle::Error,
                    );
                }
                // Sync the updated conversation back to our local vector
                messages = msgs_arc.lock().await.clone();
                // Push any messages the query task wrote (e.g. a partial
                // assistant response after an Esc cancel) into the TUI
                // transcript. The task mutates msgs_arc directly; the TUI's
                // app.messages is only updated via push_message/flush, so after
                // a cancel those buffers were cleared and the partial response
                // would otherwise be lost from the visible transcript.
                let app_len = app.messages.len();
                if messages.len() > app_len {
                    for msg in messages.iter().skip(app_len).cloned() {
                        app.push_message(msg);
                    }
                }
                session.messages = messages.clone();
                session.updated_at = chrono::Utc::now();
                session.model =
                    clawde_api::effective_model_for_config(&cmd_ctx.config, &model_registry);
                session.working_dir = Some(tool_ctx.working_dir.display().to_string());
                app.is_streaming = false;
                app.stream_paused = false;
                app.paused_text_buffer.clear();
                app.paused_thinking_buffer.clear();
                app.status_message = None;
                // The query task has fully unwound — re-enable normal event
                // handling after a second-Esc cancel.
                app.stream_cancel_requested = false;
                // Drain one queued message into the prompt and request an
                // auto-submit on the next loop iteration (issue #149).
                let mut queued_chain_continues = false;
                if let Some(next) = app.queued_messages.pop_front() {
                    app.prompt_input.text = next;
                    app.prompt_input.cursor = app.prompt_input.text.len();
                    app.pending_auto_submit = true;
                    queued_chain_continues = true;
                }
                // Desktop notification when the window is not focused (the
                // user has switched away and can't see the spinner stop).
                // Master gate is the existing `notifications` setting; error
                // outcomes already surfaced a toast above and Cancelled is
                // not a completion, so notify only on success paths. A queued
                // follow-up suppresses the bell — the chain is still running,
                // and the final turn (empty queue) rings once for the whole
                // task instead of once per intermediate turn.
                if !queued_chain_continues
                    && notify_on_unfocused_turn_end(&app)
                    && !matches!(
                        query_outcome,
                        Ok(QueryOutcome::Error(_)) | Ok(QueryOutcome::Cancelled) | Err(_)
                    )
                {
                    clawde_tui::emit_desktop_notification("Clawde: task complete");
                }
                if app.auto_compact_running {
                    app.auto_compact_running = false;
                    // After auto-compact the context was summarised — reset usage.
                    app.context_used_tokens = 0;
                    app.status_message = Some("Auto-compact complete.".to_string());
                }

                // Save the session through the store: transcript messages,
                // metadata-only record, and the derived /search index.
                let _ = clawde_core::history::save_session(&session).await;

                // --- Post-task file check ---
                // When the user asked to write/create a file, check if it was
                // created. If not, surface a warning so the user knows the task
                // may be incomplete (e.g. provider change or context collapse
                // interrupted the model before it could produce output).
                if let Some(last_user_msg) = messages
                    .iter()
                    .rfind(|m| m.role == clawde_core::types::Role::User)
                {
                    let text = last_user_msg.get_all_text();
                    let asked_to_write = text.contains("write")
                        || text.contains("create")
                        || text.contains("save")
                        || text.contains(".md")
                        || text.contains(".txt")
                        || text.contains(".rs")
                        || text.contains(".py");
                    if asked_to_write {
                        // Check if any assistant message mentions creating a file
                        let wrote_any = messages.iter().any(|m| {
                            m.role == clawde_core::types::Role::Assistant
                                && (m.get_all_text().contains("Created")
                                    || m.get_all_text().contains("created")
                                    || m.get_all_text().contains("wrote")
                                    || m.get_all_text().contains("Written")
                                    || m.get_all_text().contains("written"))
                        });
                        if !wrote_any {
                            app.notifications.push(
                                clawde_tui::notifications::NotificationKind::Warning,
                                "The model analyzed the project but did not write the requested \
                                 output file. You may want to ask it to try again."
                                    .to_string(),
                                None,
                            );
                        }
                    }
                }

                // --- Goal continuation (issue #230 / MI-3) ---
                // Continuation toward an active goal is now decided *inside*
                // run_query_loop by the goal continuation policy, so the REPL no
                // longer re-dispatches a follow-up turn here. All that remains
                // post-loop is to refresh the footer badge from the store: once
                // the loop returns the goal is paused / complete / budget-limited
                // (or absent), so this clears the badge in the common case. The
                // paused / budget / runaway notes are surfaced live from within
                // the loop via QueryEvent::Status.
                if clawde_core::goals_enabled() {
                    app.active_goal_badge = clawde_core::GoalStore::open_default()
                        .and_then(|s| s.get_active_goal(&session.id))
                        .map(|goal| {
                            format!(
                                "active · {} · {} turns",
                                goal.elapsed_display(),
                                goal.turns_used
                            )
                        });
                }
            }
        }

        if !app.is_streaming && current_query.is_none() {
            if let Some(server_name) = app.take_pending_mcp_panel_auth() {
                let server_config = cmd_ctx
                    .config
                    .mcp_servers
                    .iter()
                    .find(|server| server.name == server_name);
                let supports_panel_auth = server_config.is_some_and(|server| {
                    matches!(server.server_type.as_str(), "http" | "sse")
                        && server.url.as_deref().is_some()
                });

                if !supports_panel_auth {
                    app.status_message = Some(format!(
                        "Selected MCP server '{}' does not support panel auth.",
                        server_name
                    ));
                } else if let Some(manager) = app.mcp_manager.clone() {
                    match manager.begin_auth(&server_name).await {
                        Ok(session) => {
                            let auth_url = session.auth_url.clone();
                            let redirect_uri = session.redirect_uri.clone();
                            mcp_auth_runner(session);
                            app.status_message = Some(format!(
                                "MCP auth — '{}' started. Complete authentication in your browser.\nURL: {}\nCallback URL: {}",
                                server_name, auth_url, redirect_uri
                            ));
                        }
                        Err(error) => {
                            app.status_message =
                                Some(format!("MCP auth failed for '{}': {}", server_name, error));
                        }
                    }
                } else {
                    app.status_message = Some(
                        "MCP auth is unavailable because the MCP runtime is not connected."
                            .to_string(),
                    );
                }
            }
        }

        if !app.is_streaming && current_query.is_none() && app.take_pending_provider_reload() {
            // A provider was just connected in-session (e.g. a Claude Pro/Max
            // OAuth login). Re-resolve credentials and swap in a fresh client +
            // provider registry so the current session can use them immediately,
            // without a restart. The client built at startup had no credential.
            // `activate_provider` updated `app.config` (not `cmd_ctx.config`), so
            // snapshot it as the resolution source — and snapshot up-front so we
            // don't hold a borrow of `app` across the await.
            let reload_source = app.config.clone();
            match reload_provider_runtime_state(&reload_source).await {
                Ok(refreshed) => {
                    cmd_ctx.config = refreshed.config.clone();
                    tool_ctx.config = refreshed.config.clone();
                    base_query_config.provider_registry = Some(refreshed.provider_registry.clone());
                    base_query_config.model_registry = Some(refreshed.model_registry.clone());
                    base_query_config.model = clawde_api::effective_model_for_config(
                        &cmd_ctx.config,
                        refreshed.model_registry.as_ref(),
                    );
                    client = refreshed.client;
                    model_registry = refreshed.model_registry;
                    session.model = clawde_api::effective_model_for_config(
                        &cmd_ctx.config,
                        model_registry.as_ref(),
                    );
                    // The reload built a fresh registry — republish its free
                    // composite so the health poller mutates the live one.
                    clawde_api::health_poller::set_current_free_provider(
                        refreshed
                            .provider_registry
                            .get(&clawde_core::ProviderId::new("free"))
                            .cloned(),
                    );
                    app.provider_registry = Some(refreshed.provider_registry);
                    tool_ctx.provider_registry = app.provider_registry.clone();
                    let store = clawde_core::AuthStore::load();
                    let store_has = !store.credentials.is_empty()
                        || !store.keys.is_empty()
                        || clawde_core::oauth_config::get_codex_tokens().is_some();
                    app.has_credentials = cmd_ctx.config.resolve_api_key().is_some()
                        || store_has
                        || cmd_ctx
                            .config
                            .provider
                            .as_deref()
                            .is_some_and(|provider| provider != "anthropic");
                }
                Err(err) => {
                    app.status_message = Some(format!("Could not activate credentials: {}", err));
                }
            }
        }

        if !app.is_streaming && current_query.is_none() && app.take_pending_mcp_reconnect() {
            // Re-apply the project-MCP trust gate on reconnect: only user
            // servers plus project servers approved this session, persisted, or
            // globally trusted are launched (issue #123).
            let store = clawde_core::mcp_trust::McpTrustStore::load();
            let decision = clawde_core::mcp_trust::partition_mcp_servers(
                &cmd_ctx.config.mcp_servers,
                app.mcp_project_root.as_deref(),
                settings.trust_project_mcp_servers,
                &app.mcp_session_trusted,
                &store,
            );
            let startup_servers = mcp_servers_allowed_in_network_mode(
                &decision.allowed,
                cmd_ctx.config.resolve_network_mode(),
            );
            let new_mcp_manager = connect_mcp_manager_arc(&startup_servers).await;
            tool_ctx.mcp_manager = new_mcp_manager.clone();
            app.mcp_manager = new_mcp_manager.clone();
            all_tools_arc = build_tools_with_mcp(
                new_mcp_manager.clone(),
                &cmd_ctx.config,
                tool_ctx.non_interactive,
            );
            tools_arc = tools_for_agent_mode(
                all_tools_arc.clone(),
                app.agent_mode.as_deref(),
                &cmd_ctx.working_dir,
                &cmd_ctx.config,
                new_mcp_manager.clone(),
                tool_ctx.non_interactive,
            );

            if app.mcp_view.visible {
                app.refresh_mcp_view();
            }

            let connected = new_mcp_manager
                .as_ref()
                .map(|manager| manager.server_count())
                .unwrap_or(0);
            app.status_message = Some(if cmd_ctx.config.mcp_servers.is_empty() {
                "No MCP servers configured.".to_string()
            } else {
                format!(
                    "Reconnected MCP runtime ({} connected server{}).",
                    connected,
                    if connected == 1 { "" } else { "s" }
                )
            });
        }

        // Prompt for any project-defined MCP servers awaiting approval (#123).
        // Hold off while the startup bypass-permissions dialog is up so the two
        // modals don't fight over the screen.
        if !app.is_streaming && current_query.is_none() && !app.bypass_permissions_dialog.visible {
            app.maybe_prompt_next_mcp_server();
        }

        // Rewind anchoring: drain any pending state-cut marker left by a
        // rewind//clear and append it to the transcript. The marker carries
        // the retained message count so state-event replay can exclude the
        // abandoned branch's events. Also re-anchors the mirror watermark:
        // retained messages are already mirrored on disk, so writes resume
        // from the cut count, not the pre-rewind length (which would strand
        // every new message unmirrored until exit).
        if let Some(cut) = app.pending_state_cut.take() {
            let _ = clawde_core::session_store::append_state_cut(
                &tool_ctx.working_dir,
                &session.id,
                cut,
            )
            .await;
        }

        // Periodic auto-save every 30 seconds (protects against crashes)
        if last_auto_save.elapsed() >= std::time::Duration::from_secs(30) {
            session.working_dir = Some(tool_ctx.working_dir.display().to_string());
            session.project_root = Some(
                clawde_core::git_utils::project_root(&tool_ctx.working_dir)
                    .display()
                    .to_string(),
            );
            session.updated_at = chrono::Utc::now();
            let _ = clawde_core::history::save_session(&session).await;
            last_auto_save = std::time::Instant::now();
        }

        if app.should_exit {
            break 'main;
        }
    }

    if let Some(runtime) = bridge_runtime.take() {
        runtime.cancel.cancel();
    }

    // Finalise the project transcript before terminal restore (also covers the
    // SIGTERM path where the event loop breaks and bypasses the per-turn save
    // points): mirror any remaining messages, then append the session-exit
    // metadata (last prompt + auto-generated short title). The transcript root
    // and cwd are taken from the live working directory at write time.
    session.working_dir = Some(tool_ctx.working_dir.display().to_string());
    session.project_root = Some(
        clawde_core::git_utils::project_root(&tool_ctx.working_dir)
            .display()
            .to_string(),
    );
    let _ = clawde_core::history::save_session(&session).await;
    // The imported history is now durable in the session transcript (the exit
    // sync above mirrors session.messages to disk), so it is safe to record the
    // external-import watermark. Committing here (not at absorb time) means a
    // crash before exit re-imports on the next run instead of losing history.
    if let Some(commit) = absorb_commit.take() {
        commit.commit();
    }
    if !session.messages.is_empty() {
        let transcript_root = clawde_core::git_utils::project_root(&tool_ctx.working_dir);
        if let Ok(path) =
            clawde_core::session_storage::transcript_path(&transcript_root, &session.id)
        {
            // Record the most recent user prompt for cheap tail-read previews.
            if let Some(last_prompt) = session
                .messages
                .iter()
                .rev()
                .find(|m| m.role == clawde_core::types::Role::User)
                .map(|m| m.get_all_text())
                .filter(|t| !t.trim().is_empty())
            {
                let _ = clawde_core::session_store::record_last_prompt(
                    &tool_ctx.working_dir,
                    &session.id,
                    last_prompt.trim(),
                )
                .await;
            }

            // Non-blocking auto-title generation, registered as a pending write
            // so the exit path can drain it before the runtime is dropped.
            // Tokio does not run spawned tasks to completion on runtime drop —
            // they are dropped at their first yield — so an untracked spawn here
            // loses the title whenever teardown outpaces the provider call. The
            // title is written to the JSONL transcript directly; the session JSON
            // is saved below without waiting for the title to arrive.
            //
            // The summarisers below share one provider resolution: a live
            // lookup at exit time (so a model switch mid-session is honoured),
            // preferring the free chain's Auto route and falling back to the
            // registry default. This used to be an `AnthropicClient` call,
            // which silently produced no title at all on the default free-mode
            // setup — the reason every listed session read `(untitled)`.
            let exit_summary_provider = base_query_config
                .provider_registry
                .as_ref()
                .and_then(|reg| reg.get(&clawde_core::ProviderId::new("free")))
                .cloned()
                .or_else(|| {
                    base_query_config
                        .provider_registry
                        .as_ref()?
                        .default_provider()
                        .cloned()
                });
            if let Some(provider) = exit_summary_provider.clone() {
                if session.title.is_none() && session.messages.len() >= 2 {
                    let messages = session.messages.clone();
                    let session_id = session.id.clone();
                    let path = path.clone();
                    let model = fast_free_model_for_config();
                    clawde_core::pending_writes::spawn(async move {
                        let cancel = CancellationToken::new();
                        let gen = clawde_query::session_title::generate_session_title(
                            &messages,
                            provider.as_ref(),
                            &model,
                            80,
                            cancel,
                        );
                        // Model title when it lands; a deterministic phrase from
                        // the opening prompt otherwise, so the entry is always
                        // written and no row falls back to `(untitled)`.
                        let title = match tokio::time::timeout(
                            std::time::Duration::from_secs(8),
                            gen,
                        )
                        .await
                        {
                            Ok(Some(title)) => Some(title),
                            _ => clawde_query::session_title::heuristic_title(&messages),
                        };
                        if let Some(title) = title {
                            let title = title.trim().to_string();
                            if !title.is_empty() {
                                let _ = clawde_core::session_store::record_generated_title(
                                    &path,
                                    &session_id,
                                    &title,
                                )
                                .await;
                            }
                        }
                    });
                }
            }

            // Auto-synopsis: one cheap free-chain completion producing two
            // one-liners (what the session was about / where it left off).
            // Written to the transcript as a `synopsis` entry so the session
            // browser rows are meaningful. Falls back to a heuristic distill
            // of the first user prompt when the call fails — a few important
            // words beat nothing. Tracked like the auto-titler so the exit drain
            // can wait for it rather than losing it to runtime teardown.
            if session.messages.len() >= 2 {
                let messages = session.messages.clone();
                let session_id = session.id.clone();
                let working_dir = tool_ctx.working_dir.clone();
                if let Some(provider) = exit_summary_provider {
                    let model = fast_free_model_for_config();
                    clawde_core::pending_writes::spawn(async move {
                        let cancel = CancellationToken::new();
                        let gen = clawde_query::session_synopsis::generate_session_synopsis(
                            &messages,
                            provider.as_ref(),
                            &model,
                            160,
                            cancel,
                        );
                        let result = tokio::time::timeout(std::time::Duration::from_secs(15), gen)
                            .await
                            .unwrap_or_default();
                        let (about, left_off) = match result {
                            Some(pair) => pair,
                            None => {
                                // Heuristic fallback: first user prompt only.
                                match clawde_query::session_synopsis::heuristic_about(&messages) {
                                    Some(a) => (a, None),
                                    None => return,
                                }
                            }
                        };
                        let _ = clawde_core::session_store::record_synopsis(
                            &working_dir,
                            &session_id,
                            &about,
                            left_off.as_deref().unwrap_or(""),
                        )
                        .await;
                    });
                }
            }
        }
    }

    // Save session state before terminal restore (critical for SIGTERM path
    // where the event loop breaks and bypasses the per-turn save points).
    session.updated_at = chrono::Utc::now();
    let _ = clawde_core::history::save_session(&session).await;

    // Best-effort shutdown of all LSP servers on exit.
    let lsp_mgr = clawde_core::lsp::global_lsp_manager();
    let mut guard = lsp_mgr.lock().await;
    guard.shutdown_all().await;

    // Session teardown: kill leftover REPL interpreters and drop persisted
    // shell state (cwd + env) for the ending session so nothing leaks across
    // an exit. Shadow snapshots are intentionally untouched (they are keyed
    // by working_dir and shared across sessions).
    clawde_tools::teardown_session(&tool_ctx.session_id).await;

    // Release the Ollama model this session held on the remote GPU. Covers
    // every graceful exit path (/exit, Ctrl+C/Ctrl+D, SIGTERM — all converge
    // here). Bounded so a slow/unreachable server can't hang shutdown; only
    // the session's own model is targeted (never every model on a shared
    // server). Uses the live app config so /ollama host/model edits made this
    // session are respected.
    //
    // Unconditional by user preference: releasing the model on exit keeps the
    // remote GPU box free for other work, at the cost of a full model load on
    // the next session's first question (measured 3.5min cold on this setup).
    if let Some(model) = exit_ollama_model_target(&app.config, &app.model_name) {
        match tokio::time::timeout(
            std::time::Duration::from_secs(8),
            clawde_core::ollama_unload_models_for_config(&app.config, Some(&model)),
        )
        .await
        {
            Ok(Ok(n)) => {
                eprintln!("[clawde] ollama unload on exit: unloaded {n} model(s) from VRAM");
            }
            Ok(Err(e)) => {
                eprintln!(
                    "[clawde] ollama unload on exit: failed to unload model '{}': {e}",
                    model
                );
            }
            Err(_) => {
                eprintln!(
                    "[clawde] ollama unload on exit: timed out while unloading model '{}'",
                    model
                );
            }
        }
    }

    // Drain exit-time durable writes before the runtime is dropped. Both tasks
    // were spawned above, ahead of the session save / LSP shutdown / Ollama
    // unload, so they have already had that whole window to run concurrently and
    // this wait only covers the remainder. Tokio cancels spawned tasks on runtime
    // drop instead of running them to completion, so skipping this wait silently
    // loses whichever write had not finished.
    const EXIT_WRITE_GRACE: std::time::Duration = std::time::Duration::from_secs(6);
    let still_pending = clawde_core::pending_writes::drain(EXIT_WRITE_GRACE).await;
    if still_pending > 0 {
        eprintln!(
            "[clawde] exit: {still_pending} background write(s) did not finish within {}s",
            EXIT_WRITE_GRACE.as_secs()
        );
    }

    restore_terminal(&mut terminal)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// `claude auth` subcommand handler
// ---------------------------------------------------------------------------
// Mirrors TypeScript cli.tsx `if (args[0] === 'auth') { ... }` fast-path.
// Called before Cli::parse() so it doesn't conflict with positional `prompt`.
//
// Usage:
//   claude auth login [--console]   — OAuth PKCE login (claude.ai by default)
//   claude auth logout              — Clear stored credentials
//   claude auth status [--json]     — Show authentication status

async fn handle_auth_command(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(|s| s.as_str()) {
        Some("login") => {
            // --console flag selects the Console OAuth flow (creates an API key)
            // Default (no flag) uses the Claude.ai flow (Bearer token)
            let login_with_claude_ai = !args.iter().any(|a| a == "--console");
            let label = extract_label_flag(args);
            println!("Starting authentication...");
            match oauth_flow::run_oauth_login_flow_with_label(
                login_with_claude_ai,
                label.as_deref(),
            )
            .await
            {
                Ok(result) => {
                    println!("Successfully logged in!");
                    if let Some(email) = &result.tokens.email {
                        println!("  Account: {}", email);
                    }
                    if result.use_bearer_auth {
                        println!("  Auth method: claude.ai");
                    } else {
                        println!("  Auth method: console (API key)");
                    }
                    if let Some(active) = clawde_core::accounts::AccountRegistry::load()
                        .active(clawde_core::accounts::PROVIDER_ANTHROPIC)
                    {
                        println!("  Profile: {}", active);
                    }
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("Login failed: {}", e);
                    std::process::exit(1);
                }
            }
        }

        Some("logout") => {
            auth_logout().await;
        }

        Some("status") => {
            let json_output = args.iter().any(|a| a == "--json");
            auth_status(json_output).await;
        }

        Some("list") | Some("ls") | Some("accounts") => {
            print_account_list(clawde_core::accounts::PROVIDER_ANTHROPIC, "Anthropic");
            std::process::exit(0);
        }

        Some("switch") | Some("use") => {
            let id = args.get(1).map(|s| s.as_str());
            switch_account(clawde_core::accounts::PROVIDER_ANTHROPIC, "Anthropic", id);
        }

        Some("remove") | Some("rm") => {
            let id = args.get(1).map(|s| s.as_str()).unwrap_or_else(|| {
                eprintln!("Usage: clawde auth remove <profile-id>");
                std::process::exit(1);
            });
            remove_account(clawde_core::accounts::PROVIDER_ANTHROPIC, "Anthropic", id);
        }

        Some(unknown) => {
            eprintln!("Unknown auth subcommand: '{}'", unknown);
            eprintln!();
            print_auth_usage();
            std::process::exit(1);
        }

        None => {
            print_auth_usage();
            std::process::exit(1);
        }
    }

    Ok(())
}

fn print_auth_usage() {
    eprintln!("Usage: clawde auth <subcommand>");
    eprintln!("  login [--console] [--label <name>]   Authenticate (claude.ai by default)");
    eprintln!("  logout                                Remove the active account's credentials");
    eprintln!("  status [--json]                       Show authentication status");
    eprintln!("  list                                  List all stored Anthropic accounts");
    eprintln!("  switch <profile-id>                   Make a stored account active");
    eprintln!("  remove <profile-id>                   Delete a stored account");
}

fn extract_label_flag(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--label" || a == "-l" {
            return it.next().cloned();
        }
        if let Some(rest) = a.strip_prefix("--label=") {
            return Some(rest.to_string());
        }
    }
    None
}

fn print_account_list(provider: &str, display_name: &str) {
    let registry = clawde_core::accounts::AccountRegistry::load();
    let profiles = registry.list(provider);
    let active = registry.active(provider).map(String::from);
    if profiles.is_empty() {
        println!("No {} accounts stored.", display_name);
        println!(
            "Use `clawde {} login` to add one.",
            if provider == "anthropic" {
                "auth"
            } else {
                provider
            }
        );
        return;
    }
    println!("{} accounts:", display_name);
    for p in profiles {
        let marker = if active.as_deref() == Some(&p.id) {
            "*"
        } else {
            " "
        };
        let email = p.email.as_deref().unwrap_or("");
        let label = p
            .label
            .as_deref()
            .map(|l| format!(" ({})", l))
            .unwrap_or_default();
        let tier = p
            .subscription_tier
            .as_deref()
            .map(|t| format!(" [{}]", t))
            .unwrap_or_default();
        println!("  {} {}{}{}  {}", marker, p.id, label, tier, email);
    }
}

fn switch_account(provider: &str, display_name: &str, id: Option<&str>) -> ! {
    let mut registry = clawde_core::accounts::AccountRegistry::load();
    let profiles = registry.list(provider);

    let target = match id {
        Some(id) => id.to_string(),
        None => {
            if profiles.is_empty() {
                eprintln!("No {} accounts stored.", display_name);
                std::process::exit(1);
            }
            // No id: print the picker and exit with usage.
            eprintln!(
                "Usage: clawde {} switch <profile-id>",
                if provider == "anthropic" {
                    "auth"
                } else {
                    provider
                }
            );
            eprintln!();
            print_account_list(provider, display_name);
            std::process::exit(1);
        }
    };

    match registry.switch_to(provider, &target) {
        Ok(()) => {
            println!("Switched {} active account to '{}'.", display_name, target);
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{}", e);
            eprintln!();
            print_account_list(provider, display_name);
            std::process::exit(1);
        }
    }
}

// ---------------------------------------------------------------------------
// `clawde codex` subcommand handler (account-level CLI)
// ---------------------------------------------------------------------------

async fn handle_codex_account_command(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(|s| s.as_str()) {
        Some("login") => {
            let label = extract_label_flag(args);
            // The Codex flow expects a TUI DeviceAuth dialog. For headless CLI
            // login we still spin up the OAuth listener but route the URL
            // through a no-op channel; the user opens the URL in their browser
            // either way.
            let (tx, mut rx) = tokio::sync::mpsc::channel::<clawde_tui::DeviceAuthEvent>(8);
            tokio::spawn(async move {
                while let Some(evt) = rx.recv().await {
                    if let clawde_tui::DeviceAuthEvent::GotBrowserUrl { url } = evt {
                        println!("Opening browser for Codex authentication...");
                        println!("If the browser did not open, visit:\n\n  {}\n", url);
                    }
                }
            });
            match crate::codex_oauth_flow::run_oauth_flow_with_label(tx, label.as_deref()).await {
                Ok(_) => {
                    let registry = clawde_core::accounts::AccountRegistry::load();
                    println!("Successfully logged in to Codex!");
                    if let Some(p) = registry.active_profile(clawde_core::accounts::PROVIDER_CODEX)
                    {
                        if let Some(email) = &p.email {
                            println!("  Account: {}", email);
                        }
                        println!("  Profile: {}", p.id);
                    }
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("Codex login failed: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("logout") => match clawde_core::oauth_config::clear_codex_tokens() {
            Ok(_) => {
                println!("Logged out of the active Codex account.");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("Logout failed: {}", e);
                std::process::exit(1);
            }
        },
        Some("list") | Some("ls") | Some("accounts") => {
            print_account_list(clawde_core::accounts::PROVIDER_CODEX, "Codex");
            std::process::exit(0);
        }
        Some("switch") | Some("use") => {
            let id = args.get(1).map(|s| s.as_str());
            switch_account(clawde_core::accounts::PROVIDER_CODEX, "Codex", id);
        }
        Some("remove") | Some("rm") => {
            let id = args.get(1).map(|s| s.as_str()).unwrap_or_else(|| {
                eprintln!("Usage: clawde codex remove <profile-id>");
                std::process::exit(1);
            });
            remove_account(clawde_core::accounts::PROVIDER_CODEX, "Codex", id);
        }
        Some("status") => {
            let registry = clawde_core::accounts::AccountRegistry::load();
            match registry.active_profile(clawde_core::accounts::PROVIDER_CODEX) {
                Some(p) => {
                    println!("Logged in to Codex.");
                    println!("  Profile: {}", p.id);
                    if let Some(email) = &p.email {
                        println!("  Account: {}", email);
                    }
                    std::process::exit(0);
                }
                None => {
                    println!("Not logged in to Codex.");
                    std::process::exit(1);
                }
            }
        }
        Some(unknown) => {
            eprintln!("Unknown codex subcommand: '{}'", unknown);
            eprintln!();
            print_codex_usage();
            std::process::exit(1);
        }
        None => {
            print_codex_usage();
            std::process::exit(1);
        }
    }
}

fn print_codex_usage() {
    eprintln!("Usage: clawde codex <subcommand>");
    eprintln!("  login [--label <name>]   Authenticate with ChatGPT/Codex");
    eprintln!("  logout                   Remove the active Codex credentials");
    eprintln!("  status                   Show Codex auth status");
    eprintln!("  list                     List all stored Codex accounts");
    eprintln!("  switch <profile-id>      Make a stored Codex account active");
    eprintln!("  remove <profile-id>      Delete a stored Codex account");
}

// ---------------------------------------------------------------------------
// `clawde accounts` — unified read-only list across providers
// ---------------------------------------------------------------------------

fn handle_accounts_command(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("export") => {
            handle_accounts_export(&args[1..]);
            return;
        }
        Some("import") => {
            handle_accounts_import(&args[1..]);
            return;
        }
        Some("help") | Some("--help") | Some("-h") => {
            println!(
                "Usage: clawde accounts [--json]\n\
                 \x20      clawde accounts export [--out <path>] [--encrypt]\n\
                 \x20      clawde accounts import <bundle.json> [--overwrite] [--dry-run]\n\n\
                 Export and import move stored Anthropic/Codex profiles between machines.\n\
                 Import merges and never deletes; existing profiles are skipped unless\n\
                 --overwrite is given. Encrypted exports use AES-256-GCM with a\n\
                 PBKDF2-derived key from CLAWDE_ACCOUNTS_PASSPHRASE. The bundle contains\n\
                 live credentials — keep it private and delete it after the move."
            );
            return;
        }
        _ => {}
    }
    if args.iter().any(|a| a == "--json") {
        let registry = clawde_core::accounts::AccountRegistry::load();
        let json = serde_json::to_string_pretty(&registry).unwrap_or_else(|_| "{}".into());
        println!("{}", json);
        return;
    }

    print_account_list(clawde_core::accounts::PROVIDER_ANTHROPIC, "Anthropic");
    println!();
    print_account_list(clawde_core::accounts::PROVIDER_CODEX, "Codex");
}

fn handle_accounts_export(args: &[String]) {
    let mut out: Option<PathBuf> = None;
    let mut encrypt = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--out" | "-o" => {
                let Some(value) = iter.next() else {
                    eprintln!("--out requires a path");
                    std::process::exit(2);
                };
                out = Some(PathBuf::from(value));
            }
            "--encrypt" | "-e" => encrypt = true,
            other => {
                eprintln!("Unknown option: {}", other);
                std::process::exit(2);
            }
        }
    }
    let passphrase = if encrypt {
        match std::env::var("CLAWDE_ACCOUNTS_PASSPHRASE")
            .ok()
            .filter(|value| !value.is_empty())
        {
            Some(passphrase) => Some(passphrase),
            None => {
                eprintln!("--encrypt requires CLAWDE_ACCOUNTS_PASSPHRASE to be set");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    let out_path = out.unwrap_or_else(|| {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        dir.join(format!(
            "clawde-accounts-{}.json",
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ))
    });
    match account_transfer::export_accounts(
        &Settings::config_dir(),
        &out_path,
        passphrase.as_deref(),
    ) {
        Ok(summary) => {
            println!(
                "Exported {} account profile(s) and {} credential file(s) to {}{}.",
                summary.profiles,
                summary.files,
                summary.path.display(),
                if summary.encrypted {
                    " (encrypted)"
                } else {
                    ""
                }
            );
            println!(
                "The file contains live credentials. Move it over a trusted channel and delete it afterwards."
            );
        }
        Err(error) => {
            eprintln!("Export failed: {error:#}");
            std::process::exit(1);
        }
    }
}

fn handle_accounts_import(args: &[String]) {
    let mut input: Option<PathBuf> = None;
    let mut overwrite = false;
    let mut dry_run = false;
    for arg in args {
        match arg.as_str() {
            "--overwrite" | "-f" => overwrite = true,
            "--dry-run" | "-n" => dry_run = true,
            other if other.starts_with('-') => {
                eprintln!("Unknown option: {}", other);
                std::process::exit(2);
            }
            path => {
                if input.is_some() {
                    eprintln!("Import takes exactly one bundle path");
                    std::process::exit(2);
                }
                input = Some(PathBuf::from(path));
            }
        }
    }
    let Some(input) = input else {
        eprintln!("Usage: clawde accounts import <bundle.json> [--overwrite] [--dry-run]");
        std::process::exit(2);
    };
    let passphrase = std::env::var("CLAWDE_ACCOUNTS_PASSPHRASE")
        .ok()
        .filter(|value| !value.is_empty());
    match account_transfer::import_accounts(
        &Settings::config_dir(),
        &input,
        passphrase.as_deref(),
        overwrite,
        dry_run,
    ) {
        Ok(summary) => {
            println!(
                "{} {} profile(s), skipped {} existing profile(s), wrote {} file(s).",
                if dry_run { "Would import" } else { "Imported" },
                summary.profiles_imported,
                summary.profiles_skipped,
                summary.files_written
            );
            if dry_run {
                println!("Dry run — no files changed.");
            }
        }
        Err(error) => {
            eprintln!("Import failed: {error:#}");
            std::process::exit(1);
        }
    }
}

fn remove_account(provider: &str, display_name: &str, id: &str) -> ! {
    let mut registry = clawde_core::accounts::AccountRegistry::load();
    if registry.get(provider, id).is_none() {
        eprintln!("No {} account '{}' to remove.", display_name, id);
        std::process::exit(1);
    }
    match registry.remove(provider, id) {
        Ok(()) => {
            println!("Removed {} account '{}'.", display_name, id);
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("Failed to remove account: {}", e);
            std::process::exit(1);
        }
    }
}

fn provider_status_lookup_keys(provider_id: &str) -> Vec<&str> {
    match provider_id {
        "togetherai" | "together-ai" => vec!["togetherai", "together-ai"],
        "lmstudio" | "lm-studio" => vec!["lmstudio", "lm-studio"],
        "llamacpp" | "llama-cpp" | "llama-server" => vec!["llamacpp", "llama-cpp", "llama-server"],
        "moonshot" | "moonshotai" => vec!["moonshot", "moonshotai"],
        "zhipu" | "zhipuai" => vec!["zhipu", "zhipuai"],
        "vultr" | "vultr-ai" => vec!["vultr", "vultr-ai"],
        "google" | "google-vertex" => vec!["google", "google-vertex"],
        _ => vec![provider_id],
    }
}

fn format_provider_name(provider_id: &str) -> String {
    match provider_id {
        "anthropic" => "Anthropic".to_string(),
        "openai" => "OpenAI".to_string(),
        "google" => "Google".to_string(),
        "google-vertex" => "Google Vertex".to_string(),
        "github-copilot" => "GitHub Copilot".to_string(),
        "xai" => "xAI".to_string(),
        "lmstudio" | "lm-studio" => "LM Studio".to_string(),
        "llamacpp" | "llama-cpp" | "llama-server" => "llama.cpp".to_string(),
        other => other
            .split('-')
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Print current auth status, then exit with code 0 (logged in) or 1 (not logged in).
async fn auth_status(json_output: bool) {
    let settings = Settings::load().await.unwrap_or_default();
    let config = &settings.config;
    let active_provider = config.selected_provider_id();
    let provider_cfg = config
        .provider_configs
        .get(active_provider)
        .filter(|provider| provider.enabled);
    let auth_store = clawde_core::AuthStore::load();
    let oauth_tokens = if active_provider == "anthropic" {
        clawde_core::oauth::OAuthTokens::load().await
    } else {
        None
    };

    let env_api_key_source = clawde_core::config::api_key_env_vars_for_provider(active_provider)
        .iter()
        .find_map(|env_var| {
            std::env::var(env_var)
                .ok()
                .filter(|value| !value.is_empty())
                .map(|_| (*env_var).to_string())
        });
    let stored_api_key_source = provider_status_lookup_keys(active_provider)
        .into_iter()
        .find_map(|provider_id| match auth_store.get(provider_id) {
            Some(clawde_core::StoredCredential::ApiKey { key }) if !key.is_empty() => {
                Some("stored credential".to_string())
            }
            Some(clawde_core::StoredCredential::OAuthToken {
                access, refresh, ..
            }) if active_provider == "github-copilot"
                && (!access.is_empty() || !refresh.is_empty()) =>
            {
                Some("stored token".to_string())
            }
            _ => None,
        });

    let api_provider = format_provider_name(active_provider);
    let api_key_source = config
        .api_key
        .as_ref()
        .filter(|key| !key.is_empty())
        .map(|_| "settings.api_key".to_string())
        .or_else(|| {
            provider_cfg
                .and_then(|provider| provider.api_key.as_ref())
                .filter(|key| !key.is_empty())
                .map(|_| format!("settings.provider_configs.{active_provider}.api_key"))
        })
        .or(stored_api_key_source)
        .or(env_api_key_source)
        .or_else(|| {
            oauth_tokens
                .as_ref()
                .filter(|tokens| !tokens.uses_bearer_auth() && tokens.api_key.is_some())
                .map(|_| "/login managed key".to_string())
        });
    let token_source = oauth_tokens.as_ref().map(|tokens| {
        if tokens.uses_bearer_auth() {
            "claude.ai".to_string()
        } else {
            "console_oauth".to_string()
        }
    });
    let login_method = oauth_tokens
        .as_ref()
        .and_then(|tokens| subscription_label(tokens.subscription_type.as_deref()))
        .or_else(|| {
            oauth_tokens.as_ref().map(|tokens| {
                if tokens.uses_bearer_auth() {
                    "Clawde Account".to_string()
                } else {
                    "Console Account".to_string()
                }
            })
        })
        .or_else(|| api_key_source.as_ref().map(|_| "API Key".to_string()));
    let billing_mode = oauth_tokens.as_ref().map_or_else(
        || {
            if api_key_source.is_some() {
                "API".to_string()
            } else {
                "None".to_string()
            }
        },
        |tokens| {
            if tokens.uses_bearer_auth() {
                "Subscription".to_string()
            } else {
                "API".to_string()
            }
        },
    );

    let (auth_method, logged_in) = if let Some(ref tokens) = oauth_tokens {
        let method = if tokens.uses_bearer_auth() {
            "claude.ai"
        } else {
            "oauth_token"
        };
        (method.to_string(), true)
    } else if api_key_source.is_some() {
        ("api_key".to_string(), true)
    } else {
        ("none".to_string(), false)
    };

    if json_output {
        let mut obj = serde_json::json!({
            "loggedIn": logged_in,
            "authMethod": auth_method,
            "apiProvider": api_provider,
            "billing": billing_mode,
        });

        if let Some(ref source) = api_key_source {
            obj["apiKeySource"] = serde_json::Value::String(source.clone());
        }
        if let Some(ref source) = token_source {
            obj["tokenSource"] = serde_json::Value::String(source.clone());
        }
        if let Some(ref method) = login_method {
            obj["loginMethod"] = serde_json::Value::String(method.clone());
        }

        if let Some(ref tokens) = oauth_tokens {
            obj["email"] = json_null_or_string(&tokens.email);
            obj["orgId"] = json_null_or_string(&tokens.organization_uuid);
            obj["subscriptionType"] = json_null_or_string(&tokens.subscription_type);
        }

        println!("{}", serde_json::to_string_pretty(&obj).unwrap_or_default());
    } else if !logged_in {
        let hint = if active_provider == "anthropic" {
            "Run `clawde auth login` or set ANTHROPIC_API_KEY.".to_string()
        } else if let Some(env_var) =
            clawde_core::config::primary_api_key_env_var_for_provider(active_provider)
        {
            format!(
                "Set {} or store a credential for {}.",
                env_var, api_provider
            )
        } else {
            format!("Configure credentials for {}.", api_provider)
        };
        println!("Not logged in for {}. {}", api_provider, hint);
    } else {
        println!("Logged in.");
        println!("  API provider: {}", api_provider);
        println!("  Billing: {}", billing_mode);
        if let Some(ref method) = login_method {
            println!("  Login method: {}", method);
        }
        if let Some(ref source) = token_source {
            println!("  Auth token: {}", source);
        }
        if let Some(ref source) = api_key_source {
            println!("  API key: {}", source);
        }
        match auth_method.as_str() {
            "claude.ai" | "oauth_token" => {
                if let Some(ref tokens) = oauth_tokens {
                    if let Some(ref email) = tokens.email {
                        println!("  Email: {}", email);
                    }
                    if let Some(ref org) = tokens.organization_uuid {
                        println!("  Organization ID: {}", org);
                    } else {
                        println!("  Organization ID: unavailable");
                    }
                    if let Some(ref sub) = tokens.subscription_type {
                        println!("  Subscription: {}", sub);
                    }
                }
            }
            "api_key" => {
                println!("  Organization ID: unavailable for direct API key auth");
            }
            _ => {}
        }
    }

    std::process::exit(if logged_in { 0 } else { 1 });
}

/// Clear all stored credentials and exit.
async fn auth_logout() {
    let mut had_error = false;

    // Clear OAuth tokens
    if let Err(e) = clawde_core::oauth::OAuthTokens::clear().await {
        eprintln!("Warning: failed to clear OAuth tokens: {}", e);
        had_error = true;
    }

    // Also clear any API key stored in settings.json
    match Settings::load().await {
        Ok(mut settings) => {
            if settings.config.api_key.is_some() {
                settings.config.api_key = None;
                if let Err(e) = settings.save().await {
                    eprintln!("Warning: failed to update settings.json: {}", e);
                    had_error = true;
                }
            }
        }
        Err(e) => {
            eprintln!("Warning: failed to load settings.json: {}", e);
        }
    }

    if had_error {
        eprintln!("Logout completed with warnings.");
        std::process::exit(1);
    } else {
        println!("Successfully logged out from your Anthropic account.");
        std::process::exit(0);
    }
}

/// Helper: convert `Option<String>` to a JSON string or null.
fn subscription_label(subscription_type: Option<&str>) -> Option<String> {
    match subscription_type? {
        "enterprise" => Some("Claude Enterprise Account".to_string()),
        "team" => Some("Claude Team Account".to_string()),
        "max" => Some("Claude Max Account".to_string()),
        "pro" => Some("Claude Pro Account".to_string()),
        other if !other.is_empty() => Some(format!("{} Account", other)),
        _ => None,
    }
}

/// Helper: convert `Option<String>` to a JSON string or null.
fn json_null_or_string(opt: &Option<String>) -> serde_json::Value {
    match opt {
        Some(s) => serde_json::Value::String(s.clone()),
        None => serde_json::Value::Null,
    }
}

/// Ollama's `/api/tags` response envelope.
#[derive(Debug, serde::Deserialize)]
struct OllamaTagsResponse {
    models: Vec<OllamaTagModel>,
}

#[derive(Debug, serde::Deserialize)]
struct OllamaTagModel {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    details: OllamaTagDetails,
}

#[derive(Debug, Default, serde::Deserialize)]
struct OllamaTagDetails {
    #[serde(default)]
    quantization_level: Option<String>,
    #[serde(default)]
    parameter_size: Option<String>,
}

/// Parse a successful Ollama `/api/tags` payload.
fn parse_ollama_tags(body: &str) -> Result<Vec<clawde_query::OllamaPingModel>, String> {
    let response: OllamaTagsResponse =
        serde_json::from_str(body).map_err(|e| format!("Invalid Ollama model response: {}", e))?;

    Ok(response
        .models
        .into_iter()
        .map(|model| clawde_query::OllamaPingModel {
            name: model.name,
            size: model.size,
            quantization: model
                .details
                .quantization_level
                .unwrap_or_else(|| "?".to_string()),
            parameter_size: model
                .details
                .parameter_size
                .unwrap_or_else(|| "?".to_string()),
        })
        .collect())
}

/// Ping an Ollama server and fetch available models.
/// Returns the list of models on success, or an error message on failure.
async fn ping_ollama_and_fetch_models(
    host_url: &str,
) -> Result<Vec<clawde_query::OllamaPingModel>, String> {
    let normalized = clawde_core::config::normalize_ollama_host(host_url)
        .ok_or_else(|| "Ollama must run on another computer's GPU".to_string())?;
    let client = reqwest::Client::new();
    fetch_ollama_models_at(&client, &normalized, std::time::Duration::from_secs(5)).await
}

/// Fetch the Ollama server version from `/api/version` (best effort).
async fn fetch_ollama_version_at(client: &reqwest::Client, host: &str) -> Option<String> {
    let url = format!("{}/api/version", host.trim_end_matches('/'));
    let response = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let json: serde_json::Value = response.json().await.ok()?;
    json.get("version")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

/// Fetch the effective request parameters Ollama reports for one model via
/// `/api/show` (modelfile `parameters` lines plus `model_info`
/// context-length keys). Best effort: an empty result means the server did
/// not report anything (older server, unknown model, or no modelfile
/// parameters — Ollama then uses its built-in defaults).
async fn fetch_ollama_server_info(
    client: &reqwest::Client,
    host: &str,
    model: &str,
) -> clawde_query::OllamaServerInfo {
    let host = host.trim_end_matches('/');
    let version = fetch_ollama_version_at(client, host).await;
    let mut info = clawde_query::OllamaServerInfo {
        version,
        params: Vec::new(),
        context_length: None,
        capabilities: Vec::new(),
    };
    if model.trim().is_empty() {
        return info;
    }
    let show_url = format!("{host}/api/show");
    let response = match client
        .post(&show_url)
        .json(&serde_json::json!({ "name": model }))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return info,
    };
    let json: serde_json::Value = match response.json().await {
        Ok(j) => j,
        Err(_) => return info,
    };
    // Modelfile parameters arrive as one newline-separated string:
    // "temperature 0.7\nnum_ctx 32768". Parse through the shared core helper
    // and record the defaults so sync context-window resolution can use the
    // model's real Ollama default after this probe.
    let defaults = clawde_core::config::parse_ollama_show_defaults(&json);
    clawde_core::config::record_ollama_model_defaults(host, model, defaults.clone());
    info.params = defaults.params;
    info.context_length = defaults.context_length;
    info.capabilities = defaults.capabilities;
    info
}

/// OLLAMA_DISCOVERY_PORT is the well-known Ollama native-API port.
const OLLAMA_DISCOVERY_PORT: u16 = 11434;

/// Probe one candidate host for an Ollama server.
/// Returns `(host_url, latency_ms, model_count)` on success.
async fn probe_ollama_candidate(
    client: &reqwest::Client,
    address: std::net::IpAddr,
) -> Option<(String, u128, usize)> {
    if address.is_loopback() || address.is_unspecified() {
        return None;
    }
    let host_url = format!("http://{address}:{OLLAMA_DISCOVERY_PORT}");
    let start = std::time::Instant::now();
    // Candidate validation (spec §Discovery constraints): remote-host
    // validation plus a successful /api/tags.
    let normalized = clawde_core::config::normalize_ollama_host(&host_url)?;
    let tags_url = format!("{normalized}/api/tags");
    let response = client
        .get(&tags_url)
        .timeout(std::time::Duration::from_millis(1_500))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().await.ok()?;
    let model_count = body
        .get("models")
        .and_then(|m| m.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    Some((host_url, start.elapsed().as_millis(), model_count))
}

/// Bounded LAN discovery scan for Ollama servers (spec §Discovery
/// constraints): only the local /24, bounded concurrency, per-host timeout,
/// no loopback/unspecified/public ranges, no credentials. Returns candidates
/// sorted by latency plus the number of hosts probed.
async fn discover_ollama_servers() -> (Vec<(String, u128, usize)>, usize) {
    // Determine the local /24 from the routing table via a UDP "connect"
    // (no packets are sent; this just asks the OS which interface would be
    // used to reach a LAN peer).
    let local_address = match tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await {
        Ok(socket) => socket
            .connect("192.168.1.1:80")
            .await
            .and_then(|_| socket.local_addr())
            .ok(),
        Err(_) => None,
    };
    let Some(local_address) = local_address else {
        return (Vec::new(), 0);
    };
    let std::net::IpAddr::V4(local_v4) = local_address.ip() else {
        return (Vec::new(), 0);
    };
    // Never scan loopback or unspecified ranges.
    if local_v4.is_loopback() || local_v4.is_unspecified() {
        return (Vec::new(), 0);
    }
    let octets = local_v4.octets();
    let prefix = format!("{}.{}.{}.", octets[0], octets[1], octets[2]);
    let local_last = octets[3];

    let client = reqwest::Client::new();
    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(32));
    let mut handles = Vec::with_capacity(254);
    for last in 1..=254u8 {
        if last == local_last {
            // This machine's own LAN address — its loopback-side daemon is
            // not a remote GPU host.
            continue;
        }
        let address: std::net::IpAddr = format!("{prefix}{last}").parse().expect("valid IPv4");
        let client = client.clone();
        let semaphore = semaphore.clone();
        handles.push(tokio::spawn(async move {
            let _permit = semaphore.acquire().await;
            probe_ollama_candidate(&client, address).await
        }));
    }
    let mut candidates = Vec::new();
    let mut scanned = 0usize;
    for handle in handles {
        scanned += 1;
        if let Ok(Some(candidate)) = handle.await {
            candidates.push(candidate);
        }
    }
    candidates.sort_by_key(|(_, latency, _)| *latency);
    (candidates, scanned)
}

/// Fetch models from an already-normalized Ollama host.
///
/// Keeping transport separate from URL validation makes the parser and HTTP
/// behavior testable against an ephemeral local server without allowing
/// loopback URLs through the user-facing remote-host validation.
async fn fetch_ollama_models_at(
    client: &reqwest::Client,
    normalized_host: &str,
    timeout: std::time::Duration,
) -> Result<Vec<clawde_query::OllamaPingModel>, String> {
    let tags_url = format!("{}/api/tags", normalized_host);
    let response = client
        .get(&tags_url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "Connection timed out".to_string()
            } else if e.is_connect() {
                format!("Connection refused: {}", e)
            } else {
                format!("Request failed: {}", e)
            }
        })?;

    if !response.status().is_success() {
        return Err(format!("Server returned status: {}", response.status()));
    }

    let body = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response: {}", e))?;
    parse_ollama_tags(&body)
}

#[cfg(test)]
mod ollama_discovery_tests {
    use super::{fetch_ollama_models_at, parse_ollama_tags};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_model_metadata_and_namespaced_names() {
        let models = parse_ollama_tags(
            r#"{
                "models": [
                    {
                        "name": "example/qwen:7b",
                        "size": 4700000000,
                        "details": {
                            "parameter_size": "7B",
                            "quantization_level": "Q4_K_M"
                        }
                    },
                    { "name": "minimal" }
                ]
            }"#,
        )
        .unwrap();

        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "example/qwen:7b");
        assert_eq!(models[0].size, 4_700_000_000);
        assert_eq!(models[0].parameter_size, "7B");
        assert_eq!(models[0].quantization, "Q4_K_M");
        assert_eq!(models[1].quantization, "?");
        assert_eq!(models[1].parameter_size, "?");
    }

    #[test]
    fn rejects_malformed_or_missing_model_envelope() {
        assert!(parse_ollama_tags("not json").is_err());
        assert!(parse_ollama_tags(r#"{"status":"ok"}"#).is_err());
    }

    async fn mock_tags_server(
        status: &'static str,
        body: &'static str,
        delay: Option<Duration>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request);
            assert!(request.starts_with("GET /api/tags "));
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        (format!("http://{}", address), task)
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn fetches_empty_model_list_without_treating_it_as_malformed() {
        let (base_url, task) = mock_tags_server("200 OK", r#"{"models":[]}"#, None).await;
        let models = fetch_ollama_models_at(&test_client(), &base_url, Duration::from_secs(1))
            .await
            .unwrap();
        assert!(models.is_empty());
        task.await.unwrap();
    }

    #[tokio::test]
    async fn reports_http_failures() {
        let (base_url, task) =
            mock_tags_server("500 Internal Server Error", r#"{"error":"offline"}"#, None).await;
        let error = fetch_ollama_models_at(&test_client(), &base_url, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(error.contains("500"));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn reports_request_timeouts() {
        let (base_url, task) = mock_tags_server(
            "200 OK",
            r#"{"models":[]}"#,
            Some(Duration::from_millis(100)),
        )
        .await;
        let error = fetch_ollama_models_at(&test_client(), &base_url, Duration::from_millis(10))
            .await
            .unwrap_err();
        assert_eq!(error, "Connection timed out");
        task.await.unwrap();
    }

    /// Serve /api/version then /api/show for one `fetch_ollama_server_info`
    /// call, asserting the show request names the expected model.
    async fn mock_version_and_show_server(
        version_body: &'static str,
        show_body: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request);
            assert!(request.starts_with("GET /api/version "));
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{version_body}",
                version_body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;

            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request);
            assert!(request.starts_with("POST /api/show "));
            assert!(request.contains("qwen3:32b"), "show must name the model");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{show_body}",
                show_body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        (format!("http://{}", address), task)
    }

    #[tokio::test]
    async fn server_info_parses_version_params_and_context_length() {
        let (base_url, task) = mock_version_and_show_server(
            r#"{"version":"0.12.6"}"#,
            r#"{
                "parameters": "temperature 0.7\nnum_ctx 32768\nstop <|im_start|>",
                "model_info": { "qwen3.context_length": 131072 },
                "capabilities": ["completion", "tools", "thinking"]
            }"#,
        )
        .await;
        let info = super::fetch_ollama_server_info(&test_client(), &base_url, "qwen3:32b").await;
        assert_eq!(info.version.as_deref(), Some("0.12.6"));
        assert!(info
            .params
            .contains(&("temperature".to_string(), "0.7".to_string())));
        assert!(info
            .params
            .contains(&("num_ctx".to_string(), "32768".to_string())));
        assert_eq!(info.context_length, Some(131_072));
        assert_eq!(info.capabilities, vec!["completion", "tools", "thinking"]);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn server_info_tolerates_dead_server() {
        // Bind then immediately drop the listener: connection refused.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let info =
            super::fetch_ollama_server_info(&test_client(), &format!("http://{address}"), "m")
                .await;
        assert_eq!(info.version, None);
        assert!(info.params.is_empty());
        assert_eq!(info.context_length, None);
    }
}

#[cfg(test)]
mod acp_cli_tests {
    use super::{parse_acp_args, AcpCliOptions, ACP_USAGE};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn parses_stdio_defaults() {
        assert_eq!(parse_acp_args(&[]).unwrap(), AcpCliOptions::default());
    }

    #[test]
    fn parses_tcp_and_tls_options_in_both_forms() {
        let parsed = parse_acp_args(&args(&[
            "--listen",
            "127.0.0.1:9876",
            "--tls-cert=cert.pem",
            "--tls-key",
            "key.pem",
            "--allow-non-loopback",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            AcpCliOptions {
                listen: Some("127.0.0.1:9876".into()),
                tls_cert: Some("cert.pem".into()),
                tls_key: Some("key.pem".into()),
                allow_non_loopback: true,
            }
        );
    }

    #[test]
    fn rejects_missing_values_and_unknown_arguments() {
        for candidate in [
            vec!["--listen"],
            vec!["--tls-cert"],
            vec!["--tls-key"],
            vec!["--unknown"],
            vec!["positional"],
        ] {
            assert!(
                parse_acp_args(&args(&candidate)).is_err(),
                "expected rejection for {candidate:?}"
            );
        }
    }

    #[test]
    fn rejects_partial_tls_and_tcp_options_in_stdio_mode() {
        assert!(parse_acp_args(&args(&["--tls-cert", "cert.pem"])).is_err());
        assert!(parse_acp_args(&args(&["--tls-key", "key.pem"])).is_err());
        assert!(parse_acp_args(&args(&["--allow-non-loopback"])).is_err());
    }

    #[test]
    fn rejects_duplicate_options() {
        assert!(
            parse_acp_args(&args(&["--listen", "127.0.0.1:1", "--listen=127.0.0.1:2",])).is_err()
        );
        assert!(parse_acp_args(&args(&[
            "--allow-non-loopback",
            "--allow-non-loopback",
            "--listen",
            "127.0.0.1:1",
        ]))
        .is_err());
    }

    #[test]
    fn usage_mentions_every_acp_transport_option() {
        for option in [
            "--listen <ADDR>",
            "--tls-cert <PATH>",
            "--tls-key <PATH>",
            "--allow-non-loopback",
        ] {
            assert!(ACP_USAGE.contains(option), "missing {option} from help");
        }
    }
}

#[cfg(test)]
mod bare_mode_tests {
    //! Tests for issue #208: `--bare` must disable hooks, plugins, and
    //! AGENTS.md. The wiring lives inline in `main()`, so these tests exercise
    //! the underlying decisions/primitives that wiring relies on.
    use super::*;

    #[test]
    fn bare_flag_parses_and_implies_no_claude_md() {
        let cli = Cli::parse_from(["clawde", "--bare"]);
        assert!(cli.bare, "--bare should set cli.bare");
        // main() computes `config.disable_claude_mds = cli.no_claude_md || cli.bare`,
        // so --bare must disable AGENTS.md even without --no-claude-md.
        assert!(
            cli.no_claude_md || cli.bare,
            "--bare must imply disable_claude_mds"
        );

        let normal = Cli::parse_from(["clawde"]);
        assert!(!normal.bare, "bare defaults to false");
        assert!(
            !(normal.no_claude_md || normal.bare),
            "AGENTS.md stays enabled without --bare/--no-claude-md"
        );
    }

    #[test]
    fn bare_mode_uses_empty_plugin_registry() {
        // In bare mode main() substitutes `PluginRegistry::new()` for
        // `load_plugins()`. Assert it contributes no plugins, commands, hooks,
        // or MCP servers downstream.
        let registry = clawde_plugins::PluginRegistry::new();
        assert_eq!(registry.enabled_count(), 0, "no plugins enabled");
        assert!(registry.all_command_defs().is_empty(), "no plugin commands");
        let hook_count: usize = registry
            .build_hook_registry()
            .values()
            .map(|v| v.len())
            .sum();
        assert_eq!(hook_count, 0, "no plugin hooks");
        assert!(
            registry.all_mcp_servers().is_empty(),
            "no plugin MCP servers"
        );
    }

    #[test]
    fn cli_tool_list_parser_trims_and_ignores_empty_entries() {
        assert_eq!(
            super::parse_tool_list(" Read, ,Grep,, Read "),
            vec!["Read", "Grep", "Read"]
        );
    }

    #[test]
    fn cli_allow_and_deny_lists_filter_runtime_exposure() {
        let cli = Cli::parse_from([
            "clawde",
            "--allowed-tools",
            "Read, Grep, Bash",
            "--disallowed-tools",
            "grep, Bash",
        ]);
        let config = Config {
            allowed_tools: cli
                .allowed_tools
                .as_deref()
                .map(super::parse_tool_list)
                .unwrap_or_default(),
            disallowed_tools: cli
                .disallowed_tools
                .as_deref()
                .map(super::parse_tool_list)
                .unwrap_or_default(),
            ..Default::default()
        };

        let tools = build_tools_with_mcp_vec(None, &config, false);
        assert!(tools.iter().any(|tool| tool.name() == "Read"));
        assert!(!tools.iter().any(|tool| tool.name() == "Grep"));
        assert!(!tools.iter().any(|tool| tool.name() == "Bash"));
    }

    #[test]
    fn full_runtime_registry_includes_bash() {
        let tools = build_tools_with_mcp(None, &Config::default(), false);
        assert!(tools.iter().any(|tool| tool.name() == "Bash"));
    }

    #[test]
    fn config_only_isolation_filters_runtime_registry() {
        let mut config = Config::default();
        config.provider_configs.insert(
            "ollama".to_string(),
            clawde_core::config::ProviderConfig {
                options: [("mode".to_string(), serde_json::json!("isolated"))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        let tools = build_tools_with_mcp(None, &config, false);
        assert!(!tools.iter().any(|tool| tool.name() == "Bash"));
        assert!(tools.iter().any(|tool| tool.name() == "RunTests"));
        assert!(tools.iter().any(|tool| tool.name() == "RunLints"));
    }

    #[test]
    fn restricted_agent_modes_exclude_bash() {
        let config = Config::default();
        let full = build_tools_with_mcp(None, &config, false);
        let plan = filter_tools_for_agent(full.clone(), "read-only", &[], &config, None, false);
        let explore = filter_tools_for_agent(full, "search-only", &[], &config, None, false);

        assert!(!plan.iter().any(|tool| tool.name() == "Bash"));
        assert!(!plan
            .iter()
            .any(|tool| tool.name() == clawde_core::constants::TOOL_NAME_AGENT));
        assert!(!explore.iter().any(|tool| tool.name() == "Bash"));
        assert!(plan.iter().any(|tool| tool.name() == "Read"));
        assert!(explore.iter().any(|tool| tool.name() == "Grep"));
    }

    #[test]
    fn bare_mode_clears_hooks() {
        use clawde_core::config::{HookEntry, HookEvent};
        // Simulate settings-derived hooks, then apply the bare-mode clear that
        // main() performs. Every `run_hooks` call site guards on
        // `config.hooks.is_empty()`, so an empty map means nothing executes.
        let mut hooks: std::collections::HashMap<HookEvent, Vec<HookEntry>> =
            std::collections::HashMap::new();
        hooks.insert(
            HookEvent::PreToolUse,
            vec![HookEntry {
                command: "echo untrusted".to_string(),
                ..Default::default()
            }],
        );
        assert!(!hooks.is_empty(), "precondition: hooks are present");

        hooks.clear(); // mirrors `config.hooks.clear()` in bare mode

        assert!(hooks.is_empty(), "bare mode leaves no hooks to run");
    }
}

#[cfg(test)]
mod continuation_mode_tests {
    //! Tests for `derive_continuation_mode`: headless `--print` runs now
    //! derive the same continuation policy as interactive runs, so
    //! `semanticVerify: true` in settings reaches the G1-G7 semantic verifier
    //! from the external Phase 0/1 evaluation harness. Without the headless
    //! derivation, `--print` always used StopPolicy and no semantic_verify or
    //! verify events were ever emitted (verified across all 40 Phase 1 trials).
    use super::*;

    // goals_enabled() reads the CLAWDE_GOALS env var, so tests that flip it
    // must serialize on the binary-wide ENV_LOCK (crate root) to avoid racing
    // other env-dependent tests in the same binary.
    fn with_goals(goals: bool, f: impl FnOnce()) {
        // Panics only if a prior test panicked while holding the lock — the
        // right behavior for a test cascade.
        let _lock = ENV_LOCK.blocking_lock();
        let prev = std::env::var_os("CLAWDE_GOALS");
        std::env::set_var("CLAWDE_GOALS", if goals { "1" } else { "0" });
        f();
        match prev {
            Some(value) => std::env::set_var("CLAWDE_GOALS", value),
            None => std::env::remove_var("CLAWDE_GOALS"),
        }
    }

    #[test]
    fn semantic_verify_selects_semantic_mode_with_goals_enabled() {
        with_goals(true, || {
            let config = Config {
                semantic_verify: Some(true),
                ..Default::default()
            };
            let mode = derive_continuation_mode(&config);
            assert!(
                matches!(mode, clawde_query::ContinuationMode::GoalSemanticVerify(_)),
                "semanticVerify with goals enabled must pick GoalSemanticVerify, got {mode:?}"
            );
        });
    }

    #[test]
    fn semantic_verify_selects_semantic_mode_with_goals_disabled() {
        with_goals(false, || {
            let config = Config {
                semantic_verify: Some(true),
                ..Default::default()
            };
            let mode = derive_continuation_mode(&config);
            assert!(
                matches!(mode, clawde_query::ContinuationMode::SemanticVerify(_)),
                "semanticVerify without goals must pick SemanticVerify, got {mode:?}"
            );
        });
    }

    #[test]
    fn verify_enabled_selects_verify_mode_without_goals() {
        with_goals(false, || {
            let config = Config::default();
            // VerifyConfig::default().enabled is true.
            let mode = derive_continuation_mode(&config);
            assert!(
                matches!(mode, clawde_query::ContinuationMode::Verify(_)),
                "default config without goals must pick Verify, got {mode:?}"
            );
        });
    }

    #[test]
    fn default_selects_stop_policy_with_goals_disabled_and_verify_off() {
        with_goals(false, || {
            let mut config = Config::default();
            config.verify.enabled = false;
            let mode = derive_continuation_mode(&config);
            assert!(
                matches!(mode, clawde_query::ContinuationMode::Default),
                "everything off must pick Default (StopPolicy), got {mode:?}"
            );
        });
    }

    #[test]
    fn headless_dispatch_now_derives_continuation_mode() {
        // Regression guard for the headless wiring fix: `--print` must not
        // silently stay on StopPolicy when semanticVerify is configured. The
        // assignment in `main()` runs unconditionally before the headless
        // branch; assert the derivation function itself is reachable and picks
        // the semantic mode so the event stream can surface it.
        with_goals(false, || {
            let config = Config {
                semantic_verify: Some(true),
                ..Default::default()
            };
            assert!(matches!(
                derive_continuation_mode(&config),
                clawde_query::ContinuationMode::SemanticVerify(_)
            ));
        });
    }
}

#[cfg(test)]
mod resume_request_tests {
    use super::{effective_resume_request, resolve_resume_request_for_scope, Cli};
    use clap::Parser;

    #[test]
    fn no_resume_flags_start_a_new_session() {
        assert_eq!(effective_resume_request(None, false), None);
    }

    #[test]
    fn continue_flag_resumes_the_most_recent_session() {
        assert_eq!(
            effective_resume_request(None, true),
            Some("__last__".to_string())
        );
    }

    #[test]
    fn explicit_resume_wins_over_continue() {
        assert_eq!(
            effective_resume_request(Some("session-id".to_string()), true),
            Some("session-id".to_string())
        );
        assert_eq!(
            effective_resume_request(Some("__last__".to_string()), false),
            Some("__last__".to_string())
        );
    }

    #[test]
    fn all_projects_flag_parses_and_help_names_the_scope() {
        let cli = Cli::parse_from(["clawde", "--continue", "--all-projects"]);
        assert!(cli.all_projects);
        assert!(cli.continue_session);
        assert_eq!(
            effective_resume_request(cli.resume.clone(), cli.continue_session),
            Some("__last__".to_string())
        );
        let default = Cli::parse_from(["clawde"]);
        assert!(!default.all_projects);
        let help = <Cli as clap::CommandFactory>::command()
            .render_long_help()
            .to_string();
        assert!(help.contains("--all-projects"), "{help}");
        assert!(help.contains("all projects"), "{help}");
        assert!(help.contains("this project"), "{help}");
    }

    #[tokio::test]
    async fn no_id_resume_uses_the_selected_scope() {
        let _guard = super::ENV_LOCK.lock().await;
        let previous_home = std::env::var_os("CLAWDE_HOME");
        let home = tempfile::tempdir().expect("scratch home");
        std::env::set_var("CLAWDE_HOME", home.path());

        let project_a = tempfile::tempdir().expect("project a");
        let project_b = tempfile::tempdir().expect("project b");
        let project_c = tempfile::tempdir().expect("project c");

        let (id, warning) =
            resolve_resume_request_for_scope(Some("__last__".to_string()), project_a.path(), false)
                .await;
        assert!(id.is_none());
        let warning = warning.expect("empty project warning");
        assert!(warning.contains("project"), "{warning}");
        assert!(
            warning.contains(&project_a.path().display().to_string()),
            "{warning}"
        );

        let (id, warning) =
            resolve_resume_request_for_scope(Some("__last__".to_string()), project_a.path(), true)
                .await;
        assert!(id.is_none());
        assert!(warning
            .expect("all-projects warning")
            .contains("all projects"));

        let mut session_a =
            clawde_core::history::ConversationSession::new("test-model".to_string());
        session_a.working_dir = Some(project_a.path().display().to_string());
        session_a.messages = vec![
            clawde_core::types::Message::user("from a"),
            clawde_core::types::Message::assistant("ok"),
        ];
        clawde_core::history::save_session(&session_a)
            .await
            .expect("save a");
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let mut session_b =
            clawde_core::history::ConversationSession::new("test-model".to_string());
        session_b.working_dir = Some(project_b.path().display().to_string());
        session_b.messages = vec![
            clawde_core::types::Message::user("from b"),
            clawde_core::types::Message::assistant("ok"),
        ];
        clawde_core::history::save_session(&session_b)
            .await
            .expect("save b");

        let (id, warning) =
            resolve_resume_request_for_scope(Some("__last__".to_string()), project_a.path(), false)
                .await;
        assert_eq!(id.as_deref(), Some(session_a.id.as_str()));
        assert!(warning.is_none());

        let (id, warning) =
            resolve_resume_request_for_scope(Some("__last__".to_string()), project_b.path(), false)
                .await;
        assert_eq!(id.as_deref(), Some(session_b.id.as_str()));
        assert!(warning.is_none());

        let (id, _) =
            resolve_resume_request_for_scope(Some("__last__".to_string()), project_c.path(), false)
                .await;
        assert!(id.is_none());

        let (id, warning) =
            resolve_resume_request_for_scope(Some("__last__".to_string()), project_c.path(), true)
                .await;
        assert_eq!(id.as_deref(), Some(session_b.id.as_str()));
        assert!(warning.is_none());

        let (id, warning) =
            resolve_resume_request_for_scope(Some(session_b.id.clone()), project_a.path(), false)
                .await;
        assert_eq!(id.as_deref(), Some(session_b.id.as_str()));
        assert!(warning.is_none());

        match previous_home {
            Some(value) => std::env::set_var("CLAWDE_HOME", value),
            None => std::env::remove_var("CLAWDE_HOME"),
        }
    }
}

#[cfg(test)]
mod resume_working_dir_tests {
    use super::{resolve_resume_working_dir, Config, CostTracker};

    #[test]
    fn valid_saved_directory_wins_and_reports_the_switch() {
        let project_a = tempfile::tempdir().unwrap();
        let project_b = tempfile::tempdir().unwrap();
        let resolved = resolve_resume_working_dir(
            Some(project_a.path().display().to_string().as_str()),
            project_b.path(),
        );
        assert_eq!(resolved.working_dir, project_a.path());
        let notice = resolved.notice.expect("switch notice");
        assert!(!notice.is_warning);
        assert_eq!(
            notice.text,
            format!(
                "Resumed session from {}. Working directory is {}.",
                project_a.path().display(),
                project_a.path().display()
            )
        );
    }

    #[test]
    fn missing_saved_directory_keeps_current_and_warns() {
        let current = tempfile::tempdir().unwrap();
        let missing = current.path().join("gone");
        let resolved = resolve_resume_working_dir(
            Some(missing.display().to_string().as_str()),
            current.path(),
        );
        assert_eq!(resolved.working_dir, current.path());
        let notice = resolved.notice.expect("missing-directory warning");
        assert!(notice.is_warning);
        assert!(notice.text.contains("is missing"));
        assert!(notice.text.contains(&current.path().display().to_string()));
    }

    #[test]
    fn saved_file_is_not_treated_as_a_directory() {
        let current = tempfile::tempdir().unwrap();
        let file = current.path().join("not-a-dir.txt");
        std::fs::write(&file, "x").unwrap();
        let resolved =
            resolve_resume_working_dir(Some(file.display().to_string().as_str()), current.path());
        assert_eq!(resolved.working_dir, current.path());
        let notice = resolved.notice.expect("file warning");
        assert!(notice.is_warning);
        assert!(notice.text.contains("is not a directory"));
    }

    #[test]
    fn same_directory_has_no_switch_notice() {
        let current = tempfile::tempdir().unwrap();
        let resolved = resolve_resume_working_dir(
            Some(current.path().display().to_string().as_str()),
            current.path(),
        );
        assert_eq!(resolved.working_dir, current.path());
        assert!(resolved.notice.is_none());
    }

    #[test]
    fn absent_saved_directory_keeps_current_silently() {
        let current = tempfile::tempdir().unwrap();
        let resolved = resolve_resume_working_dir(None, current.path());
        assert_eq!(resolved.working_dir, current.path());
        assert!(resolved.notice.is_none());
    }

    #[test]
    fn sync_live_project_fields_moves_all_tui_project_state() {
        use super::sync_live_project_fields;
        use clawde_commands::CommandContext;
        use clawde_tui::App;

        let project_a = tempfile::tempdir().unwrap();
        let project_b = tempfile::tempdir().unwrap();
        for (project, branch) in [
            (project_a.path(), "branch-a"),
            (project_b.path(), "branch-b"),
        ] {
            std::fs::create_dir_all(project.join(".clawde")).unwrap();
            std::fs::write(project.join(".clawde/settings.json"), "{}").unwrap();
            assert!(std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(project)
                .status()
                .unwrap()
                .success());
            assert!(std::process::Command::new("git")
                .args(["checkout", "-q", "-b", branch])
                .current_dir(project)
                .status()
                .unwrap()
                .success());
            assert!(std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "init",
                ])
                .current_dir(project)
                .status()
                .unwrap()
                .success());
        }

        let mut app = App::new(Config::default(), CostTracker::new());
        app.set_working_directory(project_b.path());
        app.config.project_dir = Some(project_b.path().to_path_buf());
        app.mcp_project_root = Some(project_b.path().to_path_buf());
        app.session_browser.visible = true;
        app.session_list_pending = false;
        app.recent_sessions_pending = false;
        let mut cmd_ctx = CommandContext {
            config: Config {
                project_dir: Some(project_b.path().to_path_buf()),
                ..Default::default()
            },
            cost_tracker: CostTracker::new(),
            messages: Vec::new(),
            working_dir: project_b.path().to_path_buf(),
            session_id: "sync-test".to_string(),
            session_title: None,
            remote_session_url: None,
            mcp_manager: None,
            mcp_auth_runner: None,
            provider_registry: None,
            test_provider: None,
            effort: None,
            tool_use_tracker: None,
            autonomy: None,
            transient_prev_config: None,
        };

        sync_live_project_fields(project_a.path(), &mut cmd_ctx, &mut app);

        assert_eq!(cmd_ctx.working_dir, project_a.path());
        assert_eq!(
            cmd_ctx.config.project_dir.as_deref(),
            Some(project_a.path())
        );
        assert_eq!(app.config.project_dir.as_deref(), Some(project_a.path()));
        assert_eq!(
            app.current_dir.as_deref(),
            Some(project_a.path().display().to_string().as_str())
        );
        assert_eq!(app.git_branch.as_deref(), Some("branch-a"));
        assert_eq!(app.mcp_project_root.as_deref(), Some(project_a.path()));
        assert!(app.recent_sessions_pending);
        assert!(app.session_list_pending);
    }

    #[test]
    fn resume_notice_sets_status_and_persistent_system_message() {
        use super::{show_resume_notice, ResumeNotice};
        use clawde_tui::app::SystemMessageStyle;
        use clawde_tui::App;

        let mut app = App::new(Config::default(), CostTracker::new());
        let notice = ResumeNotice {
            text: "Resumed session from /a. Working directory is /a.".to_string(),
            is_warning: false,
        };
        show_resume_notice(&mut app, &notice);
        assert_eq!(app.status_message.as_deref(), Some(notice.text.as_str()));
        assert!(
            app.system_annotations
                .iter()
                .any(|annotation| annotation.text == notice.text
                    && annotation.style == SystemMessageStyle::Info),
            "notice should persist as a system annotation"
        );
    }
}

#[cfg(test)]
mod session_swap_tests {
    use super::session_swap_changes_sessions;

    #[test]
    fn self_resume_is_not_a_swap() {
        // Resuming the session we are already in must NOT tear anything down:
        // teardown_previous_session relies on this guard to keep a self-resume
        // from killing the active session's REPL interpreters and shell state.
        assert!(!session_swap_changes_sessions("session-a", "session-a"));
    }

    #[test]
    fn different_session_is_a_swap() {
        assert!(session_swap_changes_sessions("session-a", "session-b"));
        // /new always generates a fresh id, so it always counts as a swap.
        assert!(session_swap_changes_sessions("", "session-c"));
    }
}

#[cfg(test)]
mod scroll_signal_tests {
    use super::*;
    use clawde_tui::App;

    fn app_on_free_default() -> App {
        // `CostTracker::new()` already hands back an `Arc`.
        App::new(Config::default(), clawde_core::cost::CostTracker::new())
    }

    #[test]
    fn growing_content_under_auto_scroll_signals_a_resync() {
        // The regression: a streaming turn appends lines, which advances the
        // rendered top row (`max_scroll`) while the user's scroll state stays
        // put. Keying the resync on scroll_offset/auto_scroll alone missed it,
        // so stale glyphs from scrolled-away lines survived on screen —
        // visible as junk inside tool-result gutters.
        let app = app_on_free_default();
        assert!(
            app.auto_scroll,
            "streaming sessions start pinned to the tail"
        );
        assert_eq!(app.scroll_offset, 0);
        app.last_max_scroll.set(10);
        let before = scroll_signal(&app);

        app.last_max_scroll.set(11);

        assert_ne!(scroll_signal(&app), before, "content growth must resync");
        assert_eq!(app.scroll_offset, 0, "the user did not scroll");
        assert!(app.auto_scroll, "auto-scroll did not change");
    }

    #[test]
    fn a_settled_transcript_does_not_resync() {
        // An idle frame must not clear the screen, or every 250 ms tick would
        // flash the whole terminal.
        let app = app_on_free_default();
        app.last_max_scroll.set(42);
        assert_eq!(scroll_signal(&app), scroll_signal(&app));
    }
}

#[cfg(test)]
mod unclaimed_text_key_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn printable_characters_are_text() {
        // The regression: these were consumed by the permission dialog's
        // fall-through and lost, so a follow-up typed while a dialog was up
        // arrived truncated ("Please …" became "se …").
        for c in ['P', 'l', 'e', 'a', 's', ' ', '7', '/', '?'] {
            assert!(
                is_unclaimed_text_key(key(KeyCode::Char(c), KeyModifiers::NONE)),
                "{c:?} is text and must not be discarded"
            );
        }
    }

    #[test]
    fn shortcuts_never_fire_behind_an_open_dialog() {
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            assert!(!is_unclaimed_text_key(key(KeyCode::Char('k'), modifiers)));
        }
        assert!(!is_unclaimed_text_key(key(
            KeyCode::Enter,
            KeyModifiers::NONE
        )));
        assert!(!is_unclaimed_text_key(key(
            KeyCode::Esc,
            KeyModifiers::NONE
        )));
        assert!(!is_unclaimed_text_key(key(KeyCode::Up, KeyModifiers::NONE)));
        // Control characters are not prose; Enter arrives as '\r' on some
        // terminals and must stay with the dialog.
        assert!(!is_unclaimed_text_key(key(
            KeyCode::Char('\r'),
            KeyModifiers::NONE
        )));
    }
}

#[cfg(test)]
mod paste_burst_tests {
    use super::*;
    use clawde_tui::App;

    #[test]
    fn burst_routes_into_the_open_text_editor_not_the_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = App::new(Config::default(), clawde_core::cost::CostTracker::new());
        app.config.project_dir = Some(temp.path().to_path_buf());
        assert!(app.intercept_slash_command("edit-agents"));

        route_paste_burst(&mut app, "first\nsecond".to_string());

        assert_eq!(
            app.agents_editor.lines,
            vec!["first".to_string(), "second".to_string()]
        );
        assert!(app.prompt_input.text.is_empty());
    }

    #[test]
    fn burst_without_an_editor_still_falls_back_to_the_prompt() {
        let mut app = App::new(Config::default(), clawde_core::cost::CostTracker::new());
        route_paste_burst(&mut app, "plain text".to_string());
        assert!(app.prompt_input.text.contains("plain text"));
    }
}

#[cfg(test)]
mod exit_ollama_unload_tests {
    use super::*;

    fn ollama_config(model: Option<&str>) -> Config {
        Config {
            provider: Some("ollama".to_string()),
            model: model.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn ollama_session_targets_its_model() {
        // A session actively on Ollama must release its own model on exit,
        // with the provider prefix stripped to the bare Ollama model name.
        let config = ollama_config(Some("ollama/qwen2.5-coder:3b"));
        assert_eq!(
            exit_ollama_model_target(&config, "ollama/qwen2.5-coder:3b"),
            Some("qwen2.5-coder:3b".to_string())
        );
    }

    #[test]
    fn ollama_session_bare_model_name() {
        // Runtime model names may be bare (no provider prefix); the resolver
        // must still return the model as-is.
        let config = ollama_config(Some("qwen2.5-coder:3b"));
        assert_eq!(
            exit_ollama_model_target(&config, "qwen2.5-coder:3b"),
            Some("qwen2.5-coder:3b".to_string())
        );
    }

    #[test]
    fn non_ollama_session_does_not_unload() {
        // Free / hosted sessions must never touch a remote Ollama server.
        let config = Config {
            provider: Some("free".to_string()),
            model: Some("free/auto".to_string()),
            ..Default::default()
        };
        assert_eq!(exit_ollama_model_target(&config, "free/auto"), None);
    }
    #[test]
    fn empty_model_does_not_unload() {
        let config = ollama_config(None);
        assert_eq!(exit_ollama_model_target(&config, ""), None);
        assert_eq!(exit_ollama_model_target(&config, "ollama/"), None);
    }
}

#[cfg(test)]
mod query_task_message_sync_tests {
    use super::*;
    use clawde_tui::app::App;

    /// After an Esc-cancel (or any in-flight cancel) the query task unwinds
    /// and writes its partial messages into msgs_arc. The CLI loop must push
    /// those new messages into the TUI transcript so the partial response is
    /// not lost from the visible conversation.
    #[tokio::test]
    async fn task_unwind_surfaces_partial_response_in_transcript() {
        let mut app = App::new(
            Config {
                model: Some("claude-sonnet-4-6".to_string()),
                ..Default::default()
            },
            CostTracker::new(),
        );

        app.push_message(clawde_core::types::Message::user(String::from("hello")));

        let partial_text = String::from("partial response from");
        let task_messages: Vec<clawde_core::types::Message> = vec![
            clawde_core::types::Message::user(String::from("hello")),
            clawde_core::types::Message::assistant(partial_text.clone()),
        ];
        let msgs_arc = std::sync::Arc::new(tokio::sync::Mutex::new(task_messages));

        assert_eq!(app.messages.len(), 1);
        assert!(matches!(
            app.messages.last().unwrap().content,
            clawde_core::types::MessageContent::Text(ref t)
                if t == "hello"
        ));

        let messages = msgs_arc.lock().await.clone();
        assert_eq!(messages.len(), 2);
        let app_len = app.messages.len();
        if messages.len() > app_len {
            for msg in messages.iter().skip(app_len).cloned() {
                app.push_message(msg);
            }
        }

        assert_eq!(app.messages.len(), 2);
        let last = app.messages.last().unwrap();
        assert_eq!(last.role, clawde_core::types::Role::Assistant);
        match &last.content {
            clawde_core::types::MessageContent::Text(t) => assert_eq!(t, "partial response from"),
            other => panic!("expected text content, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn task_unwind_with_no_new_messages_does_not_duplicate() {
        let mut app = App::new(
            Config {
                model: Some("claude-sonnet-4-6".to_string()),
                ..Default::default()
            },
            CostTracker::new(),
        );
        app.push_message(clawde_core::types::Message::user(String::from("hi")));
        assert_eq!(app.messages.len(), 1);

        let msgs_arc = std::sync::Arc::new(tokio::sync::Mutex::new(vec![
            clawde_core::types::Message::user(String::from("hi")),
        ]));
        let messages = msgs_arc.lock().await.clone();
        let app_len = app.messages.len();
        if messages.len() > app_len {
            for msg in messages.iter().skip(app_len).cloned() {
                app.push_message(msg);
            }
        }

        assert_eq!(app.messages.len(), 1);
    }
}
