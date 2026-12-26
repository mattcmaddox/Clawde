// clawde-tools: All tool implementations for Clawde.
//
// Each tool maps to a capability the LLM can invoke: running shell commands,
// reading/writing/editing files, searching codebases, fetching web pages, etc.

// type_complexity: the REPL tool holds a boxed session-callback map whose full
// type is unwieldy; a type alias would not meaningfully improve readability.
#![allow(clippy::type_complexity)]

use async_trait::async_trait;
use clawde_core::config::PermissionMode;
use clawde_core::cost::CostTracker;
pub use clawde_core::permissions::PermissionLevel;
use clawde_core::permissions::{PermissionDecision, PermissionHandler, PermissionRequest};
use clawde_core::types::ToolDefinition;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

// Sub-modules – each contains a full tool implementation.
pub mod apply_patch;
pub mod ask_user;
pub mod batch_edit;
pub mod brief;
pub mod bundled_skills;
pub mod check_summary;
#[cfg(feature = "code_index")]
mod code_search_tool;
pub mod computer_use;
pub mod config_tool;
pub mod cron;
pub mod detect_project;
pub mod enter_plan_mode;
pub mod enter_spec_mode;
pub mod exit_plan_mode;
pub mod exit_spec_mode;
pub mod file_edit;
pub mod file_read;
pub mod file_write;
pub mod formatter;
pub mod glob_tool;
pub mod goal_complete;
pub mod grep_tool;
pub mod lenient_num;
pub mod line_endings;
pub mod lsp_tool;
pub mod mcp_auth_tool;
pub mod mcp_resources;
pub mod mcp_tool;
pub mod monitor_tool;
pub mod notebook_edit;
pub mod powershell;
pub mod pty_bash;
pub mod remote_trigger;
pub mod repl_tool;
pub mod resolve_memory_conflict;
pub mod run_lints;
pub mod run_tests;
pub mod send_message;
pub mod skill_tool;
pub mod sleep;
pub mod synthetic_output;
pub mod tasks;
pub mod team_tool;
#[cfg(test)]
pub(crate) mod test_support;
pub mod todo_write;
pub mod tool_search;
pub mod upstream_health;
pub mod web_fetch;
pub mod web_search;
pub mod worktree;

// Re-exports for convenience.
pub use apply_patch::ApplyPatchTool;
pub use ask_user::AskUserQuestionTool;
pub use batch_edit::BatchEditTool;
pub use brief::BriefTool;
pub use check_summary::{CheckKind, CheckSummary, CHECK_SUMMARY_METADATA_KEY};
#[cfg(feature = "code_index")]
pub use code_search_tool::CodeSearchTool;
pub use computer_use::ComputerUseTool;
pub use config_tool::ConfigTool;
pub use cron::{CronCreateTool, CronDeleteTool, CronListTool};
pub use detect_project::{detect_project_info, DetectProjectTool, ProjectInfo, ProjectLanguage};
pub use enter_plan_mode::EnterPlanModeTool;
pub use enter_spec_mode::EnterSpecModeTool;
pub use exit_plan_mode::ExitPlanModeTool;
pub use exit_spec_mode::ExitSpecModeTool;
pub use file_edit::FileEditTool;
pub use file_read::FileReadTool;
pub use file_write::FileWriteTool;
pub use formatter::try_format_file;
pub use glob_tool::GlobTool;
pub use goal_complete::GoalCompleteTool;
pub use grep_tool::GrepTool;
pub use lsp_tool::LspTool;
pub use mcp_auth_tool::McpAuthTool;
pub use mcp_resources::{ListMcpResourcesTool, ReadMcpResourceTool};
pub use mcp_tool::{mcp_tool_wrappers, McpToolWrapper};
pub use monitor_tool::MonitorTool;
pub use notebook_edit::NotebookEditTool;
pub use powershell::PowerShellTool;
pub use pty_bash::PtyBashTool;
pub use remote_trigger::RemoteTriggerTool;
pub use repl_tool::{kill_repl_sessions, ReplTool};
pub use resolve_memory_conflict::ResolveMemoryConflictTool;
pub use run_lints::RunLintsTool;
pub use run_tests::RunTestsTool;
pub use send_message::{drain_inbox, peek_inbox, SendMessageTool};
pub use skill_tool::SkillTool;
pub use sleep::SleepTool;
pub use synthetic_output::SyntheticOutputTool;
pub use tasks::{
    Task, TaskCreateTool, TaskGetTool, TaskListTool, TaskOutputTool, TaskStatus, TaskStopTool,
    TaskUpdateTool, TASK_STORE,
};
pub use team_tool::{register_agent_runner, AgentRunFn, TeamCreateTool, TeamDeleteTool};
pub use todo_write::TodoWriteTool;
pub use tool_search::ToolSearchTool;
pub use upstream_health::UpstreamHealthTool;
pub use web_fetch::WebFetchTool;
pub use web_search::WebSearchTool;
pub use worktree::{EnterWorktreeTool, ExitWorktreeTool};

// ---------------------------------------------------------------------------
// Tool disclosure tiers
// ---------------------------------------------------------------------------

/// Tools sent in the first request by default. Everything else built-in is
/// deferred behind `ToolSearch`; custom and MCP tools are always disclosed.
pub const CORE_TOOL_NAMES: &[&str] = &[
    clawde_core::constants::TOOL_NAME_BASH,
    clawde_core::constants::TOOL_NAME_FILE_READ,
    clawde_core::constants::TOOL_NAME_FILE_EDIT,
    clawde_core::constants::TOOL_NAME_FILE_WRITE,
    clawde_core::constants::TOOL_NAME_GLOB,
    clawde_core::constants::TOOL_NAME_GREP,
    clawde_core::constants::TOOL_NAME_WEB_FETCH,
    clawde_core::constants::TOOL_NAME_WEB_SEARCH,
    clawde_core::constants::TOOL_NAME_TODO_WRITE,
    clawde_core::constants::TOOL_NAME_ASK_USER,
    clawde_core::constants::TOOL_NAME_AGENT,
    "Skill",
    "ToolSearch",
    clawde_core::constants::TOOL_NAME_ENTER_PLAN_MODE,
    clawde_core::constants::TOOL_NAME_EXIT_PLAN_MODE,
];

/// Built-in tools that are deferred behind `ToolSearch` unless configured or
/// discovered otherwise. Names match the tool implementations exactly.
const ADVANCED_BUILTIN_TOOL_NAMES: &[&str] = &[
    clawde_core::constants::TOOL_NAME_BATCH_EDIT,
    clawde_core::constants::TOOL_NAME_APPLY_PATCH,
    clawde_core::constants::TOOL_NAME_NOTEBOOK_EDIT,
    "PowerShell",
    clawde_core::constants::TOOL_NAME_TASK_CREATE,
    clawde_core::constants::TOOL_NAME_TASK_GET,
    clawde_core::constants::TOOL_NAME_TASK_UPDATE,
    clawde_core::constants::TOOL_NAME_TASK_LIST,
    clawde_core::constants::TOOL_NAME_TASK_STOP,
    clawde_core::constants::TOOL_NAME_TASK_OUTPUT,
    clawde_core::constants::TOOL_NAME_RESOLVE_MEMORY_CONFLICT,
    clawde_core::constants::TOOL_NAME_ENTER_SPEC_MODE,
    clawde_core::constants::TOOL_NAME_EXIT_SPEC_MODE,
    "Sleep",
    "CronCreate",
    "CronDelete",
    "CronList",
    "EnterWorktree",
    "ExitWorktree",
    "ListMcpResources",
    "ReadMcpResource",
    "Brief",
    "Config",
    "UpstreamHealth",
    "SendMessage",
    "LSP",
    "REPL",
    "DetectProject",
    "RunTests",
    "RunLints",
    "TeamCreate",
    "TeamDelete",
    "StructuredOutput",
    "mcp__auth",
    "RemoteTrigger",
    "monitor",
    "GoalComplete",
    "computer",
    clawde_core::constants::TOOL_NAME_CODE_SEARCH,
];

/// Whether `name` is a built-in tool deferred behind `ToolSearch` by default.
pub fn is_advanced_builtin_tool_name(name: &str) -> bool {
    ADVANCED_BUILTIN_TOOL_NAMES.contains(&name)
}

// ---------------------------------------------------------------------------
// AskUser question channel
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Test-only env serialization
// ---------------------------------------------------------------------------

/// Crate-wide lock for tests that mutate process-global state (env vars like
/// `CLAWDE_HOME` / `HOME`, or the working directory). `cargo test --workspace`
/// runs on the default parallel runner, so every env-mutating test must
/// serialize on THIS lock — per-module `static ENV_LOCK` mutexes are separate
/// mutexes and do not serialize against each other (AGENTS.md parallel-safe
/// tests). Test-only; compiled out of production builds.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Event sent through the TUI side-channel when the `AskUserQuestion` tool
/// needs to pause the query loop and collect a response from the user.
pub struct UserQuestionEvent {
    /// The question text to display.
    pub question: String,
    /// Optional predefined choices (for multiple-choice questions).
    pub options: Option<Vec<String>>,
    /// Send the user's answer back through this channel to resume execution.
    pub reply_tx: tokio::sync::oneshot::Sender<String>,
}

// ---------------------------------------------------------------------------
// Core trait & types
// ---------------------------------------------------------------------------

/// Stable machine-readable categories for tool failures.
///
/// The human-readable `ToolResult::content` remains the model-facing payload;
/// this code is for orchestration, public telemetry, and recovery decisions.
/// New tools may continue using `ToolResult::error` and receive the legacy
/// fallback classification until they opt into a more specific category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolErrorCode {
    InvalidInput,
    PermissionDenied,
    NetworkIsolationBlocked,
    NetworkSandboxUnavailable,
    TestFailed,
    LintFailed,
    Timeout,
    ExecutionFailed,
    ToolUnavailable,
    UnknownTool,
    PlanBlocked,
    Cancelled,
}

impl ToolErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::PermissionDenied => "permission_denied",
            Self::NetworkIsolationBlocked => "network_isolation_blocked",
            Self::NetworkSandboxUnavailable => "network_sandbox_unavailable",
            Self::TestFailed => "test_failed",
            Self::LintFailed => "lint_failed",
            Self::Timeout => "timeout",
            Self::ExecutionFailed => "execution_failed",
            Self::ToolUnavailable => "tool_unavailable",
            Self::UnknownTool => "unknown_tool",
            Self::PlanBlocked => "plan_blocked",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether this error is recoverable (the model should retry with
    /// corrected arguments) vs fatal (the model should take a different
    /// approach or stop). Research: AgentDebug (Zhu et al., Sep 2025)
    /// shows that classifying errors as recoverable vs fatal improves
    /// task success by 24%.
    ///
    /// The classification is deliberately about the CALL, not the code:
    /// `TestFailed`/`LintFailed` are fatal here even though the model can
    /// recover by fixing code — the fix is a write, and the no-progress
    /// detector already resets on writes, so reclassifying them as
    /// recoverable would only weaken the detector in the true-stall case
    /// (running check after check without changing any files).
    /// [`recovery_hint`](Self::recovery_hint) still tells the model to fix
    /// the code and re-run; this method only drives orchestration (loop
    /// detection), where verification without a write is not progress.
    pub const fn is_recoverable(self) -> bool {
        matches!(
            self,
            Self::InvalidInput | Self::PermissionDenied | Self::ExecutionFailed | Self::Timeout
        )
    }

    /// Model-facing guidance for this error class. Injected after the
    /// tool error message to help the model recover correctly.
    pub const fn recovery_hint(self) -> &'static str {
        match self {
            Self::InvalidInput => {
                "This is a recoverable error. Fix the arguments and retry the same tool call."
            }
            Self::PermissionDenied => {
                "Permission was denied. Ask the user for permission, or try a different approach."
            }
            Self::ExecutionFailed => {
                "The tool execution failed. Check the error details and retry with corrected input."
            }
            Self::Timeout => {
                "The tool timed out. Simplify the request or split it into smaller steps."
            }
            Self::TestFailed | Self::LintFailed => {
                "Tests or lints failed. Read the error output and fix the code, then retry."
            }
            Self::NetworkIsolationBlocked | Self::NetworkSandboxUnavailable => {
                "Network access is blocked. Use local tools (Read, Grep, Glob, Bash) instead."
            }
            Self::ToolUnavailable | Self::UnknownTool => {
                "This tool is not available. Use a different tool to accomplish the same goal."
            }
            Self::PlanBlocked => {
                "The plan gate blocked this action. Review the plan and adjust your approach."
            }
            Self::Cancelled => "",
        }
    }
}

/// Whether a tool only reads state or can change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMutation {
    ReadOnly,
    Mutating,
}

/// Whether repeating the same call has the same effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolIdempotency {
    Idempotent,
    NonIdempotent,
}

/// Whether an orchestrator may automatically retry the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRetrySafety {
    RetrySafe,
    NeverRetry,
}

/// Whether the tool requires explicit permission approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolApprovalRequirement {
    Required,
    NotRequired,
}

/// Where the tool is allowed to operate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolWorkspaceScope {
    /// Paths must stay inside the session workspace or configured roots.
    Workspace,
    /// Session or coordination state only.
    Session,
    /// Host processes, devices, or other host-level operations.
    Host,
    /// External network or third-party integrations.
    Network,
}

/// Declarative safety contract for a tool.
///
/// The default contract is deliberately conservative: mutating and stateful
/// tools are never retry-safe, and tools keep their capability permission
/// level. Tools override [`Tool::contract`] when they know more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolContract {
    pub mutation: ToolMutation,
    pub idempotency: ToolIdempotency,
    pub retry_safety: ToolRetrySafety,
    pub approval: ToolApprovalRequirement,
    pub workspace_scope: ToolWorkspaceScope,
}

impl ToolContract {
    /// Automatic retries are allowed only for read-only, idempotent,
    /// retry-safe operations.
    pub fn permits_automatic_retry(&self) -> bool {
        self.mutation == ToolMutation::ReadOnly
            && self.idempotency == ToolIdempotency::Idempotent
            && self.retry_safety == ToolRetrySafety::RetrySafe
    }
}

/// The result of executing a tool.
#[derive(Debug, Clone)]
pub struct ToolResult {
    /// Content to send back to the model as the tool result.
    pub content: String,
    /// Images the tool produced, sent to the model as real image blocks.
    ///
    /// A tool that captures or renders an image — a screenshot, a chart, an
    /// MCP image result — cannot express it in `content`: base64 in a text
    /// block is unreadable to the model and bloats the transcript. The dispatch
    /// layer turns each entry into a `ContentBlock::Image` next to the text.
    pub images: Vec<clawde_core::types::ImageSource>,
    /// Whether this invocation was an error.
    pub is_error: bool,
    /// Optional stable category for an error result.
    pub error_code: Option<ToolErrorCode>,
    /// Optional structured metadata (for the TUI to render diffs, etc.).
    pub metadata: Option<Value>,
}

impl ToolResult {
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            is_error: false,
            error_code: None,
            metadata: None,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            is_error: true,
            error_code: None,
            metadata: None,
        }
    }

    pub fn error_with_code(code: ToolErrorCode, content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            is_error: true,
            error_code: Some(code),
            metadata: None,
        }
    }

    pub fn with_metadata(mut self, meta: Value) -> Self {
        self.metadata = Some(meta);
        self
    }

    /// Attach images the tool produced, so the model receives them as image
    /// blocks rather than as text it cannot see.
    pub fn with_images(mut self, images: Vec<clawde_core::types::ImageSource>) -> Self {
        self.images = images;
        self
    }
}

#[derive(Debug)]
pub struct PendingPermissionRequest {
    pub tool_use_id: String,
    pub request: clawde_core::permissions::PermissionRequest,
    pub reason: String,
    pub decision_tx: Option<tokio::sync::oneshot::Sender<PermissionDecision>>,
}

#[derive(Default)]
pub struct PendingPermissionStore {
    pub queue: VecDeque<PendingPermissionRequest>,
    pub waiting: HashMap<String, PendingPermissionRequest>,
}

/// Resolve a permission request that has already been surfaced to a UI.
///
/// The interactive TUI and the bridge/ACP UI share the same pending store.
/// Keeping the oneshot resolution here prevents one UI path from merely
/// dismissing its dialog while leaving the tool task blocked forever.
pub fn resolve_pending_permission(
    store: &Arc<parking_lot::Mutex<PendingPermissionStore>>,
    tool_use_id: &str,
    decision: PermissionDecision,
) -> bool {
    let Some(mut pending) = store.lock().waiting.remove(tool_use_id) else {
        return false;
    };
    if let Some(tx) = pending.decision_tx.take() {
        let _ = tx.send(decision);
    }
    true
}

/// Persistent shell state shared across Bash tool invocations within one session.
///
/// The bash tool (`PtyBashTool`) reads and writes this state on every call so
/// that `cd` and `export` commands persist across separate tool invocations, matching the
/// mental model described in the tool description ("the working directory
/// persists between commands").
#[derive(Debug, Clone, Default)]
pub struct ShellState {
    /// Current working directory as tracked by the shell state.
    /// Starts as the session's `working_dir`; updated after each `cd` command.
    pub cwd: Option<PathBuf>,
    /// Environment variable overrides exported by previous commands.
    pub env_vars: HashMap<String, String>,
}

impl ShellState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Process-global registry of shell states keyed by session_id.
/// This lets us persist cwd/env across Bash invocations without changing
/// the `ToolContext` struct (which is constructed in places we cannot modify).
static SHELL_STATE_REGISTRY: once_cell::sync::Lazy<
    dashmap::DashMap<String, Arc<parking_lot::Mutex<ShellState>>>,
> = once_cell::sync::Lazy::new(dashmap::DashMap::new);

/// Return the persistent `ShellState` for the given session, creating one if needed.
pub fn session_shell_state(session_id: &str) -> Arc<parking_lot::Mutex<ShellState>> {
    SHELL_STATE_REGISTRY
        .entry(session_id.to_string())
        .or_insert_with(|| Arc::new(parking_lot::Mutex::new(ShellState::new())))
        .clone()
}

/// Remove the shell state for a session (e.g. when the session ends).
pub fn clear_session_shell_state(session_id: &str) {
    SHELL_STATE_REGISTRY.remove(session_id);
}

/// Best-effort teardown of all per-session process/state held by the tools
/// crate: kill leftover REPL interpreters and drop the persisted shell state
/// (cwd + exported env) for `session_id`.
///
/// Deliberately does NOT touch shadow snapshots: those are keyed by
/// `working_dir` and shared across sessions (`/undo`, `/revert`, `/checkpoints`),
/// so clearing them on one session's exit would destroy another session's
/// rollback state.
pub async fn teardown_session(session_id: &str) {
    kill_repl_sessions(session_id).await;
    clear_session_shell_state(session_id);
}

/// Write `contents` to `path` atomically: write to a temp file in the same
/// directory, then rename over the destination. A crash or disk-full mid-write
/// can never leave the destination truncated or half-written.
pub(crate) async fn write_atomic(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = atomic_tmp_path(path);

    tokio::fs::write(&tmp, contents).await?;
    // Preserve the original file's permissions (e.g. the executable bit on
    // Unix), which a fresh temp file would otherwise reset.
    if let Ok(meta) = tokio::fs::metadata(path).await {
        let _ = tokio::fs::set_permissions(&tmp, meta.permissions()).await;
    }
    match tokio::fs::rename(&tmp, path).await {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            Err(e)
        }
    }
}

/// Monotonic counter for unique temp filenames. Two writes racing in the same
/// process must never share a `.clawde-tmp-*` path: the first `rename` moves the
/// second writer's scratch file away, so the second `rename` fails with ENOENT.
/// That surfaced as `Failed to write file <path>: No such file or directory
/// (os error 2)` whenever one turn issued several edits against the same file
/// (observed on `trimux` during the 2026-09-26 evaluation). Same guard — and
/// same reason — as `AUTH_TMP_SEQ` / `SETTINGS_TMP_SEQ` in `clawde-core`.
static WRITE_ATOMIC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Scratch path used by [`write_atomic`]. Unique per call, in the destination's
/// own directory so the final `rename` stays on one filesystem.
///
/// The destination is deliberately NOT canonicalized: resolving a symlinked
/// target could point the `rename` at another mount and turn a currently-working
/// write into an EXDEV failure.
fn atomic_tmp_path(path: &std::path::Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    path.with_file_name(format!(
        ".{}.clawde-tmp-{}-{}",
        file_name,
        std::process::id(),
        WRITE_ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Most match sites to name in a "must be unique" error before eliding.
const MATCH_SITES_LISTED: usize = 5;

/// One-based line numbers where `needle` begins in `haystack`.
///
/// Used to tell the model *where* an ambiguous `old_string` matched. Without
/// this, `Edit`/`BatchEdit` only report a count, the model re-reads the file and
/// guesses — and a guess that still is not unique costs another whole turn
/// (observed repeatedly on `trimux`, 2026-09-26).
///
/// Requires a non-empty `needle`; an empty one returns no sites. That
/// deliberately diverges from `str::matches`, which reports exactly one
/// (empty) match for `""`. Every caller rejects an empty `old_string` before it
/// counts, so the divergence is unreachable — and returning no sites is the
/// safe answer, because the alternative would report a line number that is
/// really just "the whole file".
pub(crate) fn match_line_numbers(haystack: &str, needle: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    if needle.is_empty() {
        return lines;
    }
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        let absolute = offset + pos;
        let line = haystack[..absolute].matches('\n').count() + 1;
        lines.push(line);
        // Advance past this match so overlapping repeats are counted the same
        // way `str::matches` counts them.
        offset = absolute + needle.len();
        if offset >= haystack.len() {
            break;
        }
    }
    lines
}

/// Render [`match_line_numbers`] as `line 12, 40, 88`, eliding long lists.
pub(crate) fn describe_match_lines(haystack: &str, needle: &str) -> String {
    let lines = match_line_numbers(haystack, needle);
    if lines.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = lines
        .iter()
        .take(MATCH_SITES_LISTED)
        .map(|l| l.to_string())
        .collect();
    let mut rendered = format!("line {}", shown.join(", "));
    if lines.len() > MATCH_SITES_LISTED {
        rendered.push_str(&format!(", … (+{} more)", lines.len() - MATCH_SITES_LISTED));
    }
    rendered
}

/// A ready-to-interpolate ` (line 2, 4)` clause, or an empty string when the
/// sites could not be determined.
///
/// Stops a caller that reaches the ambiguity branch with an empty `old_string`
/// from rendering a dangling `appears 3 times in f.txt ()` — the count in that
/// message comes from `str::matches`, which *does* report matches for `""`.
pub(crate) fn match_sites_clause(haystack: &str, needle: &str) -> String {
    let described = describe_match_lines(haystack, needle);
    if described.is_empty() {
        String::new()
    } else {
        format!(" ({described})")
    }
}

/// A cloneable handle for injecting notification messages into the next agent turn.
/// Used by background tasks with `notify_on_complete` to signal completion without polling.
#[derive(Clone)]
pub struct CompletionNotifier(Arc<dyn Fn(String) + Send + Sync>);

impl CompletionNotifier {
    pub fn new(f: impl Fn(String) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
    pub fn notify(&self, msg: String) {
        (self.0)(msg);
    }
}

/// Shared context passed to every tool invocation.
#[derive(Clone)]
pub struct ToolContext {
    pub working_dir: PathBuf,
    pub permission_mode: PermissionMode,
    pub permission_handler: Arc<dyn PermissionHandler>,
    pub cost_tracker: Arc<CostTracker>,
    pub session_id: String,
    pub file_history: Arc<parking_lot::Mutex<clawde_core::file_history::FileHistory>>,
    pub current_turn: Arc<AtomicUsize>,
    /// If true, suppress interactive prompts (batch / CI mode).
    pub non_interactive: bool,
    /// Optional MCP manager for ListMcpResources / ReadMcpResource tools.
    pub mcp_manager: Option<Arc<clawde_mcp::McpManager>>,
    /// Configured event hooks (PreToolUse, PostToolUse, etc.).
    pub config: clawde_core::config::Config,
    /// Live provider registry when the query loop has one, so read-only
    /// health tools (e.g. `UpstreamHealthTool`) can report measured upstream
    /// performance to the model. `None` in contexts without a registry (the
    /// tool then reports "no provider health data available").
    pub provider_registry: Option<std::sync::Arc<clawde_api::ProviderRegistry>>,
    /// Managed agent (manager-executor) configuration, if active.
    pub managed_agent_config: Option<clawde_core::config::ManagedAgentConfig>,
    /// Shared run budget when managed agents or a USD cap are active.
    pub run_budget: Option<Arc<clawde_core::RunBudget>>,
    /// Current session thinking-effort override. `run_query_loop` rebinds this
    /// from the loop's `QueryConfig` so sub-agents inherit the parent's effort.
    pub effort: Option<clawde_core::effort::EffortLevel>,
    /// Optional notifier for injecting completion messages into the next agent turn.
    /// Set when the query loop has a command queue wired up.
    pub completion_notifier: Option<CompletionNotifier>,
    /// Queue used by interactive mode to surface permission dialogs to the TUI.
    pub pending_permissions: Option<Arc<parking_lot::Mutex<PendingPermissionStore>>>,
    /// Shared permission manager so the interactive loop can record session/persistent approvals.
    pub permission_manager:
        Option<Arc<std::sync::Mutex<clawde_core::permissions::PermissionManager>>>,
    /// Channel for the `AskUserQuestion` tool to send questions to the TUI and
    /// receive the user's typed answer.  `None` in headless / non-interactive mode.
    pub user_question_tx: Option<tokio::sync::mpsc::UnboundedSender<UserQuestionEvent>>,
    /// Session-scoped autonomy state (autopilot). `None` when autopilot is not
    /// wired (headless, gateway, sub-agent harnesses) — autopilot then fails
    /// closed: no deferral, no queue, no non-blocking path.
    pub autonomy: Option<Arc<parking_lot::Mutex<clawde_core::autonomy::AutonomyState>>>,
    /// Cancellation token for the owning query loop (issue #218). The parallel
    /// Cancellation token for the owning query loop (issue #218). The parallel
    /// tool executor selects on this to abandon in-flight tools when the user
    /// cancels, and long-running tools may observe it to bail out early. Defaults
    /// to a fresh disconnected token; `run_query_loop` rebinds it to the loop's
    /// actual token so cancellation propagates into tools and sub-agents.
    pub cancel_token: tokio_util::sync::CancellationToken,
}

#[derive(Clone, Copy)]
struct PermissionCapabilities {
    level: PermissionLevel,
    network_capable: bool,
    stateful: bool,
}

impl ToolContext {
    /// Resolve a potentially relative path against the working directory.
    ///
    /// Returns the *un-canonicalized* join of `working_dir` and `path`:
    /// `working_dir` is NOT canonicalized here, and neither is the result.
    /// This is deliberate — the method must support paths that do not exist
    /// yet (Write/Edit/ApplyPatch create new files, and `Path::canonicalize`
    /// fails on non-existent paths).
    ///
    /// Contract for callers: any containment check against the result MUST
    /// canonicalize BOTH sides before comparing (see
    /// [`ToolContext::path_is_within_workspace`], which does exactly that), so
    /// a symlinked `working_dir` never causes a false rejection. Do not do a
    /// raw `resolved.starts_with(working_dir)` on the output of this method.
    pub fn resolve_path(&self, path: &str) -> PathBuf {
        let p = PathBuf::from(path);
        if p.is_absolute() {
            p
        } else {
            self.working_dir.join(p)
        }
    }

    /// Record a successful file-modifying tool execution for blast-radius
    /// observability (Phase 4F). Call after Write, Edit, or ApplyPatch
    /// succeeds.
    pub fn record_file_changed(&self) {
        if let Some(autonomy) = &self.autonomy {
            autonomy.lock().record_file_changed();
        }
    }

    fn permission_allowed_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.config.workspace_paths.clone();
        roots.extend(self.config.additional_dirs.clone());
        roots
    }

    fn build_permission_request(
        &self,
        tool_name: &str,
        description: &str,
        details: Option<String>,
        is_read_only: bool,
        path: Option<PathBuf>,
        capabilities: PermissionCapabilities,
    ) -> PermissionRequest {
        PermissionRequest {
            tool_name: tool_name.to_string(),
            description: description.to_string(),
            details,
            is_read_only,
            path: path.map(|p| p.display().to_string()),
            working_dir: Some(self.working_dir.clone()),
            allowed_roots: self.permission_allowed_roots(),
            context_description: None,
            network_isolated: clawde_core::network_isolation_enabled(&self.config),
            permission_level: capabilities.level,
            network_capable: capabilities.network_capable,
            stateful: capabilities.stateful,
        }
    }

    fn request_permission_inner(
        &self,
        request: PermissionRequest,
    ) -> Result<(), clawde_core::error::ClaudeError> {
        let explicitly_denied = self
            .config
            .disallowed_tools
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&request.tool_name));
        let explicitly_allowed = self
            .config
            .allowed_tools
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&request.tool_name));
        if explicitly_denied || (!self.config.allowed_tools.is_empty() && !explicitly_allowed) {
            return Err(clawde_core::error::ClaudeError::PermissionDenied(format!(
                "Tool '{}' is blocked by the configured tool access rules",
                request.tool_name
            )));
        }
        self.ensure_network_allowed_for_tool(&request.tool_name, request.network_capable)?;
        if explicitly_allowed {
            return Ok(());
        }
        let interactive_reason = request.details.clone();
        let decision = self.permission_handler.request_permission(&request);
        match decision {
            PermissionDecision::Allow | PermissionDecision::AllowPermanently => {
                // Blast-radius (Phase 4F): track review-required actions that
                // execute under bypass. Only increment when we have an autonomy
                // handle (interactive session) and the action would have been
                // review-required — i.e., bypass is allowing something that
                // autopilot would defer.
                if let Some(autonomy) = &self.autonomy {
                    let risk = clawde_core::action_risk::classify_action(
                        &request.tool_name,
                        &request.description,
                        request.permission_level,
                        request.path.as_deref(),
                        request.network_capable,
                        request.stateful,
                    );
                    if matches!(risk, clawde_core::action_risk::ActionRisk::ReviewRequired) {
                        autonomy.lock().record_risky_action_allowed();
                    }
                }
                Ok(())
            }
            PermissionDecision::Ask { reason } => {
                // Autopilot (Phase 4B): never block on a dialog. Safe actions
                // run, review-required actions are deferred with a stable id,
                // and irreversible actions are denied outright. This runs
                // before the interactive queue so an unattended session can
                // never wait on a TUI/ACP response.
                if let Some(autonomy) = &self.autonomy {
                    let mut state = autonomy.lock();
                    // Phase 4D: an approved item pre-authorizes this exact
                    // request. Consume the approval and let the call run
                    // through the normal typed executor (one approval, one
                    // execution). This is checked before classification so an
                    // approved retry is not re-deferred.
                    if let Some(_approved_id) =
                        state.take_approved_match(&self.session_id, &request)
                    {
                        return Ok(());
                    }
                    if state.is_active(&self.session_id) {
                        let risk = clawde_core::action_risk::classify_action(
                            &request.tool_name,
                            &request.description,
                            request.permission_level,
                            request.path.as_deref(),
                            request.network_capable,
                            request.stateful,
                        );
                        match risk {
                            clawde_core::action_risk::ActionRisk::Safe => return Ok(()),
                            clawde_core::action_risk::ActionRisk::Irreversible => {
                                state.record_irreversible_denied();
                                return Err(clawde_core::error::ClaudeError::PermissionDenied(
                                    format!(
                                        "Denied: '{}' is classified as irreversible and cannot run under autopilot.",
                                        request.tool_name
                                    ),
                                ));
                            }
                            clawde_core::action_risk::ActionRisk::ReviewRequired => {
                                let project_root = request
                                    .working_dir
                                    .as_deref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| self.working_dir.display().to_string());
                                let reason_text =
                                    interactive_reason.clone().unwrap_or_else(|| reason.clone());
                                match state.enqueue_tool_call(
                                    &self.session_id,
                                    &project_root,
                                    &request.tool_name,
                                    request.clone(),
                                    risk,
                                    reason_text,
                                ) {
                                    Some(item) => {
                                        return Err(clawde_core::error::ClaudeError::PermissionDenied(
                                            format!(
                                                "Deferred for user review as {}. Continue with safe work; do not retry this exact action until the user reviews it.",
                                                item.id
                                            ),
                                        ));
                                    }
                                    None => {
                                        return Err(clawde_core::error::ClaudeError::PermissionDenied(
                                            format!(
                                                "Denied: the autopilot review queue is full ({} items). Continue with safe work; do not retry this exact action.",
                                                state.capacity
                                            ),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                if self.non_interactive {
                    Err(clawde_core::error::ClaudeError::PermissionDenied(format!(
                        "Permission denied for tool '{}': {}",
                        request.tool_name,
                        interactive_reason.unwrap_or(reason)
                    )))
                } else {
                    let Some(queue) = &self.pending_permissions else {
                        return Err(clawde_core::error::ClaudeError::PermissionDenied(format!(
                            "Permission denied for tool '{}'",
                            request.tool_name
                        )));
                    };

                    let (tx, rx) = tokio::sync::oneshot::channel();
                    queue.lock().queue.push_back(PendingPermissionRequest {
                        tool_use_id: format!(
                            "perm-{}-{}",
                            self.session_id,
                            self.current_turn.fetch_add(1, Ordering::Relaxed)
                        ),
                        request,
                        reason: interactive_reason.unwrap_or(reason),
                        decision_tx: Some(tx),
                    });

                    let decision = tokio::task::block_in_place(|| rx.blocking_recv());
                    match decision {
                        Ok(PermissionDecision::Allow | PermissionDecision::AllowPermanently) => {
                            Ok(())
                        }
                        _ => Err(clawde_core::error::ClaudeError::PermissionDenied(
                            "Permission denied by user".to_string(),
                        )),
                    }
                }
            }
            _ => Err(clawde_core::error::ClaudeError::PermissionDenied(format!(
                "Permission denied for tool '{}'",
                request.tool_name
            ))),
        }
    }

    /// Enforce the session network-mode boundary using the tool's capability
    /// metadata.
    ///
    /// The dispatcher calls this with `Tool::network_capable()`. Self-gating
    /// tools must call it with `true` when they can execute arbitrary code or
    /// otherwise reach the network, so bypass permissions cannot turn an
    /// offline or private session back online. Private mode keeps only
    /// WebSearch (which then requires strict SearXNG).
    pub fn ensure_network_allowed_for_tool(
        &self,
        tool_name: &str,
        network_capable: bool,
    ) -> Result<(), clawde_core::error::ClaudeError> {
        if clawde_core::network_mode_blocks_tool(&self.config, tool_name, network_capable, false) {
            let reason = match self.config.resolve_network_mode() {
                clawde_core::NetworkMode::Offline => {
                    "network offline mode: network-capable tools are disabled"
                }
                _ => "network private mode: only SearXNG-backed WebSearch is allowed; direct and non-search network tools are disabled",
            };
            return Err(clawde_core::error::ClaudeError::PermissionDenied(format!(
                "Tool '{}' is unavailable in {}.",
                tool_name, reason
            )));
        }
        Ok(())
    }

    /// Check permissions using the concrete tool's typed capabilities.
    pub fn check_permission_for_tool(
        &self,
        tool: &dyn Tool,
        description: &str,
        is_read_only: bool,
    ) -> Result<(), clawde_core::error::ClaudeError> {
        let request = self.build_permission_request(
            tool.name(),
            description,
            None,
            is_read_only,
            None,
            PermissionCapabilities {
                level: tool.permission_level(),
                network_capable: tool.network_capable(),
                stateful: tool.stateful(),
            },
        );
        self.request_permission_inner(request)
    }

    pub fn check_permission_for_tool_path(
        &self,
        tool: &dyn Tool,
        description: &str,
        path: PathBuf,
        is_read_only: bool,
    ) -> Result<(), clawde_core::error::ClaudeError> {
        let request = self.build_permission_request(
            tool.name(),
            description,
            None,
            is_read_only,
            Some(path),
            PermissionCapabilities {
                level: tool.permission_level(),
                network_capable: tool.network_capable(),
                stateful: tool.stateful(),
            },
        );
        self.request_permission_inner(request)
    }

    pub fn check_permission_with_details_and_path_for_tool(
        &self,
        tool: &dyn Tool,
        description: &str,
        details: &str,
        path: PathBuf,
        is_read_only: bool,
        network_capable: Option<bool>,
    ) -> Result<(), clawde_core::error::ClaudeError> {
        let request = self.build_permission_request(
            tool.name(),
            description,
            Some(details.to_string()),
            is_read_only,
            Some(path),
            PermissionCapabilities {
                level: tool.permission_level(),
                network_capable: network_capable.unwrap_or_else(|| tool.network_capable()),
                stateful: tool.stateful(),
            },
        );
        self.request_permission_inner(request).map_err(|e| {
            // Normalize only the bare interactive denial ("Permission denied by
            // user") so the tool name + details are attached. Every other inner
            // error — explicit deny, network isolation, autopilot deferral with
            // its stable id, irreversible denial — must survive verbatim so the
            // model sees the actionable message (e.g. "Deferred for user review
            // as AP-001 …").
            match e {
                clawde_core::error::ClaudeError::PermissionDenied(ref msg)
                    if msg == "Permission denied by user" =>
                {
                    clawde_core::error::ClaudeError::PermissionDenied(format!(
                        "Permission denied for tool '{}': {}",
                        tool.name(),
                        details
                    ))
                }
                other => other,
            }
        })
    }

    pub fn path_is_within_workspace(&self, path: &std::path::Path) -> bool {
        let resolved = canonicalize_for_containment(path);
        let mut roots = vec![canonicalize_for_containment(&self.working_dir)];
        roots.extend(
            self.permission_allowed_roots()
                .into_iter()
                .map(|root| canonicalize_for_containment(&root)),
        );
        roots.iter().any(|root| resolved.starts_with(root))
    }

    /// Enforce the tool's workspace scope outside the model.
    ///
    /// For `Workspace`-scoped tools, every path-like input value must resolve
    /// inside the working directory or a configured workspace root. Non-file
    /// tools have no path inputs and pass unchanged.
    pub fn check_workspace_scope(&self, tool: &dyn Tool, input: &Value) -> Result<(), String> {
        let contract = tool.contract();
        if contract.workspace_scope != ToolWorkspaceScope::Workspace {
            return Ok(());
        }
        let artifact_root = canonicalize_for_containment(
            &clawde_core::config::Settings::state_dir().join("tool-results"),
        );
        let allow_artifact_read = contract.mutation == ToolMutation::ReadOnly;
        let mut raw_paths = Vec::new();
        collect_workspace_path_values(input, &mut raw_paths);
        for raw in raw_paths {
            let resolved = self.resolve_path(&raw);
            let canonical = canonicalize_for_containment(&resolved);
            if allow_artifact_read && canonical.starts_with(&artifact_root) {
                continue;
            }
            if !self.path_is_within_workspace(&resolved) {
                return Err(format!(
                    "Tool '{}' was blocked: path '{}' is outside the workspace roots. \
                     Use a path under the working directory or a configured allowed root.",
                    tool.name(),
                    raw
                ));
            }
        }
        Ok(())
    }

    pub fn current_turn_index(&self) -> usize {
        self.current_turn.load(Ordering::Relaxed)
    }

    pub fn record_file_change(
        &self,
        path: PathBuf,
        before_content: &[u8],
        after_content: &[u8],
        tool_name: &str,
    ) {
        self.file_history.lock().record_modification(
            path,
            before_content,
            after_content,
            self.current_turn_index(),
            tool_name,
        );
        // Blast-radius: every successful file write increments the counter.
        self.record_file_changed();
    }
}

/// Resolve a path for containment checks, including paths that do not exist
/// yet. The nearest existing ancestor is canonicalized (resolving symlinks),
/// then missing components are applied lexically so `..` cannot escape the
/// workspace.
fn canonicalize_for_containment(path: &std::path::Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    for ancestor in absolute.ancestors() {
        if let Ok(canonical) = std::fs::canonicalize(ancestor) {
            if let Ok(rest) = absolute.strip_prefix(ancestor) {
                let mut resolved = canonical;
                for component in rest.components() {
                    match component {
                        std::path::Component::CurDir => {}
                        std::path::Component::ParentDir => {
                            resolved.pop();
                        }
                        std::path::Component::Normal(part) => resolved.push(part),
                        std::path::Component::RootDir => resolved.push("/"),
                        std::path::Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
                    }
                }
                return resolved;
            }
        }
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            std::path::Component::Normal(part) => resolved.push(part),
            std::path::Component::RootDir => resolved.push("/"),
            std::path::Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
        }
    }
    resolved
}

/// Extract path-like values from tool input for workspace enforcement.
fn collect_workspace_path_values(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                match key.as_str() {
                    "file_path" | "filePath" | "path" | "notebook_path" | "notebookPath" => {
                        if let Some(path) = child.as_str() {
                            if !path.trim().is_empty() {
                                out.push(path.to_string());
                            }
                        }
                    }
                    "paths" | "files" => {
                        if let Some(items) = child.as_array() {
                            for item in items {
                                if let Some(path) = item.as_str() {
                                    if !path.trim().is_empty() {
                                        out.push(path.to_string());
                                    }
                                }
                            }
                        }
                    }
                    _ => collect_workspace_path_values(child, out),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_workspace_path_values(item, out);
            }
        }
        _ => {}
    }
}

/// The trait every tool must implement.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Human-readable name (matches the constant in clawde_core::constants).
    fn name(&self) -> &str;

    /// One-line description shown to the LLM.
    fn description(&self) -> &str;

    /// The permission level the tool requires.
    fn permission_level(&self) -> PermissionLevel;

    /// Whether this tool can make an outbound network request.
    ///
    /// Isolated Ollama mode removes these tools from the active tool set and
    /// the query dispatcher rejects them as a second, bypass-resistant
    /// backstop. Keep this capability metadata conservative: a false negative
    /// would expose an online side effect to offline mode.
    fn network_capable(&self) -> bool {
        false
    }

    /// Whether this tool remains available in isolated Ollama mode.
    ///
    /// This is separate from `network_capable()`: a tool may be network-capable
    /// in general but expose a narrowly validated, OS-sandboxed local mode.
    /// Such tools must enforce that mode in `execute()` and fail closed when
    /// the sandbox is unavailable. Arbitrary shell and other network-capable
    /// tools keep the default `false`.
    fn available_in_ollama_isolated_mode(&self) -> bool {
        false
    }

    /// Whether this tool performs its own permission gating inside `execute()`.
    ///
    /// - `false` (default): the central backstop in `execute_tool` is
    ///   responsible for gating this tool. Secure by default — a tool that
    ///   forgets to call `ctx.check_permission*` is still caught by the backstop
    ///   whenever its `permission_level()` is a gated level.
    /// - `true`: the tool already prompts for permission internally (it calls
    ///   `ctx.check_permission*` in `execute()`), so the central gate must NOT
    ///   also prompt — this prevents double-prompting.
    fn self_gates(&self) -> bool {
        false
    }

    /// Whether this tool mutates session or coordination state without being
    /// a filesystem/process capability. Read-only agents exclude these tools.
    fn stateful(&self) -> bool {
        false
    }

    /// Whether this tool is "advanced" / rarely used and a candidate for
    /// deferred (on-demand) disclosure rather than being sent in every request.
    ///
    /// Built-in tools outside [`CORE_TOOL_NAMES`] return `true`; custom, MCP
    /// and test tools keep the `false` default so they are always disclosed.
    /// The query loop omits advanced tools from the first request and adds a
    /// tool back once `ToolSearch` has surfaced it.
    fn advanced(&self) -> bool {
        is_advanced_builtin_tool_name(self.name())
    }

    /// Declarative safety contract for recovery, approval, and workspace
    /// policy. Defaults are conservative and derived from the capability
    /// metadata above.
    fn contract(&self) -> ToolContract {
        let permission_level = self.permission_level();
        let read_only = permission_level.is_read_only() && !self.stateful();
        let workspace_scope = if matches!(
            permission_level,
            PermissionLevel::Execute | PermissionLevel::Dangerous
        ) {
            ToolWorkspaceScope::Host
        } else if self.network_capable() || self.name().starts_with("mcp__") {
            ToolWorkspaceScope::Network
        } else if self.stateful() {
            ToolWorkspaceScope::Session
        } else {
            ToolWorkspaceScope::Workspace
        };
        ToolContract {
            mutation: if read_only {
                ToolMutation::ReadOnly
            } else {
                ToolMutation::Mutating
            },
            idempotency: if read_only {
                ToolIdempotency::Idempotent
            } else {
                ToolIdempotency::NonIdempotent
            },
            retry_safety: if read_only {
                ToolRetrySafety::RetrySafe
            } else {
                ToolRetrySafety::NeverRetry
            },
            approval: if permission_level.requires_approval() {
                ToolApprovalRequirement::Required
            } else {
                ToolApprovalRequirement::NotRequired
            },
            workspace_scope,
        }
    }

    /// JSON Schema describing the tool's input parameters.
    fn input_schema(&self) -> Value;

    /// Execute the tool with the given JSON input.
    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult;

    /// Produce a `ToolDefinition` suitable for sending to the API.
    fn to_definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_string(),
            description: self.description().to_string(),
            input_schema: self.input_schema(),
        }
    }
}

/// One built-in tool's permission and capability metadata as reported by the
/// deterministic audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAuditEntry {
    pub name: String,
    pub permission_level: PermissionLevel,
    pub network_capable: bool,
    pub available_in_ollama_isolated_mode: bool,
    pub self_gates: bool,
    pub stateful: bool,
    pub contract: ToolContract,
    pub findings: Vec<String>,
}

/// Deterministic report for the built-in tool registry. `violations` are
/// structural errors that should be fixed in code; `warnings` document
/// intentional policy edges that deserve review when a tool is changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAuditReport {
    pub entries: Vec<ToolAuditEntry>,
    pub violations: Vec<String>,
    pub warnings: Vec<String>,
}

impl ToolAuditReport {
    pub fn has_violations(&self) -> bool {
        !self.violations.is_empty()
    }
}

/// Audit every statically registered built-in tool without executing it.
///
/// Dynamic MCP tools are audited when they are wrapped and exposed by their
/// session; this report intentionally covers only the built-in registry so it
/// remains deterministic and safe for `/doctor`.
pub fn audit_builtin_tools() -> ToolAuditReport {
    let tools = all_tools();
    let mut entries = Vec::with_capacity(tools.len());
    let mut violations = Vec::new();
    let mut warnings = Vec::new();
    let mut names = std::collections::HashSet::new();

    for tool in tools {
        let name = tool.name().to_string();
        let mut findings = Vec::new();
        if name.trim().is_empty() {
            findings.push("empty tool name".to_string());
            violations.push("a registered tool has an empty name".to_string());
        }
        if !names.insert(name.to_ascii_lowercase()) {
            findings.push("duplicate tool name".to_string());
            violations.push(format!("duplicate tool name: {}", name));
        }
        if tool.description().trim().is_empty() {
            findings.push("empty description".to_string());
            violations.push(format!("{} has an empty description", name));
        }
        let schema = tool.input_schema();
        if !schema.is_object()
            || (schema.get("type").is_none() && schema.get("properties").is_none())
        {
            findings.push("invalid input schema".to_string());
            violations.push(format!("{} has an invalid input schema", name));
        }

        let permission_level = tool.permission_level();
        let network_capable = tool.network_capable();
        let isolated = tool.available_in_ollama_isolated_mode();
        let self_gates = tool.self_gates();
        let stateful = tool.stateful();
        let contract = tool.contract();
        if contract.retry_safety == ToolRetrySafety::RetrySafe
            && (contract.mutation != ToolMutation::ReadOnly
                || contract.idempotency != ToolIdempotency::Idempotent)
        {
            let finding = format!(
                "{} is marked retry-safe but is not read-only and idempotent",
                name
            );
            findings.push(finding.clone());
            warnings.push(finding);
        }
        if contract.approval == ToolApprovalRequirement::Required
            && !permission_level.requires_approval()
        {
            let finding = format!("{} requires approval but uses {:?}", name, permission_level);
            findings.push(finding.clone());
            warnings.push(finding);
        }
        if permission_level == PermissionLevel::Forbidden {
            findings.push("forbidden tool is registered".to_string());
            violations.push(format!("{} is registered with Forbidden permission", name));
        }
        if stateful && permission_level.is_read_only() {
            let finding = format!(
                "{} is stateful but uses {:?}; the stateful policy must remain enabled",
                name, permission_level
            );
            findings.push(finding.clone());
            warnings.push(finding);
        }
        if network_capable && permission_level.is_read_only() {
            let finding = format!(
                "{} is read-only but network-capable; allowed by default outside isolation",
                name
            );
            findings.push(finding.clone());
            warnings.push(finding);
        }
        if network_capable && isolated && !self_gates {
            let finding = format!(
                "{} relies on central dispatch for its isolated-mode exception",
                name
            );
            findings.push(finding.clone());
            warnings.push(finding);
        }

        entries.push(ToolAuditEntry {
            name,
            permission_level,
            network_capable,
            available_in_ollama_isolated_mode: isolated,
            self_gates,
            stateful,
            contract,
            findings,
        });
    }

    ToolAuditReport {
        entries,
        violations,
        warnings,
    }
}

/// Return all built-in tools (excluding AgentTool, which lives in cc-query).
pub fn all_tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(PtyBashTool),
        Box::new(FileReadTool),
        Box::new(FileEditTool),
        Box::new(FileWriteTool),
        Box::new(BatchEditTool),
        Box::new(ApplyPatchTool),
        Box::new(GlobTool),
        Box::new(GrepTool),
        Box::new(WebFetchTool),
        Box::new(WebSearchTool),
        Box::new(NotebookEditTool),
        Box::new(TaskCreateTool),
        Box::new(TaskGetTool),
        Box::new(TaskUpdateTool),
        Box::new(TaskListTool),
        Box::new(TaskStopTool),
        Box::new(TaskOutputTool),
        Box::new(TodoWriteTool),
        Box::new(AskUserQuestionTool),
        Box::new(ResolveMemoryConflictTool),
        Box::new(EnterPlanModeTool),
        Box::new(ExitPlanModeTool),
        Box::new(EnterSpecModeTool),
        Box::new(ExitSpecModeTool),
        Box::new(PowerShellTool),
        Box::new(SleepTool),
        Box::new(CronCreateTool),
        Box::new(CronDeleteTool),
        Box::new(CronListTool),
        Box::new(EnterWorktreeTool),
        Box::new(ExitWorktreeTool),
        Box::new(ListMcpResourcesTool),
        Box::new(ReadMcpResourceTool),
        Box::new(ToolSearchTool),
        Box::new(BriefTool),
        Box::new(ConfigTool),
        Box::new(UpstreamHealthTool),
        Box::new(SendMessageTool),
        Box::new(SkillTool),
        Box::new(LspTool),
        Box::new(ReplTool),
        Box::new(DetectProjectTool),
        Box::new(RunTestsTool),
        Box::new(RunLintsTool),
        Box::new(TeamCreateTool),
        Box::new(TeamDeleteTool),
        Box::new(SyntheticOutputTool),
        Box::new(McpAuthTool),
        Box::new(RemoteTriggerTool),
        Box::new(MonitorTool),
        Box::new(GoalCompleteTool),
        // Computer Use is only available when compiled with the feature flag.
        #[cfg(feature = "computer-use")]
        Box::new(computer_use::ComputerUseTool),
        // Local BM25 code index is opt-in via its feature flag.
        #[cfg(feature = "code_index")]
        Box::new(CodeSearchTool),
    ]
}

/// Find a tool by name. Exact names win; a unique case-insensitive match
/// recovers provider/tool-call casing drift without making ambiguous names
/// executable.
pub fn find_tool(name: &str) -> Option<Box<dyn Tool>> {
    let requested = name.trim();
    let mut tools = all_tools();
    if let Some(index) = tools.iter().position(|tool| tool.name() == requested) {
        return Some(tools.remove(index));
    }
    let mut matches = tools
        .into_iter()
        .filter(|tool| tool.name().eq_ignore_ascii_case(requested));
    let first = matches.next();
    if first.is_some() && matches.next().is_none() {
        first
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_no_unreferenced_pub_functions_in_workspace() {
        // Dead-code guard: rustc's `dead_code` lint never fires for `pub` items,
        // so a `pub fn` that nothing calls silently rots. The shared
        // implementation in `clawde_core::dead_code_guard` scans the workspace
        // and fails if any `pub fn` / `pub async fn` declared in this crate has
        // no reference anywhere except its own declaration.
        clawde_core::dead_code_guard::assert_no_dead_pub_functions(env!("CARGO_MANIFEST_DIR"));
    }

    struct AskPermissionHandler {
        reason: String,
    }

    impl clawde_core::permissions::PermissionHandler for AskPermissionHandler {
        fn check_permission(
            &self,
            _request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            clawde_core::permissions::PermissionDecision::Ask {
                reason: self.reason.clone(),
            }
        }

        fn request_permission(
            &self,
            request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            self.check_permission(request)
        }
    }

    fn test_tool_context(
        handler: Arc<dyn clawde_core::permissions::PermissionHandler>,
    ) -> ToolContext {
        use clawde_core::config::Config;

        ToolContext {
            working_dir: PathBuf::from("/workspace"),
            permission_mode: clawde_core::config::PermissionMode::Default,
            permission_handler: handler,
            cost_tracker: clawde_core::cost::CostTracker::new(),
            session_id: "test".to_string(),
            file_history: Arc::new(parking_lot::Mutex::new(
                clawde_core::file_history::FileHistory::new(),
            )),
            current_turn: Arc::new(AtomicUsize::new(0)),
            non_interactive: true,
            mcp_manager: None,
            config: Config::default(),
            provider_registry: None,
            managed_agent_config: None,
            run_budget: None,
            effort: None,
            completion_notifier: None,
            pending_permissions: None,
            permission_manager: None,
            user_question_tx: None,
            autonomy: None,
            cancel_token: tokio_util::sync::CancellationToken::new(),
        }
    }

    // ---- Tool registry tests ------------------------------------------------

    #[test]
    fn test_all_tools_non_empty() {
        let tools = all_tools();
        assert!(
            !tools.is_empty(),
            "all_tools() must return at least one tool"
        );
    }

    #[test]
    fn test_all_tools_have_unique_names() {
        let tools = all_tools();
        let mut names = std::collections::HashSet::new();
        for tool in &tools {
            assert!(
                names.insert(tool.name().to_string()),
                "Duplicate tool name: {}",
                tool.name()
            );
        }
    }

    #[test]
    fn isolated_mode_marks_indirect_network_capabilities() {
        let names: std::collections::HashSet<String> = all_tools()
            .into_iter()
            .filter(|tool| tool.network_capable())
            .map(|tool| tool.name().to_string())
            .collect();
        for name in [
            "Bash",
            "PowerShell",
            "REPL",
            "WebSearch",
            "WebFetch",
            "RemoteTrigger",
            "LSP",
            "ListMcpResources",
            "ReadMcpResource",
            "RunTests",
            "RunLints",
            "EnterWorktree",
            "CronCreate",
            "TeamCreate",
        ] {
            assert!(
                names.contains(name),
                "missing network capability for {name}"
            );
        }
    }

    #[test]
    fn isolated_mode_exception_is_narrow_and_explicit() {
        let tools = all_tools();
        let run_tests = tools.iter().find(|tool| tool.name() == "RunTests").unwrap();
        let run_lints = tools.iter().find(|tool| tool.name() == "RunLints").unwrap();
        let bash = tools.iter().find(|tool| tool.name() == "Bash").unwrap();
        assert!(run_tests.network_capable());
        assert!(run_tests.available_in_ollama_isolated_mode());
        assert!(run_lints.network_capable());
        assert!(run_lints.available_in_ollama_isolated_mode());
        assert!(bash.network_capable());
        assert!(!bash.available_in_ollama_isolated_mode());
    }

    #[test]
    fn permission_audit_covers_registry_and_has_no_structural_violations() {
        let report = audit_builtin_tools();
        assert_eq!(report.entries.len(), all_tools().len());
        assert!(
            !report.has_violations(),
            "permission audit violations: {:?}",
            report.violations
        );
        assert!(report.entries.iter().any(|entry| entry.stateful));
        assert!(report.entries.iter().any(|entry| entry.network_capable));
    }

    #[test]
    fn permission_audit_marks_stateful_none_tools_explicitly() {
        let report = audit_builtin_tools();
        let send = report
            .entries
            .iter()
            .find(|entry| entry.name == "SendMessage")
            .expect("SendMessage must be audited");
        assert_eq!(send.permission_level, PermissionLevel::None);
        assert!(send.stateful);
        assert!(send
            .findings
            .iter()
            .any(|finding| finding.contains("stateful")));
    }

    #[test]
    fn test_all_tools_have_non_empty_descriptions() {
        for tool in all_tools() {
            assert!(
                !tool.description().is_empty(),
                "Tool '{}' has empty description",
                tool.name()
            );
        }
    }

    #[test]
    fn test_all_tools_have_valid_input_schema() {
        for tool in all_tools() {
            let schema = tool.input_schema();
            assert!(
                schema.is_object(),
                "Tool '{}' input_schema must be a JSON object",
                tool.name()
            );
            assert!(
                schema.get("type").is_some() || schema.get("properties").is_some(),
                "Tool '{}' schema missing type or properties",
                tool.name()
            );
        }
    }

    #[test]
    fn test_find_tool_found() {
        let tool = find_tool("Bash");
        assert!(tool.is_some(), "Should find the Bash tool");
        assert_eq!(tool.unwrap().name(), "Bash");
    }

    #[test]
    fn test_find_tool_not_found() {
        assert!(find_tool("NonExistentTool12345").is_none());
    }

    #[test]
    fn test_find_tool_accepts_unique_case_insensitive_alias() {
        assert_eq!(
            find_tool(" bash ").map(|tool| tool.name().to_string()),
            Some("Bash".to_string())
        );
        assert_eq!(
            find_tool("read").map(|tool| tool.name().to_string()),
            Some("Read".to_string())
        );
    }

    #[test]
    fn test_core_tools_present() {
        let expected = [
            "Bash",
            "Read",
            "Edit",
            "Write",
            "Glob",
            "Grep",
            "WebFetch",
            "WebSearch",
            "TodoWrite",
            "Skill",
            "DetectProject",
            "RunTests",
            "RunLints",
        ];
        for name in &expected {
            assert!(
                find_tool(name).is_some(),
                "Expected tool '{}' not found in all_tools()",
                name
            );
        }
    }

    // ---- Autopilot deferral tests (Phase 4B) -------------------------------

    fn autopilot_context() -> (
        ToolContext,
        Arc<parking_lot::Mutex<clawde_core::autonomy::AutonomyState>>,
    ) {
        let handler = Arc::new(AskPermissionHandler {
            reason: "needs review".to_string(),
        });
        let mut ctx = test_tool_context(handler);
        ctx.non_interactive = false;
        ctx.session_id = "sess-1".to_string();
        let state = Arc::new(parking_lot::Mutex::new(
            clawde_core::autonomy::AutonomyState::new("sess-1"),
        ));
        state.lock().start_autopilot("sess-1");
        ctx.autonomy = Some(state.clone());
        (ctx, state)
    }

    #[test]
    fn autopilot_defers_review_required_actions_with_stable_id() {
        let (ctx, state) = autopilot_context();
        let err = ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git push",
                std::path::PathBuf::from("git push"),
                false,
                None,
            )
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Deferred for user review as AP-001"),
            "{}",
            msg
        );
        assert!(msg.contains("do not retry this exact action"));
        assert_eq!(state.lock().pending_count(), 1);
        let item = &state.lock().items[0];
        assert_eq!(item.id, "AP-001");
        assert_eq!(item.session_id, "sess-1");
    }

    #[test]
    fn autopilot_allows_safe_actions_without_enqueueing() {
        let (ctx, state) = autopilot_context();
        assert!(ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "ls",
                std::path::PathBuf::from("ls"),
                false,
                None,
            )
            .is_ok());
        assert_eq!(state.lock().pending_count(), 0);
    }

    #[test]
    fn autopilot_denies_irreversible_actions_without_enqueueing() {
        let (ctx, state) = autopilot_context();
        let err = ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "rm -rf /",
                std::path::PathBuf::from("rm -rf /"),
                false,
                None,
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("irreversible"),
            "{}",
            err.to_string()
        );
        assert_eq!(state.lock().pending_count(), 0);
    }

    #[test]
    fn approved_item_allows_exact_retry_and_is_consumed() {
        use clawde_core::autonomy::DeferredState;
        let (ctx, state) = autopilot_context();
        // First call defers.
        let err = ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git push",
                std::path::PathBuf::from("git push"),
                false,
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("AP-001"));
        assert_eq!(state.lock().pending_count(), 1);

        // User approves the item.
        state
            .lock()
            .approve_item("sess-1", "AP-001", |_| Ok(()))
            .unwrap();
        assert_eq!(state.lock().items[0].state, DeferredState::Approved);

        // The model retries the exact call: pre-authorized, runs, consumed.
        assert!(ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git push",
                std::path::PathBuf::from("git push"),
                false,
                None,
            )
            .is_ok());
        assert_eq!(state.lock().items[0].state, DeferredState::Completed);

        // A third attempt has no approval left -> deferred again (new id).
        let err = ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git push",
                std::path::PathBuf::from("git push"),
                false,
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("AP-002"), "{}", err);
    }

    #[test]
    fn approved_item_does_not_authorize_changed_request() {
        use clawde_core::autonomy::DeferredState;
        let (ctx, state) = autopilot_context();
        let _ = ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git push",
                std::path::PathBuf::from("git push"),
                false,
                None,
            )
            .unwrap_err();
        state
            .lock()
            .approve_item("sess-1", "AP-001", |_| Ok(()))
            .unwrap();

        // A different command must NOT consume the approval; it is deferred
        // again instead of running.
        let err = ctx
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git commit -m x",
                std::path::PathBuf::from("git commit -m x"),
                false,
                None,
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("AP-002"),
            "changed command must be re-deferred, got {}",
            err
        );
        assert_eq!(state.lock().items[0].state, DeferredState::Approved);
    }

    #[test]
    fn autopilot_falls_back_when_session_does_not_match() {
        let (ctx, _state) = autopilot_context();
        let mut mismatched = ctx.clone();
        mismatched.session_id = "other-session".to_string();
        let err = mismatched
            .check_permission_with_details_and_path_for_tool(
                &crate::pty_bash::PtyBashTool,
                "execute",
                "git push",
                std::path::PathBuf::from("git push"),
                false,
                None,
            )
            .unwrap_err();
        // No autonomy handle for this session -> ordinary interactive path with
        // no pending-permission store -> plain denial, never a deferral.
        assert!(!err.to_string().contains("Deferred for user review"));
    }

    // ---- ToolResult tests ---------------------------------------------------

    #[test]
    fn test_tool_result_success() {
        let r = ToolResult::success("done");
        assert!(!r.is_error);
        assert_eq!(r.content, "done");
        assert!(r.error_code.is_none());
        assert!(r.metadata.is_none());
    }

    #[test]
    fn test_tool_result_error() {
        let r = ToolResult::error("something went wrong");
        assert!(r.is_error);
        assert_eq!(r.content, "something went wrong");
        assert!(r.error_code.is_none());
    }

    #[test]
    fn test_tool_result_error_code_is_stable_and_preserved() {
        let r = ToolResult::error_with_code(ToolErrorCode::NetworkIsolationBlocked, "offline")
            .with_metadata(serde_json::json!({"safe": true}));
        assert_eq!(r.error_code, Some(ToolErrorCode::NetworkIsolationBlocked));
        assert_eq!(
            ToolErrorCode::NetworkIsolationBlocked.as_str(),
            "network_isolation_blocked"
        );
        assert!(r.metadata.is_some());
    }

    #[test]
    fn test_tool_result_with_metadata() {
        let r = ToolResult::success("ok")
            .with_metadata(serde_json::json!({"file": "foo.rs", "lines": 10}));
        assert!(r.metadata.is_some());
        let meta = r.metadata.unwrap();
        assert_eq!(meta["file"], "foo.rs");
    }

    // ---- ToolContext::resolve_path tests ------------------------------------

    #[test]
    fn test_resolve_path_absolute() {
        use clawde_core::permissions::AutoPermissionHandler;

        let handler = Arc::new(AutoPermissionHandler {
            mode: clawde_core::config::PermissionMode::Default,
        });
        let ctx = test_tool_context(handler);

        // Absolute paths pass through unchanged
        let resolved = ctx.resolve_path("/absolute/path/file.rs");
        assert_eq!(resolved, PathBuf::from("/absolute/path/file.rs"));
    }

    #[test]
    fn test_resolve_path_relative() {
        use clawde_core::permissions::AutoPermissionHandler;

        let handler = Arc::new(AutoPermissionHandler {
            mode: clawde_core::config::PermissionMode::Default,
        });
        let ctx = test_tool_context(handler);

        // Relative paths get joined with working_dir
        let resolved = ctx.resolve_path("src/main.rs");
        assert_eq!(resolved, PathBuf::from("/workspace/src/main.rs"));
    }

    /// The containment check must accept a file reached through a symlinked
    /// working_dir: `resolve_path` returns the un-canonicalized join, and
    /// `path_is_within_workspace` canonicalizes both sides before comparing.
    /// Guards the documented contract on `resolve_path`.
    #[cfg(unix)]
    #[test]
    fn test_path_is_within_workspace_handles_symlinked_working_dir() {
        use clawde_core::permissions::AutoPermissionHandler;
        use std::os::unix::fs::symlink;

        let real = tempfile::tempdir().unwrap();
        let link_dir = tempfile::tempdir().unwrap();
        let link = link_dir.path().join("project-link");
        symlink(real.path(), &link).unwrap();
        let file = link.join("src/main.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "fn main() {}").unwrap();

        let handler = Arc::new(AutoPermissionHandler {
            mode: clawde_core::config::PermissionMode::Default,
        });
        let ctx = ToolContext {
            working_dir: link.clone(),
            permission_mode: clawde_core::config::PermissionMode::Default,
            permission_handler: handler,
            cost_tracker: clawde_core::cost::CostTracker::new(),
            session_id: "test".to_string(),
            file_history: Arc::new(parking_lot::Mutex::new(
                clawde_core::file_history::FileHistory::new(),
            )),
            current_turn: Arc::new(AtomicUsize::new(0)),
            non_interactive: true,
            mcp_manager: None,
            config: clawde_core::config::Config::default(),
            provider_registry: None,
            managed_agent_config: None,
            run_budget: None,
            effort: None,
            completion_notifier: None,
            pending_permissions: None,
            permission_manager: None,
            user_question_tx: None,
            autonomy: None,
            cancel_token: tokio_util::sync::CancellationToken::new(),
        };

        // The un-canonicalized resolved path (through the symlink) must still
        // pass the containment check.
        let resolved = ctx.resolve_path("src/main.rs");
        assert!(ctx.path_is_within_workspace(&resolved));
        // A file outside the real target is still rejected.
        assert!(!ctx.path_is_within_workspace(std::path::Path::new("/etc/passwd")));
    }

    #[test]
    fn test_resolve_pending_permission_sends_decision_once() {
        let store = Arc::new(parking_lot::Mutex::new(PendingPermissionStore::default()));
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        store.lock().waiting.insert(
            "perm-1".to_string(),
            PendingPermissionRequest {
                tool_use_id: "perm-1".to_string(),
                request: clawde_core::permissions::PermissionRequest {
                    tool_name: "Bash".to_string(),
                    description: "run test".to_string(),
                    details: None,
                    is_read_only: false,
                    path: Some("python3 -m pytest -q".to_string()),
                    working_dir: None,
                    allowed_roots: vec![],
                    context_description: None,
                    network_isolated: false,
                    permission_level: PermissionLevel::Execute,
                    network_capable: false,
                    stateful: false,
                },
                reason: "approval required".to_string(),
                decision_tx: Some(tx),
            },
        );

        assert!(resolve_pending_permission(
            &store,
            "perm-1",
            PermissionDecision::Allow,
        ));
        assert!(matches!(rx.try_recv(), Ok(PermissionDecision::Allow)));
        assert!(!resolve_pending_permission(
            &store,
            "perm-1",
            PermissionDecision::Deny,
        ));
    }

    #[test]
    fn test_resolve_pending_permission_missing_id_is_non_destructive() {
        let store = Arc::new(parking_lot::Mutex::new(PendingPermissionStore::default()));
        assert!(!resolve_pending_permission(
            &store,
            "missing",
            PermissionDecision::Deny,
        ));
        assert!(store.lock().waiting.is_empty());
    }

    #[test]
    fn private_mode_backstop_admits_only_opted_in_mcp_tools() {
        let mut ctx = test_tool_context(Arc::new(AskPermissionHandler {
            reason: "should not reach permission handler".to_string(),
        }));
        ctx.config.network_mode = Some(clawde_core::NetworkMode::Private);
        let error = ctx
            .ensure_network_allowed_for_tool("searxng_web_url_read", true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("private mode"));
        ctx.config
            .mcp_servers
            .push(clawde_core::config::McpServerConfig {
                name: "searxng".to_string(),
                command: None,
                args: vec![],
                env: std::collections::HashMap::new(),
                url: Some("http://192.168.1.55:3008/mcp".to_string()),
                server_type: "http".to_string(),
                origin: clawde_core::config::McpServerOrigin::User,
                tools: vec![],
                read_only_tools: vec![],
                allow_in_private: true,
            });
        ctx.ensure_network_allowed_for_tool("searxng_web_url_read", true)
            .expect("opted-in MCP tool must pass the private-mode backstop");
        ctx.ensure_network_allowed_for_tool("WebFetch", true)
            .expect_err("WebFetch stays blocked in private mode");
    }

    #[test]
    fn config_only_isolation_blocks_permission_backstop_network_tools() {
        let mut ctx = test_tool_context(Arc::new(AskPermissionHandler {
            reason: "should not reach permission handler".to_string(),
        }));
        ctx.config.provider_configs.insert(
            "ollama".to_string(),
            clawde_core::config::ProviderConfig {
                options: [("mode".to_string(), serde_json::json!("isolated"))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );

        let error = ctx
            .ensure_network_allowed_for_tool("WebFetch", true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("offline mode"));
        assert!(error.contains("WebFetch"));
    }

    #[test]
    fn test_request_permission_uses_details_for_non_interactive_errors() {
        let ctx = test_tool_context(Arc::new(AskPermissionHandler {
            reason: "generic reason".to_string(),
        }));
        let request = ctx.build_permission_request(
            "PowerShell",
            "[High risk] set execution policy",
            Some("[High risk] This may modify system-wide security policy.".to_string()),
            false,
            Some(PathBuf::from("Set-ExecutionPolicy RemoteSigned")),
            PermissionCapabilities {
                level: PermissionLevel::Execute,
                network_capable: true,
                stateful: false,
            },
        );

        let error = ctx
            .request_permission_inner(request)
            .unwrap_err()
            .to_string();
        assert!(error.contains("[High risk] This may modify system-wide security policy."));
        assert!(!error.contains("generic reason"));
    }

    #[test]
    fn test_request_permission_falls_back_to_handler_reason_without_details() {
        let ctx = test_tool_context(Arc::new(AskPermissionHandler {
            reason: "generic reason".to_string(),
        }));
        let request = ctx.build_permission_request(
            "Bash",
            "run ls",
            None,
            false,
            Some(PathBuf::from("ls -la")),
            PermissionCapabilities {
                level: PermissionLevel::Execute,
                network_capable: true,
                stateful: false,
            },
        );

        let error = ctx
            .request_permission_inner(request)
            .unwrap_err()
            .to_string();
        assert!(error.contains("generic reason"));
    }

    // ---- PermissionLevel tests ---------------------------------------------

    #[test]
    fn test_permission_level_order() {
        // Just verify the variants exist and are distinct
        assert_ne!(PermissionLevel::None, PermissionLevel::ReadOnly);
        assert_ne!(PermissionLevel::Write, PermissionLevel::Execute);
        assert_ne!(PermissionLevel::Execute, PermissionLevel::Dangerous);
    }

    #[test]
    fn test_bash_tool_permission_level() {
        assert_eq!(PtyBashTool.permission_level(), PermissionLevel::Execute);
    }

    #[test]
    fn test_file_read_permission_level() {
        assert_eq!(FileReadTool.permission_level(), PermissionLevel::ReadOnly);
    }

    #[test]
    fn test_file_edit_permission_level() {
        assert_eq!(FileEditTool.permission_level(), PermissionLevel::Write);
    }

    #[test]
    fn test_file_write_permission_level() {
        assert_eq!(FileWriteTool.permission_level(), PermissionLevel::Write);
    }

    // ---- Tool contract tests ------------------------------------------------

    #[test]
    fn builtin_tool_contracts_expose_recovery_and_scope_metadata() {
        let read = FileReadTool.contract();
        assert_eq!(read.mutation, ToolMutation::ReadOnly);
        assert_eq!(read.idempotency, ToolIdempotency::Idempotent);
        assert_eq!(read.retry_safety, ToolRetrySafety::RetrySafe);
        assert_eq!(read.approval, ToolApprovalRequirement::NotRequired);
        assert_eq!(read.workspace_scope, ToolWorkspaceScope::Workspace);
        assert!(read.permits_automatic_retry());

        let write = FileWriteTool.contract();
        assert_eq!(write.mutation, ToolMutation::Mutating);
        assert_eq!(write.idempotency, ToolIdempotency::NonIdempotent);
        assert_eq!(write.retry_safety, ToolRetrySafety::NeverRetry);
        assert_eq!(write.approval, ToolApprovalRequirement::Required);
        assert_eq!(write.workspace_scope, ToolWorkspaceScope::Workspace);
        assert!(!write.permits_automatic_retry());

        let bash = PtyBashTool.contract();
        assert_eq!(bash.mutation, ToolMutation::Mutating);
        assert_eq!(bash.retry_safety, ToolRetrySafety::NeverRetry);
        assert_eq!(bash.approval, ToolApprovalRequirement::Required);
        assert_eq!(bash.workspace_scope, ToolWorkspaceScope::Host);
        assert!(!bash.permits_automatic_retry());

        let fetch = WebFetchTool.contract();
        assert_eq!(fetch.mutation, ToolMutation::ReadOnly);
        assert_eq!(fetch.idempotency, ToolIdempotency::Idempotent);
        assert_eq!(fetch.retry_safety, ToolRetrySafety::RetrySafe);
        assert_eq!(fetch.workspace_scope, ToolWorkspaceScope::Network);
        assert!(fetch.permits_automatic_retry());

        let report = audit_builtin_tools();
        assert!(report
            .entries
            .iter()
            .any(|entry| entry.name == "Read" && entry.contract == read));
    }

    #[test]
    fn contract_never_allows_retry_for_mutating_or_non_idempotent_tools() {
        let mut contract = FileReadTool.contract();
        assert!(contract.permits_automatic_retry());
        contract.mutation = ToolMutation::Mutating;
        assert!(!contract.permits_automatic_retry());
        contract.mutation = ToolMutation::ReadOnly;
        contract.idempotency = ToolIdempotency::NonIdempotent;
        assert!(!contract.permits_automatic_retry());
        contract.idempotency = ToolIdempotency::Idempotent;
        contract.retry_safety = ToolRetrySafety::NeverRetry;
        assert!(!contract.permits_automatic_retry());
    }

    #[test]
    fn workspace_scope_check_blocks_outside_paths_and_allows_configured_roots() {
        use clawde_core::permissions::AutoPermissionHandler;
        let dir = tempfile::tempdir().unwrap();
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let handler = Arc::new(AutoPermissionHandler {
            mode: clawde_core::config::PermissionMode::Default,
        });
        let mut ctx = test_tool_context(handler);
        ctx.working_dir = dir.path().to_path_buf();

        let inside = dir.path().join("new/nested/file.rs");
        assert!(ctx.path_is_within_workspace(&inside));
        assert!(ctx
            .check_workspace_scope(
                &FileWriteTool,
                &serde_json::json!({"file_path": inside.to_string_lossy()})
            )
            .is_ok());

        let outside_file = outside.path().join("escaped.rs");
        let err = ctx
            .check_workspace_scope(
                &FileWriteTool,
                &serde_json::json!({"file_path": outside_file.to_string_lossy()}),
            )
            .unwrap_err();
        assert!(err.contains("outside the workspace roots"), "{}", err);

        let err = ctx
            .check_workspace_scope(
                &FileWriteTool,
                &serde_json::json!({"file_path": "../escaped.rs"}),
            )
            .unwrap_err();
        assert!(err.contains("outside the workspace roots"), "{}", err);

        let nested_input = serde_json::json!({
            "edits": [{"file_path": outside_file.to_string_lossy()}]
        });
        assert!(ctx
            .check_workspace_scope(&FileWriteTool, &nested_input)
            .is_err());

        ctx.config
            .workspace_paths
            .push(allowed.path().to_path_buf());
        let allowed_file = allowed.path().join("ok.rs");
        assert!(ctx
            .check_workspace_scope(
                &FileWriteTool,
                &serde_json::json!({"file_path": allowed_file.to_string_lossy()})
            )
            .is_ok());

        // Large tool-result artifacts are readable by read-only tools, but
        // never writable through the workspace-scope path check.
        let artifact_file = clawde_core::config::Settings::state_dir()
            .join("tool-results")
            .join("session")
            .join("out.txt");
        assert!(ctx
            .check_workspace_scope(
                &FileReadTool,
                &serde_json::json!({"file_path": artifact_file.to_string_lossy()})
            )
            .is_ok());
        assert!(ctx
            .check_workspace_scope(
                &FileWriteTool,
                &serde_json::json!({"file_path": artifact_file.to_string_lossy()})
            )
            .is_err());

        // Network/host tools are not evaluated by the filesystem-root check.
        assert!(ctx
            .check_workspace_scope(
                &PtyBashTool,
                &serde_json::json!({"path": outside_file.to_string_lossy()})
            )
            .is_ok());
    }

    // ---- Tool to_definition tests ------------------------------------------

    #[test]
    fn test_tool_to_definition() {
        let def = PtyBashTool.to_definition();
        assert_eq!(def.name, "Bash");
        assert!(!def.description.is_empty());
        assert!(def.input_schema.is_object());
    }

    // ---- write_atomic tests -------------------------------------------------
    //
    // `write_atomic` is the single atomic-write path that ApplyPatch, BatchEdit,
    // NotebookEdit and the cron store (#226) all route through. These tests pin
    // its contract: it writes the exact bytes and never leaves a temp file
    // behind on success — the guarantee that makes those tools crash-safe.

    /// Count the `.clawde-tmp-*` scratch files left in `dir`.
    fn count_atomic_tmp_files(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".clawde-tmp-"))
            .count()
    }

    #[tokio::test]
    async fn write_atomic_writes_content_and_leaves_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.txt");

        // Fresh file.
        write_atomic(&path, b"hello\nworld\n").await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\nworld\n");
        assert_eq!(count_atomic_tmp_files(dir.path()), 0, "no tmp after create");

        // Overwrite an existing file (the crash-truncation scenario #226 fixes).
        write_atomic(&path, b"replaced").await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced");
        assert_eq!(
            count_atomic_tmp_files(dir.path()),
            0,
            "no tmp after overwrite"
        );
    }

    /// The executable bit (and other permissions) must survive an atomic
    /// overwrite, since we rename a fresh temp file over the destination.
    #[cfg(unix)]
    #[tokio::test]
    async fn write_atomic_preserves_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.sh");

        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();

        write_atomic(&path, b"#!/bin/sh\necho hi\n").await.unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "executable bit preserved");
        assert_eq!(count_atomic_tmp_files(dir.path()), 0);
    }

    /// Two writes aimed at one destination must never share a scratch path. When
    /// they did, the first `rename` moved the second writer's temp file away and
    /// the second `rename` failed with ENOENT — reported to the model as
    /// `Failed to write file <path>: No such file or directory (os error 2)`
    /// when a single turn fired several edits at the same file.
    #[test]
    fn atomic_tmp_paths_are_unique_per_call() {
        let dest = std::path::Path::new("/tmp/same-destination.txt");
        let first = atomic_tmp_path(dest);
        let second = atomic_tmp_path(dest);

        assert_ne!(
            first, second,
            "concurrent writes to one file must not share a temp path"
        );
        // Same directory as the destination, so the rename stays on one
        // filesystem.
        assert_eq!(first.parent(), dest.parent());
        assert_eq!(second.parent(), dest.parent());
    }

    /// End-to-end half of the same bug: many overlapping writes to a single
    /// destination must all report success. Pre-fix, the shared temp name made
    /// the losers fail with ENOENT.
    #[tokio::test]
    async fn concurrent_writes_to_one_file_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("contended.txt");

        for round in 0..8u32 {
            let mut tasks = Vec::new();
            for writer in 0..16u32 {
                let path = path.clone();
                tasks.push(tokio::spawn(async move {
                    let payload = format!("round-{round}-writer-{writer}");
                    let outcome = write_atomic(&path, payload.as_bytes()).await;
                    (payload, outcome)
                }));
            }

            let mut payloads = Vec::new();
            for task in tasks {
                let (payload, outcome) = task.await.unwrap();
                assert!(
                    outcome.is_ok(),
                    "round {round}: concurrent write of {payload} failed: {:?}",
                    outcome.err()
                );
                payloads.push(payload);
            }

            let landed = std::fs::read_to_string(&path).unwrap();
            assert!(
                payloads.contains(&landed),
                "landed content must be exactly one writer's payload, got {landed:?}"
            );
        }

        assert_eq!(
            count_atomic_tmp_files(dir.path()),
            0,
            "no scratch files may survive the concurrent writes"
        );
    }

    // ---- match-site reporting (Edit / BatchEdit ambiguity errors) -----------

    /// The ambiguity error has to say *where* the matches are, otherwise the
    /// model re-reads the file and guesses — and a wrong guess burns a turn.
    #[test]
    fn match_line_numbers_locates_every_match() {
        let source = "alpha\nbeta\nalpha\ngamma\nalpha\n";
        assert_eq!(match_line_numbers(source, "alpha"), vec![1, 3, 5]);
        assert_eq!(match_line_numbers(source, "gamma"), vec![4]);
        // Lines are one-based, and a match at the very top is line 1.
        assert_eq!(match_line_numbers("alpha\n", "alpha"), vec![1]);
    }

    /// No match (or an empty needle) reports nothing rather than panicking.
    #[test]
    fn match_line_numbers_handles_absent_and_empty_needles() {
        assert!(match_line_numbers("alpha\n", "missing").is_empty());
        assert!(match_line_numbers("alpha\n", "").is_empty());
    }

    /// Consecutive matches on one line are each counted, matching how
    /// `str::matches(..).count()` (the uniqueness check) counts them.
    #[test]
    fn match_line_numbers_counts_repeats_within_a_line() {
        let source = "let x = 1; let x = 2;\n";
        assert_eq!(match_line_numbers(source, "let x"), vec![1, 1]);
    }

    /// Long lists elide so one error cannot flood the context window.
    #[test]
    fn describe_match_lines_elides_long_lists() {
        let source = "hit\n".repeat(9);
        let described = describe_match_lines(&source, "hit");
        assert!(
            described.starts_with("line 1, 2, 3, 4, 5"),
            "got: {described}"
        );
        assert!(described.ends_with("(+4 more)"), "got: {described}");
    }

    /// A short list is printed in full, and an absent needle prints nothing.
    #[test]
    fn describe_match_lines_prints_short_lists_and_empty() {
        assert_eq!(describe_match_lines("a\nb\na\n", "a"), "line 1, 3");
        assert_eq!(describe_match_lines("a\n", "zzz"), "");
    }

    /// Pin the one intentional divergence from `str::matches`, so it stays a
    /// documented contract rather than something a future reader rediscovers.
    /// An empty needle makes `str::matches` report `len + 1` matches (one before
    /// every character plus one at the end), which is why every call site must
    /// reject an empty `old_string` before it counts. Our helper answers "no
    /// sites" instead, and the clause collapses, so a caller that ever lost that
    /// guard could not emit a dangling `()`.
    #[test]
    fn empty_needle_reports_no_sites_and_renders_no_clause() {
        assert_eq!("".matches("").count(), 1);
        assert_eq!("abc".matches("").count(), 4);
        assert!(match_line_numbers("abc", "").is_empty());
        assert_eq!(match_sites_clause("abc", ""), "");
        assert_eq!(match_sites_clause("a\na\n", "a"), " (line 1, 2)");
    }

    /// The uniqueness decision uses `str::matches(..).count()`; the error text
    /// lists sites from [`match_line_numbers`]. If the two ever disagreed, the
    /// message would contradict itself ("appears 2 times (line 5)"). This walks
    /// a deterministic cross-product of texts and non-empty needles — the
    /// documented precondition — and asserts they always agree.
    #[test]
    fn match_site_count_always_agrees_with_str_matches() {
        let texts = [
            "",
            "a",
            "\n",
            "a\na",
            "a\na\na\n",
            "aa",
            "aaaa",
            "aabaa",
            "ab\nab\nab",
            "line1\nline2\nline1\nline3\nline1\n",
            "x\r\nx\r\nx",
        ];
        let needles = ["a", "aa", "ab", "x", "line1", "\n", "a\n", "aabaa", "zzz"];

        for text in texts {
            for needle in needles {
                let counted = text.matches(needle).count();
                let listed = match_line_numbers(text, needle).len();
                assert_eq!(
                    counted, listed,
                    "str::matches and match_line_numbers disagree for \
                     text={text:?} needle={needle:?}"
                );
            }
        }
    }

    /// The listed lines must actually contain the needle — otherwise the model
    /// is sent to a line that does not hold the match.
    #[test]
    fn every_listed_line_really_contains_the_needle() {
        let text = "alpha\nbeta\nalpha\ngamma\nalpha\ndelta alpha\n";
        for line_no in match_line_numbers(text, "alpha") {
            let line = text.lines().nth(line_no - 1).expect("line exists");
            assert!(
                line.contains("alpha"),
                "reported line {line_no} ({line:?}) does not contain the needle"
            );
        }
    }
}

#[cfg(test)]
mod tool_tier_tests {
    use super::*;

    #[test]
    fn advanced_tier_covers_every_non_core_builtin() {
        let tools = all_tools();
        let names: std::collections::HashSet<String> =
            tools.iter().map(|tool| tool.name().to_string()).collect();
        for core in CORE_TOOL_NAMES {
            if *core == clawde_core::constants::TOOL_NAME_AGENT {
                continue;
            }
            assert!(
                names.contains(*core),
                "core tool missing from all_tools: {core}"
            );
        }
        assert!(CORE_TOOL_NAMES.len() <= 20, "core set stays small");
        for tool in &tools {
            if CORE_TOOL_NAMES.contains(&tool.name()) {
                assert!(
                    !tool.advanced(),
                    "core tool marked advanced: {}",
                    tool.name()
                );
            } else {
                assert!(
                    tool.advanced(),
                    "non-core builtin not deferred behind ToolSearch: {}",
                    tool.name()
                );
            }
        }
        assert!(!is_advanced_builtin_tool_name("SomeCustomTool"));
    }
}
