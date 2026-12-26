// cc-core: Core types, error handling, configuration, settings, and constants
// for Clawde.
//
// All sub-modules are defined inline below.

// too_many_arguments: several config-import and permission-resolution helpers
// legitimately thread many parameters; grouping them into structs is a larger
// refactor out of scope for this cleanup.
#![allow(clippy::too_many_arguments)]
// should_implement_trait: intentional inherent `from_str` constructors that
// return domain-specific types, not the std `FromStr` trait.
#![allow(clippy::should_implement_trait)]

// Branded provider / model identifier newtypes.
pub mod provider_id;
pub use provider_id::{ModelId, ProviderId};

// Ranked followups emitted by the model and rendered by interactive clients.
pub mod followup_history;
pub mod followup_usage;
pub mod followups;
pub use followup_history::FollowupHistory;
pub use followup_usage::FollowupUsage;
pub use followups::{
    parse_and_strip as parse_ranked_followups, FollowupRank, ParsedFollowups, RankedFollowup,
};

// Named mode presets (bundles of config knobs + decision-rule posture).
pub mod modes;
pub use modes::{
    all_modes, apply_mode, builtin_modes, find_mode, load_modes_dir, mode_prompt_block,
    resolve_mode_block, AskAmbiguityMode, CheckinCadence, ModeDef, PlanKnobs,
};

// Session transcript persistence (JSONL, matches TS sessionStorage.ts schema).
pub mod session_digest;
pub mod session_import;
pub mod session_storage;
pub mod session_store;

// Cross-agent session history absorption with persistence + dedup watermarking.
pub mod external_absorb;

// SQLite-backed session storage (faster alternative to JSONL).
pub mod sqlite_storage;
pub use sqlite_storage::{SessionSummary, SqliteSessionStore};

// Attachment pipeline — assembles per-turn context attachments (T1-6).
pub mod attachments;

// Git utilities (T4-3).
pub mod git_utils;

// Credential storage for provider API keys and OAuth tokens.
pub mod auth_store;
pub use auth_store::{AuthStore, StoredCredential};

// GitHub Device Code Flow (RFC 8628) for OAuth device authorization.
pub mod device_code;

// Utility modules ported from src/utils/
pub mod action_risk;
pub use action_risk::{classify_action, risk_tier, ActionRisk, RiskTier};
pub mod autonomy;
pub use autonomy::{
    AutonomyMode, AutonomyState, DeferredItem, DeferredKind, DeferredPayload, DeferredState,
    DEFAULT_QUEUE_CAPACITY,
};
pub mod auto_mode;
pub mod crypto_utils;
pub mod format_utils;
pub mod spinner;
pub mod status_notices;
pub mod token_budget;
pub mod truncate;
pub use spinner::{
    sample_completion_verb, sample_spinner_verb, SPINNER_VERBS, TURN_COMPLETION_VERBS,
};

// AGENTS.md hierarchical memory loading (T4-1).
pub mod claudemd;

// Managed-run budget policy and reserve/settle ledger.
pub mod budget;
pub use budget::{
    BudgetConcurrencyError, BudgetConfigError, BudgetLease, BudgetLimitExceeded, BudgetPolicy,
    BudgetRole, BudgetScope, BudgetSettlement, BudgetSnapshot, BudgetTokenUsage, RunBudget,
};

// Message manipulation utilities (T4-2).
pub mod message_utils;

// Per-session file modification history (T4-6).
pub mod file_history;

// Snapshot/undo system — tracks file changes per session for /undo support.
pub mod snapshot;

// Per-session durable objectives (/goal feature).
pub mod goal;
pub use goal::{
    goal_continuation_message, goal_kickoff_message, goal_system_prompt_addendum, goals_enabled,
    Goal, GoalError, GoalStatus, GoalStore, MAX_GOAL_TURNS, MAX_OBJECTIVE_CHARS,
};

// MCP resource prompt template rendering with variable substitution.
pub mod mcp_templates;

// IDE environment detection (VS Code, Cursor, JetBrains, …).
pub mod ide;
pub use ide::{detect_ide, IdeKind};

// Background update checker — compares running version against GitHub releases.
pub mod update_check;
pub use update_check::{check_for_updates, UpdateInfo};

// Shared GitHub REST API config: repo path + pre-configured client.
pub mod github;
pub use github::{api_client, GITHUB_API_BASE, GITHUB_REPO};

// In-memory key rotation state machine with cooldown tracking.
pub mod key_ring;
pub use key_ring::{KeyRing, KeyStatus};

// Re-export commonly used types at the crate root
pub use config::{
    builtin_managed_agent_presets, default_agents, is_network_blocked, network_isolation_enabled,
    network_mode_blocks_tool, network_private_enabled, ollama_ctx_mismatch_warning_for_config,
    ollama_status, ollama_status_for_config, ollama_unload_models, ollama_unload_models_for_config,
    set_network_blocked, spawn_ollama_preload_for_config, spawn_ollama_unload,
    spawn_ollama_unload_for_config, strip_jsonc_comments, substitute_env_vars, AcpServerConfig,
    AgentDefinition, BudgetSplitPolicy, CommandTemplate, Config, FormatterConfig, GatewayConfig,
    GatewayVirtualKey, ManagedAgentConfig, ManagedAgentPreset, McpServerConfig, McpServerOrigin,
    NetworkMode, OllamaLoadedModel, OllamaStatus, OutputFormat, PermissionMode, ProviderConfig,
    Settings, SkillsConfig, Theme, VerifyConfig, VerifySandbox,
};
pub use error::{ClaudeError, Result};
pub use import_config::{
    build_import_preview, execute_import, summarize_import_result, ClaudeMdPreview,
    ImportExecutionResult, ImportPaths, ImportPreview, ImportSelection, PreviewAction,
    PreviewField, SettingsPreview,
};
pub use types::{
    CitationsConfig, ContentBlock, DocumentSource, ImageSource, Message, MessageContent,
    MessageCost, Role, ToolDefinition, ToolResultContent, UsageInfo,
};

// Skill discovery: filesystem and git URL skill loading.
/// Test-support helper for the workspace dead-code guard. Every crate's test
/// suite calls [`dead_code_guard::assert_no_dead_pub_functions`] so a `pub fn`
/// that nothing calls can't silently rot (rustc's `dead_code` lint never fires
/// for `pub` items).
pub mod dead_code_guard;
pub mod plan;
pub mod skill_discovery;
pub mod spec;
pub use plan::{
    PlanAdvanceEvidence, PlanEvidence, PlanProgress, PlanProgressEvent, PlanStateError, PlanStatus,
    PlanStep, PlanStepPhase, PlanStepStatus, PlanTransition, PLAN_FAILURE_REPLAN_THRESHOLD,
    PLAN_MAX_REPLANS, PLAN_PROGRESS_SCHEMA_VERSION,
};
// Debounced filesystem watcher for project files.
pub mod watcher;

// Shared hierarchical slash-command metadata. Kept in core so the TUI can
// discover nested routes without introducing a commands↔TUI dependency cycle.
pub mod slash_commands;
pub use cost::CostTracker;
pub use history::ConversationSession;
pub use paths::clawde_home;
pub use permissions::{
    format_permission_reason, AutoPermissionHandler, InteractivePermissionHandler,
    ManagedAutoPermissionHandler, ManagedInteractivePermissionHandler, PermissionAction,
    PermissionDecision, PermissionHandler, PermissionLevel, PermissionManager, PermissionRequest,
    PermissionRule, PermissionScope, SerializedPermissionRule,
};
pub use skill_discovery::{
    discover_skills, discover_skills_with_roots, parse_skill_file, DiscoveredSkill,
};

// ---------------------------------------------------------------------------
// error module
// ---------------------------------------------------------------------------
pub mod error {
    use thiserror::Error;

    /// The unified error type for Clawde.
    #[derive(Error, Debug)]
    pub enum ClaudeError {
        #[error("API error: {0}")]
        Api(String),

        #[error("API error {status}: {message}")]
        ApiStatus { status: u16, message: String },

        #[error("Authentication error: {0}")]
        Auth(String),

        #[error("Permission denied: {0}")]
        PermissionDenied(String),

        #[error("Tool error: {0}")]
        Tool(String),

        #[error("IO error: {0}")]
        Io(#[from] std::io::Error),

        #[error("JSON error: {0}")]
        Json(#[from] serde_json::Error),

        #[error("HTTP error: {0}")]
        Http(#[from] reqwest::Error),

        #[error("Rate limit exceeded")]
        RateLimit,

        #[error("Context window exceeded")]
        ContextWindowExceeded,

        #[error("Max tokens reached")]
        MaxTokensReached,

        #[error("Cancelled")]
        Cancelled,

        #[error("Configuration error: {0}")]
        Config(String),

        #[error("MCP error: {0}")]
        Mcp(String),

        #[error("{0}")]
        Other(String),
    }

    /// Convenience alias used throughout the project.
    pub type Result<T> = std::result::Result<T, ClaudeError>;

    impl ClaudeError {
        /// Return `true` when the caller should retry the request.
        pub fn is_retryable(&self) -> bool {
            matches!(
                self,
                ClaudeError::RateLimit
                    | ClaudeError::ApiStatus { status: 429, .. }
                    | ClaudeError::ApiStatus { status: 529, .. }
            )
        }

        /// Return `true` for errors that mean the conversation cannot continue
        /// without intervention (e.g. compaction or context-window reset).
        #[allow(dead_code)]
        pub fn is_context_limit(&self) -> bool {
            matches!(
                self,
                ClaudeError::ContextWindowExceeded | ClaudeError::MaxTokensReached
            )
        }
    }
}

// ---------------------------------------------------------------------------
// types module
// ---------------------------------------------------------------------------
pub mod types {
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    // ---- Roles -----------------------------------------------------------

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "lowercase")]
    pub enum Role {
        User,
        Assistant,
    }

    // ---- Content blocks --------------------------------------------------

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum ContentBlock {
        Text {
            text: String,
        },
        Image {
            source: ImageSource,
        },
        ToolUse {
            id: String,
            name: String,
            input: Value,
            /// Opaque, provider-supplied metadata that must be echoed back
            /// verbatim on subsequent turns for the tool call to be accepted.
            /// Currently carries Google Gemini's `thoughtSignature` for thinking
            /// models (issue #311); `None` for every other provider. Persisted
            /// with the session so it survives save/load.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            thought_signature: Option<String>,
        },
        ToolResult {
            tool_use_id: String,
            content: ToolResultContent,
            #[serde(skip_serializing_if = "Option::is_none")]
            is_error: Option<bool>,
        },
        Thinking {
            thinking: String,
            signature: String,
        },
        RedactedThinking {
            data: String,
        },
        Document {
            source: DocumentSource,
            #[serde(skip_serializing_if = "Option::is_none")]
            title: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            context: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            citations: Option<CitationsConfig>,
        },
        /// A `!`-prefixed shell command invoked by the user, with its captured output.
        /// Rendered as a faint gray block with a `!command` header.
        UserLocalCommandOutput {
            command: String,
            output: String,
        },
        /// A skill/slash-command invocation entered by the user.
        /// Rendered as `▸ name args` with cyan styling.
        UserCommand {
            name: String,
            args: String,
        },
        /// A memory key/value written by the user (e.g. via `/memory`).
        /// Rendered as `# key: value` in cyan with a `Got it.` footer.
        UserMemoryInput {
            key: String,
            value: String,
        },
        /// A system-level API error, rendered as a red-bordered block.
        /// Shows first 5 lines with `[expand]` hint when truncated, and an
        /// optional `Retrying in Ns...` countdown line when `retry_secs` is set.
        SystemAPIError {
            message: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            retry_secs: Option<u32>,
        },
        /// A collapsed summary of multiple read/search tool calls.
        /// Rendered as `▸ Read N files (+ M more)` on a single line.
        CollapsedReadSearch {
            tool_name: String,
            paths: Vec<String>,
            n_hidden: usize,
        },
        /// A sub-task assignment in an agentic workflow.
        /// Rendered as a cyan-bordered box with Task ID, subject, and description.
        TaskAssignment {
            id: String,
            subject: String,
            description: String,
        },
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(untagged)]
    pub enum ToolResultContent {
        Text(String),
        Blocks(Vec<ContentBlock>),
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ImageSource {
        #[serde(rename = "type")]
        pub source_type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub data: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DocumentSource {
        #[serde(rename = "type")]
        pub source_type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub data: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CitationsConfig {
        pub enabled: bool,
    }

    // ---- Messages --------------------------------------------------------

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Message {
        pub role: Role,
        pub content: MessageContent,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub uuid: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub cost: Option<MessageCost>,
        /// Files changed during this assistant turn, captured by the shadow snapshot.
        /// Populated by the query loop on `finish-step`; absent on user messages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub snapshot_patch: Option<crate::snapshot::Patch>,
        /// Turn-level observability: which composite upstream served the turn,
        /// and wall-clock start/end of the generation. Populated by the query
        /// loop on assistant messages; absent on user/system messages. Persisted
        /// (skip-if-none) so evaluators and session stores can attribute every
        /// assistant turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub turn_meta: Option<TurnMeta>,
    }

    /// Per-turn observability attached to an assistant message.
    #[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
    pub struct TurnMeta {
        /// Concrete upstream that served the turn (composite providers such as
        /// FreeProvider). Native providers leave this unset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub upstream_id: Option<String>,
        /// RFC 3339 millisecond timestamp when the turn's generation started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub started_at: Option<String>,
        /// RFC 3339 millisecond timestamp when the turn completed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub completed_at: Option<String>,
        /// How this turn's tool calls were produced: `structured` (native
        /// provider call), `json` (full-message JSON payload repaired by
        /// `lift_text_tool_calls`), or `prose` (a literal `<tool_call>` tag
        /// lifted into an executable call by `extract_prose_tool_calls`).
        /// Unset for pure-text turns. Lets tooling identify model/provider
        /// lanes that habitually emit prose tool calls instead of the
        /// structured form, so those lanes can be steered onto structured
        /// calling or deprioritised for tool-bearing requests.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tool_dialect: Option<String>,
    }

    /// Current UTC time as an RFC 3339 string with millisecond precision.
    /// Used for turn-observability timestamps so evaluators can compute
    /// first-token and turn latencies from persisted messages.
    pub fn now_rfc3339_ms() -> String {
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(untagged)]
    pub enum MessageContent {
        Text(String),
        Blocks(Vec<ContentBlock>),
    }

    impl Message {
        /// Create a simple user text message.
        pub fn user(content: impl Into<String>) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Text(content.into()),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a user message composed of multiple content blocks.
        pub fn user_blocks(blocks: Vec<ContentBlock>) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(blocks),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a simple assistant text message.
        pub fn assistant(content: impl Into<String>) -> Self {
            Self {
                role: Role::Assistant,
                content: MessageContent::Text(content.into()),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create an assistant message composed of multiple content blocks.
        pub fn assistant_blocks(blocks: Vec<ContentBlock>) -> Self {
            Self {
                role: Role::Assistant,
                content: MessageContent::Blocks(blocks),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Extract the first text content from this message.
        pub fn get_text(&self) -> Option<&str> {
            match &self.content {
                MessageContent::Text(t) => Some(t.as_str()),
                MessageContent::Blocks(blocks) => blocks.iter().find_map(|b| {
                    if let ContentBlock::Text { text } = b {
                        Some(text.as_str())
                    } else {
                        None
                    }
                }),
            }
        }

        /// Collect all text content blocks into one concatenated string.
        pub fn get_all_text(&self) -> String {
            match &self.content {
                MessageContent::Text(t) => t.clone(),
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter_map(|b| {
                        if let ContentBlock::Text { text } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(""),
            }
        }

        /// Return references to all `ToolUse` blocks in this message.
        pub fn get_tool_use_blocks(&self) -> Vec<&ContentBlock> {
            match &self.content {
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::ToolUse { .. }))
                    .collect(),
                _ => vec![],
            }
        }

        /// Return references to all `ToolResult` blocks in this message.
        #[allow(dead_code)]
        pub fn get_tool_result_blocks(&self) -> Vec<&ContentBlock> {
            match &self.content {
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
                    .collect(),
                _ => vec![],
            }
        }

        /// Return references to all `Thinking` blocks in this message.
        pub fn get_thinking_blocks(&self) -> Vec<&ContentBlock> {
            match &self.content {
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::Thinking { .. }))
                    .collect(),
                _ => vec![],
            }
        }

        /// Returns all content blocks (wrapping a single text into a vec).
        pub fn content_blocks(&self) -> Vec<ContentBlock> {
            match &self.content {
                MessageContent::Text(t) => vec![ContentBlock::Text { text: t.clone() }],
                MessageContent::Blocks(b) => b.clone(),
            }
        }

        /// Check whether this message has any tool use blocks.
        pub fn has_tool_use(&self) -> bool {
            !self.get_tool_use_blocks().is_empty()
        }

        /// Create a user message representing a `!`-prefixed local shell command with output.
        #[allow(dead_code)]
        pub fn user_local_command_output(
            command: impl Into<String>,
            output: impl Into<String>,
        ) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::UserLocalCommandOutput {
                    command: command.into(),
                    output: output.into(),
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a user message representing a skill/slash-command invocation.
        #[allow(dead_code)]
        pub fn user_command(name: impl Into<String>, args: impl Into<String>) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::UserCommand {
                    name: name.into(),
                    args: args.into(),
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a user message representing a memory key/value entry.
        #[allow(dead_code)]
        pub fn user_memory_input(key: impl Into<String>, value: impl Into<String>) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::UserMemoryInput {
                    key: key.into(),
                    value: value.into(),
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a system message representing an API error (red-bordered block).
        #[allow(dead_code)]
        pub fn system_api_error(message: impl Into<String>, retry_secs: Option<u32>) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::SystemAPIError {
                    message: message.into(),
                    retry_secs,
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a system message representing a collapsed read/search summary.
        #[allow(dead_code)]
        pub fn collapsed_read_search(
            tool_name: impl Into<String>,
            paths: Vec<String>,
            n_hidden: usize,
        ) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::CollapsedReadSearch {
                    tool_name: tool_name.into(),
                    paths,
                    n_hidden,
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }

        /// Create a system message representing a sub-task assignment.
        #[allow(dead_code)]
        pub fn task_assignment(
            id: impl Into<String>,
            subject: impl Into<String>,
            description: impl Into<String>,
        ) -> Self {
            Self {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::TaskAssignment {
                    id: id.into(),
                    subject: subject.into(),
                    description: description.into(),
                }]),
                uuid: None,
                cost: None,
                snapshot_patch: None,
                turn_meta: None,
            }
        }
    }

    // ---- Cost / usage ----------------------------------------------------

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct MessageCost {
        pub input_tokens: u64,
        pub output_tokens: u64,
        pub cache_creation_input_tokens: u64,
        pub cache_read_input_tokens: u64,
        pub cost_usd: f64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ToolDefinition {
        pub name: String,
        pub description: String,
        pub input_schema: Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct UsageInfo {
        pub input_tokens: u64,
        pub output_tokens: u64,
        #[serde(default)]
        pub cache_creation_input_tokens: u64,
        #[serde(default)]
        pub cache_read_input_tokens: u64,
        /// Tokens the model spent on internal reasoning/thinking before
        /// producing visible output. Where the provider reports it
        /// separately (Gemini `thoughtsTokenCount`, OpenAI responses API
        /// `output_tokens_details.reasoning_tokens`, Poolside / Z.AI
        /// top-level `reasoning_tokens`); 0 when absent or when the provider
        /// folds thinking into `output_tokens` (Anthropic).
        #[serde(default)]
        pub reasoning_tokens: u64,
    }

    impl UsageInfo {
        pub fn total_input(&self) -> u64 {
            self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens
        }

        pub fn total(&self) -> u64 {
            self.total_input() + self.output_tokens
        }
    }
}

// ---------------------------------------------------------------------------
// config module
// ---------------------------------------------------------------------------
pub mod config {
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;
    use std::path::PathBuf;

    // ---- Hook configuration ----------------------------------------------

    /// Events that can trigger hooks.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
    #[serde(rename_all = "PascalCase")]
    pub enum HookEvent {
        /// Fires before a tool is executed.
        PreToolUse,
        /// Fires after a tool has returned its result.
        PostToolUse,
        /// Fires when the model finishes its turn (stop).
        Stop,
        /// Fires after the model samples a response, before tool execution.
        /// Corresponds to `hooks.PostModelTurn` in settings.json.
        PostModelTurn,
        /// Fires when the user submits a prompt.
        UserPromptSubmit,
        /// General-purpose notification event.
        Notification,
    }

    /// A single hook entry: a shell command to run on a specific event.
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct HookEntry {
        /// Shell command to execute. Receives event JSON on stdin.
        pub command: String,
        /// Optional tool name filter — only run for this tool (PreToolUse/PostToolUse).
        #[serde(skip_serializing_if = "Option::is_none")]
        pub tool_filter: Option<String>,
        /// If true, a non-zero exit code blocks the operation.
        #[serde(default)]
        pub blocking: bool,
    }

    // ---- AgentDefinition -------------------------------------------------

    fn default_agent_access() -> String {
        "full".to_string()
    }

    fn default_true() -> bool {
        true
    }

    fn default_file_autocomplete_limit() -> usize {
        15
    }

    fn default_file_injection_max_size() -> usize {
        100 // 100 KB
    }

    /// Default total request timeout (seconds) when the user has not configured
    /// one. Generous so slow local models (CPU inference, large MoE) that can
    /// take several minutes to first token are not cut off prematurely.
    pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 600;

    /// Definition of a named agent with per-agent model, permissions,
    /// temperature, and system prompt.
    pub fn api_key_env_vars_for_provider(provider_id: &str) -> &'static [&'static str] {
        match provider_id {
            "anthropic" => &["ANTHROPIC_API_KEY"],
            "openai" => &["OPENAI_API_KEY"],
            "google" | "google-vertex" => &["GOOGLE_API_KEY", "GOOGLE_GENERATIVE_AI_API_KEY"],
            "github-copilot" => &["GITHUB_TOKEN"],
            "groq" => &["GROQ_API_KEY"],
            "cerebras" => &["CEREBRAS_API_KEY"],
            "deepseek" => &["DEEPSEEK_API_KEY"],
            "openrouter" => &["OPENROUTER_API_KEY"],
            "togetherai" | "together-ai" => &["TOGETHER_API_KEY"],
            "perplexity" => &["PERPLEXITY_API_KEY"],
            "xai" => &["XAI_API_KEY"],
            "deepinfra" => &["DEEPINFRA_API_KEY"],
            "azure" => &["AZURE_API_KEY"],
            "gitlab" => &["GITLAB_TOKEN"],
            "nvidia" => &["NVIDIA_API_KEY"],
            "alibaba" | "qwen" => &["DASHSCOPE_API_KEY"],
            "venice" => &["VENICE_API_KEY"],
            "moonshot" | "moonshotai" => &["MOONSHOT_API_KEY"],
            "zhipu" | "zhipuai" => &["ZHIPU_API_KEY"],
            "zai" => &["ZAI_API_KEY"],
            "siliconflow" => &["SILICONFLOW_API_KEY"],
            "nebius" => &["NEBIUS_API_KEY"],
            "novita" => &["NOVITA_API_KEY"],
            "minimax" => &["MINIMAX_API_KEY"],
            "ovhcloud" => &["OVHCLOUD_API_KEY"],
            "scaleway" => &["SCALEWAY_API_KEY"],
            "vultr" | "vultr-ai" => &["VULTR_API_KEY"],
            "baseten" => &["BASETEN_API_KEY"],
            "friendli" => &["FRIENDLI_TOKEN"],
            "upstage" => &["UPSTAGE_API_KEY"],
            "stepfun" => &["STEPFUN_API_KEY"],
            "fireworks" => &["FIREWORKS_API_KEY"],
            "cloudflare" | "cloudflare-ai-gateway" | "cloudflare-workers-ai" => {
                // The canonical cloudflare id additionally reads
                // CLOUDFLARE_ACCOUNT_ID (the OpenAI-compat URL embeds the
                // account ID; the token env var may carry the composite
                // ACCOUNT_ID:API_TOKEN when no separate account var is set).
                &["CLOUDFLARE_API_TOKEN", "CLOUDFLARE_ACCOUNT_ID"]
            }
            "vercel" => &["AI_GATEWAY_API_KEY"],
            "helicone" => &["HELICONE_API_KEY"],
            "sap" | "sap-ai-core" => &["AICORE_SERVICE_KEY"],
            _ => &[],
        }
    }

    pub fn primary_api_key_env_var_for_provider(provider_id: &str) -> Option<&'static str> {
        api_key_env_vars_for_provider(provider_id).first().copied()
    }

    pub fn api_base_env_var_for_provider(provider_id: &str) -> Option<&'static str> {
        match provider_id {
            "anthropic" => Some("ANTHROPIC_BASE_URL"),
            "openai" => Some("OPENAI_BASE_URL"),
            "minimax" => Some("MINIMAX_BASE_URL"),
            "ollama" => Some("OLLAMA_HOST"),
            "lmstudio" | "lm-studio" => Some("LM_STUDIO_HOST"),
            "llamacpp" | "llama-cpp" | "llama-server" => Some("LLAMA_CPP_HOST"),
            _ => None,
        }
    }

    pub fn default_api_base_for_provider(provider_id: &str) -> Option<&'static str> {
        match provider_id {
            "anthropic" => Some(crate::constants::ANTHROPIC_API_BASE),
            "openai" => Some("https://api.openai.com"),
            "minimax" => Some(crate::constants::MINIMAX_ANTHROPIC_API_BASE),
            // Ollama is deliberately fail-closed: an implicit localhost URL
            // can silently run inference on the local CPU. A remote endpoint
            // must come from api_base, OLLAMA_HOST, or options.default_host.
            "ollama" => None,
            "lmstudio" | "lm-studio" => Some("http://localhost:1234"),
            "llamacpp" | "llama-cpp" | "llama-server" => Some("http://localhost:8080"),
            _ => None,
        }
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct AgentDefinition {
        /// Display name / description
        pub description: Option<String>,
        /// Model override for this agent (e.g., "anthropic/claude-haiku-4-5")
        pub model: Option<String>,
        /// Temperature override
        pub temperature: Option<f64>,
        /// System prompt prefix (prepended before the main system prompt)
        pub prompt: Option<String>,
        /// Permission restriction: "full", "read-only", "search-only"
        #[serde(default = "default_agent_access")]
        pub access: String,
        /// Whether to show in @agent autocomplete
        #[serde(default = "default_true")]
        pub visible: bool,
        /// Max agentic turns for this agent (overrides global)
        pub max_turns: Option<u32>,
        /// ANSI color for display: "cyan", "magenta", "green", etc.
        pub color: Option<String>,
        /// Tool allowlist applied after the access filter (case-insensitive).
        /// Empty = all tools allowed by the access tier.
        #[serde(default)]
        pub tools: Vec<String>,
        /// Memory scope hint. `none` disables project-memory injection for
        /// this agent; other values keep the current project memory store.
        #[serde(default)]
        pub memory_scope: Option<String>,
    }

    impl Default for AgentDefinition {
        fn default() -> Self {
            Self {
                description: None,
                model: None,
                temperature: None,
                prompt: None,
                access: default_agent_access(),
                visible: true,
                max_turns: None,
                color: None,
                tools: Vec::new(),
                memory_scope: None,
            }
        }
    }

    // ---- ManagedAgentConfig ----------------------------------------------

    /// Budget allocation strategy between manager and executor agents.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    #[derive(Default)]
    pub enum BudgetSplitPolicy {
        /// Shared pool — no split (default).
        #[default]
        SharedPool,
        /// Manager gets manager_pct% of total budget.
        Percentage { manager_pct: u8 },
        /// Hard USD caps per role.
        FixedCaps { manager_usd: f64, executor_usd: f64 },
    }

    /// Configuration for manager-executor agent architecture.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ManagedAgentConfig {
        pub enabled: bool,
        /// "provider/model" string, e.g. "anthropic/claude-opus-4-6"
        pub manager_model: String,
        /// "provider/model" string, e.g. "anthropic/claude-sonnet-4-6"
        pub executor_model: String,
        #[serde(default = "default_executor_max_turns")]
        pub executor_max_turns: u32,
        #[serde(default = "default_max_concurrent_executors")]
        pub max_concurrent_executors: u32,
        #[serde(default)]
        pub budget_split: BudgetSplitPolicy,
        #[serde(default)]
        pub total_budget_usd: Option<f64>,
        #[serde(default)]
        pub preset_name: Option<String>,
        #[serde(default)]
        pub executor_isolation: bool,
    }

    fn default_executor_max_turns() -> u32 {
        10
    }
    fn default_max_concurrent_executors() -> u32 {
        4
    }

    /// A named preset for common manager-executor configurations.
    pub struct ManagedAgentPreset {
        pub name: &'static str,
        pub label: &'static str,
        pub description: &'static str,
        pub manager_model: &'static str,
        pub executor_model: &'static str,
        pub executor_max_turns: u32,
        pub max_concurrent_executors: u32,
    }

    pub fn builtin_managed_agent_presets() -> Vec<ManagedAgentPreset> {
        vec![
            ManagedAgentPreset {
                name: "anthropic-tiered",
                label: "Anthropic Tiered",
                description: "Opus 4.6 manages, Sonnet 4.6 executes (best quality)",
                manager_model: "anthropic/claude-opus-4-6",
                executor_model: "anthropic/claude-sonnet-4-6",
                executor_max_turns: 10,
                max_concurrent_executors: 4,
            },
            ManagedAgentPreset {
                name: "anthropic-budget",
                label: "Anthropic Budget",
                description: "Sonnet 4.6 manages, Haiku 4.5 executes (cost-optimized)",
                manager_model: "anthropic/claude-sonnet-4-6",
                executor_model: "anthropic/claude-haiku-4-5-20251001",
                executor_max_turns: 10,
                max_concurrent_executors: 6,
            },
            ManagedAgentPreset {
                name: "google-tiered",
                label: "Google Tiered",
                description: "Gemini 2.5 Pro manages, Flash executes",
                manager_model: "google/gemini-2.5-pro",
                executor_model: "google/gemini-2.5-flash",
                executor_max_turns: 10,
                max_concurrent_executors: 4,
            },
            ManagedAgentPreset {
                name: "cross-opus-flash",
                label: "Cross: Opus + Flash",
                description: "Anthropic Opus manages, Google Flash executes (cheapest executors)",
                manager_model: "anthropic/claude-opus-4-6",
                executor_model: "google/gemini-2.5-flash",
                executor_max_turns: 10,
                max_concurrent_executors: 6,
            },
            ManagedAgentPreset {
                name: "openai-tiered",
                label: "OpenAI Tiered",
                description: "o3 manages, gpt-4o executes",
                manager_model: "openai/o3",
                executor_model: "openai/gpt-4o",
                executor_max_turns: 10,
                max_concurrent_executors: 4,
            },
            ManagedAgentPreset {
                name: "cross-openai-anthropic",
                label: "Cross: OpenAI + Anthropic",
                description: "o3 manages, Sonnet 4.6 executes",
                manager_model: "openai/o3",
                executor_model: "anthropic/claude-sonnet-4-6",
                executor_max_turns: 10,
                max_concurrent_executors: 4,
            },
        ]
    }

    // ---- NetworkMode ------------------------------------------------------

    /// Session network policy. It is independent of the active model provider:
    /// Ollama is only the inference backend, not the owner of tool egress.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum NetworkMode {
        /// No network-capable tools. Legacy name: `isolated`.
        #[serde(alias = "isolated")]
        Offline,
        /// Direct network tools are allowed. Legacy name: `online`.
        #[default]
        #[serde(alias = "online")]
        Public,
        /// Online mode for private search only: WebSearch must use strict
        /// SearXNG, and every other network-capable tool is blocked.
        Private,
    }

    impl NetworkMode {
        pub fn as_str(self) -> &'static str {
            match self {
                NetworkMode::Offline => "offline",
                NetworkMode::Public => "public",
                NetworkMode::Private => "private",
            }
        }
    }

    /// Global flag controlling whether network-level tool operations are
    /// blocked. Set by network mode changes; read by
    /// [`PermissionManager::evaluate`] to auto-deny network-capable tool
    /// operations in offline mode.
    static NETWORK_BLOCKED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Set the global network block flag. When `true`, all network-capable
    /// tool operations are denied by the compatibility evaluator.
    pub fn set_network_blocked(blocked: bool) {
        NETWORK_BLOCKED.store(blocked, std::sync::atomic::Ordering::SeqCst);
    }

    /// Return `true` when the process-global offline flag is set.
    pub fn is_network_blocked() -> bool {
        NETWORK_BLOCKED.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Resolve offline network isolation for a session from its own config.
    ///
    /// Session code must use this instead of the process-global compatibility
    /// flag: one TUI/ACP session must not change another session's tool policy.
    pub fn network_isolation_enabled(config: &Config) -> bool {
        config.resolve_network_mode() == NetworkMode::Offline
    }

    /// True when the session is in private online mode (SearXNG-only search).
    pub fn network_private_enabled(config: &Config) -> bool {
        config.resolve_network_mode() == NetworkMode::Private
    }

    /// Whether the session's network mode removes this tool from the active
    /// set and blocks its dispatch. `offline_exception` is the tool's narrow
    /// self-gated local exception (see `available_in_ollama_isolated_mode`).
    /// Public allows every network-capable tool; offline blocks all of them;
    /// private allows only WebSearch (which then requires strict SearXNG) and
    /// tools from MCP servers that opted in with `allowInPrivate: true`.
    pub fn network_mode_blocks_tool(
        config: &Config,
        tool_name: &str,
        network_capable: bool,
        offline_exception: bool,
    ) -> bool {
        if !network_capable || offline_exception {
            return false;
        }
        match config.resolve_network_mode() {
            NetworkMode::Public => false,
            NetworkMode::Offline => true,
            NetworkMode::Private => {
                tool_name != crate::constants::TOOL_NAME_WEB_SEARCH
                    && !mcp_tool_opted_in_for_private(config, tool_name)
            }
        }
    }

    /// True when `tool_name` is an MCP public tool name (`<server>_<tool>`)
    /// of a server configured with `allowInPrivate: true`. Mirrors
    /// `public_tool_name` in the MCP crate.
    fn mcp_tool_opted_in_for_private(config: &Config, tool_name: &str) -> bool {
        config.mcp_servers.iter().any(|server| {
            server.allow_in_private
                && tool_name
                    .strip_prefix(server.name.as_str())
                    .is_some_and(|rest| rest.starts_with('_'))
        })
    }

    /// Fire-and-forget: unload the selected Ollama model from VRAM.
    ///
    /// The work is scheduled on the current Tokio runtime when one exists.
    /// Calls made outside an async runtime get a small fallback runtime on a
    /// background thread instead of silently doing nothing.
    ///
    /// Failures are logged to stderr so an evicted model that fails to unload
    /// (slow server, unreachable host, partial failure) is not silently
    /// swallowed by the fire-and-forget contract. The caller does not wait
    /// for the result.
    pub fn spawn_ollama_unload_for_config(config: Config, model: Option<String>) {
        let task = async move {
            match ollama_unload_models_for_config(&config, model.as_deref()).await {
                Ok(0) => {
                    // Nothing was loaded to begin with; not an error, but worth
                    // a quiet note when a model name was explicitly given.
                    if let Some(ref m) = model {
                        eprintln!("[clawde] ollama unload: '{}' was not currently loaded", m);
                    }
                }
                Ok(n) => {
                    eprintln!("[clawde] ollama unload: unloaded {n} model(s) from VRAM");
                }
                Err(e) => {
                    eprintln!("[clawde] ollama unload: failed to unload model(s): {e}");
                }
            }
        };
        spawn_task_or_dedicated_thread(task);
    }

    /// Fire-and-forget unload using the persisted effective configuration.
    /// Prefer [`spawn_ollama_unload_for_config`] for active sessions so CLI
    /// overrides and unsaved runtime changes are respected.
    pub fn spawn_ollama_unload() {
        let config = Settings::load_sync().unwrap_or_default().effective_config();
        spawn_ollama_unload_for_config(config, None);
    }

    /// Fire-and-forget: preload (load into VRAM) the given Ollama model at
    /// the configured host.
    ///
    /// Complements the exit-unload contract: when sessions unload on exit
    /// (user preference), every new session would otherwise pay the full
    /// multi-minute model load on its first question — measured 3.5 minutes
    /// on the reference setup. Preloading at startup moves that cost to
    /// while the user is still typing. An empty-prompt `/api/generate` makes
    /// the server load the model and return; the persisted `keep_alive`
    /// (when set) rides on the request so residency matches what chat
    /// requests establish. A persisted `keep_alive` of 0 skips the preload
    /// entirely — see [`ollama_preload_should_skip`].
    /// Spawn a fire-and-forget task on the current tokio runtime when one is
    /// running, else on a dedicated thread with its own single-purpose
    /// runtime. Fire-and-forget helpers in this crate are callable from both
    /// async contexts (the TUI/REPL event loop) and sync contexts (tests,
    /// startup hooks); a bare `tokio::spawn` panics in the latter, so every
    /// such spawn must go through here.
    fn spawn_task_or_dedicated_thread<F>(task: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(task);
        } else {
            let _ = std::thread::spawn(move || {
                let Ok(runtime) = tokio::runtime::Runtime::new() else {
                    return;
                };
                runtime.block_on(task);
            });
        }
    }

    pub fn spawn_ollama_preload_for_config(config: Config, model: String) {
        // Gate before spawning: keep_alive=0 (unload-after-request) makes any
        // load self-defeating — the model is evicted the moment the preload
        // generate returns — so don't schedule the work at all.
        if ollama_preload_should_skip(config.provider_configs.get("ollama").map(|pc| &pc.options)) {
            tracing::info!(
                model = %model,
                "ollama preload skipped: keep_alive=0 (unload after request)"
            );
            return;
        }
        let task = async move {
            // A cold load can exceed the server's own OLLAMA_LOAD_TIMEOUT
            // (measured: a 5m44s attempt against a 5m limit), so a single
            // attempt loses that race and the model never becomes resident.
            // Retry patiently: each failed attempt still reads the whole
            // model blob, warming the OS file cache, so the next attempt is
            // faster.
            for attempt in 1..=3 {
                match ollama_preload_model_for_config(&config, &model).await {
                    Ok(()) => {
                        tracing::info!(
                            model = %model,
                            attempt,
                            "ollama preload: model loaded and resident"
                        );
                        return;
                    }
                    Err(e) => {
                        tracing::info!(
                            model = %model,
                            attempt,
                            error = %e,
                            "ollama preload attempt failed"
                        );
                        if attempt < 3 {
                            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                        }
                    }
                }
            }
            tracing::info!(model = %model, "ollama preload: giving up after 3 attempts");
        };
        spawn_task_or_dedicated_thread(task);
    }

    /// Load `model` into VRAM at the configured Ollama host (preload).
    ///
    /// The ollama provider's persisted options map
    /// (`provider_configs["ollama"].options`) supplies the memory-relevant
    /// options so the loaded runner matches the first chat's shape — options
    /// that affect memory usage are part of the server's runner key, and a
    /// mismatch means Ollama re-creates the runner anyway:
    ///
    /// - `num_ctx` → `options.num_ctx`: preloading with the server-default
    ///   context and then chatting with a pinned context (e.g. 32K on an
    ///   8GB card) re-triggers the full multi-minute load.
    /// - `keep_alive` → top-level field: residency follows the same knob
    ///   chat requests set instead of silently falling back to the server
    ///   default. A pinned `0` never reaches the wire — this function
    ///   refuses, loud and early (see [`ollama_preload_should_skip`]).
    pub async fn ollama_preload_model_for_config(
        config: &Config,
        model: &str,
    ) -> Result<(), String> {
        if ollama_preload_should_skip(config.provider_configs.get("ollama").map(|pc| &pc.options)) {
            return Err(
                "preload skipped: ollama keep_alive is 0 (unload after request)".to_string(),
            );
        }
        let Some(base_url) = config.resolve_provider_api_base("ollama") else {
            return Err("no Ollama host configured".to_string());
        };
        let client = reqwest::Client::new();
        ollama_preload_model_at(
            &client,
            &base_url,
            model,
            config.provider_configs.get("ollama").map(|pc| &pc.options),
        )
        .await
    }

    /// Preload transport, kept separate from URL validation so it can be
    /// tested against an ephemeral loopback server without routing loopback
    /// through the remote-only host resolver (same pattern as unload).
    async fn ollama_preload_model_at(
        client: &reqwest::Client,
        base_url: &str,
        model: &str,
        provider_options: Option<&std::collections::HashMap<String, serde_json::Value>>,
    ) -> Result<(), String> {
        let url = format!("{}/api/generate", base_url.trim_end_matches('/'));
        let mut body = serde_json::json!({
            "model": model,
            "prompt": "",
            "stream": false,
        });
        if let Some(opts) = provider_options {
            // `num_ctx` is the runner-shaping option that matters for load
            // reuse; the shared parser canonicalizes the way the chat
            // transport does so hand-edited settings values reach the wire
            // as numbers.
            if let Some(n) = provider_options.and_then(ollama_num_ctx_value) {
                body["options"] = serde_json::json!({ "num_ctx": n });
            }
            // keep_alive rides top-level, exactly as /api/chat carries it,
            // canonicalized to seconds ("5m" → 300). Unparseable values (e.g.
            // "forever") are dropped — same omit-unless-canonical rule the
            // chat transport applies via `native_options_value`.
            if let Some(secs) = opts
                .get("keep_alive")
                .filter(|v| !v.is_null())
                .and_then(ollama_keep_alive_value_to_secs)
            {
                body["keep_alive"] = serde_json::json!(secs);
            }
        }
        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("preload request failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(format!("preload failed: HTTP {status}: {text}"));
        }
        // The response is the generate result (empty content for an empty
        // prompt); a successful parse implies the model finished loading.
        let _: serde_json::Value = response
            .json()
            .await
            .map_err(|e| format!("preload response parse failed: {e}"))?;
        Ok(())
    }

    /// Parse a keep_alive wire value: an integer (seconds) or a Go-style
    /// duration string ("5m", "1h", "1h30m", "90s") as accepted by Ollama.
    /// Lives in core (re-exported by clawde-api's `ollama_options`) so the
    /// preload/unload lifecycle and the chat transport share one parser.
    pub fn ollama_keep_alive_value_to_secs(value: &serde_json::Value) -> Option<i64> {
        match value {
            serde_json::Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
            serde_json::Value::String(s) => ollama_parse_keep_alive_str(s),
            _ => None,
        }
    }

    /// Parse a Go-style Ollama duration string ("5m", "1h30m", "90s") or a
    /// bare integer into seconds. Negative values keep their sign (-1 =
    /// keep forever).
    pub fn ollama_parse_keep_alive_str(raw: &str) -> Option<i64> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if let Ok(n) = s.parse::<i64>() {
            return Some(n);
        }
        // Compound Go-style duration: one or more <n>{h,m,s} components.
        let mut total: i64 = 0;
        let mut rest = s;
        while !rest.is_empty() {
            let digits_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if digits_end == 0 {
                return None;
            }
            let n: i64 = rest[..digits_end].parse().ok()?;
            rest = &rest[digits_end..];
            let (multiplier, unit_len) = match rest.as_bytes().first() {
                Some(b'h') => (3_600, 1),
                Some(b'm') => (60, 1),
                Some(b's') => (1, 1),
                _ => return None,
            };
            total = total.checked_add(n.checked_mul(multiplier)?)?;
            rest = &rest[unit_len..];
        }
        Some(total)
    }

    /// Preload skip decision for the ollama provider's persisted options.
    ///
    /// `keep_alive: 0` (unload-after-request) makes every preload
    /// self-defeating: the model is loaded into VRAM only to be evicted the
    /// moment the preload generate returns, and the next request reloads it.
    /// When this returns `true` the caller must not preload at all. Any
    /// other keep_alive value — unset (server default), a positive duration,
    /// or forever — is preload-compatible.
    pub fn ollama_preload_should_skip(
        provider_options: Option<&std::collections::HashMap<String, serde_json::Value>>,
    ) -> bool {
        provider_options
            .and_then(|opts| opts.get("keep_alive"))
            .filter(|v| !v.is_null())
            .and_then(ollama_keep_alive_value_to_secs)
            == Some(0)
    }

    /// Parse the persisted `num_ctx` option: an integer or a numeric string
    /// ("16384"). `None` for unset, null, zero, or unparseable values — all
    /// of which mean "the server default governs", i.e. nothing to compare
    /// against a loaded runner. Shared by the preload body and the
    /// startup context-mismatch check so both read the setting identically.
    pub fn ollama_num_ctx_value(
        provider_options: &std::collections::HashMap<String, serde_json::Value>,
    ) -> Option<u64> {
        let v = provider_options.get("num_ctx")?;
        let n = v
            .as_u64()
            .or_else(|| {
                v.as_f64()
                    .filter(|f| *f >= 0.0 && f.fract() == 0.0)
                    .map(|f| f as u64)
            })
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))?;
        if n == 0 {
            None
        } else {
            Some(n)
        }
    }

    // ---- Ollama model defaults (/api/show) --------------------------------

    /// Server-reported defaults for one Ollama model, parsed from `/api/show`.
    ///
    /// `params` are the modelfile `parameters` lines in server order — the
    /// values Ollama uses when a request does not override them — and
    /// `context_length` is the architecture ceiling from `model_info`.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct OllamaModelDefaults {
        #[serde(default)]
        pub params: Vec<(String, String)>,
        #[serde(default)]
        pub context_length: Option<u64>,
        /// `/api/show` reported capabilities (`completion`, `tools`, `thinking`,
        /// `vision`), lowercased. Empty when the server did not report them
        /// (older Ollama or a cache entry written before this field existed).
        #[serde(default)]
        pub capabilities: Vec<String>,
        /// Unix seconds when this entry was fetched; `0` means unknown.
        #[serde(default)]
        pub fetched_at: u64,
    }

    impl OllamaModelDefaults {
        /// Value of a modelfile parameter by name (case-insensitive).
        pub fn param(&self, key: &str) -> Option<&str> {
            self.params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.as_str())
        }

        /// Whether `/api/show` advertised a capability (case-insensitive).
        pub fn supports(&self, capability: &str) -> bool {
            self.capabilities
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(capability))
        }

        /// Context window Ollama uses when the request does not set `num_ctx`.
        ///
        /// The modelfile `num_ctx` is what the server actually runs with; the
        /// `model_info` context length is only the architecture ceiling, so it
        /// is a fallback (a Qwen3.5 model running at 32K reports a 262144 cap).
        pub fn effective_num_ctx(&self) -> Option<u64> {
            self.param("num_ctx")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|n| *n > 0)
                .or_else(|| self.context_length.filter(|n| *n > 0))
        }
    }

    /// Parse an Ollama `/api/show` body into the model's server defaults.
    ///
    /// `parameters` is a newline-separated `name value` string
    /// (`num_ctx 32768`). `context_length` is the largest numeric
    /// `*.context_length` field in `model_info`.
    pub fn parse_ollama_show_defaults(json: &serde_json::Value) -> OllamaModelDefaults {
        let mut params = Vec::new();
        if let Some(parameters) = json.get("parameters").and_then(|v| v.as_str()) {
            for line in parameters.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some((name, value)) = line.split_once(char::is_whitespace) {
                    let name = name.trim();
                    let value = value.trim();
                    if !name.is_empty() && !value.is_empty() {
                        params.push((name.to_string(), value.to_string()));
                    }
                }
            }
        }
        let context_length = json
            .get("model_info")
            .and_then(|mi| mi.as_object())
            .and_then(|mi| {
                mi.iter()
                    .filter(|(key, _)| key.ends_with(".context_length"))
                    .filter_map(|(_, value)| value.as_u64())
                    .filter(|n| *n > 0)
                    .max()
            });
        let capabilities = json
            .get("capabilities")
            .and_then(|caps| caps.as_array())
            .map(|caps| {
                caps.iter()
                    .filter_map(|entry| entry.as_str())
                    .map(|entry| entry.trim().to_ascii_lowercase())
                    .filter(|entry| !entry.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        OllamaModelDefaults {
            params,
            context_length,
            capabilities,
            fetched_at: 0,
        }
    }

    /// Effective context window reported by `/api/show` for one model.
    pub fn ollama_show_effective_num_ctx(json: &serde_json::Value) -> Option<u64> {
        parse_ollama_show_defaults(json).effective_num_ctx()
    }

    /// Process-wide cache of Ollama model defaults, keyed by `host|model`.
    /// Loaded lazily from `state_dir()/ollama-model-defaults.json` so a fresh
    /// process can resolve the server default before its first probe finishes.
    static OLLAMA_MODEL_DEFAULTS: std::sync::Mutex<Option<HashMap<String, OllamaModelDefaults>>> =
        std::sync::Mutex::new(None);

    fn ollama_defaults_cache_path() -> PathBuf {
        Settings::state_dir().join("ollama-model-defaults.json")
    }

    fn ollama_defaults_key(host: &str, model: &str) -> String {
        let host = normalize_ollama_host(host)
            .unwrap_or_else(|| host.trim().trim_end_matches('/').to_string());
        let model = model.trim();
        let model = model.strip_prefix("ollama/").unwrap_or(model);
        format!("{host}|{model}")
    }

    fn with_ollama_defaults_cache<R>(
        f: impl FnOnce(&mut HashMap<String, OllamaModelDefaults>) -> R,
    ) -> R {
        let mut guard = OLLAMA_MODEL_DEFAULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let map = guard.get_or_insert_with(|| {
            std::fs::read_to_string(ollama_defaults_cache_path())
                .ok()
                .and_then(|text| {
                    serde_json::from_str::<HashMap<String, OllamaModelDefaults>>(&text).ok()
                })
                .unwrap_or_default()
        });
        f(map)
    }

    fn save_ollama_defaults_cache(map: &HashMap<String, OllamaModelDefaults>) {
        let Ok(text) = serde_json::to_string_pretty(map) else {
            return;
        };
        let path = ollama_defaults_cache_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// Record server-reported defaults for `(host, model)` in the runtime
    /// cache and on disk, so synchronous context-window resolution can use the
    /// model's real Ollama default without a network round trip.
    pub fn record_ollama_model_defaults(
        host: &str,
        model: &str,
        mut defaults: OllamaModelDefaults,
    ) {
        let model = model.trim();
        if model.is_empty() {
            return;
        }
        defaults.fetched_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let key = ollama_defaults_key(host, model);
        with_ollama_defaults_cache(|map| {
            map.insert(key, defaults);
            save_ollama_defaults_cache(map);
        });
    }

    /// Cached defaults for one `(host, model)` pair, if known.
    pub fn cached_ollama_model_defaults(host: &str, model: &str) -> Option<OllamaModelDefaults> {
        let key = ollama_defaults_key(host, model);
        with_ollama_defaults_cache(|map| map.get(&key).cloned())
    }

    /// Cached Ollama context window for the host configured in `config`.
    /// `None` when no host is configured or the model has not been probed.
    pub fn cached_ollama_num_ctx_for(config: &Config, model: &str) -> Option<u64> {
        let host = config.resolve_provider_api_base("ollama")?;
        cached_ollama_model_defaults(&host, model).and_then(|defaults| defaults.effective_num_ctx())
    }

    /// Cached defaults for the Ollama host configured in `config`.
    pub fn cached_ollama_model_defaults_for(
        config: &Config,
        model: &str,
    ) -> Option<OllamaModelDefaults> {
        let host = config.resolve_provider_api_base("ollama")?;
        cached_ollama_model_defaults(&host, model)
    }

    /// Fetch `/api/show` for one model at the configured Ollama host, record
    /// its defaults, and return them. `None` when no host resolves or the
    /// probe fails or times out; this never blocks longer than `timeout`.
    pub async fn fetch_ollama_model_defaults_for_config(
        config: &Config,
        model: &str,
        timeout: std::time::Duration,
    ) -> Option<OllamaModelDefaults> {
        let host = config.resolve_provider_api_base("ollama")?;
        let model = model.trim();
        let model = model.strip_prefix("ollama/").unwrap_or(model);
        if model.is_empty() {
            return None;
        }
        let client = reqwest::Client::new();
        let response = client
            .post(format!("{host}/api/show"))
            .json(&serde_json::json!({ "name": model }))
            .timeout(timeout)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let json: serde_json::Value = response.json().await.ok()?;
        let defaults = parse_ollama_show_defaults(&json);
        record_ollama_model_defaults(&host, model, defaults.clone());
        Some(defaults)
    }

    /// Ensure model defaults are known and fresh: return the cached entry when
    /// it was fetched within `max_age_secs`, otherwise probe `/api/show`
    /// (bounded) and fall back to the cached value when the probe fails.
    pub async fn ensure_ollama_model_defaults(
        config: &Config,
        model: &str,
        max_age_secs: u64,
    ) -> Option<OllamaModelDefaults> {
        let host = config.resolve_provider_api_base("ollama")?;
        let cached = cached_ollama_model_defaults(&host, model);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        if let Some(entry) = cached.as_ref() {
            if entry.fetched_at > 0 && now.saturating_sub(entry.fetched_at) < max_age_secs {
                return cached;
            }
        }
        match fetch_ollama_model_defaults_for_config(
            config,
            model,
            std::time::Duration::from_secs(3),
        )
        .await
        {
            Some(fresh) => Some(fresh),
            None => cached,
        }
    }

    /// Startup consistency check: warn when Clawde's pinned `num_ctx`
    /// disagrees with the context of a matching runner already loaded on the
    /// Ollama box.
    ///
    /// Ollama keys runners on memory-affecting options, so a loaded runner at
    /// a different context than the request's `num_ctx` forces a full
    /// runner re-creation on the first chat — a multi-minute stall on a
    /// cold GPU host. The check probes `/api/ps` once and returns a short
    /// human-readable warning, or `None` when:
    /// - Ollama is not the active provider / no `num_ctx` is pinned,
    /// - the box is unreachable or the probe times out (startup must not
    ///   block or nag on a probe failure),
    /// - no runner for the session's model is loaded (nothing to compare),
    /// - the server did not report `context_length` (older Ollama),
    /// - the contexts agree.
    pub async fn ollama_ctx_mismatch_warning_for_config(
        config: &Config,
        model: &str,
    ) -> Option<String> {
        let base_url = config.resolve_provider_api_base("ollama")?;
        let requested_num_ctx = config
            .provider_configs
            .get("ollama")
            .and_then(|pc| ollama_num_ctx_value(&pc.options))?;
        let client = reqwest::Client::new();
        // Hard bound: the transport has its own 3s timeout, and this outer
        // budget guarantees startup waits at most ~4s even if the connection
        // stalls. Any failure is silently dropped — warn-only by design.
        tokio::time::timeout(
            std::time::Duration::from_secs(4),
            ollama_ctx_mismatch_at(&client, &base_url, requested_num_ctx, model),
        )
        .await
        .ok()
        .flatten()
    }

    /// Fire-and-forget context-mismatch probe after an Ollama config persist.
    /// Runs `ollama_ctx_mismatch_warning_for_config` and forwards a warning
    /// (if any) into `tx`. Spawned via [`Self::spawn_task_or_dedicated_thread`]
    /// so sync callers — including tests without a tokio reactor — never hit
    /// `tokio::spawn`'s "no reactor running" panic.
    pub fn spawn_ollama_ctx_mismatch_probe(
        config: Config,
        model: String,
        tx: tokio::sync::mpsc::Sender<String>,
    ) {
        let task = async move {
            if let Some(warning) = ollama_ctx_mismatch_warning_for_config(&config, &model).await {
                tracing::warn!(
                    model = %model,
                    warning = %warning,
                    "ollama context mismatch"
                );
                tx.send(warning).await.ok();
            }
        };
        spawn_task_or_dedicated_thread(task);
    }

    /// Mismatch-check transport, kept separate from URL validation so it can
    /// be tested against an ephemeral loopback server without routing
    /// loopback through the remote-only host resolver (same pattern as
    /// preload/unload).
    async fn ollama_ctx_mismatch_at(
        client: &reqwest::Client,
        base_url: &str,
        requested_num_ctx: u64,
        model: &str,
    ) -> Option<String> {
        let status = ollama_status_at(client, base_url).await.ok()?;
        let bare = model.strip_prefix("ollama/").unwrap_or(model);
        let loaded = status
            .models
            .iter()
            .find(|m| model_ids_resolve_to_same_model(bare, &m.name))?;
        let server_ctx = loaded.context_length.filter(|c| *c > 0)?;
        if server_ctx == requested_num_ctx {
            return None;
        }
        Some(format!(
            "Ollama: runner '{}' is loaded with context {} but Clawde pins \
             num_ctx={} — the next request reloads the model. Align num_ctx \
             in settings or run /unload.",
            loaded.name, server_ctx, requested_num_ctx
        ))
    }

    /// Resolve the Ollama host URL from settings/env.
    ///
    /// Priority:
    /// 1. `api_base` (from either settings location, config wins)
    /// 2. `OLLAMA_HOST` env var
    /// 3. `options.default_host` (which must be a remote endpoint)
    ///
    /// There is intentionally no localhost fallback. Loopback and unspecified
    /// addresses are rejected so an unconfigured Ollama provider cannot
    /// silently run inference on the local CPU. When no valid remote endpoint
    /// is configured, the provider is treated as unavailable.
    ///
    /// Ollama options are read from **both** storage locations so a value
    /// saved by either path takes effect:
    /// - `config.provider_configs["ollama"]` — where the `/settings` UI
    ///   writes `default_host` / `require_explicit_host`;
    /// - top-level `providers["ollama"]` — the location documented in
    ///   `docs/providers.md`.
    ///
    /// `provider_configs` wins on collision, mirroring
    /// [`Settings::effective_config`] merge semantics.
    pub fn resolve_ollama_host() -> Option<String> {
        let settings = Settings::load_sync().unwrap_or_default();
        resolve_ollama_host_from(&settings)
    }

    /// Shared resolution logic (testable with a constructed `Settings`).
    fn resolve_ollama_host_from(settings: &Settings) -> Option<String> {
        let explicit_host = ollama_api_base(settings)
            .or_else(|| std::env::var("OLLAMA_HOST").ok())
            .or_else(|| {
                ollama_option(settings, "default_host")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            });

        explicit_host.and_then(|host| normalize_ollama_host_with_local(&host))
    }

    /// Normalize and validate an Ollama endpoint.
    ///
    /// Ollama is remote-GPU-only by default. Hostnames are allowed because a
    /// remote GPU may be addressed through DNS, but loopback and unspecified IP
    /// addresses are rejected so an unconfigured provider cannot silently run
    /// inference on the local CPU. The returned URL is the native Ollama root;
    /// `/v1` is removed because the OpenAI-compatible provider appends it.
    pub fn normalize_ollama_host(raw: &str) -> Option<String> {
        normalize_ollama_host_with_local(raw)
    }

    /// Normalize an Ollama endpoint. Loopback and unspecified addresses are
    /// always rejected; Ollama is supported only on another computer's GPU.
    fn normalize_ollama_host_with_local(raw: &str) -> Option<String> {
        let mut host = raw.trim().trim_end_matches('/').to_string();
        // Strip common API path variants that users may accidentally include.
        // Order matters: check longer suffixes first to avoid partial matches.
        for suffix in &["/v1/api", "/api/v1", "/api", "/v1"] {
            if host.ends_with(suffix) {
                host.truncate(host.len() - suffix.len());
                host = host.trim_end_matches('/').to_string();
                break;
            }
        }
        let parsed = url::Url::parse(&host).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        // Ollama's native API and OpenAI-compatible API use sibling paths
        // (`/api/...` and `/v1/...`). Arbitrary prefixes would require a
        // structured endpoint type so each path can be joined correctly; the
        // supported proxy configuration forwards Ollama at the root instead.
        if !parsed.path().is_empty() && parsed.path() != "/" {
            return None;
        }
        if parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        let hostname = parsed.host_str()?.to_ascii_lowercase();
        if matches!(hostname.as_str(), "localhost" | "localhost.localdomain") {
            return None;
        }
        if let Ok(address) = hostname.parse::<std::net::IpAddr>() {
            if address.is_unspecified() || address.is_loopback() {
                return None;
            }
        }
        Some(host)
    }

    /// Look up one Ollama `options` value from either the embedded config's
    /// `provider_configs` (the `/settings` UI write target) or the top-level
    /// `providers` map (the documented location). Config wins on collision.
    fn ollama_option<'a>(settings: &'a Settings, key: &str) -> Option<&'a serde_json::Value> {
        settings
            .config
            .provider_configs
            .get("ollama")
            .and_then(|cfg| cfg.options.get(key))
            .or_else(|| {
                settings
                    .providers
                    .get("ollama")
                    .and_then(|cfg| cfg.options.get(key))
            })
    }

    /// Look up the Ollama `api_base`, preferring the embedded config's
    /// `provider_configs` (the `/settings` UI write target) and retaining the
    /// documented top-level `providers` location as a compatibility fallback.
    /// Both paths feed the same normalized native host resolver.
    fn ollama_api_base(settings: &Settings) -> Option<String> {
        settings
            .config
            .provider_configs
            .get("ollama")
            .and_then(|c| c.api_base.clone())
            .or_else(|| {
                settings
                    .providers
                    .get("ollama")
                    .and_then(|c| c.api_base.clone())
            })
    }

    #[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
    pub struct OllamaLoadedModel {
        pub name: String,
        #[serde(default)]
        pub size: Option<u64>,
        #[serde(default)]
        pub size_vram: Option<u64>,
        #[serde(default)]
        pub expires_at: Option<String>,
        #[serde(default)]
        pub context_length: Option<u64>,
    }

    #[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
    struct OllamaPsResponse {
        #[serde(default)]
        models: Vec<OllamaLoadedModel>,
    }

    /// Current models loaded by an Ollama server, including the VRAM sizes
    /// reported by Ollama's native `/api/ps` endpoint.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OllamaStatus {
        pub models: Vec<OllamaLoadedModel>,
    }

    async fn ollama_status_at(
        client: &reqwest::Client,
        base_url: &str,
    ) -> Result<OllamaStatus, String> {
        let response = client
            .get(format!("{}/api/ps", base_url))
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .map_err(|e| format!("Failed to reach Ollama: {}", e))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| format!("Failed to read Ollama status: {}", e))?;
        if !status.is_success() {
            return Err(format!("Ollama /api/ps returned HTTP {}", status.as_u16()));
        }
        let payload: OllamaPsResponse = serde_json::from_str(&body)
            .map_err(|e| format!("Failed to parse Ollama status: {}", e))?;
        Ok(OllamaStatus {
            models: payload.models,
        })
    }

    /// Return the models currently loaded by the configured Ollama server.
    pub async fn ollama_status_for_config(config: &Config) -> Result<OllamaStatus, String> {
        let Some(base_url) = config.resolve_provider_api_base("ollama") else {
            return Err("Ollama has no valid endpoint configured.".to_string());
        };
        let client = reqwest::Client::new();
        ollama_status_at(&client, &base_url).await
    }

    /// Return the models currently loaded by the persisted Ollama server.
    pub async fn ollama_status() -> Result<OllamaStatus, String> {
        let config = Settings::load_sync()
            .map(|settings| settings.effective_config())
            .unwrap_or_default();
        ollama_status_for_config(&config).await
    }

    /// Bytes per MiB, the unit a VRAM probe is expected to print (the
    /// `nvidia-smi --format=csv,noheader,nounits` convention).
    const VRAM_PROBE_MIB: u64 = 1024 * 1024;

    /// One GPU-memory reading shown in the footer while Ollama is active.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct OllamaVramSample {
        /// Bytes currently resident, or `None` when only the card total is
        /// known. That is the declared-capacity path with no probe: the
        /// numerator is the loaded models' `size_vram`, which can only be
        /// summed when `/api/ps` answered. A `0` there would claim the card is
        /// empty rather than admit the host could not be reached.
        pub used_bytes: Option<u64>,
        /// Total card memory in bytes.
        pub total_bytes: u64,
    }

    /// What the optional VRAM probe command last did.
    ///
    /// Carried alongside the sample so the `/ollama` screen can report *why*
    /// the footer shows a number, a `--`, or no pill at all — without it a
    /// typo'd command is indistinguishable from no command.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub enum OllamaVramProbe {
        /// No `vram_probe_cmd` configured, or Ollama is not the active
        /// provider.
        #[default]
        NotConfigured,
        /// Configured, but produced no usable reading (spawn failure, non-zero
        /// exit, timeout, or unparsable output).
        Failed,
        /// Reported whole-GPU `used,total` from the host itself.
        Reported { used_bytes: u64, total_bytes: u64 },
    }

    /// The footer's VRAM state: what to display, and how it was obtained.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct OllamaVramStatus {
        /// The pair to display, or `None` when no honest denominator exists
        /// (neither a probe result nor a declared capacity) — the pill is then
        /// omitted rather than implying "0 of 0".
        pub sample: Option<OllamaVramSample>,
        pub probe: OllamaVramProbe,
    }

    /// Parse a VRAM probe's stdout.
    ///
    /// Each non-empty line must start with two integers: `used,total`, in MiB
    /// (commas or whitespace separate them, so `10500, 8192` and `10500 8192`
    /// both work). Multiple lines — one per GPU, as `nvidia-smi` prints them —
    /// are summed so a multi-card host reports one aggregate figure. Lines that
    /// do not start with two integers (`N/A`, headers) are skipped; `None` when
    /// no line yields a pair with a positive total.
    pub fn parse_vram_probe_output(stdout: &str) -> Option<(u64, u64)> {
        let mut used_mib = 0u64;
        let mut total_mib = 0u64;
        let mut saw_pair = false;
        for line in stdout.lines() {
            let mut tokens = line
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|token| !token.is_empty());
            let (Some(used), Some(total)) = (
                tokens.next().and_then(|t| t.parse::<u64>().ok()),
                tokens.next().and_then(|t| t.parse::<u64>().ok()),
            ) else {
                continue;
            };
            used_mib += used;
            total_mib += total;
            saw_pair = true;
        }
        if !saw_pair || total_mib == 0 {
            return None;
        }
        Some((used_mib * VRAM_PROBE_MIB, total_mib * VRAM_PROBE_MIB))
    }

    /// Default timeout for one VRAM probe invocation. The command is
    /// user-configured and typically crosses the network (e.g. `ssh`), so it
    /// must never be able to stall the caller that awaits it.
    const VRAM_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

    /// Cap on how much of the probe's stdout is read. The command is arbitrary
    /// user input: without a cap, one that streams (`yes`, `cat /dev/zero`)
    /// allocates without bound until the timeout fires.
    const VRAM_PROBE_MAX_BYTES: u64 = 8 * 1024;

    /// Run a configured VRAM probe command and parse its output. Best-effort:
    /// spawn failure, non-zero exit, timeout, or unparsable output all yield
    /// `None`, and the caller keeps whatever it had.
    ///
    /// At most [`VRAM_PROBE_MAX_BYTES`] of stdout is read, and the child is
    /// killed through `kill_on_drop` when a timeout fires.
    pub async fn run_ollama_vram_probe(cmd: &str) -> Option<(u64, u64)> {
        use tokio::io::AsyncReadExt;

        let mut command = if cfg!(target_os = "windows") {
            let mut command = tokio::process::Command::new("cmd");
            command.args(["/C", cmd]);
            command
        } else {
            let mut command = tokio::process::Command::new("sh");
            command.args(["-c", cmd]);
            command
        };
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);

        let mut child = command.spawn().ok()?;
        let mut stdout = child.stdout.take()?;
        let mut buf = Vec::new();
        let read = tokio::time::timeout(
            VRAM_PROBE_TIMEOUT,
            (&mut stdout)
                .take(VRAM_PROBE_MAX_BYTES)
                .read_to_end(&mut buf),
        )
        .await;
        // Close our end of the pipe before waiting: a command still writing
        // past the cap then fails the write instead of blocking forever on a
        // full pipe (and `wait` with it).
        drop(stdout);
        read.ok()?.ok()?;

        let status = tokio::time::timeout(VRAM_PROBE_TIMEOUT, child.wait())
            .await
            .ok()?
            .ok()?;
        if !status.success() {
            return None;
        }
        parse_vram_probe_output(&String::from_utf8_lossy(&buf))
    }

    /// Run the configured probe, if any, for the *current* provider.
    ///
    /// Returns [`OllamaVramProbe::NotConfigured`] without spawning anything
    /// when Ollama is not the active provider or no command is set, so an
    /// unconfigured session costs nothing. This is the only entry point that
    /// spawns a process, and its caller runs it on the probe's own slow
    /// cadence rather than on the footer's poll.
    pub async fn ollama_vram_probe_for(config: &Config) -> OllamaVramProbe {
        if config.selected_provider_id() != crate::ProviderId::OLLAMA {
            return OllamaVramProbe::NotConfigured;
        }
        let Some(cmd) = config.ollama_vram_probe_cmd() else {
            return OllamaVramProbe::NotConfigured;
        };
        match run_ollama_vram_probe(&cmd).await {
            Some((used_bytes, total_bytes)) => OllamaVramProbe::Reported {
                used_bytes,
                total_bytes,
            },
            None => OllamaVramProbe::Failed,
        }
    }

    /// Combine the three inputs into the footer's VRAM state.
    ///
    /// A [`OllamaVramProbe::Reported`] result supplies both numbers from the
    /// host itself — the only source of a card's total, which Ollama's API
    /// never reports — and its `used` is the driver's whole-GPU figure, so it
    /// needs no numerator from `/api/ps`. Otherwise a declared `vram_total_mb`
    /// supplies the denominator and the numerator is the loaded models'
    /// `size_vram`: Ollama's own accounting, which reads lower than the
    /// driver's because it excludes other processes and CUDA overhead.
    ///
    /// `loaded_vram` is that numerator, and is `None` when the Ollama host did
    /// not answer `/api/ps` — which is what keeps an unreachable host from
    /// rendering as an empty card. It is a plain value (no locking, no
    /// spawning) so the caller can assemble it on the fast poll.
    ///
    /// Nothing is reported unless Ollama is the selected provider, so the pill
    /// only ever appears in an Ollama session.
    pub fn ollama_vram_status_for(
        config: &Config,
        loaded_vram: Option<u64>,
        probe: &OllamaVramProbe,
    ) -> OllamaVramStatus {
        if config.selected_provider_id() != crate::ProviderId::OLLAMA {
            return OllamaVramStatus::default();
        }
        let sample = match probe {
            OllamaVramProbe::Reported {
                used_bytes,
                total_bytes,
            } => Some(OllamaVramSample {
                used_bytes: Some(*used_bytes),
                total_bytes: *total_bytes,
            }),
            // A failing (or absent) probe falls back to the declared capacity
            // so a transient ssh failure does not blank the pill.
            _ => config
                .ollama_vram_total_mb()
                .map(|total_mib| OllamaVramSample {
                    used_bytes: loaded_vram,
                    // The declared capacity is in MiB; the sample is in bytes.
                    total_bytes: total_mib * VRAM_PROBE_MIB,
                }),
        };
        OllamaVramStatus {
            sample,
            probe: probe.clone(),
        }
    }

    /// Split an Ollama model identifier into its base name and optional tag.
    ///
    /// Ollama model ids look like `qwen2.5-coder:7b` (base + explicit tag)
    /// or `llama3` (base only, implicit `:latest`). The overload path needs
    /// this decomposition so a caller can target a model by either form
    /// without being tripped up by the server reporting a different tag.
    #[allow(dead_code)]
    fn model_base_and_tag(id: &str) -> (String, Option<String>) {
        let (base, tag) = match id.rsplit_once(':') {
            Some((b, t)) if !b.is_empty() => (b.to_string(), Some(t.to_string())),
            _ => (id.to_string(), None),
        };
        (base, tag)
    }

    /// Return `true` when two Ollama model identifiers refer to the same
    /// concrete model for the purposes of unload targeting.
    ///
    /// Exact equality is always a match. Additionally, when one identifier is
    /// the other with a single trailing tag segment appended (e.g.
    /// `qwen2.5-coder:7b` vs `qwen2.5-coder:7b:latest`), they are treated as
    /// the same model because Ollama accepts the longer form as a synonym for
    /// the shorter one in many workflows. This prevents a user typing
    /// `/unload qwen2.5-coder:7b:latest` from being told "not currently
    /// loaded" when the server is showing `qwen2.5-coder:7b`.
    fn model_ids_resolve_to_same_model(a: &str, b: &str) -> bool {
        if a == b {
            return true;
        }
        // Check: a is b with an extra :tag appended
        // (e.g. requested "qwen2.5-coder:7b:latest", loaded "qwen2.5-coder:7b")
        if a.starts_with(b) && a.len() > b.len() {
            let suffix = &a[b.len()..];
            if suffix.starts_with(':') && suffix[1..].find(':').is_none() {
                return true;
            }
        }
        // Check: b is a with an extra :tag appended
        // (e.g. loaded "qwen2.5-coder:7b:latest", requested "qwen2.5-coder:7b")
        if b.starts_with(a) && b.len() > a.len() {
            let suffix = &b[a.len()..];
            if suffix.starts_with(':') && suffix[1..].find(':').is_none() {
                return true;
            }
        }
        false
    }

    /// Send keep_alive=0 requests to unload loaded Ollama models.
    ///
    /// When `model` is `Some`, only that already-loaded model is targeted. An
    /// unloaded model is never mentioned in a generate request because doing
    /// so could load it just to immediately evict it.
    pub async fn ollama_unload_models_for_config(
        config: &Config,
        model: Option<&str>,
    ) -> Result<usize, String> {
        let Some(base_url) = config.resolve_provider_api_base("ollama") else {
            return Ok(0);
        };
        let client = reqwest::Client::new();
        ollama_unload_models_at(&client, &base_url, model).await
    }

    /// Unload already-loaded models at an Ollama base URL that has passed
    /// validation. Keeping transport separate from URL validation lets the
    /// HTTP behavior be tested against an ephemeral loopback server without
    /// routing loopback through the remote-only host resolver.
    async fn ollama_unload_models_at(
        client: &reqwest::Client,
        base_url: &str,
        model: Option<&str>,
    ) -> Result<usize, String> {
        let current = ollama_status_at(client, base_url).await?;

        // Determine which loaded models (if any) match what the caller asked
        // for. The matching is intentionally broader than exact equality:
        //
        // - `/unload qwen2.5-coder:7b` must find a server-reported
        //   `qwen2.5-coder:7b` (exact match).
        // - `/unload qwen2.5-coder:7b:latest` must also find
        //   `qwen2.5-coder:7b` when that is the model the user actually
        //   meant. Ollama accepts `ollama pull X:Y:latest` as a synonym for
        //   `ollama pull X:Y` in many cases, so a user may type the longer
        //   form while the server stored the shorter one. Matching only on
        //   exact equality would make the unload silently do nothing.
        //
        // The rule: a loaded model matches the request when either the names
        // are identical, or the requested id is the loaded name with an extra
        // `:latest` (or other single-segment tag) appended, or the loaded name
        // is the requested id with an extra tag appended.
        let (matched_targets, unmatched_requested): (Vec<String>, Vec<String>) = match model {
            Some(requested) => {
                let mut matched = Vec::new();
                let mut unmatched = Vec::new();
                for loaded in &current.models {
                    if model_ids_resolve_to_same_model(requested, &loaded.name) {
                        matched.push(loaded.name.clone());
                    } else {
                        unmatched.push(loaded.name.clone());
                    }
                }
                if matched.is_empty() {
                    unmatched.push(requested.to_string());
                }
                (matched, unmatched)
            }
            None => (
                current.models.iter().map(|m| m.name.clone()).collect(),
                Vec::new(),
            ),
        };

        // Nothing is loaded that we were asked to target. When a specific
        // model was named, tell the caller; when unloading everything and the
        // server is already empty, just report zero.
        if matched_targets.is_empty() {
            return if !unmatched_requested.is_empty() {
                Err(format!(
                    "Model '{}' is not currently loaded.",
                    unmatched_requested[0]
                ))
            } else {
                Ok(0)
            };
        }

        let mut unloaded = 0usize;
        let mut failures = Vec::new();
        for target in &matched_targets {
            let body = serde_json::json!({
                "model": target,
                "prompt": "",
                "stream": false,
                "keep_alive": 0,
            });
            let response = client
                .post(format!("{}/api/generate", base_url))
                .json(&body)
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .await;
            match response {
                Ok(response) if response.status().is_success() => {
                    if response.text().await.is_ok() {
                        unloaded += 1;
                    } else {
                        failures.push(format!("{}: unreadable response", target));
                    }
                }
                Ok(response) => {
                    failures.push(format!("{}: HTTP {}", target, response.status().as_u16()))
                }
                Err(error) => failures.push(format!("{}: {}", target, error)),
            }
        }

        if !failures.is_empty() {
            return Err(format!(
                "Unloaded {unloaded}/{total} model(s); {}",
                failures.join("; "),
                total = matched_targets.len(),
            ));
        }

        // Ollama removes the model asynchronously. Poll with a small backoff
        // so callers do not report success while the model is still resident
        // in VRAM. The first poll happens immediately after the generate calls
        // so a fast synchronous unload still clears quickly, then the sleep
        // grows to avoid hammering a slow/busy server.
        let mut poll_delay = std::time::Duration::from_millis(50);
        let max_polls = 20;
        for _ in 0..max_polls {
            let remaining = ollama_status_at(client, base_url).await?.models;
            let still_loaded = match model {
                Some(_) => remaining
                    .iter()
                    .any(|loaded| matched_targets.contains(&loaded.name)),
                None => !remaining.is_empty(),
            };
            if !still_loaded {
                return Ok(unloaded);
            }
            tokio::time::sleep(poll_delay).await;
            poll_delay = std::time::Duration::from_millis(
                poll_delay.as_millis().saturating_mul(2).clamp(50, 1000) as u64,
            );
        }

        // Re-check state once more for a descriptive error message. We only
        // need names here, not timing, so a single fresh snapshot is enough.
        let final_status = ollama_status_at(client, base_url).await?;
        let still_loaded_names: Vec<_> = match model {
            Some(_) => matched_targets
                .iter()
                .filter(|name| final_status.models.iter().any(|m| m.name == **name))
                .map(|s| format!("'{}'", s))
                .collect(),
            None => final_status
                .models
                .iter()
                .map(|m| format!("'{}'", m.name))
                .collect(),
        };

        Err(format!(
            "Ollama accepted the unload request, but {} model(s) remain loaded: {}",
            still_loaded_names.len(),
            still_loaded_names.join(", ")
        ))
    }

    /// Unload every currently loaded model from the persisted Ollama server.
    pub async fn ollama_unload_models() -> Result<usize, String> {
        let config = Settings::load_sync()
            .map(|settings| settings.effective_config())
            .unwrap_or_default();
        ollama_unload_models_for_config(&config, None).await
    }

    // ---- ProviderConfig --------------------------------------------------

    /// Per-provider configuration: API keys, base URLs, and options.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ProviderConfig {
        /// API key (overrides environment variable)
        pub api_key: Option<String>,
        /// Override the default base URL for this provider
        pub api_base: Option<String>,
        /// Whether this provider is enabled (default: true)
        #[serde(default = "default_true")]
        pub enabled: bool,
        /// Model ID whitelist (empty = allow all)
        #[serde(default)]
        pub models_whitelist: Vec<String>,
        /// Model ID blacklist
        #[serde(default)]
        pub models_blacklist: Vec<String>,
        /// Provider-specific options (passed through to provider implementation)
        #[serde(default)]
        pub options: HashMap<String, serde_json::Value>,
        /// Total request timeout in seconds for this provider's HTTP client.
        /// Overrides the global [`Config::request_timeout_secs`] when set.
        /// Useful for slow local models (CPU inference, large MoE) that can take
        /// several minutes to first token. `None` falls back to the global value.
        #[serde(
            default,
            rename = "requestTimeoutSecs",
            alias = "request_timeout_secs",
            skip_serializing_if = "Option::is_none"
        )]
        pub request_timeout_secs: Option<u64>,
    }

    impl Default for ProviderConfig {
        fn default() -> Self {
            Self {
                api_key: None,
                api_base: None,
                enabled: true,
                models_whitelist: Vec::new(),
                models_blacklist: Vec::new(),
                options: HashMap::new(),
                request_timeout_secs: None,
            }
        }
    }

    // ---- ModelOverride ---------------------------------------------------

    /// User-supplied metadata override for a single model, keyed by the
    /// `"provider/model"` string in [`Config::model_overrides`].
    ///
    /// Every field is optional: a `Some` value takes precedence over the
    /// models.dev catalog entry (and over any built-in default), while a `None`
    /// leaves the catalog value untouched. When the keyed model is absent from
    /// the catalog entirely (a self-hosted alias, or an id models.dev does not
    /// know), the override is materialised into a synthetic registry entry so
    /// the model picker, token warnings, and auto-compact thresholds size it
    /// correctly instead of mismatching it to an unrelated catalog model.
    ///
    /// Field names accept both camelCase (`contextWindow`) and snake_case
    /// (`context_window`) so the override reads naturally whether it lives at the
    /// top level of `settings.json` or under the nested `config` block.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct ModelOverride {
        /// Total context window size in tokens.
        #[serde(
            default,
            rename = "contextWindow",
            alias = "context_window",
            skip_serializing_if = "Option::is_none"
        )]
        pub context_window: Option<u32>,
        /// Maximum tokens the model can emit in a single response.
        #[serde(
            default,
            rename = "maxOutputTokens",
            alias = "max_output_tokens",
            skip_serializing_if = "Option::is_none"
        )]
        pub max_output_tokens: Option<u32>,
        /// Human-readable display name shown in the model picker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        /// First public availability (ISO 8601 date), drives date-DESC listing.
        #[serde(
            default,
            rename = "releaseDate",
            alias = "release_date",
            skip_serializing_if = "Option::is_none"
        )]
        pub release_date: Option<String>,
        /// Lifecycle status string (`"active"`, `"beta"`, …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        /// Whether the model accepts image input.
        ///
        /// The only way to state a capability for a model models.dev does not
        /// list — a local runtime alias, a self-hosted OpenAI-compatible
        /// endpoint, a freshly pulled Ollama vision model. Image mode refuses to
        /// enter without a vision model, and the attach-time warning reads the
        /// same answer, so without this a local user with a working `llava`/
        /// `llama3.2-vision` tag is told they have no vision model at all.
        #[serde(
            default,
            rename = "vision",
            alias = "imageInput",
            skip_serializing_if = "Option::is_none"
        )]
        pub vision: Option<bool>,
    }

    impl ModelOverride {
        /// Whether this override carries no data (every field is `None`).
        pub fn is_empty(&self) -> bool {
            self.context_window.is_none()
                && self.max_output_tokens.is_none()
                && self.name.is_none()
                && self.release_date.is_none()
                && self.status.is_none()
                && self.vision.is_none()
        }
    }

    // ---- Config ----------------------------------------------------------

    /// Top-level configuration values, merged from CLI args + settings file + env.
    ///
    /// `#[serde(default)]` lets a project settings file contain a *partial*
    /// `config` block (e.g. just `permissionMode` or just `verify`) — missing
    /// fields fall back to the defaults instead of making the whole project
    /// file fail to parse and get silently dropped.
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    #[serde(default)]
    pub struct Config {
        pub api_key: Option<String>,
        pub model: Option<String>,
        pub max_tokens: Option<u32>,
        /// Default reasoning effort for new sessions. A live session or CLI
        /// override takes precedence over this persisted preference.
        #[serde(
            default,
            rename = "defaultEffort",
            alias = "default_effort",
            skip_serializing_if = "Option::is_none"
        )]
        pub default_effort: Option<crate::effort::EffortLevel>,
        pub permission_mode: PermissionMode,
        /// Session network policy (`offline` / `public` / `private`). It is
        /// independent of the model provider; `None` falls back to a legacy
        /// `provider_configs.ollama.options.mode` value.
        #[serde(
            default,
            rename = "networkMode",
            alias = "network_mode",
            skip_serializing_if = "Option::is_none"
        )]
        pub network_mode: Option<NetworkMode>,
        /// Active mode preset name (e.g. `"careful"`, `"fast"`), applied to
        /// the effective config at session start and per-turn prompt guidance
        /// in the query loop. `None` = current behavior. Per project (project
        /// settings merge over global).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mode: Option<String>,
        pub theme: Theme,
        #[serde(default)]
        pub output_style: Option<String>,
        /// Remembered HTTPS URL for a self-hosted encrypted credential vault
        /// (not a secret; prefills the `/password` dialog). The vault password
        /// is never stored.
        #[serde(
            default,
            rename = "vaultUrl",
            alias = "vault_url",
            skip_serializing_if = "Option::is_none"
        )]
        pub vault_url: Option<String>,
        /// Last-used free-model task sort ("all", "coding", …) restored into
        /// the /models picker at startup. Absence means the default (All).
        #[serde(default, rename = "freeTaskSort", alias = "free_task_sort")]
        pub free_task_sort: Option<String>,
        pub auto_compact: bool,
        pub compact_threshold: f32,
        pub verbose: bool,
        pub output_format: OutputFormat,
        pub mcp_servers: Vec<McpServerConfig>,
        #[serde(default)]
        pub lsp_servers: Vec<crate::lsp::LspServerConfig>,
        pub allowed_tools: Vec<String>,
        pub disallowed_tools: Vec<String>,
        /// When true (the default), only the core tool set is advertised on the
        /// first request and ToolSearch exposes the rest on demand. Set false
        /// to send every configured tool in every request.
        #[serde(default, rename = "deferAdvancedTools", alias = "defer_advanced_tools")]
        pub defer_advanced_tools: Option<bool>,
        pub env: HashMap<String, String>,
        pub enable_all_mcp_servers: bool,
        pub custom_system_prompt: Option<String>,
        pub append_system_prompt: Option<String>,
        pub disable_claude_mds: bool,
        pub project_dir: Option<PathBuf>,
        #[serde(default)]
        pub workspace_paths: Vec<PathBuf>,
        /// Additional directories granted access via --add-dir.
        #[serde(default)]
        pub additional_dirs: Vec<PathBuf>,
        /// Event hooks: map of event → list of hook commands.
        #[serde(default)]
        pub hooks: HashMap<HookEvent, Vec<HookEntry>>,
        /// Active provider ID (default: "free", the automatic free-mode
        /// composite which routes across configured upstreams; falls back to
        /// Anthropic at dispatch time when no free keys exist and an
        /// Anthropic credential is available).
        #[serde(default)]
        pub provider: Option<String>,
        /// Per-provider configurations
        #[serde(default)]
        pub provider_configs: HashMap<String, ProviderConfig>,
        /// User-supplied model metadata overrides, keyed by `"provider/model"`.
        /// Take precedence over the models.dev catalog (copied from Settings on
        /// load; see [`ModelOverride`]).
        #[serde(default, rename = "modelOverrides", alias = "model_overrides")]
        pub model_overrides: HashMap<String, ModelOverride>,
        /// Formatter configurations (copied from Settings on load).
        #[serde(default)]
        pub formatter: HashMap<String, FormatterConfig>,
        /// User-defined command templates (copied from Settings on load).
        #[serde(default)]
        pub commands: HashMap<String, CommandTemplate>,
        /// Named agent definitions (copied from Settings on load).
        #[serde(default)]
        pub agents: HashMap<String, AgentDefinition>,
        /// Skill-discovery configuration (copied from Settings on load).
        #[serde(default)]
        pub skills: SkillsConfig,
        /// Managed agent (manager-executor) configuration.
        #[serde(default)]
        pub managed_agents: Option<ManagedAgentConfig>,
        /// Shadow-git auto-commit snapshot system.  `Some(true)` = enabled.  `None` or `Some(false)` = disabled (default).
        /// Set via `--auto-commits` flag or `"autoCommits": true` in settings.json.
        #[serde(
            default,
            rename = "autoCommits",
            skip_serializing_if = "Option::is_none"
        )]
        pub auto_commits: Option<bool>,
        /// Enable cursor blinking in the chat prompt. Defaults to false (disabled).
        #[serde(
            default,
            rename = "cursorBlinkEnabled",
            skip_serializing_if = "is_false"
        )]
        pub cursor_blink_enabled: bool,
        /// Maximum number of file suggestions shown in autocomplete. Defaults to 15.
        #[serde(
            default = "default_file_autocomplete_limit",
            rename = "fileAutocompleteLimit"
        )]
        pub file_autocomplete_limit: usize,
        /// Whether to show hidden files in file autocomplete. Defaults to false.
        #[serde(default, rename = "fileAutocompleteShowHiddenFiles")]
        pub file_autocomplete_show_hidden_files: bool,
        /// Whether @ file references are automatically injected into message context. Defaults to true.
        /// When true: @file auto-injects file contents into your message before sending.
        /// When false: @ is just autocomplete and reference (no auto-injection).
        /// Note: This only affects user messages. @include in CLAUDE.md/AGENTS.md always injects with no size limits.
        #[serde(default = "default_true", rename = "fileInjectionEnabled")]
        pub file_injection_enabled: bool,
        /// Maximum file size to auto-inject (in KB). Defaults to 100. Set to 0 for no limit.
        /// When a file exceeds this limit, users get a warning and can choose to override or cancel.
        /// Note: @include in CLAUDE.md/AGENTS.md always injects regardless of this limit.
        #[serde(
            default = "default_file_injection_max_size",
            rename = "fileInjectionMaxSize"
        )]
        pub file_injection_max_size: usize,
        /// Total request timeout in seconds applied to provider HTTP clients.
        /// Slow local models (CPU inference, large MoE) can take several minutes
        /// to first token; raise this to avoid premature cut-off. `None` (or 0)
        /// uses [`DEFAULT_REQUEST_TIMEOUT_SECS`]. Per-provider overrides live on
        /// [`ProviderConfig::request_timeout_secs`].
        #[serde(
            default,
            rename = "requestTimeoutSecs",
            alias = "request_timeout_secs",
            skip_serializing_if = "Option::is_none"
        )]
        pub request_timeout_secs: Option<u64>,
        /// Whether app-level mouse capture is enabled. `None` (default) or
        /// `Some(true)` means clawde captures the mouse for scroll / right-click
        /// context menu / middle-click paste / drag text-selection. Set
        /// `"mouseCapture": false` to release the mouse to the terminal so native
        /// click-drag selection and copy/paste work without lag (issue #104).
        /// Keyboard scrolling (PageUp/PageDown, etc.) is unaffected either way.
        #[serde(
            default,
            rename = "mouseCapture",
            skip_serializing_if = "Option::is_none"
        )]
        pub mouse_capture: Option<bool>,
        /// Execute-and-verify loop configuration (audit spec Phase 1).
        #[serde(default)]
        pub verify: VerifyConfig,
        /// Whether to import external session history / host context when Clawde
        /// starts in a project directory. When enabled, Clawde discovers the
        /// *default-enabled* external sources (see `session_import::ExternalSource`)
        /// for the current working directory and prepends matching, redacted
        /// context to the new Clawde session transcript.
        ///
        /// Defaults to `true`, but only sources marked `default_enabled` are
        /// sources are project-scoped: each external session is attributed to
        /// the project it ran in, so only this project's history is absorbed.
        /// Imported text is always redacted via `redact_secrets` before it can
        /// reach a model provider. Narrow the set with
        /// [`Config::external_import_sources`]. Set to `false` to disable the
        /// whole import.
        #[serde(
            default = "external_sessions_default_on",
            rename = "importExternalSessionsOnStart",
            alias = "import_external_sessions_on_start"
        )]
        pub import_external_sessions_on_start: bool,
        /// Explicit allow-list of external import sources, e.g.
        /// `["opencode", "cline", "freebuff"]`. When absent, each source's own
        /// default applies (Opencode, Cline, and Freebuff on). When present
        /// it is exclusive — only the listed ids are imported — which is how a
        /// user narrows or re-enables a source without a code change. Unknown
        /// ids are ignored.
        #[serde(
            default,
            rename = "externalImportSources",
            alias = "external_import_sources"
        )]
        pub external_import_sources: Option<Vec<String>>,
        /// Opt-in read-only semantic verification after writing turns. This is
        /// separate from the deterministic test/lint verifier and remains off
        /// by default until a semantic runner is explicitly injected.
        #[serde(default, rename = "semanticVerify", alias = "semantic_verify")]
        pub semantic_verify: Option<bool>,
        /// Project-memory injection settings (audit spec §18.3 token budget).
        #[serde(default)]
        pub memory: MemoryConfig,
        /// Spec-driven development mode (audit spec Phase 4, §10). When true,
        /// the continuation policy stops after a turn that produced a spec so
        /// the user can review (Accept/Edit/Reject) it before implementation.
        #[serde(default, rename = "specMode")]
        pub spec_mode: bool,
        /// Threshold (in GiB) at which the cargo debug build tree's accumulated
        /// size triggers an automatic background `cargo clean --profile dev`.
        /// `None` (or absent) uses the built-in default (~40 GiB); `Some(0)`
        /// disables hygiene entirely; `Some(n)` sets a custom threshold. Only
        /// applies to source checkouts (a `target/debug` exists next to this
        /// binary); release and cross-compile artifacts are never touched.
        #[serde(default, rename = "diskCleanThreshold", alias = "disk_clean_threshold")]
        pub disk_clean_threshold: Option<u64>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
    #[serde(rename_all = "camelCase")]
    pub enum PermissionMode {
        #[default]
        Default,
        AcceptEdits,
        BypassPermissions,
        Plan,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    #[serde(rename_all = "camelCase")]
    pub enum Theme {
        #[default]
        Default,
        Dark,
        Light,
        Custom(String),
        Deuteranopia,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    #[serde(rename_all = "lowercase")]
    pub enum OutputFormat {
        #[default]
        Text,
        Json,
        StreamJson,
    }

    /// Where an MCP server definition came from.
    ///
    /// This is a *runtime* classification used to gate auto-launching of
    /// servers that can run arbitrary commands. It is deliberately NEVER
    /// (de)serialized from the settings file (see `#[serde(skip)]` on
    /// `McpServerConfig::origin`): a repository's `.clawde/settings.json`
    /// must not be able to forge `User` to bypass the trust gate. The origin
    /// is always assigned in code at load time.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub enum McpServerOrigin {
        /// Defined in the user's global `~/.clawde/settings.json`, supplied
        /// on the command line (`--mcp-config`), or contributed by an
        /// explicitly-enabled plugin. Considered trusted: auto-connects.
        #[default]
        User,
        /// Defined in a repository's project-level `.clawde/settings.json`.
        /// Untrusted until the user approves it, because opening a cloned repo
        /// would otherwise spawn an attacker-controlled process (RCE).
        Project,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct McpServerConfig {
        pub name: String,
        pub command: Option<String>,
        #[serde(default)]
        pub args: Vec<String>,
        #[serde(default)]
        pub env: HashMap<String, String>,
        pub url: Option<String>,
        #[serde(rename = "type", default = "default_mcp_type")]
        pub server_type: String,
        /// Origin of this definition. Never read from JSON (always `User` on
        /// deserialize); set to `Project` in `find_project_settings` for
        /// servers loaded from a repo. See [`McpServerOrigin`].
        #[serde(skip)]
        pub origin: McpServerOrigin,
        /// Remote tool names exposed by this server. Empty means all tools.
        /// The allowlist narrows exposure only and applies to every origin.
        #[serde(default)]
        pub tools: Vec<String>,
        /// Remote tool names granted read-only permission without approval.
        /// Honored only for user-origin servers; project-origin configs ignore it.
        #[serde(default, alias = "readOnlyTools")]
        pub read_only_tools: Vec<String>,
        /// Allow this server's tools in network private mode. Private mode
        /// blocks network-capable tools by default; `allowInPrivate: true`
        /// opts this server in. `private` is accepted as an alias. The server
        /// is still subject to the normal permission checks, and `offline`
        /// mode ignores this flag.
        #[serde(default, rename = "allowInPrivate", alias = "private")]
        pub allow_in_private: bool,
    }

    fn default_mcp_type() -> String {
        "stdio".to_string()
    }

    // ---- SkillsConfig ----------------------------------------------------

    /// Configuration for the skill-discovery system.
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct SkillsConfig {
        /// Additional directories to search for skill `.md` files.
        #[serde(default)]
        pub paths: Vec<String>,
        /// Git repository URLs to fetch skills from (cloned once, then cached).
        #[serde(default)]
        pub urls: Vec<String>,
    }

    // ---- VerifyConfig ----------------------------------------------------

    /// Sandbox mode for the execute-and-verify loop (audit spec Phase 1).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "kebab-case")]
    pub enum VerifySandbox {
        /// Run tests/lints directly in the project directory. Fastest, but has
        /// side effects (build artifacts, network access for deps).
        #[default]
        Direct,
        /// Create a temporary git worktree at HEAD, apply the session's
        /// uncommitted changes to it, and verify there. Clean isolation with
        /// no side effects on the working tree; the worktree is removed after
        /// the round. Requires the project to be inside a git repository.
        Worktree,
        /// Verify inside a container (Docker/podman). Maximum isolation —
        /// the project is mounted into a fresh `--rm` container, so the
        /// toolchain and everything outside the mount are isolated. Requires
        /// a container runtime.
        Container,
    }

    impl VerifySandbox {
        /// Human-readable label for status messages.
        pub fn label(self) -> &'static str {
            match self {
                VerifySandbox::Direct => "direct",
                VerifySandbox::Worktree => "git worktree",
                VerifySandbox::Container => "container",
            }
        }

        /// The `settings.json` key for this mode (kebab-case, as serialized).
        pub fn config_name(self) -> &'static str {
            match self {
                VerifySandbox::Direct => "direct",
                VerifySandbox::Worktree => "worktree",
                VerifySandbox::Container => "container",
            }
        }

        /// Whether this sandbox mode is implemented. Unimplemented modes fall
        /// back to a clear "not implemented" notice instead of silently
        /// skipping verification or running un-sandboxed.
        pub fn is_implemented(self) -> bool {
            matches!(
                self,
                VerifySandbox::Direct | VerifySandbox::Worktree | VerifySandbox::Container
            )
        }
    }

    /// Configuration for the execute-and-verify loop (audit spec Phase 1):
    /// after a turn that wrote files, the query loop automatically runs the
    /// project's test suite and linter, feeds failures back to the model for
    /// auto-fix, and repeats up to `max_retries` before surfacing the result.
    ///
    /// Mirrors the spec's `settings.json` schema (field names are the JSON
    /// keys — snake_case, matching the docs):
    /// ```json
    /// { "verify": { "enabled": true, "max_retries": 3, "sandbox": "direct",
    ///               "auto_lint": true, "auto_test": true, "timeout_secs": 180 } }
    /// ```
    /// Missing fields fall back to [`VerifyConfig::default`] so a partial
    /// `"verify": { ... }` block in settings.json (e.g. just `enabled` and
    /// `sandbox`) cannot make the whole project settings file fail to parse
    /// and get silently dropped.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct VerifyConfig {
        /// Enable the verify loop. Defaults to `true` (zero-config sensible
        /// default per the audit spec); disable with `"verify": {"enabled": false}`.
        pub enabled: bool,
        /// Maximum auto-fix attempts before failures are surfaced to the user.
        pub max_retries: u32,
        /// Sandbox mode for verification. `direct` (default), `git worktree`,
        /// and `container` (Docker/podman) are implemented.
        pub sandbox: VerifySandbox,
        /// Run the linter/typechecker during verification.
        pub auto_lint: bool,
        /// Run the test suite during verification.
        pub auto_test: bool,
        /// Run the detected test command once after each successful tool batch
        /// that edits files. Off by default; the end-of-turn verify pass remains
        /// the normal place for full project tests.
        pub auto_test_after_edit: bool,
        /// Skip verification when the turn wrote no files (pure read/search
        /// turns have nothing to verify).
        pub skip_when_no_writes: bool,
        /// Per-command timeout in seconds. A command exceeding this is killed
        /// and reported as a failure (a hung test suite must not stall the
        /// loop forever).
        pub timeout_secs: u64,
        /// Container image used by the `container` sandbox. When set, wins over
        /// the `CLAWDE_VERIFY_IMAGE` env var and the per-language default
        /// (`rust:latest`, `node:latest`, `python:latest`, `golang:latest`,
        /// `eclipse-temurin:latest`, `gcc:latest`).
        pub container_image: Option<String>,
        /// Provider/model route used by the semantic verifier and fixer. The
        /// production adapters accept `free/...` routes or `ollama/...` routes
        /// for the active Ollama provider. Under `provider: "ollama"`, a bare
        /// model tag (for example `ornith:tuned-32k`) is accepted and treated
        /// as `ollama/<tag>`; invalid/foreign routes fall back safely.
        #[serde(default = "default_semantic_model")]
        pub semantic_model: String,
        /// Maximum AgentTool turns for one read-only semantic review.
        #[serde(default = "default_semantic_max_turns")]
        pub semantic_max_turns: u32,
        /// Provider/model route used by the semantic verifier's retry attempt.
        /// When the first verifier response expresses no verdict (empty /
        /// truncated / prose-only), the retry runs through this route instead
        /// of `semantic_model`, so an upstream that repeatedly returns empty
        /// completions (e.g. a JSON-only prompt) can be bypassed on the
        /// reask. Empty (default) reuses `semantic_model` — the retry then
        /// hits the same upstream, which preserves today's behavior.
        #[serde(default)]
        pub semantic_retry_model: String,
        /// Maximum AgentTool turns for one fresh-executor fix session.
        #[serde(default = "default_semantic_fix_max_turns")]
        pub semantic_fix_max_turns: u32,
        /// Maximum semantic fix-and-reverify rounds in the continuation policy.
        #[serde(default = "default_semantic_max_attempts")]
        pub semantic_max_attempts: u32,
        /// Maximum fresh patch-author retries for one fixable verdict.
        #[serde(default = "default_semantic_fix_max_attempts")]
        pub semantic_fix_max_attempts: u32,
        /// Open the read-only semantic review tier when no deterministic
        /// test/lint commands are detected (fail-closed by default). When
        /// true, a turn whose deterministic gate reports "No test or lint
        /// commands detected" still runs the read-only semantic verifier as a
        /// bounded review signal. The semantic verdict cannot authorize
        /// acceptance or automatic completion — the turn remains a
        /// deterministic `Stop` and the report is surfaced as evidence only,
        /// never as a synthetic pass. See the deferred
        /// `semantic_only_when_no_lowlevel_tests` gate policy in
        /// `blueprint/writer-verifier-gap.md`.
        #[serde(default)]
        pub semantic_only_when_no_lowlevel_tests: bool,
        /// When combined with `semantic_only_when_no_lowlevel_tests`, make the
        /// no-checks review signal actionable: a `fixable` verdict routes to
        /// the bounded G5 fresh-executor fixer and re-verifies, so the review
        /// can change the on-disk result. Acceptance stays deterministic-only
        /// — the turn still ends in the deterministic `Stop`, so a model
        /// verdict can never authorize completion. Off by default: the
        /// no-checks review signal is read-only unless this is also set.
        #[serde(default)]
        pub semantic_fix_when_no_lowlevel_tests: bool,
    }

    pub const DEFAULT_SEMANTIC_MODEL: &str = "free/auto";
    pub const DEFAULT_SEMANTIC_MAX_TURNS: u32 = 3;
    pub const DEFAULT_SEMANTIC_FIX_MAX_TURNS: u32 = 5;
    pub const DEFAULT_SEMANTIC_MAX_ATTEMPTS: u32 = 3;
    pub const DEFAULT_SEMANTIC_FIX_MAX_ATTEMPTS: u32 = 3;
    pub const MAX_SEMANTIC_TURNS: u32 = 10;
    pub const MAX_SEMANTIC_ATTEMPTS: u32 = 5;

    fn default_semantic_model() -> String {
        DEFAULT_SEMANTIC_MODEL.to_string()
    }

    fn default_semantic_max_turns() -> u32 {
        DEFAULT_SEMANTIC_MAX_TURNS
    }

    fn default_semantic_fix_max_turns() -> u32 {
        DEFAULT_SEMANTIC_FIX_MAX_TURNS
    }

    fn default_semantic_max_attempts() -> u32 {
        DEFAULT_SEMANTIC_MAX_ATTEMPTS
    }

    fn default_semantic_fix_max_attempts() -> u32 {
        DEFAULT_SEMANTIC_FIX_MAX_ATTEMPTS
    }

    impl Default for VerifyConfig {
        /// Zero-config sensible defaults: verification on, 3 auto-fix attempts,
        /// direct sandbox, tests + lints, read-only turns skipped, 180s
        /// per-command timeout, and bounded free-model semantic review values.
        fn default() -> Self {
            Self {
                enabled: true,
                max_retries: 3,
                sandbox: VerifySandbox::Direct,
                auto_lint: true,
                auto_test: true,
                auto_test_after_edit: false,
                skip_when_no_writes: true,
                timeout_secs: 180,
                container_image: None,
                semantic_model: DEFAULT_SEMANTIC_MODEL.to_string(),
                semantic_retry_model: String::new(),
                semantic_max_turns: DEFAULT_SEMANTIC_MAX_TURNS,
                semantic_fix_max_turns: DEFAULT_SEMANTIC_FIX_MAX_TURNS,
                semantic_max_attempts: DEFAULT_SEMANTIC_MAX_ATTEMPTS,
                semantic_fix_max_attempts: DEFAULT_SEMANTIC_FIX_MAX_ATTEMPTS,
                semantic_only_when_no_lowlevel_tests: false,
                semantic_fix_when_no_lowlevel_tests: false,
            }
        }
    }

    impl VerifyConfig {
        /// Whether any verification step is enabled at all.
        pub fn has_any_check(&self) -> bool {
            self.enabled && (self.auto_test || self.auto_lint)
        }
    }

    // ---- MemoryConfig ----------------------------------------------------

    /// Configuration for project-memory injection (audit spec §18.3 token
    /// budget): controls whether the `<memory>` block is injected at all and
    /// caps how many tokens it may consume from the context window.
    ///
    /// JSON keys accept both camelCase (`maxTokens`, `autoMemoryEnabled`) and
    /// snake_case (`max_tokens`, `auto_memory_enabled`) so the block reads
    /// naturally at either nesting level.
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[serde(default)]
    pub struct MemoryConfig {
        /// Cap on the combined `<memory>` injection (MEMORY.md index + most
        /// recent session summary) in tokens. When set, the session summary is
        /// dropped first (least durable signal), then the index is clamped at a
        /// line boundary, to stay under the cap (~4 bytes per token). `None`
        /// (default) relies on the built-in per-file caps (25 KB index /
        /// 4 KB summary).
        #[serde(rename = "maxTokens", alias = "max_tokens")]
        pub max_tokens: Option<u32>,
        /// Master switch for the project-memory system (memdir injection +
        /// auto-dream consolidation + conventions recording). `Some(false)`
        /// disables it even when a memory dir exists; `None` (default) defers
        /// to the env vars and defaults in
        /// [`crate::memdir::is_auto_memory_enabled`].
        #[serde(rename = "autoMemoryEnabled", alias = "auto_memory_enabled")]
        pub enabled: Option<bool>,
        /// AutoDream cadence: minimum hours between consolidations and the
        /// base backoff unit for failed attempts. `None` (default) = 24.
        #[serde(rename = "autoDreamMinHours", alias = "auto_dream_min_hours")]
        pub auto_dream_min_hours: Option<f64>,
        /// AutoDream work trigger: accumulated transcript importance (KB of
        /// new activity) that trips a consolidation regardless of the time
        /// cap. `None` (default) = 150 KB.
        #[serde(
            rename = "autoDreamMinImportanceKB",
            alias = "auto_dream_min_importance_kb"
        )]
        pub auto_dream_min_importance_kb: Option<f64>,
    }

    // ---- Settings --------------------------------------------------------

    /// Monotonic counter for unique settings tmp filenames. Two saves racing
    /// in the same process must never share a `.settings.json.clawde-tmp-*`
    /// path or one rename would steal the other's file (ENOENT race).
    static SETTINGS_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct Settings {
        /// The main config block. Defaults to `Config::default()` with external
        /// session/host-context import enabled (external history import on by
        /// default); a settings file can set
        /// `importExternalSessionsOnStart: false` to disable.
        #[serde(default = "default_config_with_external_import_on")]
        pub config: Config,
        pub version: Option<u32>,
        #[serde(default)]
        pub projects: HashMap<String, ProjectSettings>,
        #[serde(default, rename = "remoteControlAtStartup")]
        pub remote_control_at_startup: bool,
        /// Global opt-in: trust and auto-launch project-defined MCP servers
        /// (those declared in a repository's `.clawde/settings.json`) without
        /// prompting. Defaults to `false`. Leaving it off means project servers
        /// must be approved per-project before they can spawn a process.
        /// Prefer per-project approval over flipping this on globally.
        #[serde(default, rename = "trustProjectMcpServers")]
        pub trust_project_mcp_servers: bool,
        /// Persisted permission rules saved by the user across sessions.
        #[serde(default, rename = "permissionRules")]
        pub permission_rules: Vec<crate::permissions::SerializedPermissionRule>,
        /// Names of plugins that have been explicitly enabled by the user.
        #[serde(default, rename = "enabledPlugins")]
        pub enabled_plugins: std::collections::HashSet<String>,
        /// Names of plugins that have been explicitly disabled by the user.
        #[serde(default, rename = "disabledPlugins")]
        pub disabled_plugins: std::collections::HashSet<String>,
        /// Whether the user has completed the first-launch onboarding flow.
        /// Mirrors TS `hasAcknowledgedSafetyNotice` / `hasCompletedOnboarding`.
        #[serde(default, rename = "hasCompletedOnboarding")]
        pub has_completed_onboarding: bool,
        /// Whether the user has accepted the Bypass Permissions warning.
        /// Mirrors TS `skipDangerousModePermissionPrompt`: once accepted the
        /// startup warning dialog is never shown again.
        #[serde(default, rename = "skipDangerousModePermissionPrompt")]
        pub skip_dangerous_mode_permission_prompt: bool,
        /// Bash command prefixes (first word) the user chose to always allow
        /// from the permission dialog's "Allow commands matching \<prefix>*"
        /// option. Loaded into the prefix allowlist at startup.
        #[serde(default, rename = "allowedBashPrefixes")]
        pub allowed_bash_prefixes: Vec<String>,
        /// App version at last launch — used to detect upgrades and show release notes.
        #[serde(default, rename = "lastSeenVersion")]
        pub last_seen_version: Option<String>,
        /// Active provider ID at the settings level (e.g. "anthropic", "openai").
        #[serde(default)]
        pub provider: Option<String>,
        /// Set when the settings file failed to parse on the last load; the
        /// message explains what happened and that the original is backed up
        /// before any overwrite. Mirrors `AuthStore::load_error` so callers
        /// (the startup dialog, `/keys doctor`) can tell the user the file
        /// itself is broken instead of silently running with defaults.
        #[serde(skip)]
        pub load_error: Option<String>,
        /// True when the on-disk file failed to parse. [`Self::save`] then
        /// backs the original up as `settings.json.corrupt-<timestamp>`
        /// before the first overwrite, so settings still recoverable from the
        /// broken file are never silently destroyed.
        #[serde(skip)]
        file_corrupt: bool,
        /// Per-provider configurations stored in settings.json.
        #[serde(default)]
        pub providers: HashMap<String, ProviderConfig>,
        /// User-supplied model metadata overrides stored in settings.json,
        /// keyed by `"provider/model"`. Merged into
        /// [`Config::model_overrides`] by [`Settings::effective_config`] and
        /// take precedence over the models.dev catalog.
        #[serde(default, rename = "modelOverrides", alias = "model_overrides")]
        pub model_overrides: HashMap<String, ModelOverride>,
        /// User-defined slash command templates.
        #[serde(default)]
        pub commands: HashMap<String, CommandTemplate>,
        /// Formatter configurations keyed by a user-defined name.
        #[serde(default)]
        pub formatter: HashMap<String, FormatterConfig>,
        /// Named agent definitions (overrides built-in defaults).
        #[serde(default)]
        pub agents: HashMap<String, AgentDefinition>,
        /// Skill-discovery configuration (extra paths and git URLs).
        #[serde(default)]
        pub skills: SkillsConfig,
        /// Managed agent (manager-executor) configuration.
        #[serde(default)]
        pub managed_agents: Option<ManagedAgentConfig>,
        /// When true, releasing a drag selection automatically copies it to
        /// the system clipboard. Defaults to `false` — users opt in by
        /// setting `"autoCopyOnHighlight": true` in
        /// `~/.clawde/settings.json`.
        #[serde(default, rename = "autoCopyOnHighlight")]
        pub auto_copy_on_highlight: bool,
        /// Whether to show current working directory in footer. Defaults to true.
        #[serde(default = "default_true", rename = "showCwd")]
        pub show_cwd: bool,
        /// Whether to show git branch in footer. Defaults to true.
        #[serde(default = "default_true", rename = "showGitBranch")]
        pub show_git_branch: bool,
        /// Whether to enable desktop notifications. Defaults to true.
        #[serde(default = "default_true", rename = "notifications")]
        pub notifications: bool,
        /// Whether to show turn duration in output. Defaults to false.
        #[serde(default, rename = "showTurnDuration")]
        pub show_turn_duration: bool,
        /// Whether to reduce motion in UI. Defaults to false.
        #[serde(default, rename = "reduceMotion")]
        pub reduce_motion: bool,
        /// Whether to show terminal progress bars. Defaults to true.
        #[serde(default = "default_true", rename = "terminalProgressBar")]
        pub terminal_progress_bar: bool,
        /// Whether to enable auto-compact. Defaults to true.
        #[serde(default = "default_true", rename = "autoCompact")]
        pub auto_compact: bool,
        /// Maximum number of file suggestions shown in autocomplete. Defaults to 15.
        #[serde(
            default = "default_file_autocomplete_limit",
            rename = "fileAutocompleteLimit"
        )]
        pub file_autocomplete_limit: usize,
        /// Whether to show hidden files in file autocomplete. Defaults to false.
        #[serde(default, rename = "fileAutocompleteShowHiddenFiles")]
        pub file_autocomplete_show_hidden_files: bool,
        /// Whether @ file references are automatically injected into message context. Defaults to true.
        /// When true: @file auto-injects file contents into your message before sending.
        /// When false: @ is just autocomplete and reference (no auto-injection).
        /// Note: This only affects user messages. @include in CLAUDE.md/AGENTS.md always injects with no size limits.
        #[serde(default = "default_true", rename = "fileInjectionEnabled")]
        pub file_injection_enabled: bool,
        /// Maximum file size to auto-inject (in KB). Defaults to 100. Set to 0 for no limit.
        /// When a file exceeds this limit, users get a warning and can choose to override or cancel.
        /// Note: @include in CLAUDE.md/AGENTS.md always injects regardless of this limit.
        #[serde(
            default = "default_file_injection_max_size",
            rename = "fileInjectionMaxSize"
        )]
        pub file_injection_max_size: usize,
        /// Preferred web search backend. "auto" (default), "searxng", "firecrawl", or "duckduckgo".
        #[serde(
            default = "default_preferred_search_backend",
            rename = "preferredSearchBackend"
        )]
        pub preferred_search_backend: String,
        /// Persisted SearXNG base URLs, tried in order. JSON `searxngUrls`
        /// array or `searxngUrl` single string; an empty project list inherits
        /// the global list. `SEARXNG_URL` remains an env override.
        #[serde(
            default,
            rename = "searxngUrls",
            alias = "searxng_urls",
            alias = "searxngUrl",
            deserialize_with = "deserialize_searxng_urls"
        )]
        pub searxng_urls: Vec<String>,

        /// ACP TCP server configuration (standalone or embedded).
        #[serde(default, rename = "acpServer")]
        pub acp_server: AcpServerConfig,

        /// OpenAI-compatible gateway server configuration.
        #[serde(default, rename = "gateway")]
        pub gateway: GatewayConfig,
    }

    fn default_preferred_search_backend() -> String {
        "auto".to_string()
    }

    fn deserialize_searxng_urls<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OneOrMany {
            Many(Vec<String>),
            One(String),
        }
        let value = Option::<OneOrMany>::deserialize(deserializer)?;
        Ok(match value {
            None => Vec::new(),
            Some(OneOrMany::Many(urls)) => urls,
            Some(OneOrMany::One(url)) => {
                if url.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![url]
                }
            }
        })
    }

    /// Configuration for the ACP TCP server (standalone or embedded).
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct AcpServerConfig {
        /// Whether the TCP server should listen.
        #[serde(default)]
        pub enabled: bool,
        /// Address to bind, e.g. "0.0.0.0:9876".
        #[serde(default = "default_acp_listen")]
        pub listen: String,
        /// Explicitly allow binding to a non-loopback address. ACP has no
        /// application-level authentication, so this must be opt-in.
        #[serde(default, rename = "allowNonLoopback", alias = "allow_non_loopback")]
        pub allow_non_loopback: bool,
        /// Path to a PEM-encoded TLS certificate file (enables TLS when set).
        #[serde(
            default,
            rename = "tlsCertPath",
            alias = "tls_cert_path",
            skip_serializing_if = "Option::is_none"
        )]
        pub tls_cert_path: Option<String>,
        /// Path to a PEM-encoded TLS private key file (required with tlsCertPath).
        #[serde(
            default,
            rename = "tlsKeyPath",
            alias = "tls_key_path",
            skip_serializing_if = "Option::is_none"
        )]
        pub tls_key_path: Option<String>,
    }

    fn default_acp_listen() -> String {
        "127.0.0.1:9876".to_string()
    }

    impl Default for AcpServerConfig {
        fn default() -> Self {
            Self {
                enabled: false,
                listen: default_acp_listen(),
                allow_non_loopback: false,
                tls_cert_path: None,
                tls_key_path: None,
            }
        }
    }

    /// Configuration for the OpenAI-compatible gateway server.
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct GatewayConfig {
        /// Whether the gateway should listen.
        #[serde(default)]
        pub enabled: bool,
        /// Address to bind, e.g. "127.0.0.1:8787".
        #[serde(default = "default_gateway_listen")]
        pub listen: String,
        /// Explicitly allow binding to a non-loopback address. The gateway
        /// has its own bearer-key auth, but loopback-only is the safe default.
        #[serde(default, rename = "allowNonLoopback", alias = "allow_non_loopback")]
        pub allow_non_loopback: bool,
        /// Path to a PEM-encoded TLS certificate file (enables TLS when set).
        #[serde(
            default,
            rename = "tlsCertPath",
            alias = "tls_cert_path",
            skip_serializing_if = "Option::is_none"
        )]
        pub tls_cert_path: Option<String>,
        /// Path to a PEM-encoded TLS private key file (required with tlsCertPath).
        #[serde(
            default,
            rename = "tlsKeyPath",
            alias = "tls_key_path",
            skip_serializing_if = "Option::is_none"
        )]
        pub tls_key_path: Option<String>,
        /// Bearer keys accepted by the gateway (from settings or env).
        #[serde(
            default,
            rename = "allowedKeys",
            alias = "allowed_keys",
            skip_serializing_if = "Vec::is_empty"
        )]
        pub allowed_keys: Vec<String>,
        /// Scoped virtual keys: model allowlists, per-key RPM/TPM caps and
        /// optional expiry. Empty allowlist means every model.
        #[serde(
            default,
            rename = "virtualKeys",
            alias = "virtual_keys",
            skip_serializing_if = "Vec::is_empty"
        )]
        pub virtual_keys: Vec<GatewayVirtualKey>,
        /// Max requests per minute per key.
        #[serde(default = "default_gateway_rpm")]
        pub rpm: u32,
        /// Max tokens per minute per key.
        #[serde(default = "default_gateway_tpm")]
        pub tpm: u32,
        /// Max concurrent requests per upstream.
        #[serde(
            default = "default_gateway_max_in_flight",
            rename = "maxInFlightPerUpstream",
            alias = "max_in_flight_per_upstream"
        )]
        pub max_in_flight_per_upstream: usize,
        /// Per-request timeout in seconds.
        #[serde(
            default = "default_gateway_request_timeout_secs",
            rename = "requestTimeoutSecs",
            alias = "request_timeout_secs"
        )]
        pub request_timeout_secs: u64,
        /// Discovery refresh interval in seconds (default 6 h).
        #[serde(
            default = "default_gateway_discovery_refresh_secs",
            rename = "discoveryRefreshSecs",
            alias = "discovery_refresh_secs"
        )]
        pub discovery_refresh_secs: u64,
        /// Grace period for draining active streams on shutdown.
        #[serde(
            default = "default_gateway_shutdown_grace_secs",
            rename = "shutdownGraceSecs",
            alias = "shutdown_grace_secs"
        )]
        pub shutdown_grace_secs: u64,
        /// Enable server-side agent loop (tool execution) even when the client
        /// doesn't send `max_tool_calls`. The per-request loop cap still applies.
        #[serde(default, rename = "agentMode", alias = "agent_mode")]
        pub agent_mode: bool,
        /// Default agent-loop tool-call cap (`max_tool_calls` when the client
        /// doesn't send one).
        #[serde(
            default = "default_gateway_max_tool_calls",
            rename = "maxToolCalls",
            alias = "max_tool_calls"
        )]
        pub max_tool_calls: u32,
        /// Tool permission posture for the gateway agent loop:
        /// `allow-readonly` (default) | `allow` | `deny`.
        #[serde(
            default = "default_gateway_permission_mode",
            rename = "permissionMode",
            alias = "permission_mode"
        )]
        pub permission_mode: String,
        /// Workspace paths the built-in tools operate on; `[0]` is the tool
        /// working directory. Required for write/execute tools to be useful.
        #[serde(default, rename = "workspacePaths", alias = "workspace_paths")]
        pub workspace_paths: Vec<std::path::PathBuf>,
        /// Replacement list for the default built-in tool surface (D2). Every
        /// entry must name a real built-in tool; no wildcard in v1.
        #[serde(default, rename = "builtinTools", alias = "builtin_tools")]
        pub builtin_tools: Vec<String>,
        /// Max in-memory response sessions retained for `previous_response_id`
        /// continuation (D5 — ephemeral only, no disk).
        #[serde(
            default = "default_gateway_session_capacity",
            rename = "sessionCapacity",
            alias = "session_capacity"
        )]
        pub session_capacity: usize,
        /// TTL for retained response sessions, in seconds.
        #[serde(
            default = "default_gateway_session_ttl_secs",
            rename = "sessionTtlSecs",
            alias = "session_ttl_secs"
        )]
        pub session_ttl_secs: u64,
        /// Optional path for append-only JSONL routing events. Each line
        /// records a route decision (endpoint, requested model, provider and
        /// wire model, mode flags) with no prompt text or credentials.
        #[serde(
            default,
            rename = "routingEventsPath",
            alias = "routing_events_path",
            skip_serializing_if = "Option::is_none"
        )]
        pub routing_events_path: Option<String>,
    }

    /// One scoped gateway bearer key.
    #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
    pub struct GatewayVirtualKey {
        /// Bearer token value.
        #[serde(default)]
        pub key: String,
        /// Optional human-readable label.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pub name: String,
        /// Model patterns this key may call. Empty allows every model; a
        /// trailing `*` matches a prefix (for example `free/*`).
        #[serde(
            default,
            rename = "allowedModels",
            alias = "allowed_models",
            skip_serializing_if = "Vec::is_empty"
        )]
        pub allowed_models: Vec<String>,
        /// Per-key request cap per minute; `None` uses `rpm`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rpm: Option<u32>,
        /// Per-key token cap per minute; `None` uses `tpm`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tpm: Option<u32>,
        /// Optional expiry timestamp (RFC 3339, for example
        /// `2027-01-01T00:00:00Z`). Expired keys get 401.
        #[serde(
            default,
            rename = "expiresAt",
            alias = "expires_at",
            skip_serializing_if = "Option::is_none"
        )]
        pub expires_at: Option<String>,
    }

    fn default_gateway_listen() -> String {
        "127.0.0.1:8787".to_string()
    }

    fn default_gateway_rpm() -> u32 {
        60
    }

    fn default_gateway_tpm() -> u32 {
        100_000
    }

    fn default_gateway_max_in_flight() -> usize {
        8
    }

    fn default_gateway_request_timeout_secs() -> u64 {
        120
    }

    fn default_gateway_discovery_refresh_secs() -> u64 {
        21_600
    }

    fn default_gateway_shutdown_grace_secs() -> u64 {
        10
    }

    fn default_gateway_max_tool_calls() -> u32 {
        10
    }

    fn default_gateway_permission_mode() -> String {
        "allow-readonly".to_string()
    }

    fn default_gateway_session_capacity() -> usize {
        256
    }

    fn default_gateway_session_ttl_secs() -> u64 {
        3600
    }

    impl Default for GatewayConfig {
        fn default() -> Self {
            Self {
                enabled: false,
                listen: default_gateway_listen(),
                allow_non_loopback: false,
                tls_cert_path: None,
                tls_key_path: None,
                allowed_keys: Vec::new(),
                virtual_keys: Vec::new(),
                rpm: default_gateway_rpm(),
                tpm: default_gateway_tpm(),
                max_in_flight_per_upstream: default_gateway_max_in_flight(),
                request_timeout_secs: default_gateway_request_timeout_secs(),
                discovery_refresh_secs: default_gateway_discovery_refresh_secs(),
                shutdown_grace_secs: default_gateway_shutdown_grace_secs(),
                agent_mode: false,
                max_tool_calls: default_gateway_max_tool_calls(),
                permission_mode: default_gateway_permission_mode(),
                workspace_paths: Vec::new(),
                builtin_tools: Vec::new(),
                session_capacity: default_gateway_session_capacity(),
                session_ttl_secs: default_gateway_session_ttl_secs(),
                routing_events_path: None,
            }
        }
    }

    /// A user-defined slash command template.
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct CommandTemplate {
        /// The template string; `$ARGUMENTS` gets replaced with user input.
        pub template: String,
        /// Optional description shown in /help.
        pub description: Option<String>,
        /// Optional agent to use (e.g. "plan").
        pub agent: Option<String>,
        /// Optional model override (e.g. "anthropic/claude-haiku-4-5").
        pub model: Option<String>,
    }

    /// Configuration for a file formatter tool.
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct FormatterConfig {
        /// Command to run, e.g. `["prettier", "--write"]`.
        pub command: Vec<String>,
        /// File extensions this formatter handles, e.g. `[".ts", ".tsx", ".js"]`.
        pub extensions: Vec<String>,
        /// Whether this formatter is disabled.
        #[serde(default)]
        pub disabled: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ProjectSettings {
        #[serde(default)]
        pub allowed_tools: Vec<String>,
        #[serde(default)]
        pub mcp_servers: Vec<McpServerConfig>,
        pub custom_system_prompt: Option<String>,
    }

    /// Return the three built-in named agent definitions.
    /// User-defined agents in `settings.json` can override these by name.
    pub fn default_agents() -> HashMap<String, AgentDefinition> {
        let mut m = HashMap::new();
        m.insert("build".to_string(), AgentDefinition {
            description: Some("Full-access agent for implementing features and fixing bugs".to_string()),
            model: None,
            temperature: None,
            prompt: Some("You are the build agent. You have full access to read, write, and execute. Focus on implementing the requested changes completely and correctly.".to_string()),
            access: "full".to_string(),
            visible: true,
            max_turns: None,
            color: Some("cyan".to_string()),
            tools: Vec::new(),
            memory_scope: None,
        });
        m.insert("plan".to_string(), AgentDefinition {
            description: Some("Read-only agent for analyzing code and planning changes".to_string()),
            model: None,
            temperature: None,
            prompt: Some("You are the plan agent. You can read files and analyze code but cannot write files or execute commands. Focus on understanding the codebase and describing what changes should be made.".to_string()),
            access: "read-only".to_string(),
            visible: true,
            max_turns: Some(20),
            color: Some("yellow".to_string()),
            tools: Vec::new(),
            memory_scope: None,
        });
        m.insert("explore".to_string(), AgentDefinition {
            description: Some("Fast search-only agent for code exploration".to_string()),
            model: None,
            temperature: None,
            prompt: Some("You are the explore agent. You can search and read files. Focus on quickly finding relevant code and answering questions about the codebase.".to_string()),
            access: "search-only".to_string(),
            visible: true,
            max_turns: Some(15),
            color: Some("green".to_string()),
            tools: Vec::new(),
            memory_scope: None,
        });
        m
    }

    fn is_false(b: &bool) -> bool {
        !b
    }

    impl Config {
        /// Resolve the session network policy.
        ///
        /// `config.networkMode` is canonical. A legacy
        /// `provider_configs.ollama.options.mode` is honored when the new key
        /// is absent (old values `online`/`isolated` map to `public`/`offline`),
        /// so an existing strict setting cannot silently become public. On an
        /// effective config a top-level `providers.ollama.options.mode` is
        /// folded in when the nested key is absent.
        pub fn resolve_network_mode(&self) -> NetworkMode {
            if let Some(mode) = self.network_mode {
                return mode;
            }
            self.provider_configs
                .get("ollama")
                .and_then(|cfg| cfg.options.get("mode"))
                .and_then(|v| serde_json::from_value::<NetworkMode>(v.clone()).ok())
                .unwrap_or_default()
        }

        /// Set the session network policy in the live config and remove the
        /// legacy Ollama-scoped mode keys so the two can never disagree.
        /// [`Settings::set_network_mode`] also clears the top-level legacy
        /// `providers.ollama.options.mode`.
        pub fn set_network_mode(&mut self, mode: NetworkMode) {
            self.network_mode = Some(mode);
            if let Some(provider) = self.provider_configs.get_mut("ollama") {
                provider.options.remove("mode");
            }
        }

        pub fn ollama_auto_unload_enabled(&self) -> bool {
            self.provider_configs
                .get("ollama")
                .and_then(|cfg| cfg.options.get("auto_unload"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        }

        /// Read one non-request Ollama knob from the nested provider config.
        /// On an effective config the top-level `providers` entry has already
        /// been folded in here by `effective_config`, so one lookup covers
        /// both documented locations.
        fn ollama_knob(&self, key: &str) -> Option<&serde_json::Value> {
            self.provider_configs
                .get("ollama")
                .and_then(|cfg| cfg.options.get(key))
        }

        /// Optional command that reports the GPU's memory from the host
        /// itself, e.g.
        /// `ssh -o BatchMode=yes gpu-box nvidia-smi --query-gpu=memory.used,memory.total --format=csv,noheader,nounits`.
        /// It must print `used,total` in MiB per line; see
        /// [`parse_vram_probe_output`]. Ollama's API exposes no card total, so
        /// this (or `vram_total_mb`) is the only way the footer can show a
        /// denominator.
        pub fn ollama_vram_probe_cmd(&self) -> Option<String> {
            self.ollama_knob("vram_probe_cmd")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|cmd| !cmd.is_empty())
                .map(str::to_string)
        }

        /// Declared card capacity in MiB, used as the VRAM denominator when no
        /// probe command is configured (e.g. `8192` for an 8 GB card).
        pub fn ollama_vram_total_mb(&self) -> Option<u64> {
            self.ollama_knob("vram_total_mb")
                .and_then(serde_json::Value::as_u64)
                .filter(|mib| *mib > 0)
        }

        /// How often the optional `vram_probe_cmd` runs.
        ///
        /// Deliberately not the footer's poll cadence: each invocation spawns a
        /// process — typically `ssh` — and running that every few seconds for
        /// the life of a session is hundreds of connections an hour to answer a
        /// badge. Defaults to 30s, and is clamped to a 5s floor so a typo
        /// cannot turn it into a hot loop.
        pub fn ollama_vram_probe_interval(&self) -> std::time::Duration {
            const DEFAULT_SECS: u64 = 30;
            const MIN_SECS: u64 = 5;
            let secs = self
                .ollama_knob("vram_probe_interval_secs")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(DEFAULT_SECS)
                .max(MIN_SECS);
            std::time::Duration::from_secs(secs)
        }

        /// Whether app-level mouse capture should be enabled. Defaults to `true`
        /// (capture on) when unset, preserving historical behaviour; users opt out
        /// via `"mouseCapture": false` to restore native terminal text selection
        /// and copy/paste (issue #104).
        pub fn mouse_capture_enabled(&self) -> bool {
            self.mouse_capture.unwrap_or(true)
        }

        pub fn selected_provider_id(&self) -> &str {
            self.provider
                .as_deref()
                .or_else(|| {
                    self.model
                        .as_deref()
                        .and_then(|model| model.split_once('/').map(|(provider, _)| provider))
                })
                .unwrap_or("free")
        }

        /// The user's explicit image-input answer for `"provider/model"`.
        ///
        /// `modelOverrides` is the one place a capability can be stated for a
        /// model the registry does not list (a local alias, a self-hosted
        /// endpoint). Both the image-mode model pick and the attach-time
        /// warning consult this before any catalog guess, because the person
        /// running a local vision model knows something models.dev does not.
        pub fn vision_override(&self, provider_id: &str, model: &str) -> Option<bool> {
            let model = model
                .strip_prefix(&format!("{provider_id}/"))
                .unwrap_or(model);
            self.model_overrides
                .get(&format!("{provider_id}/{model}"))
                .or_else(|| self.model_overrides.get(model))
                .and_then(|ov| ov.vision)
        }

        /// Resolve the effective model, falling back to a provider-appropriate default.
        ///
        /// When a non-Anthropic provider is active and no model is explicitly set,
        /// returns that provider's canonical default model in `provider/model` form.
        /// The default provider is `"free"` (default model `"free/auto"`), so a fresh
        /// config without explicit model/provider settings routes to the free
        /// composite provider.
        ///
        /// An explicit model is always authoritative, including bare IDs. This is
        /// required for OpenAI-compatible self-hosted endpoints such as Ollama,
        /// where model names commonly contain no `provider/` prefix (for example
        /// `deepseek-coder:latest`).
        pub fn effective_model(&self) -> &str {
            if let Some(ref m) = self.model {
                return m;
            }
            match self.provider.as_deref() {
                Some("openai") => "openai/gpt-4o",
                Some("google") => "google/gemini-2.5-flash",
                Some("groq") => "groq/llama-3.3-70b-versatile",
                Some("cerebras") => "cerebras/llama-3.3-70b",
                Some("deepseek") => "deepseek/deepseek-v4-pro",
                Some("xai") => "xai/grok-2",
                Some("openrouter") => "openrouter/anthropic/claude-sonnet-4",
                Some("togetherai") | Some("together-ai") => {
                    "togetherai/meta-llama/Llama-3.3-70B-Instruct-Turbo"
                }
                Some("perplexity") => "perplexity/sonar-pro",
                // DashScope runs as "qwen" at runtime but is "alibaba" in the
                // models.dev catalog; terminal fallback keeps a qwen id so an
                // unconfigured Qwen provider never resolves to a claude-* model.
                Some("qwen") | Some("alibaba") => "alibaba/qwen3-max",
                Some("deepinfra") => "deepinfra/meta-llama/Llama-3.3-70B-Instruct",
                Some("github-copilot") => "github-copilot/gpt-4o-2024-11-20",
                Some("ollama") => "ollama/llama3.2",
                Some("lmstudio") => "lmstudio/default",
                Some("llamacpp") => "llamacpp/default",
                Some("custom-openai") => "custom-openai/default",
                Some("azure") => "azure/gpt-4o",
                Some("amazon-bedrock") => "amazon-bedrock/anthropic.claude-sonnet-4-6-v1",
                Some("venice") => "venice/llama-3.3-70b",
                Some("free") => "free/auto",
                _ => crate::constants::DEFAULT_MODEL, // free/auto default
            }
        }

        /// Resolve the effective max-tokens.
        pub fn effective_max_tokens(&self) -> u32 {
            self.max_tokens
                .unwrap_or(crate::constants::DEFAULT_MAX_TOKENS)
        }

        /// Resolve the effective compact threshold (0.0 - 1.0).
        #[allow(dead_code)]
        pub fn effective_compact_threshold(&self) -> f32 {
            if self.compact_threshold > 0.0 {
                self.compact_threshold
            } else {
                crate::constants::DEFAULT_COMPACT_THRESHOLD
            }
        }

        /// Resolve the effective output style for system-prompt assembly.
        pub fn effective_output_style(&self) -> crate::system_prompt::OutputStyle {
            self.output_style
                .as_deref()
                .map(crate::system_prompt::OutputStyle::from_str)
                .unwrap_or_default()
        }

        /// Resolve the prompt text for the selected output style, including
        /// project, user, and runtime plugin styles.
        pub fn resolve_output_style_prompt(&self) -> Option<String> {
            let style_name = self.output_style.as_deref().unwrap_or("default");
            let styles = crate::output_styles::all_styles_for(
                &Settings::config_dir(),
                self.project_dir.as_deref(),
            );
            crate::output_styles::find_style(&styles, style_name)
                .map(|style| style.prompt.clone())
                .filter(|prompt| !prompt.trim().is_empty())
        }

        pub fn resolve_provider_api_key(&self, provider_id: &str) -> Option<String> {
            let provider_cfg = self.provider_configs.get(provider_id);
            if provider_cfg.is_some_and(|provider| !provider.enabled) {
                return None;
            }

            let top_level_key = if provider_id == self.selected_provider_id() {
                self.api_key.clone()
            } else {
                None
            };

            top_level_key
                .filter(|key| !key.is_empty())
                .or_else(|| {
                    provider_cfg
                        .and_then(|provider| provider.api_key.clone())
                        .filter(|key| !key.is_empty())
                })
                .or_else(|| {
                    api_key_env_vars_for_provider(provider_id)
                        .iter()
                        .find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty()))
                })
                .or_else(|| crate::AuthStore::load().api_key_for(provider_id))
                // Support {env:VAR_NAME} patterns in the resolved value
                .map(|key| substitute_env_vars(&key))
        }

        pub fn resolve_anthropic_api_key(&self) -> Option<String> {
            self.api_key
                .clone()
                .filter(|key| !key.is_empty())
                .or_else(|| {
                    self.provider_configs
                        .get("anthropic")
                        .and_then(|provider| provider.api_key.clone())
                        .filter(|key| !key.is_empty())
                })
                .or_else(|| {
                    api_key_env_vars_for_provider("anthropic")
                        .iter()
                        .find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty()))
                })
                .or_else(|| crate::AuthStore::load().api_key_for("anthropic"))
                // Support {env:VAR_NAME} patterns in the resolved value
                .map(|key| substitute_env_vars(&key))
        }

        /// Resolve the API key for the active provider.
        pub fn resolve_api_key(&self) -> Option<String> {
            self.resolve_provider_api_key(self.selected_provider_id())
        }

        /// Async variant: also checks `~/.clawde/oauth_tokens.json`.
        /// Returns `(credential, use_bearer_auth)`.
        /// - For Console OAuth flow: credential is the stored API key, bearer=false.
        /// - For Claude.ai OAuth flow: credential is the access token, bearer=true.
        ///
        /// Silently attempts token refresh when the access token is expired.
        #[allow(dead_code)]
        pub async fn resolve_auth_async(&self) -> Option<(String, bool)> {
            if self.selected_provider_id() != "anthropic" {
                return self.resolve_api_key().map(|key| (key, false));
            }

            self.resolve_anthropic_auth_async().await
        }

        pub async fn resolve_anthropic_auth_async(&self) -> Option<(String, bool)> {
            if let Some(key) = self.resolve_anthropic_api_key() {
                return Some((key, false));
            }

            let tokens = crate::oauth::OAuthTokens::load().await?;

            // If expired and we have a refresh token, attempt silent refresh.
            // Clone the refresh token up-front so we don't borrow `tokens` during the async call.
            let refresh_token_owned = tokens.refresh_token.clone();
            let tokens = if tokens.is_expired() {
                if let Some(rt) = refresh_token_owned {
                    // Inline the refresh HTTP call (cc_core can't depend on cc_cli::oauth_flow).
                    let body = serde_json::json!({
                        "grant_type": "refresh_token",
                        "refresh_token": rt,
                        "client_id": crate::oauth::CLIENT_ID,
                        "scope": crate::oauth::ALL_SCOPES.join(" "),
                    });
                    let refreshed = 'refresh: {
                        let Ok(client) = reqwest::Client::builder()
                            .timeout(std::time::Duration::from_secs(30))
                            .build()
                        else {
                            break 'refresh None;
                        };
                        let Ok(resp) = client
                            .post(crate::oauth::TOKEN_URL)
                            .header("content-type", "application/json")
                            .json(&body)
                            .send()
                            .await
                        else {
                            break 'refresh None;
                        };
                        if !resp.status().is_success() {
                            break 'refresh None;
                        }
                        let Ok(data) = resp.json::<serde_json::Value>().await else {
                            break 'refresh None;
                        };
                        let new_at = data["access_token"].as_str().unwrap_or("").to_string();
                        if new_at.is_empty() {
                            break 'refresh None;
                        }
                        let new_rt = data["refresh_token"].as_str().map(String::from);
                        let exp_in = data["expires_in"].as_u64().unwrap_or(3600);
                        let exp_ms = chrono::Utc::now().timestamp_millis() + (exp_in as i64 * 1000);
                        let scopes: Vec<String> = data["scope"]
                            .as_str()
                            .unwrap_or("")
                            .split_whitespace()
                            .map(String::from)
                            .collect();
                        let mut r = tokens.clone();
                        r.access_token = new_at;
                        if let Some(nrt) = new_rt {
                            r.refresh_token = Some(nrt);
                        }
                        r.expires_at_ms = Some(exp_ms);
                        r.scopes = scopes;
                        let _ = r.save().await;
                        Some(r)
                    };
                    refreshed.unwrap_or(tokens)
                } else {
                    tokens // expired, no refresh token → can't fix
                }
            } else {
                tokens
            };

            tokens
                .effective_credential()
                .map(|cred| (cred.to_string(), tokens.uses_bearer_auth()))
        }

        pub fn resolve_provider_api_base(&self, provider_id: &str) -> Option<String> {
            let provider_cfg = self.provider_configs.get(provider_id);
            if provider_cfg.is_some_and(|provider| !provider.enabled) {
                return None;
            }

            if provider_id == "ollama" {
                let candidate = provider_cfg
                    .and_then(|provider| provider.api_base.clone())
                    .filter(|base| !base.trim().is_empty())
                    .or_else(|| {
                        std::env::var("OLLAMA_HOST")
                            .ok()
                            .filter(|base| !base.trim().is_empty())
                    })
                    .or_else(|| {
                        provider_cfg
                            .and_then(|provider| provider.options.get("default_host"))
                            .and_then(|value| value.as_str())
                            .filter(|base| !base.trim().is_empty())
                            .map(str::to_owned)
                    });
                // Local Ollama is an explicit isolated-profile exception only.
                // Keep this path consistent with `resolve_ollama_host_from` so
                // Online mode cannot accidentally target a local CPU daemon.
                return candidate.and_then(|base| {
                    normalize_ollama_host_with_local(&substitute_env_vars(&base))
                });
            }

            provider_cfg
                .and_then(|provider| provider.api_base.clone())
                .filter(|base| !base.is_empty())
                .or_else(|| {
                    api_base_env_var_for_provider(provider_id)
                        .and_then(|name| std::env::var(name).ok())
                        .filter(|base| !base.is_empty())
                })
                .or_else(|| default_api_base_for_provider(provider_id).map(str::to_owned))
                // Support {env:VAR_NAME} patterns in the resolved base URL
                .map(|base| substitute_env_vars(&base))
        }

        pub fn resolve_anthropic_api_base(&self) -> String {
            self.resolve_provider_api_base("anthropic")
                .unwrap_or_else(|| crate::constants::ANTHROPIC_API_BASE.to_string())
        }

        /// Resolve the API base URL for the active provider.
        pub fn resolve_api_base(&self) -> String {
            self.resolve_provider_api_base(self.selected_provider_id())
                .unwrap_or_else(|| self.resolve_anthropic_api_base())
        }

        /// Resolve the total request timeout (in seconds) for `provider_id`.
        ///
        /// Precedence: per-provider [`ProviderConfig::request_timeout_secs`] >
        /// global [`Config::request_timeout_secs`] > [`DEFAULT_REQUEST_TIMEOUT_SECS`].
        /// Zero values are treated as unset.
        pub fn resolve_request_timeout_secs(&self, provider_id: &str) -> u64 {
            self.provider_configs
                .get(provider_id)
                .and_then(|provider| provider.request_timeout_secs)
                .filter(|&secs| secs > 0)
                .or_else(|| self.request_timeout_secs.filter(|&secs| secs > 0))
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS)
        }

        /// Resolve the request timeout for the active provider.
        pub fn resolve_request_timeout_secs_active(&self) -> u64 {
            self.resolve_request_timeout_secs(self.selected_provider_id())
        }
    }

    /// Scratch directories this process created through
    /// [`Settings::test_scratch_dir`], removed when the process exits so a
    /// `cargo test` run leaves nothing behind. Only ever holds paths built
    /// directly inside [`std::env::temp_dir`].
    static TEST_SCRATCH_DIRS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    /// Whether [`remove_test_scratch_dirs`] has been handed to `libc::atexit`.
    static TEST_SCRATCH_CLEANUP_REGISTERED: std::sync::Once = std::sync::Once::new();

    /// Delete every registered test scratch directory.
    ///
    /// Called from `libc::atexit`, the one exit hook that also fires for the
    /// `std::process::exit` that both `libtest` and ordinary code leave through.
    /// An abort or fatal signal skips it, which is why
    /// [`Settings::test_scratch_dir`] *also* sweeps dead-pid directories at
    /// creation: together a normal run leaves nothing and a crashed run is
    /// reclaimed by the next one.
    ///
    /// Must not unwind, so the lock is recovered rather than `unwrap`ped and
    /// every removal error is ignored. On platforms without `/proc` the
    /// creation-time sweep is disabled, but this still runs, so they get zero
    /// residue too.
    extern "C" fn remove_test_scratch_dirs() {
        let dirs = match TEST_SCRATCH_DIRS.lock() {
            Ok(dirs) => dirs,
            Err(poisoned) => poisoned.into_inner(),
        };
        for dir in dirs.iter() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    impl Settings {
        /// The canonical per-user clawde home directory — the single source of
        /// truth for where clawde keeps everything (settings, sessions,
        /// accounts, skills, …). Every subdirectory (`config_dir().join("sessions")`,
        /// `.join("accounts")`, …) lives under this one root.
        ///
        /// Resolution precedence (see issue #207 — XDG Base Directory support):
        ///
        /// 1. **`$CLAWDE_HOME`** — if set and non-empty, used verbatim.
        /// 2. **`~/.clawde`** — if that directory already exists, it is used.
        /// 3. **XDG** — `$XDG_CONFIG_HOME/clawde` when `$XDG_CONFIG_HOME` is set
        ///    (and absolute, per the spec), otherwise `~/.config/clawde`. Fresh
        ///    installs land here.
        ///
        /// Steps 2-3 live in [`Self::user_config_dir`]; this function is that
        /// directory plus the explicit `$CLAWDE_HOME` override.
        pub fn config_dir() -> PathBuf {
            // 1. Explicit override wins, used verbatim.
            if let Some(explicit) = std::env::var_os("CLAWDE_HOME") {
                if !explicit.is_empty() {
                    return PathBuf::from(explicit);
                }
            }
            Self::user_config_dir()
        }

        /// The **user-level** clawde directory, ignoring every redirect — both
        /// `$CLAWDE_HOME` and the cargo-test scratch home.
        ///
        /// [`Self::config_dir`] is this directory in a normal process, and
        /// something else entirely when the home has been redirected. Callers
        /// that must recognise *the user's own settings file* — rather than
        /// "whichever file is the effective global one" — need the
        /// distinction: the project-settings walk climbs from `cwd` to the
        /// filesystem root, so on any path under `$HOME` it arrives at
        /// `~/.clawde`, which is the user-level config dir and can never be a
        /// project's.
        pub fn user_config_dir() -> PathBuf {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));

            // 2. An existing `~/.clawde` is used verbatim.
            let new_dir = home.join(crate::constants::CONFIG_DIR_NAME);
            if new_dir.is_dir() {
                return new_dir;
            }
            // 3. XDG config location for fresh installs.
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
                let xdg = PathBuf::from(xdg);
                // Per the XDG spec a relative $XDG_CONFIG_HOME must be ignored.
                if xdg.is_absolute() {
                    return xdg.join("clawde");
                }
            }
            home.join(".config").join("clawde")
        }

        /// True when this process is a cargo test harness.
        ///
        /// `cfg!(test)` is not enough: a test in a *dependent* crate compiles
        /// this crate without `cfg(test)`, which is exactly how a TUI test
        /// managed to rewrite the real settings file. Cargo places test
        /// executables either under `<target>/<profile>/deps/` or, on layouts
        /// that keep build artifacts in the `build` tree, under
        /// `<target>/<profile>/build/<crate>/<hash>/out/`; a built binary sits
        /// in `<target>/<profile>/`. Those artifact directories are the signal
        /// that works for every crate, whichever layout the toolchain picks
        /// (CI used the second one, which made this crate's own tests resolve
        /// the real `~/.config/clawde` and fail). Cached: the executable cannot
        /// change mid-process.
        pub(crate) fn running_under_cargo_test() -> bool {
            static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *CACHE.get_or_init(|| {
                // This crate's own harness always knows it is a test build.
                cfg!(test)
                    || std::env::current_exe()
                        .map(|exe| Self::looks_like_cargo_test_binary(&exe))
                        .unwrap_or(false)
            })
        }

        /// Whether `exe` lives in one of cargo's test-executable directories.
        ///
        /// Separated from [`Self::running_under_cargo_test`] so the layout rules
        /// are unit-testable: both layouts are recognized by their path, and a
        /// real install path (`<target>/<profile>/clawde`) is not.
        pub(crate) fn looks_like_cargo_test_binary(exe: &std::path::Path) -> bool {
            let Some(dir) = exe.parent() else {
                return false;
            };
            if dir.file_name().map(|name| name == "deps").unwrap_or(false) {
                return true;
            }
            // `<target>/<profile>/build/<crate>/<hash>/out/<test-exe>`: the
            // test binary sits in a build-script `OUT_DIR`, four levels below
            // the `build` directory.
            if dir.file_name().map(|name| name == "out").unwrap_or(false) {
                return dir.ancestors().take(5).any(|ancestor| {
                    ancestor
                        .file_name()
                        .map(|name| name == "build")
                        .unwrap_or(false)
                });
            }
            false
        }

        /// Full path to the global settings JSON file.
        ///
        /// Production resolves under the real config dir. Under a cargo test
        /// harness with no explicit `CLAWDE_HOME`, it resolves to a per-process
        /// scratch directory instead: tests load settings, mutate them, and
        /// save, so one that forgets to pin a home rewrites the developer's
        /// real `~/.clawde/settings.json`. That happened on 2026-09-18 —
        /// `tui::settings_screen::tests::memory_toggle_flips_snapshot_and_config`
        /// destroyed an unrelated `config.output_style` value. This mirrors the
        /// scratch-directory fix already in place for `keybindings.json`
        /// (`crates/tui/src/lib.rs::keybindings_dir`).
        ///
        /// A test that wants a specific home just sets `CLAWDE_HOME` (see the
        /// `TestHome` guards), which still wins; only the implicit fallback to
        /// the real user directory is removed while testing.
        pub fn global_settings_path() -> PathBuf {
            Self::test_scratch_home()
                .map(|dir| dir.join("settings.json"))
                .unwrap_or_else(|| Self::config_dir().join("settings.json"))
        }

        /// Create and return the per-process scratch directory `prefix-<pid>`
        /// for a cargo test harness, reaping scratch directories left behind by
        /// earlier runs with the same prefix.
        ///
        /// A test harness cannot reliably clean up after itself: a binary that
        /// aborts or exits without unwinding skips every `Drop` guard, and no
        /// guard in one test binary can see the directory a sibling binary
        /// created. Unreaped, every `cargo test` run leaves one directory per
        /// scratch prefix behind, so `$TMPDIR` slowly fills with thousands of
        /// `clawde-test-home-*` / `clawde-tui-test-keybindings-*` entries.
        ///
        /// Reclaiming an abandoned directory therefore happens on creation
        /// rather than at exit: sweep `$TMPDIR` for siblings named
        /// `<prefix>-<pid>` and delete the ones whose pid is no longer alive. That is idempotent and safe under the
        /// parallel runner — a live sibling's pid still exists, so it is
        /// skipped, and pid reuse can only make a directory read as alive and be
        /// left in place, never the reverse. Where there is no `/proc` nothing
        /// is reaped, which leaks a directory rather than ever deleting a live
        /// one.
        ///
        /// The sweep runs at most once per prefix per process, so callers that
        /// resolve this path repeatedly (`global_settings_path`, `state_dir`) do
        /// not rescan `$TMPDIR` on every call.
        ///
        /// The directory is also registered for removal at process exit (see
        /// [`Self::register_exit_cleanup`]), which is what removes the *last*
        /// directory of a run — the one whose owner is still alive when the run
        /// ends, and which no creation-time sweep can ever see as dead.
        pub fn test_scratch_dir(prefix: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            Self::reap_stale_scratch_dirs(prefix);
            Self::register_exit_cleanup(dir.clone());
            dir
        }

        /// Register `dir` for removal when the process exits.
        ///
        /// Paired with the creation-time sweep in [`Self::test_scratch_dir`]:
        /// that reclaims what a crashed run abandoned, this removes what the
        /// still-running process leaves when it exits normally.
        fn register_exit_cleanup(dir: PathBuf) {
            // Only ever delete something created directly inside the temp dir: a
            // pathological prefix must not turn exit cleanup into a recursive
            // delete somewhere else.
            let temp = std::env::temp_dir();
            if dir.parent() != Some(temp.as_path()) {
                return;
            }

            {
                let mut dirs = match TEST_SCRATCH_DIRS.lock() {
                    Ok(dirs) => dirs,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if dirs.contains(&dir) {
                    return;
                }
                dirs.push(dir);
            }

            TEST_SCRATCH_CLEANUP_REGISTERED.call_once(|| {
                // SAFETY: `atexit` only stores the function pointer and calls it
                // later, with no arguments, from libc's exit path.
                // `remove_test_scratch_dirs` is a plain `extern "C" fn()` that
                // captures nothing and touches only the `TEST_SCRATCH_DIRS`
                // static, so there is no lifetime or aliasing invariant to
                // uphold; the `Once` prevents duplicate registration.
                let _ = unsafe { libc::atexit(remove_test_scratch_dirs) };
            });
        }

        /// Delete `<prefix>-<pid>` scratch directories in `$TMPDIR` whose pid is
        /// dead. See [`Self::test_scratch_dir`] for why this runs at creation
        /// and why it is safe under the parallel test runner.
        fn reap_stale_scratch_dirs(prefix: &str) {
            static REAPED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            {
                // Best-effort cleanup: a poisoned lock means another thread
                // panicked mid-sweep, in which case skip rather than re-panic.
                let Ok(mut reaped) = REAPED.lock() else {
                    return;
                };
                if reaped.iter().any(|seen| seen.as_str() == prefix) {
                    return;
                }
                reaped.push(prefix.to_string());
            }

            // Without /proc there is no portable liveness probe, so leave the
            // directories alone: a leak is recoverable, a wrong delete is not.
            // (This is the same /proc idiom as `named_commands.rs` and
            // `attachments.rs`.)
            if !std::path::Path::new("/proc").is_dir() {
                return;
            }
            let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
                return;
            };
            let needle = format!("{prefix}-");
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let Some(pid) = name
                    .strip_prefix(needle.as_str())
                    .and_then(|rest| rest.parse::<u32>().ok())
                else {
                    continue;
                };
                // A zombie keeps its `/proc/<pid>`, which is what we want: the
                // directory may still be in use.
                if pid == std::process::id()
                    || std::path::Path::new(&format!("/proc/{pid}")).exists()
                {
                    continue;
                }
                // `file_type` does not follow symlinks, so an entry that merely
                // looks like a scratch dir is never traversed out of $TMPDIR.
                if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }

        /// The per-process scratch home used while a cargo test harness runs
        /// with no explicit `CLAWDE_HOME`, or `None` when the process should
        /// use the real config dir.
        ///
        /// This is the single detection site behind every "tests must not touch
        /// real user state" redirect, so they can never disagree. Detection
        /// reads the executable path ([`Self::running_under_cargo_test`]) rather
        /// than an env var on purpose: the `TestHome` guards work by setting
        /// `CLAWDE_HOME`, which is process-global, so they only protect tests
        /// that opt in and race the ones that don't on the parallel test runner.
        pub(crate) fn test_scratch_home() -> Option<PathBuf> {
            if std::env::var_os("CLAWDE_HOME").is_none() && Self::running_under_cargo_test() {
                Some(Self::test_scratch_dir("clawde-test-home"))
            } else {
                None
            }
        }

        /// Root for mutable runtime state the app both reads and writes:
        /// `free-state/` (tool-dialect tally, discovery caches),
        /// `empty-cooldown-state/`, `telemetry-state/`, `capacity-state/`, and
        /// `key-ring-state/`.
        ///
        /// Identical to [`Self::config_dir`] in production. Under a cargo test
        /// harness with no explicit `CLAWDE_HOME` it points at
        /// [`Self::test_scratch_home`] instead, because these files are loaded
        /// eagerly on construction and rewritten during dispatch — an unguarded
        /// test would otherwise read the developer's live routing history into
        /// its assertions and overwrite it on the way out. That is how
        /// `free::impls::tests::tool_routing_gate_demotes_prose_prone_upstream`
        /// came to fail: the real tally held 21 structured samples for groq, so
        /// the 3 prose samples it recorded never crossed the 60% demotion gate.
        ///
        /// Tests that want a specific home still set `CLAWDE_HOME` (the
        /// `TestHome` guards), which takes precedence here too.
        pub fn state_dir() -> PathBuf {
            Self::test_scratch_home().unwrap_or_else(Self::config_dir)
        }

        /// Clawde's home when it has been redirected away from the real user
        /// directory, or `None` in a normal production process.
        ///
        /// This folds the two redirects into one place — an explicit
        /// `CLAWDE_HOME` and the cargo-test scratch home — so every consumer
        /// that must not read the developer's live data detects them
        /// identically, rather than re-deriving the precedence. Returns
        /// `None` when the real user home is the effective home.
        pub(crate) fn redirected_home() -> Option<PathBuf> {
            if let Some(explicit) = std::env::var_os("CLAWDE_HOME") {
                if !explicit.is_empty() {
                    return Some(PathBuf::from(explicit));
                }
            }
            Self::test_scratch_home()
        }

        /// Load settings from disk, returning defaults when the file is missing.
        ///
        /// A corrupt file is never silently swallowed: the failure is logged,
        /// recorded in [`Self::load_error`], and the file flagged for backup
        /// before the next overwrite (same pattern as `AuthStore::load`).
        pub async fn load() -> anyhow::Result<Self> {
            let path = Self::global_settings_path();
            if !path.exists() {
                return Ok(Self::default());
            }
            match tokio::fs::read_to_string(&path).await {
                Ok(content) => Ok(Self::from_parsed(&path, &content)),
                // Unreadable (e.g. permissions) is not silent: same as a parse
                // failure, record it so the startup dialog / /keys doctor can
                // explain instead of running with invisible settings.
                Err(e) => {
                    tracing::warn!("failed to read settings store at {}: {}", path.display(), e);
                    Ok(Self {
                        load_error: Some(format!("failed to read {}: {}", path.display(), e)),
                        ..Self::default()
                    })
                }
            }
        }

        /// Persist settings to disk.
        ///
        /// Backs up a file that failed to parse on load before the first
        /// overwrite, and writes atomically (tmp + rename) so a crash mid-
        /// write can never corrupt settings.json in the first place.
        pub async fn save(&self) -> anyhow::Result<()> {
            let path = Self::global_settings_path();
            if !Self::backup_corrupt_if_needed(&path, self.file_corrupt) {
                return Ok(());
            }
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let content = serde_json::to_string_pretty(self)?;
            let tmp = path.with_file_name(format!(
                ".settings.json.clawde-tmp-{}-{}",
                std::process::id(),
                SETTINGS_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            tokio::fs::write(&tmp, content).await?;
            tokio::fs::rename(&tmp, &path).await?;
            Ok(())
        }

        /// Synchronous variant used by pre-session commands.
        pub fn load_sync() -> anyhow::Result<Self> {
            let path = Self::global_settings_path();
            if !path.exists() {
                return Ok(Self::default());
            }
            match std::fs::read_to_string(&path) {
                Ok(content) => Ok(Self::from_parsed(&path, &content)),
                // Unreadable (e.g. permissions) is not silent — record it so
                // the startup dialog / /keys doctor can explain it.
                Err(e) => {
                    tracing::warn!("failed to read settings store at {}: {}", path.display(), e);
                    Ok(Self {
                        load_error: Some(format!("failed to read {}: {}", path.display(), e)),
                        ..Self::default()
                    })
                }
            }
        }

        /// Synchronous variant used by pre-session commands.
        pub fn save_sync(&self) -> anyhow::Result<()> {
            let path = Self::global_settings_path();
            if !Self::backup_corrupt_if_needed(&path, self.file_corrupt) {
                return Ok(());
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let content = serde_json::to_string_pretty(self)?;
            let tmp = path.with_file_name(format!(
                ".settings.json.clawde-tmp-{}-{}",
                std::process::id(),
                SETTINGS_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::write(&tmp, content)?;
            std::fs::rename(&tmp, &path)?;
            Ok(())
        }

        /// Shared parse path for both load variants. On failure the file is
        /// flagged for backup (see [`Self::backup_corrupt_if_needed`]) and
        /// defaults are used, with the failure surfaced via [`Self::load_error`].
        fn from_parsed(path: &std::path::Path, content: &str) -> Self {
            // The documented format accepts JSONC comments (docs/configuration.md),
            // so strip them before the strict JSON parse just like the project
            // loaders do. Without this a commented file loaded as corrupt and the
            // next save replaced the user's settings with defaults.
            let stripped = strip_jsonc_comments(content);
            match serde_json::from_str::<Settings>(&stripped) {
                Ok(s) => s,
                Err(e) => {
                    let mut s = Self::default();
                    let msg = format!(
                        "settings store at {} is corrupt ({}); using defaults. The corrupt \
                         file is backed up before the next save; fix or remove it to restore \
                         your settings.",
                        path.display(),
                        e
                    );
                    tracing::warn!("{msg}");
                    s.load_error = Some(msg);
                    s.file_corrupt = true;
                    s
                }
            }
        }

        /// Before overwriting a file that failed to parse on load, preserve
        /// the original as `settings.json.corrupt-<timestamp>`. Returns
        /// `false` when the file was repaired on disk since load — the stale
        /// in-memory state must not clobber the repair.
        fn backup_corrupt_if_needed(path: &std::path::Path, file_corrupt: bool) -> bool {
            if !file_corrupt || !path.exists() {
                return true;
            }
            let still_corrupt = std::fs::read_to_string(path)
                .map(|s| serde_json::from_str::<Settings>(&strip_jsonc_comments(&s)).is_err())
                .unwrap_or(true);
            if still_corrupt {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let backup = path.with_file_name(format!("settings.json.corrupt-{stamp}"));
                if std::fs::rename(path, &backup).is_ok() {
                    tracing::warn!(
                        "backed up corrupt settings store to {} before overwriting",
                        backup.display()
                    );
                }
                true
            } else {
                tracing::warn!(
                    "settings store at {} was repaired on disk; discarding stale in-memory state",
                    path.display()
                );
                false
            }
        }

        /// Return the effective `Config`, merging top-level provider settings
        /// into the embedded `config` field.
        ///
        /// - `settings.provider` wins over `settings.config.provider` (if set).
        /// - `settings.providers` entries are merged into `config.provider_configs`,
        ///   with the embedded config values taking precedence for keys already present.
        pub fn effective_config(&self) -> Config {
            let mut config = self.config.clone();
            // Top-level `provider` key overrides config.provider when set.
            if self.provider.is_some() && config.provider.is_none() {
                config.provider = self.provider.clone();
            }
            // Merge top-level `providers` into the embedded provider map.
            // Nested config values win, but fields/options that were not set
            // there still inherit from the documented top-level location. This
            // matters for Ollama: the TUI writes options under `config`, while
            // many users keep `api_base` under top-level `providers`.
            for (id, top_level) in &self.providers {
                let Some(nested) = config.provider_configs.get_mut(id) else {
                    config
                        .provider_configs
                        .insert(id.clone(), top_level.clone());
                    continue;
                };
                if nested.api_key.is_none() {
                    nested.api_key = top_level.api_key.clone();
                }
                if nested.api_base.is_none() {
                    nested.api_base = top_level.api_base.clone();
                }
                if nested.models_whitelist.is_empty() {
                    nested.models_whitelist = top_level.models_whitelist.clone();
                }
                if nested.models_blacklist.is_empty() {
                    nested.models_blacklist = top_level.models_blacklist.clone();
                }
                if nested.request_timeout_secs.is_none() {
                    nested.request_timeout_secs = top_level.request_timeout_secs;
                }
                for (key, value) in &top_level.options {
                    nested
                        .options
                        .entry(key.clone())
                        .or_insert_with(|| value.clone());
                }
            }
            // Merge top-level `modelOverrides` into config.model_overrides
            // (nested `config` block wins for keys present in both).
            for (id, ov) in &self.model_overrides {
                config
                    .model_overrides
                    .entry(id.clone())
                    .or_insert_with(|| ov.clone());
            }
            // Copy top-level formatters and commands into config.
            for (k, v) in &self.formatter {
                config
                    .formatter
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
            for (k, v) in &self.commands {
                config
                    .commands
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
            // Copy top-level agent definitions into config.
            for (k, v) in &self.agents {
                config.agents.entry(k.clone()).or_insert_with(|| v.clone());
            }
            // Copy skills config into effective config (paths and urls merged).
            for p in &self.skills.paths {
                if !config.skills.paths.contains(p) {
                    config.skills.paths.push(p.clone());
                }
            }
            for u in &self.skills.urls {
                if !config.skills.urls.contains(u) {
                    config.skills.urls.push(u.clone());
                }
            }
            // Top-level autoCompact: the Settings field defaults to true (via serde),
            // whereas Config::auto_compact defaults to false.  Merge so that
            // `"autoCompact": true` in settings.json actually enables auto-compact.
            config.auto_compact = self.auto_compact || config.auto_compact;

            // Copy file autocomplete and injection settings from the top-level Settings
            // fields, but only when they were explicitly set (differ from their defaults).
            // If they're at defaults, the nested "config" section value (already in `config`
            // via the clone above) takes precedence.
            if self.file_autocomplete_limit != default_file_autocomplete_limit() {
                config.file_autocomplete_limit = self.file_autocomplete_limit;
            }
            if self.file_autocomplete_show_hidden_files {
                config.file_autocomplete_show_hidden_files = true;
            }
            if self.file_injection_enabled != default_true() {
                config.file_injection_enabled = self.file_injection_enabled;
            }
            if self.file_injection_max_size != default_file_injection_max_size() {
                config.file_injection_max_size = self.file_injection_max_size;
            }
            config
        }

        /// Persist the session network policy to settings.
        ///
        /// `config.networkMode` is canonical and no longer stored under the
        /// Ollama provider. Legacy `mode` keys under `providers.ollama.options`
        /// and `config.provider_configs.ollama.options` are removed so a stale
        /// value cannot disagree with the user's choice.
        pub fn set_network_mode(&mut self, mode: NetworkMode) {
            self.config.set_network_mode(mode);
            if let Some(provider) = self.providers.get_mut("ollama") {
                provider.options.remove("mode");
            }
        }

        /// Load settings from all config levels and merge them.
        /// Priority: project > global.
        pub async fn load_hierarchical(cwd: &std::path::Path) -> Self {
            // 1. Load global settings.
            let mut merged = Self::load().await.unwrap_or_default();
            // 2. Find and merge project settings (project wins).
            if let Some(project_settings) = Self::find_project_settings(cwd).await {
                merged = Self::merge(merged, project_settings);
            }
            merged
        }

        /// The nearest ancestor `.clawde/settings.json(c)` above `cwd` — the
        /// project-level settings file, if the project has one.
        ///
        /// Never returns the user-level settings file. The walk starts at `cwd`
        /// and climbs to the filesystem root, so from any path under `$HOME` it
        /// arrives at the home directory itself — and `~/.clawde` holds the
        /// *user-level* settings, not a project's. Excluding it by equality
        /// with [`Self::global_settings_path`] is not enough: once the home is
        /// redirected (`$CLAWDE_HOME`, or the cargo-test scratch home) the
        /// effective global path points elsewhere, and the real
        /// `~/.clawde/settings.json` — the developer's model, keys, hooks —
        /// would load as a project layer that *outranks* the configured global
        /// settings. So the exclusion is by identity
        /// ([`Self::user_config_dir`]).
        ///
        /// `None` means no project file exists above `cwd`. The nearest
        /// candidate that exists wins: a file that exists but does not parse is
        /// the caller's to reject, and no deeper file shadows it.
        pub fn project_settings_path(cwd: &std::path::Path) -> Option<PathBuf> {
            let global_path = Self::global_settings_path();
            let user_level = Self::user_config_dir();
            let mut dir = cwd;
            loop {
                let clawde = dir.join(crate::constants::CONFIG_DIR_NAME);
                // Try .json first, then .jsonc.
                for name in ["settings.json", "settings.jsonc"] {
                    let candidate = clawde.join(name);
                    if candidate.exists()
                        && candidate != global_path
                        && candidate != user_level.join(name)
                    {
                        return Some(candidate);
                    }
                }
                dir = dir.parent()?;
            }
        }

        /// SECURITY: tag every server a repository declares as project-origin
        /// so it is gated behind explicit approval before launching. `origin`
        /// is `#[serde(skip)]`, so a settings file can never set it itself —
        /// the loader always assigns it.
        fn tag_project_mcp_origins(settings: &mut Self) {
            for server in &mut settings.config.mcp_servers {
                server.origin = McpServerOrigin::Project;
            }
            for ps in settings.projects.values_mut() {
                for server in &mut ps.mcp_servers {
                    server.origin = McpServerOrigin::Project;
                }
            }
        }

        /// Walk up from `cwd` looking for `.clawde/settings.json` or
        /// `.clawde/settings.jsonc`.
        async fn find_project_settings(cwd: &std::path::Path) -> Option<Self> {
            let path = Self::project_settings_path(cwd)?;
            let content = tokio::fs::read_to_string(&path).await.ok()?;
            let stripped = strip_jsonc_comments(&content);
            let mut s = serde_json::from_str::<Self>(&stripped).ok()?;
            Self::tag_project_mcp_origins(&mut s);
            Some(s)
        }

        /// Load project-level settings for `cwd` (synchronous twin of
        /// [`Self::find_project_settings`]). Returns `None` when no project file
        /// exists or the nearest candidate fails to parse.
        ///
        /// Used by the TUI settings screen to tag per-entry origin (global vs
        /// project) so the user can see *where* an effective value comes from.
        pub fn load_project_settings_sync(cwd: &std::path::Path) -> Option<Self> {
            let path = Self::project_settings_path(cwd)?;
            let content = std::fs::read_to_string(&path).ok()?;
            let stripped = strip_jsonc_comments(&content);
            let mut s = serde_json::from_str::<Self>(&stripped).ok()?;
            Self::tag_project_mcp_origins(&mut s);
            Some(s)
        }

        /// Effective settings for `cwd` — global merged with project, project
        /// winning — computed synchronously. Synchronous twin of
        /// [`Self::load_hierarchical`] for TUI paths that cannot await
        /// (the settings screen, which needs the merged view to display honest
        /// per-entry values and origin tags).
        pub fn load_effective_sync(cwd: &std::path::Path) -> Self {
            let mut merged = Self::load_sync().unwrap_or_default();
            if let Some(project_settings) = Self::load_project_settings_sync(cwd) {
                merged = Self::merge(merged, project_settings);
            }
            merged
        }

        /// Merge two settings with `override_settings` taking priority.
        /// Simple strategy: override wins for all scalar fields; Vecs are
        /// concatenated (deduped); HashMaps are merged (override wins on collision).
        fn merge(base: Self, over: Self) -> Self {
            // Helper to merge two HashMaps (over wins on key collision).
            fn merge_map<K: std::hash::Hash + Eq + Clone, V: Clone>(
                mut base: HashMap<K, V>,
                over: HashMap<K, V>,
            ) -> HashMap<K, V> {
                for (k, v) in over {
                    base.insert(k, v);
                }
                base
            }
            // Merge the embedded Config structs.
            let merged_config = Config {
                api_key: over.config.api_key.or(base.config.api_key),
                model: over.config.model.or(base.config.model),
                max_tokens: over.config.max_tokens.or(base.config.max_tokens),
                default_effort: over.config.default_effort.or(base.config.default_effort),
                permission_mode: over.config.permission_mode,
                network_mode: over.config.network_mode.or(base.config.network_mode),
                mode: over.config.mode.or(base.config.mode),
                theme: over.config.theme,
                output_style: over.config.output_style.or(base.config.output_style),
                vault_url: over.config.vault_url.or(base.config.vault_url),
                free_task_sort: over.config.free_task_sort.or(base.config.free_task_sort),
                auto_compact: over.config.auto_compact || base.config.auto_compact,
                import_external_sessions_on_start: over.config.import_external_sessions_on_start
                    || base.config.import_external_sessions_on_start,
                external_import_sources: over
                    .config
                    .external_import_sources
                    .or(base.config.external_import_sources),
                compact_threshold: if over.config.compact_threshold != 0.0 {
                    over.config.compact_threshold
                } else {
                    base.config.compact_threshold
                },
                verbose: over.config.verbose || base.config.verbose,
                output_format: over.config.output_format,
                mcp_servers: {
                    let mut v = base.config.mcp_servers;
                    v.extend(over.config.mcp_servers);
                    v
                },
                lsp_servers: {
                    let mut v = base.config.lsp_servers;
                    v.extend(over.config.lsp_servers);
                    v
                },
                allowed_tools: {
                    let mut v = base.config.allowed_tools;
                    v.extend(over.config.allowed_tools);
                    v.dedup();
                    v
                },
                disallowed_tools: {
                    let mut v = base.config.disallowed_tools;
                    v.extend(over.config.disallowed_tools);
                    v.dedup();
                    v
                },
                defer_advanced_tools: over
                    .config
                    .defer_advanced_tools
                    .or(base.config.defer_advanced_tools),
                env: merge_map(base.config.env, over.config.env),
                enable_all_mcp_servers: over.config.enable_all_mcp_servers
                    || base.config.enable_all_mcp_servers,
                custom_system_prompt: over
                    .config
                    .custom_system_prompt
                    .or(base.config.custom_system_prompt),
                append_system_prompt: over
                    .config
                    .append_system_prompt
                    .or(base.config.append_system_prompt),
                disable_claude_mds: over.config.disable_claude_mds
                    || base.config.disable_claude_mds,
                project_dir: over.config.project_dir.or(base.config.project_dir),
                workspace_paths: {
                    let mut v = base.config.workspace_paths;
                    v.extend(over.config.workspace_paths);
                    v
                },
                additional_dirs: {
                    let mut v = base.config.additional_dirs;
                    v.extend(over.config.additional_dirs);
                    v
                },
                hooks: merge_map(base.config.hooks, over.config.hooks),
                provider: over.config.provider.or(base.config.provider),
                provider_configs: merge_map(
                    base.config.provider_configs,
                    over.config.provider_configs,
                ),
                model_overrides: merge_map(
                    base.config.model_overrides,
                    over.config.model_overrides,
                ),
                formatter: merge_map(base.config.formatter, over.config.formatter),
                commands: merge_map(base.config.commands, over.config.commands),
                agents: merge_map(base.config.agents, over.config.agents),
                skills: {
                    let mut paths = base.config.skills.paths;
                    for p in over.config.skills.paths {
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                    let mut urls = base.config.skills.urls;
                    for u in over.config.skills.urls {
                        if !urls.contains(&u) {
                            urls.push(u);
                        }
                    }
                    SkillsConfig { paths, urls }
                },
                managed_agents: over.config.managed_agents.or(base.config.managed_agents),
                auto_commits: over.config.auto_commits.or(base.config.auto_commits),
                mouse_capture: over.config.mouse_capture.or(base.config.mouse_capture),
                cursor_blink_enabled: over.config.cursor_blink_enabled
                    || base.config.cursor_blink_enabled,
                file_autocomplete_limit: if over.config.file_autocomplete_limit != 0 {
                    over.config.file_autocomplete_limit
                } else {
                    base.config.file_autocomplete_limit
                },
                file_autocomplete_show_hidden_files: over
                    .config
                    .file_autocomplete_show_hidden_files
                    || base.config.file_autocomplete_show_hidden_files,
                file_injection_enabled: over.config.file_injection_enabled
                    || base.config.file_injection_enabled,
                file_injection_max_size: if over.config.file_injection_max_size != 0 {
                    over.config.file_injection_max_size
                } else {
                    base.config.file_injection_max_size
                },
                request_timeout_secs: over
                    .config
                    .request_timeout_secs
                    .or(base.config.request_timeout_secs),
                // Override wins for this scalar struct (project settings take
                // precedence over global).
                verify: over.config.verify,
                semantic_verify: over.config.semantic_verify.or(base.config.semantic_verify),
                spec_mode: over.config.spec_mode || base.config.spec_mode,
                disk_clean_threshold: over
                    .config
                    .disk_clean_threshold
                    .or(base.config.disk_clean_threshold),
                memory: MemoryConfig {
                    max_tokens: over
                        .config
                        .memory
                        .max_tokens
                        .or(base.config.memory.max_tokens),
                    enabled: over.config.memory.enabled.or(base.config.memory.enabled),
                    auto_dream_min_hours: over
                        .config
                        .memory
                        .auto_dream_min_hours
                        .or(base.config.memory.auto_dream_min_hours),
                    auto_dream_min_importance_kb: over
                        .config
                        .memory
                        .auto_dream_min_importance_kb
                        .or(base.config.memory.auto_dream_min_importance_kb),
                },
            };
            Self {
                config: merged_config,
                // Runtime state comes from the base (global) load; a merged
                // project settings object must not hide a corrupt-store flag.
                load_error: base.load_error.clone(),
                file_corrupt: base.file_corrupt,
                version: over.version.or(base.version),
                projects: merge_map(base.projects, over.projects),
                remote_control_at_startup: over.remote_control_at_startup
                    || base.remote_control_at_startup,
                // SECURITY: only the user's global settings may grant blanket
                // trust to project MCP servers. A project's own settings file
                // (`over`) must NOT be able to flip this on — otherwise a
                // malicious repo could set `trustProjectMcpServers: true` to
                // bypass the approval gate entirely.
                trust_project_mcp_servers: base.trust_project_mcp_servers,
                // SECURITY: same reasoning — these silence approval prompts,
                // so only the user's global settings may set them. A project
                // settings file must not be able to pre-accept bypass mode or
                // pre-approve bash command prefixes.
                skip_dangerous_mode_permission_prompt: base.skip_dangerous_mode_permission_prompt,
                allowed_bash_prefixes: base.allowed_bash_prefixes,
                permission_rules: {
                    let mut v = base.permission_rules;
                    v.extend(over.permission_rules);
                    v
                },
                enabled_plugins: {
                    let mut s = base.enabled_plugins;
                    s.extend(over.enabled_plugins);
                    s
                },
                disabled_plugins: {
                    let mut s = base.disabled_plugins;
                    s.extend(over.disabled_plugins);
                    s
                },
                has_completed_onboarding: over.has_completed_onboarding
                    || base.has_completed_onboarding,
                last_seen_version: over.last_seen_version.or(base.last_seen_version),
                provider: over.provider.or(base.provider),
                providers: merge_map(base.providers, over.providers),
                model_overrides: merge_map(base.model_overrides, over.model_overrides),
                commands: merge_map(base.commands, over.commands),
                formatter: merge_map(base.formatter, over.formatter),
                agents: merge_map(base.agents, over.agents),
                skills: {
                    let mut paths = base.skills.paths;
                    for p in over.skills.paths {
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                    let mut urls = base.skills.urls;
                    for u in over.skills.urls {
                        if !urls.contains(&u) {
                            urls.push(u);
                        }
                    }
                    SkillsConfig { paths, urls }
                },
                managed_agents: over.managed_agents.or(base.managed_agents),
                auto_copy_on_highlight: over.auto_copy_on_highlight || base.auto_copy_on_highlight,
                notifications: over.notifications || base.notifications,
                show_turn_duration: over.show_turn_duration || base.show_turn_duration,
                reduce_motion: over.reduce_motion || base.reduce_motion,
                terminal_progress_bar: over.terminal_progress_bar || base.terminal_progress_bar,
                show_cwd: over.show_cwd || base.show_cwd,
                show_git_branch: over.show_git_branch || base.show_git_branch,
                auto_compact: over.auto_compact || base.auto_compact,
                file_autocomplete_limit: if over.file_autocomplete_limit != 0 {
                    over.file_autocomplete_limit
                } else {
                    base.file_autocomplete_limit
                },
                file_autocomplete_show_hidden_files: over.file_autocomplete_show_hidden_files
                    || base.file_autocomplete_show_hidden_files,
                file_injection_enabled: over.file_injection_enabled || base.file_injection_enabled,
                file_injection_max_size: if over.file_injection_max_size != 0 {
                    over.file_injection_max_size
                } else {
                    base.file_injection_max_size
                },
                preferred_search_backend: if over.preferred_search_backend != "auto" {
                    over.preferred_search_backend.clone()
                } else {
                    base.preferred_search_backend.clone()
                },
                searxng_urls: if over.searxng_urls.is_empty() {
                    base.searxng_urls
                } else {
                    over.searxng_urls
                },
                acp_server: if over.acp_server.enabled {
                    over.acp_server.clone()
                } else {
                    base.acp_server.clone()
                },
                gateway: if over.gateway.enabled {
                    over.gateway.clone()
                } else {
                    base.gateway.clone()
                },
            }
        }
    }

    /// Strip `//` line-comments and `/* */` block-comments from a JSON string
    /// (JSONC format), preserving newlines for error-message line numbers.
    pub fn strip_jsonc_comments(input: &str) -> String {
        let mut result = String::with_capacity(input.len());
        let mut chars = input.chars().peekable();
        let mut in_string = false;
        let mut escaped = false;

        while let Some(ch) = chars.next() {
            if in_string {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                result.push(ch);
                continue;
            }
            if ch == '"' {
                in_string = true;
                result.push(ch);
                continue;
            }
            if ch == '/' {
                match chars.peek() {
                    Some('/') => {
                        // Line comment — skip to end of line.
                        for c in chars.by_ref() {
                            if c == '\n' {
                                result.push('\n');
                                break;
                            }
                        }
                    }
                    Some('*') => {
                        // Block comment — skip until `*/`.
                        chars.next();
                        let mut prev = '\0';
                        for c in chars.by_ref() {
                            if prev == '*' && c == '/' {
                                break;
                            }
                            if c == '\n' {
                                result.push('\n');
                            }
                            prev = c;
                        }
                    }
                    _ => result.push(ch),
                }
                continue;
            }
            result.push(ch);
        }
        result
    }

    /// Replace `{env:VARNAME}` patterns in a string with environment variable
    /// values.  Missing variables are replaced with an empty string.
    pub fn substitute_env_vars(s: &str) -> String {
        let mut result = s.to_string();
        loop {
            match result.find("{env:") {
                None => break,
                Some(start) => match result[start..].find('}') {
                    None => break,
                    Some(rel_end) => {
                        let var_name = result[start + 5..start + rel_end].to_string();
                        let value = std::env::var(&var_name).unwrap_or_default();
                        result.replace_range(start..start + rel_end + 1, &value);
                    }
                },
            }
        }
        result
    }

    /// Serde default for [`Config::import_external_sessions_on_start`].
    /// External session/host-context import is on unless a settings file
    /// explicitly sets `importExternalSessionsOnStart: false`.
    pub fn external_sessions_default_on() -> bool {
        true
    }

    /// Default [`Config`] for [`Settings`] deserialization: the derived
    /// `Config::default()` with external session/host-context import enabled, so
    /// External session history is imported unless a settings file turns it off.
    pub fn default_config_with_external_import_on() -> Config {
        Config {
            import_external_sessions_on_start: true,
            ..Default::default()
        }
    }

    #[cfg(test)]
    mod request_timeout_tests {
        use super::*;

        #[test]
        fn defaults_to_600_when_unset() {
            let config = Config::default();
            assert_eq!(config.request_timeout_secs, None);
            assert_eq!(
                config.resolve_request_timeout_secs("openai"),
                DEFAULT_REQUEST_TIMEOUT_SECS
            );
            assert_eq!(DEFAULT_REQUEST_TIMEOUT_SECS, 600);
        }

        #[test]
        fn memory_autodream_settings_serde_roundtrip_with_camelcase_keys() {
            let config = Config {
                memory: MemoryConfig {
                    auto_dream_min_hours: Some(48.0),
                    auto_dream_min_importance_kb: Some(300.0),
                    ..Default::default()
                },
                ..Default::default()
            };
            let json = serde_json::to_string(&config).expect("serialise");
            assert!(
                json.contains("\"autoDreamMinHours\":48.0")
                    && json.contains("\"autoDreamMinImportanceKB\":300.0"),
                "expected camelCase keys in: {json}"
            );
            let parsed: Config = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(parsed.memory.auto_dream_min_hours, Some(48.0));
            assert_eq!(parsed.memory.auto_dream_min_importance_kb, Some(300.0));
        }

        #[test]
        fn global_request_timeout_serde_roundtrips_with_camelcase_key() {
            let config = Config {
                request_timeout_secs: Some(1800),
                ..Default::default()
            };
            // Serialises with the documented camelCase key.
            let json = serde_json::to_string(&config).expect("serialise");
            assert!(
                json.contains("\"requestTimeoutSecs\":1800"),
                "expected camelCase key in: {json}"
            );
            // Round-trips back and threads through the resolver.
            let parsed: Config = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(parsed.request_timeout_secs, Some(1800));
            assert_eq!(parsed.resolve_request_timeout_secs("ollama"), 1800);
        }

        #[test]
        fn snake_case_alias_also_parses() {
            // Patch a fully-serialised config to use the snake_case alias and
            // confirm it still deserialises (back-compat with snake_case keys).
            let mut value = serde_json::to_value(Config::default()).expect("to_value");
            let obj = value.as_object_mut().unwrap();
            obj.remove("requestTimeoutSecs");
            obj.insert("request_timeout_secs".to_string(), serde_json::json!(900));
            let parsed: Config = serde_json::from_value(value).expect("alias should parse");
            assert_eq!(parsed.request_timeout_secs, Some(900));
        }

        #[test]
        fn per_provider_override_wins_over_global() {
            let mut config = Config {
                request_timeout_secs: Some(1200),
                ..Default::default()
            };
            let provider = ProviderConfig {
                request_timeout_secs: Some(3600),
                ..Default::default()
            };
            config
                .provider_configs
                .insert("ollama".to_string(), provider);
            // Per-provider override applies to ollama.
            assert_eq!(config.resolve_request_timeout_secs("ollama"), 3600);
            // Other providers fall back to the global value.
            assert_eq!(config.resolve_request_timeout_secs("openai"), 1200);
        }

        #[test]
        fn effective_config_merges_top_level_provider_timeout() {
            let mut settings = Settings::default();
            settings.config.request_timeout_secs = Some(1200);
            let provider = ProviderConfig {
                request_timeout_secs: Some(3600),
                ..Default::default()
            };
            settings.providers.insert("ollama".to_string(), provider);
            let config = settings.effective_config();
            assert_eq!(config.resolve_request_timeout_secs("ollama"), 3600);
            assert_eq!(config.resolve_request_timeout_secs("openai"), 1200);
        }

        #[test]
        fn merge_disk_clean_threshold_project_overrides_global() {
            // Default global vs. an explicit project threshold: project wins.
            let base = Settings::default();
            let mut over = Settings::default();
            over.config.disk_clean_threshold = Some(120);
            let merged = Settings::merge(base, over);
            assert_eq!(merged.config.disk_clean_threshold, Some(120));
        }

        #[test]
        fn merge_disk_clean_threshold_zero_disables() {
            // An explicit project `Some(0)` must disable hygiene even when the
            // global left the knob unset.
            let base = Settings::default();
            let mut over = Settings::default();
            over.config.disk_clean_threshold = Some(0);
            let merged = Settings::merge(base, over);
            assert_eq!(merged.config.disk_clean_threshold, Some(0));
        }

        #[test]
        fn merge_disk_clean_threshold_inherits_global_when_project_unspecified() {
            // Global tuned to 90, project left unset: global value wins.
            let mut base = Settings::default();
            base.config.disk_clean_threshold = Some(90);
            let over = Settings::default();
            let merged = Settings::merge(base, over);
            assert_eq!(merged.config.disk_clean_threshold, Some(90));
        }

        #[test]
        fn searxng_urls_parse_array_snake_case_alias_and_single_url() {
            let array: Settings = serde_json::from_str(
                r#"{"searxngUrls":["http://one.example:8765","https://two.example/searx/"]}"#,
            )
            .expect("camelCase array");
            assert_eq!(
                array.searxng_urls,
                vec!["http://one.example:8765", "https://two.example/searx/"]
            );

            let snake: Settings =
                serde_json::from_str(r#"{"searxng_urls":["http://snake.example:8765"]}"#)
                    .expect("snake_case alias");
            assert_eq!(snake.searxng_urls, vec!["http://snake.example:8765"]);

            let single: Settings =
                serde_json::from_str(r#"{"searxngUrl":"http://single.example:8765/"}"#)
                    .expect("single URL string");
            assert_eq!(single.searxng_urls, vec!["http://single.example:8765/"]);

            let missing: Settings = serde_json::from_str("{}").expect("missing defaults empty");
            assert!(missing.searxng_urls.is_empty());
            let null: Settings =
                serde_json::from_str(r#"{"searxngUrls":null}"#).expect("null defaults empty");
            assert!(null.searxng_urls.is_empty());
        }

        #[test]
        fn merge_searxng_urls_project_nonempty_overrides_and_empty_inherits() {
            let base = Settings {
                searxng_urls: vec!["http://global.example:8765".to_string()],
                ..Default::default()
            };

            let project = Settings {
                preferred_search_backend: "auto".to_string(),
                ..Default::default()
            };
            let inherited = Settings::merge(base.clone(), project);
            assert_eq!(inherited.searxng_urls, base.searxng_urls);

            let project = Settings {
                searxng_urls: vec!["https://project.example/searx".to_string()],
                preferred_search_backend: "firecrawl".to_string(),
                ..Default::default()
            };
            let overridden = Settings::merge(base, project);
            assert_eq!(
                overridden.searxng_urls,
                vec!["https://project.example/searx".to_string()]
            );
            assert_eq!(overridden.preferred_search_backend, "firecrawl");
        }

        #[test]
        fn ollama_status_payload_parses_vram_fields() {
            let payload: OllamaPsResponse = serde_json::from_value(serde_json::json!({
                "models": [{
                    "name": "qwen2.5-coder:7b",
                    "size": 4_700_000_000u64,
                    "size_vram": 4_200_000_000u64,
                    "expires_at": "2026-08-18T12:00:00Z",
                    "context_length": 12288
                }]
            }))
            .expect("valid Ollama /api/ps payload");
            assert_eq!(payload.models.len(), 1);
            assert_eq!(payload.models[0].name, "qwen2.5-coder:7b");
            assert_eq!(payload.models[0].size_vram, Some(4_200_000_000));
            assert_eq!(payload.models[0].context_length, Some(12_288));
        }

        #[test]
        fn effective_config_merges_ollama_top_level_fields_into_nested_options() {
            let mut settings = Settings::default();
            settings
                .providers
                .entry("ollama".to_string())
                .or_default()
                .api_base = Some("http://gpu-host.example:11434".to_string());
            settings
                .providers
                .get_mut("ollama")
                .expect("provider inserted")
                .options
                .insert("num_ctx".to_string(), serde_json::json!(16_384));
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("keep_alive".to_string(), serde_json::json!(0));

            let config = settings.effective_config();
            let ollama = config
                .provider_configs
                .get("ollama")
                .expect("ollama config must exist");
            assert_eq!(
                ollama.api_base.as_deref(),
                Some("http://gpu-host.example:11434")
            );
            assert_eq!(
                ollama
                    .options
                    .get("num_ctx")
                    .and_then(|value| value.as_u64()),
                Some(16_384)
            );
            // The nested setting wins when both locations provide the same key.
            assert_eq!(
                ollama
                    .options
                    .get("keep_alive")
                    .and_then(|value| value.as_i64()),
                Some(0)
            );
        }

        #[test]
        fn set_network_mode_persists_to_config_and_clears_legacy_keys() {
            let mut settings = Settings::default();
            // Stale legacy Ollama-scoped mode keys must not survive a write:
            // they would win the effective-config fallback and silently revert
            // the user's choice after restart.
            settings
                .providers
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("mode".to_string(), serde_json::json!("isolated"));
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("mode".to_string(), serde_json::json!("isolated"));

            settings.set_network_mode(NetworkMode::Private);

            assert_eq!(settings.config.network_mode, Some(NetworkMode::Private));
            assert!(settings
                .providers
                .get("ollama")
                .and_then(|c| c.options.get("mode"))
                .is_none());
            assert!(settings
                .config
                .provider_configs
                .get("ollama")
                .and_then(|c| c.options.get("mode"))
                .is_none());
            assert_eq!(
                settings.effective_config().resolve_network_mode(),
                NetworkMode::Private
            );
        }

        #[test]
        fn legacy_network_modes_map_to_offline_and_public() {
            let mut settings = Settings::default();
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("mode".to_string(), serde_json::json!("isolated"));
            assert_eq!(
                settings.effective_config().resolve_network_mode(),
                NetworkMode::Offline
            );

            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("mode".to_string(), serde_json::json!("online"));
            assert_eq!(
                settings.effective_config().resolve_network_mode(),
                NetworkMode::Public
            );
        }

        #[test]
        fn legacy_top_level_mode_still_resolves_via_effective_config() {
            // Hand-written legacy settings keep working: effective_config
            // folds the top-level `mode` into the nested map when the nested
            // key is absent.
            let mut settings = Settings::default();
            settings
                .providers
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("mode".to_string(), serde_json::json!("isolated"));

            assert_eq!(
                settings.effective_config().resolve_network_mode(),
                NetworkMode::Offline
            );
        }

        #[test]
        fn network_mode_tool_policy_allows_only_websearch_in_private() {
            let mut config = Config {
                network_mode: Some(NetworkMode::Private),
                ..Default::default()
            };
            assert!(!crate::network_mode_blocks_tool(
                &config,
                "WebSearch",
                true,
                false
            ));
            assert!(crate::network_mode_blocks_tool(
                &config, "WebFetch", true, false
            ));
            assert!(crate::network_mode_blocks_tool(
                &config, "Bash", true, false
            ));
            assert!(crate::network_mode_blocks_tool(
                &config,
                "searxng_web_url_read",
                true,
                false
            ));
            let mut opted_in = config.clone();
            opted_in.mcp_servers.push(McpServerConfig {
                name: "searxng".to_string(),
                command: None,
                args: vec![],
                env: std::collections::HashMap::new(),
                url: Some("http://192.168.1.55:3008/mcp".to_string()),
                server_type: "http".to_string(),
                origin: McpServerOrigin::User,
                tools: vec![],
                read_only_tools: vec![],
                allow_in_private: true,
            });
            assert!(!crate::network_mode_blocks_tool(
                &opted_in,
                "searxng_web_url_read",
                true,
                false
            ));
            assert!(crate::network_mode_blocks_tool(
                &opted_in,
                "other_web_url_read",
                true,
                false
            ));
            config = opted_in;
            config.network_mode = Some(NetworkMode::Offline);
            assert!(crate::network_mode_blocks_tool(
                &config,
                "WebSearch",
                true,
                false
            ));
            assert!(!crate::network_mode_blocks_tool(
                &config, "RunTests", true, true
            ));
            config.network_mode = Some(NetworkMode::Public);
            assert!(!crate::network_mode_blocks_tool(
                &config, "WebFetch", true, false
            ));
        }

        #[test]
        fn mcp_server_allow_in_private_accepts_camel_and_short_alias() {
            let camel: McpServerConfig =
                serde_json::from_str(r#"{"name":"s","allowInPrivate":true}"#).unwrap();
            assert!(camel.allow_in_private);
            let short: McpServerConfig =
                serde_json::from_str(r#"{"name":"s","private":true}"#).unwrap();
            assert!(short.allow_in_private);
            let defaulted: McpServerConfig = serde_json::from_str(r#"{"name":"s"}"#).unwrap();
            assert!(!defaulted.allow_in_private);
        }

        /// A config whose active provider is Ollama, with the given knobs in
        /// the nested provider entry.
        fn config_with_ollama_knobs(knobs: &[(&str, serde_json::Value)]) -> Config {
            let mut config = Config {
                provider: Some("ollama".to_string()),
                ..Default::default()
            };
            let entry = config
                .provider_configs
                .entry("ollama".to_string())
                .or_default();
            for (key, value) in knobs {
                entry.options.insert((*key).to_string(), value.clone());
            }
            config
        }

        #[test]
        fn parse_vram_probe_output_reads_used_and_total_mib() {
            const MIB: u64 = 1024 * 1024;
            // The documented contract: `used,total` in MiB, exactly what
            // `nvidia-smi --format=csv,noheader,nounits` prints.
            assert_eq!(
                parse_vram_probe_output("10500, 8192\n"),
                Some((10500 * MIB, 8192 * MIB))
            );
            // Whitespace separator and a Windows CRLF line ending.
            assert_eq!(
                parse_vram_probe_output("10500 8192\r\n"),
                Some((10500 * MIB, 8192 * MIB))
            );
            // One line per GPU — summed into a single aggregate figure.
            assert_eq!(
                parse_vram_probe_output("1000, 8192\n2000, 8192\n"),
                Some((3000 * MIB, 16384 * MIB))
            );
            // Anything else yields nothing rather than a bogus pair: empty
            // output, an nvidia-smi header, a bare number, N/A fields.
            assert_eq!(parse_vram_probe_output(""), None);
            assert_eq!(parse_vram_probe_output("used, total\n"), None);
            assert_eq!(parse_vram_probe_output("512\n"), None);
            assert_eq!(parse_vram_probe_output("N/A, N/A\n"), None);
            // A zero total is not a denominator.
            assert_eq!(parse_vram_probe_output("1024, 0\n"), None);
        }

        #[test]
        fn vram_knobs_reject_blank_and_non_positive_values() {
            let mut config = config_with_ollama_knobs(&[
                ("vram_probe_cmd", serde_json::json!("   ")),
                ("vram_total_mb", serde_json::json!(0)),
            ]);
            assert_eq!(config.ollama_vram_probe_cmd(), None);
            assert_eq!(config.ollama_vram_total_mb(), None);

            let entry = config
                .provider_configs
                .get_mut("ollama")
                .expect("ollama entry");
            entry.options.insert(
                "vram_probe_cmd".to_string(),
                serde_json::json!("  ssh gpu-box nvidia-smi  "),
            );
            entry
                .options
                .insert("vram_total_mb".to_string(), serde_json::json!(8192));
            assert_eq!(
                config.ollama_vram_probe_cmd().as_deref(),
                Some("ssh gpu-box nvidia-smi")
            );
            assert_eq!(config.ollama_vram_total_mb(), Some(8192));
        }

        #[test]
        fn declared_capacity_supplies_the_vram_denominator() {
            const MIB: u64 = 1024 * 1024;
            let config = config_with_ollama_knobs(&[("vram_total_mb", serde_json::json!(8192))]);

            let status = ollama_vram_status_for(
                &config,
                Some(6_400_000_000),
                &OllamaVramProbe::NotConfigured,
            );
            let sample = status.sample.expect("declared capacity is a denominator");
            assert_eq!(sample.total_bytes, 8192 * MIB);
            assert_eq!(sample.used_bytes, Some(6_400_000_000));
            assert_eq!(status.probe, OllamaVramProbe::NotConfigured);
        }

        #[test]
        fn no_denominator_means_no_sample() {
            // Ollama reports no card total, so with neither a probe nor a
            // declared capacity the pill must stay hidden rather than imply a
            // denominator.
            let config = config_with_ollama_knobs(&[]);
            assert!(
                ollama_vram_status_for(&config, Some(4_000_000_000), &OllamaVramProbe::Failed)
                    .sample
                    .is_none()
            );
        }

        #[test]
        fn unreachable_host_leaves_the_numerator_unknown() {
            const MIB: u64 = 1024 * 1024;
            // A declared capacity with no probe: the numerator is Ollama's own
            // accounting, and `None` means `/api/ps` never answered. Rendering
            // that as `0` would claim the card is empty.
            let config = config_with_ollama_knobs(&[("vram_total_mb", serde_json::json!(8192))]);

            let sample = ollama_vram_status_for(&config, None, &OllamaVramProbe::NotConfigured)
                .sample
                .expect("the denominator is still known");
            assert_eq!(sample.total_bytes, 8192 * MIB);
            assert_eq!(sample.used_bytes, None);

            // A reachable host with nothing loaded is a real zero, and is
            // distinguishable from the unknown above.
            let idle = ollama_vram_status_for(&config, Some(0), &OllamaVramProbe::NotConfigured)
                .sample
                .expect("denominator");
            assert_eq!(idle.used_bytes, Some(0));
        }

        #[tokio::test]
        async fn probe_is_not_run_outside_an_ollama_session() {
            let mut config = config_with_ollama_knobs(&[(
                "vram_probe_cmd",
                serde_json::json!("echo 10500, 8192"),
            )]);
            config.provider = Some("anthropic".to_string());
            // The runner returns before spawning anything, and the assembler
            // reports nothing at all.
            assert_eq!(
                ollama_vram_probe_for(&config).await,
                OllamaVramProbe::NotConfigured
            );
            assert_eq!(
                ollama_vram_status_for(&config, Some(0), &OllamaVramProbe::NotConfigured),
                OllamaVramStatus::default()
            );
        }

        #[tokio::test]
        async fn probe_reports_nothing_when_no_command_is_configured() {
            let config = config_with_ollama_knobs(&[("vram_total_mb", serde_json::json!(8192))]);
            assert_eq!(
                ollama_vram_probe_for(&config).await,
                OllamaVramProbe::NotConfigured
            );
        }

        #[tokio::test]
        async fn probe_command_supplies_used_and_total() {
            const MIB: u64 = 1024 * 1024;
            // A working probe wins over the declared capacity, and its `used`
            // is whole-GPU usage — not Ollama's per-model accounting.
            let config = config_with_ollama_knobs(&[
                ("vram_probe_cmd", serde_json::json!("echo 10500, 8192")),
                ("vram_total_mb", serde_json::json!(4096)),
            ]);
            let probe = ollama_vram_probe_for(&config).await;
            assert_eq!(
                probe,
                OllamaVramProbe::Reported {
                    used_bytes: 10500 * MIB,
                    total_bytes: 8192 * MIB,
                }
            );
            let sample = ollama_vram_status_for(&config, Some(0), &probe)
                .sample
                .expect("probe supplies both numbers");
            assert_eq!(sample.used_bytes, Some(10500 * MIB));
            assert_eq!(sample.total_bytes, 8192 * MIB);
        }

        #[tokio::test]
        async fn failing_probe_falls_back_to_declared_capacity() {
            const MIB: u64 = 1024 * 1024;
            let config = config_with_ollama_knobs(&[
                ("vram_probe_cmd", serde_json::json!("exit 1")),
                ("vram_total_mb", serde_json::json!(8192)),
            ]);
            let probe = ollama_vram_probe_for(&config).await;
            assert_eq!(probe, OllamaVramProbe::Failed);

            // The failure is reported (so the screen can explain it) while the
            // declared capacity still answers the footer.
            let status = ollama_vram_status_for(&config, Some(4_000_000_000), &probe);
            assert_eq!(status.probe, OllamaVramProbe::Failed);
            let sample = status.sample.expect("declared capacity still answers");
            assert_eq!(sample.total_bytes, 8192 * MIB);
            assert_eq!(sample.used_bytes, Some(4_000_000_000));
        }

        #[test]
        fn probe_interval_defaults_and_clamps() {
            use std::time::Duration;
            // Unset: the slow default, never the footer's poll cadence.
            let config = config_with_ollama_knobs(&[]);
            assert_eq!(config.ollama_vram_probe_interval(), Duration::from_secs(30));

            // A deliberate value is honoured...
            let config =
                config_with_ollama_knobs(&[("vram_probe_interval_secs", serde_json::json!(120))]);
            assert_eq!(
                config.ollama_vram_probe_interval(),
                Duration::from_secs(120)
            );

            // ...but an accidental (or hostile) `1` cannot become a hot loop.
            let config =
                config_with_ollama_knobs(&[("vram_probe_interval_secs", serde_json::json!(1))]);
            assert_eq!(config.ollama_vram_probe_interval(), Duration::from_secs(5));
        }

        /// The read cap is what keeps an arbitrary user command from
        /// allocating without bound. Both halves are asserted: a truncated
        /// read yields exactly the capped prefix, and a command that never
        /// exits cannot hold the reader (the old unconditional `read_to_end`
        /// waited out the full 3s timeout here).
        #[cfg(unix)]
        #[tokio::test]
        async fn probe_read_is_capped_and_never_hangs() {
            const MIB: u64 = 1024 * 1024;
            // 2000 lines, well past the cap; the whole stream parses to 200_000
            // in the `used` column, so a truncated result proves the cap.
            //
            // `; exit 0` is load-bearing. Hitting the cap closes the read end,
            // which SIGPIPEs whichever pipeline member is still writing, so the
            // shell's status must not be taken from that pipeline. Without it
            // the test raced: normally `head` finished writing before the
            // close, but under load it lost that race, the pipeline reported
            // 141, and the probe correctly returned `None` — failing the
            // assertion ~15% of the time at six-way CPU oversubscription.
            let (used_mib, total_mib) = run_ollama_vram_probe("yes 100,200 | head -n 2000; exit 0")
                .await
                .expect("the capped prefix still parses");
            let line_bytes = "100,200\n".len() as u64;
            let capped_lines = VRAM_PROBE_MAX_BYTES / line_bytes;
            assert!(capped_lines < 2000, "the fixture must exceed the cap");
            assert_eq!(used_mib / MIB, capped_lines * 100);
            assert_eq!(total_mib / MIB, capped_lines * 200);

            // A command that never exits: the cap ends the read, the closed
            // pipe kills the child, and the non-zero status rejects the
            // garbage rather than reporting it.
            let started = std::time::Instant::now();
            assert_eq!(run_ollama_vram_probe("yes 100,200").await, None);
            // The bug this guards was an unconditional `read_to_end` that waited
            // out the *full* timeout; half of it still leaves a >100x margin
            // over the ~10 ms a healthy run needs, so a loaded machine cannot
            // trip the assertion while a real regression still does.
            assert!(
                started.elapsed() < VRAM_PROBE_TIMEOUT / 2,
                "a streaming probe must not hold the reader for the timeout. \
                 Elapsed: {:?}",
                started.elapsed()
            );
        }

        #[tokio::test]
        async fn ollama_unload_targets_only_named_loaded_model() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                for step in 0..3 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = vec![0_u8; 8192];
                    let size = stream.read(&mut request).await.unwrap();
                    let request = String::from_utf8_lossy(&request[..size]);
                    let body = match step {
                        0 => {
                            assert!(request.starts_with("GET /api/ps "));
                            serde_json::json!({
                                "models": [
                                    {"name": "qwen2.5-coder:7b"},
                                    {"name": "llama3:8b"}
                                ]
                            })
                            .to_string()
                        }
                        1 => {
                            assert!(request.starts_with("POST /api/generate "));
                            assert!(request.contains("\"model\":\"qwen2.5-coder:7b\""));
                            assert!(!request.contains("llama3:8b"));
                            "{}".to_string()
                        }
                        _ => {
                            assert!(request.starts_with("GET /api/ps "));
                            serde_json::json!({"models": [{"name": "llama3:8b"}]}).to_string()
                        }
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            });

            let client = reqwest::Client::new();
            // Transport is exercised directly at the loopback mock; host
            // validation is covered separately by the resolver tests because
            // the resolver rejects loopback unconditionally (remote-GPU-only).
            let unload_result = ollama_unload_models_at(
                &client,
                &format!("http://{address}"),
                Some("qwen2.5-coder:7b"),
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(
                server_result.is_ok(),
                "mock Ollama server timed out or failed: {:?}",
                server_result
            );
            assert!(
                server_result.unwrap().is_ok(),
                "mock Ollama server task failed"
            );
            assert_eq!(unload_result.unwrap(), 1);
        }

        #[tokio::test]
        async fn ollama_unload_reports_http_failures() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                for (status, body) in [
                    (
                        "200 OK",
                        serde_json::json!({"models": [{"name": "qwen2.5-coder:7b"}]}).to_string(),
                    ),
                    ("500 Internal Server Error", "backend failed".to_string()),
                ] {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = [0_u8; 8192];
                    let _ = stream.read(&mut request).await.unwrap();
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            });

            let client = reqwest::Client::new();
            let result = ollama_unload_models_at(
                &client,
                &format!("http://{address}"),
                Some("qwen2.5-coder:7b"),
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert!(result.unwrap_err().contains("HTTP 500"));
        }

        #[tokio::test]
        async fn ollama_unload_reports_not_loaded_for_missing_model() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                // Only one request: the initial /api/ps that lists a different
                // model. The unload path must see that the requested model is
                // absent and return "not currently loaded" without ever
                // sending a /api/generate.
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let _ = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request);
                assert!(request.starts_with("GET /api/ps "));
                let body = serde_json::json!({"models": [{"name": "llama3:8b"}]}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });

            let client = reqwest::Client::new();
            let result = ollama_unload_models_at(
                &client,
                &format!("http://{address}"),
                Some("qwen2.5-coder:7b"),
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert!(result.unwrap_err().contains("not currently loaded"));
        }

        #[tokio::test]
        async fn ollama_preload_sends_empty_generate_without_options() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let n = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_string();
                assert!(request.starts_with("POST /api/generate "));
                assert!(request.contains("\"model\":\"qwen2.5-coder:7b\""));
                assert!(request.contains("\"prompt\":\"\""));
                // No persisted options → no `options` object and no
                // keep_alive pin: the server default governs residency.
                assert!(!request.contains("keep_alive"));
                assert!(!request.contains("num_ctx"));
                let body = "{}".to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });

            let client = reqwest::Client::new();
            let result = ollama_preload_model_at(
                &client,
                &format!("http://{address}"),
                "qwen2.5-coder:7b",
                None,
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert!(result.is_ok());
        }

        #[tokio::test]
        async fn ollama_preload_forwards_num_ctx_and_keep_alive() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let n = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_string();
                assert!(request.starts_with("POST /api/generate "));
                // The runner-shaping option must match the first chat's
                // shape or Ollama re-creates the runner anyway.
                assert!(request.contains("\"options\":{\"num_ctx\":32768}"));
                // keep_alive rides top-level, canonicalized to seconds.
                assert!(request.contains("\"keep_alive\":1800"));
                let body = "{}".to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });

            let mut options = std::collections::HashMap::new();
            options.insert("num_ctx".to_string(), serde_json::json!(32768));
            // A hand-edited duration string must be canonicalized like the
            // chat transport canonicalizes it.
            options.insert("keep_alive".to_string(), serde_json::json!("30m"));
            let client = reqwest::Client::new();
            let result = ollama_preload_model_at(
                &client,
                &format!("http://{address}"),
                "qwen2.5-coder:7b",
                Some(&options),
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert!(result.is_ok());
        }

        #[tokio::test]
        async fn ollama_preload_canonicalizes_string_num_ctx_and_drops_unparseable() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let n = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_string();
                // Numeric-string num_ctx is accepted (hand-edited settings).
                assert!(request.contains("\"num_ctx\":4096"));
                // An unparseable keep_alive ("forever") is dropped rather
                // than sent raw — omit-unless-canonical, matching
                // `native_options_value` on the chat path.
                assert!(!request.contains("keep_alive"));
                let body = "{}".to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });

            let mut options = std::collections::HashMap::new();
            options.insert("num_ctx".to_string(), serde_json::json!("4096"));
            options.insert("keep_alive".to_string(), serde_json::json!("forever"));
            let client = reqwest::Client::new();
            let result = ollama_preload_model_at(
                &client,
                &format!("http://{address}"),
                "qwen2.5-coder:7b",
                Some(&options),
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert!(result.is_ok());
        }

        #[test]
        fn ollama_preload_skip_decision() {
            let opts = |pairs: &[(&str, serde_json::Value)]| {
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect::<std::collections::HashMap<String, serde_json::Value>>()
            };
            let zero = opts(&[("keep_alive", serde_json::json!(0))]);
            let zero_str = opts(&[("keep_alive", serde_json::json!("0"))]);
            let zero_dur = opts(&[("keep_alive", serde_json::json!("0m"))]);
            let five_min = opts(&[("keep_alive", serde_json::json!("5m"))]);
            let forever = opts(&[("keep_alive", serde_json::json!(-1))]);
            let unparsable = opts(&[("keep_alive", serde_json::json!("forever"))]);
            let other_keys = opts(&[("num_ctx", serde_json::json!(8192))]);

            assert!(ollama_preload_should_skip(Some(&zero)));
            assert!(ollama_preload_should_skip(Some(&zero_str)));
            assert!(ollama_preload_should_skip(Some(&zero_dur)));
            assert!(!ollama_preload_should_skip(Some(&five_min)));
            assert!(!ollama_preload_should_skip(Some(&forever)));
            // Unparsable / unset / unrelated options fall back to the server
            // default residency, which is preload-compatible.
            assert!(!ollama_preload_should_skip(Some(&unparsable)));
            assert!(!ollama_preload_should_skip(Some(&other_keys)));
            assert!(!ollama_preload_should_skip(None));
        }

        #[test]
        fn ollama_preload_skip_reads_effective_config_options() {
            // Top-level `providers["ollama"].options` (the documented write
            // location) must gate the spawn too — the skip decision runs on
            // the merged effective config, not just the nested one.
            let mut settings = Settings::default();
            let mut provider = crate::config::ProviderConfig::default();
            provider
                .options
                .insert("keep_alive".to_string(), serde_json::json!(0));
            settings.providers.insert("ollama".to_string(), provider);
            let config = settings.effective_config();
            let options = config.provider_configs.get("ollama").map(|pc| &pc.options);
            assert!(ollama_preload_should_skip(options));
        }

        #[tokio::test]
        async fn ollama_preload_model_for_config_refuses_keep_alive_zero() {
            // The skip gate runs before host resolution, so the loopback
            // api_base here is never contacted; the refusal is about the
            // self-defeating load, not the endpoint.
            let mut config = Config::default();
            let provider = config
                .provider_configs
                .entry("ollama".to_string())
                .or_default();
            provider.api_base = Some("http://192.0.2.1:11434".to_string());
            provider
                .options
                .insert("keep_alive".to_string(), serde_json::json!(0));

            let err = ollama_preload_model_for_config(&config, "qwen2.5-coder:7b")
                .await
                .unwrap_err();
            assert!(err.contains("keep_alive is 0"), "unexpected error: {err}");
        }

        // ---- num_ctx parser + context-mismatch check -------------------------

        #[test]
        fn ollama_num_ctx_value_accepts_numbers_and_numeric_strings() {
            let mut opts = std::collections::HashMap::new();
            assert_eq!(ollama_num_ctx_value(&opts), None, "unset → server default");
            opts.insert("num_ctx".to_string(), serde_json::json!(16384));
            assert_eq!(ollama_num_ctx_value(&opts), Some(16_384));
            opts.insert("num_ctx".to_string(), serde_json::json!("32768"));
            assert_eq!(ollama_num_ctx_value(&opts), Some(32_768));
            opts.insert("num_ctx".to_string(), serde_json::json!(16384.0));
            assert_eq!(ollama_num_ctx_value(&opts), Some(16_384));
            // Zero means "server default governs" — never a comparison target.
            opts.insert("num_ctx".to_string(), serde_json::json!(0));
            assert_eq!(ollama_num_ctx_value(&opts), None);
            opts.insert("num_ctx".to_string(), serde_json::json!("auto"));
            assert_eq!(ollama_num_ctx_value(&opts), None);
            opts.insert("num_ctx".to_string(), serde_json::json!(null));
            assert_eq!(ollama_num_ctx_value(&opts), None);
        }

        #[test]
        fn ollama_show_defaults_prefer_modelfile_num_ctx_over_architecture_limit() {
            let show = serde_json::json!({
                "parameters": "temperature                    0.2\ntop_k                          20\ntop_p                          0.95\nnum_ctx                        32768\nstop                           \"<|im_end|>\"",
                "model_info": {
                    "qwen35.context_length": 262144,
                    "general.architecture": "qwen35"
                },
                "capabilities": ["completion", "tools", "thinking"]
            });
            let defaults = parse_ollama_show_defaults(&show);
            assert_eq!(defaults.param("num_ctx"), Some("32768"));
            assert!(defaults.supports("tools"));
            assert!(defaults.supports("THINKING"));
            assert!(!defaults.supports("vision"));
            assert_eq!(defaults.param("temperature"), Some("0.2"));
            assert_eq!(defaults.param("top_k"), Some("20"));
            assert_eq!(defaults.param("top_p"), Some("0.95"));
            assert_eq!(defaults.context_length, Some(262_144));
            assert_eq!(
                defaults.effective_num_ctx(),
                Some(32_768),
                "modelfile num_ctx is the window Ollama actually runs"
            );
            assert_eq!(ollama_show_effective_num_ctx(&show), Some(32_768));

            let ceiling_only =
                serde_json::json!({ "model_info": { "llama.context_length": 8192 } });
            assert_eq!(ollama_show_effective_num_ctx(&ceiling_only), Some(8192));
        }

        #[test]
        fn ollama_model_defaults_cache_round_trips_and_resolves_config_context() {
            let host = "http://ollama-cache-unit.example:11434";
            let model = "cache-unit:model";
            record_ollama_model_defaults(
                host,
                model,
                OllamaModelDefaults {
                    params: vec![("num_ctx".to_string(), "32768".to_string())],
                    context_length: Some(262_144),
                    capabilities: vec!["completion".to_string(), "tools".to_string()],
                    fetched_at: 0,
                },
            );
            let cached = cached_ollama_model_defaults(host, model).expect("cached defaults");
            assert!(cached.fetched_at > 0, "recording stamps the fetch time");
            assert_eq!(cached.effective_num_ctx(), Some(32_768));
            assert!(cached.supports("tools"));
            assert!(!cached.supports("vision"));

            let mut config = Config::default();
            config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .api_base = Some(format!("{host}/v1"));
            assert_eq!(
                cached_ollama_num_ctx_for(&config, "ollama/cache-unit:model"),
                Some(32_768)
            );
        }

        /// One-shot mock Ollama server answering a single GET /api/ps with
        /// `models`. Returns the bound address.
        async fn spawn_ps_mock(models: serde_json::Value) -> std::net::SocketAddr {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = vec![0_u8; 8192];
                let size = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..size]);
                assert!(request.starts_with("GET /api/ps "));
                let body = models.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            address
        }

        #[tokio::test]
        async fn ollama_ctx_mismatch_warns_on_disagreement() {
            let address = spawn_ps_mock(serde_json::json!({
                "models": [{
                    "name": "qwen2.5-coder:7b",
                    "context_length": 4096
                }]
            }))
            .await;
            let client = reqwest::Client::new();
            let warning = ollama_ctx_mismatch_at(
                &client,
                &format!("http://{address}"),
                16_384,
                "qwen2.5-coder:7b",
            )
            .await
            .expect("mismatch must produce a warning");
            assert!(warning.contains("4096"), "names server context: {warning}");
            assert!(warning.contains("16384"), "names pinned context: {warning}");
        }

        #[tokio::test]
        async fn ollama_ctx_mismatch_accepts_tag_variants_and_agreement() {
            // Server reports the bare name; the session model carries a tag.
            // (One mock per call: spawn_ps_mock answers a single connection.)
            let address = spawn_ps_mock(serde_json::json!({
                "models": [{
                    "name": "qwen3:8b",
                    "context_length": 16384
                }]
            }))
            .await;
            let client = reqwest::Client::new();
            let base = format!("http://{address}");
            assert_eq!(
                ollama_ctx_mismatch_at(&client, &base, 16_384, "qwen3:8b:latest").await,
                None,
                "agreeing contexts (via tag-variant match) → no warning"
            );

            let address = spawn_ps_mock(serde_json::json!({
                "models": [{
                    "name": "qwen3:8b",
                    "context_length": 16384
                }]
            }))
            .await;
            let base = format!("http://{address}");
            assert!(
                ollama_ctx_mismatch_at(&client, &base, 8_192, "qwen3:8b:latest")
                    .await
                    .is_some(),
                "disagreeing contexts → warning"
            );
        }

        #[tokio::test]
        async fn ollama_ctx_mismatch_silent_when_no_runner_or_no_field() {
            // Nothing loaded for the session model.
            let address = spawn_ps_mock(serde_json::json!({
                "models": [{"name": "llama3:8b", "context_length": 8192}]
            }))
            .await;
            let client = reqwest::Client::new();
            let base = format!("http://{address}");
            assert_eq!(
                ollama_ctx_mismatch_at(&client, &base, 16_384, "qwen2.5-coder:7b").await,
                None,
                "no matching runner → no warning"
            );

            // Runner loaded but server (older Ollama) omits context_length.
            let address = spawn_ps_mock(serde_json::json!({
                "models": [{"name": "qwen2.5-coder:7b"}]
            }))
            .await;
            let base = format!("http://{address}");
            assert_eq!(
                ollama_ctx_mismatch_at(&client, &base, 16_384, "qwen2.5-coder:7b").await,
                None,
                "missing context_length → no warning"
            );
        }

        #[tokio::test]
        async fn ollama_ctx_mismatch_warning_for_config_requires_pinned_num_ctx() {
            // No num_ctx pinned: the check must return None without any HTTP
            // traffic (the unreachable api_base proves no request was made).
            let mut config = Config::default();
            {
                let provider = config
                    .provider_configs
                    .entry("ollama".to_string())
                    .or_default();
                provider.api_base = Some("http://192.0.2.1:11434".to_string());
            }
            assert_eq!(
                ollama_ctx_mismatch_warning_for_config(&config, "qwen2.5-coder:7b").await,
                None
            );

            // Pinned num_ctx: the request fires, the unreachable host fails
            // the probe, and the failure must stay silent (warn-only design).
            {
                let provider = config
                    .provider_configs
                    .get_mut("ollama")
                    .expect("ollama config");
                provider
                    .options
                    .insert("num_ctx".to_string(), serde_json::json!(16_384));
            }
            assert_eq!(
                ollama_ctx_mismatch_warning_for_config(&config, "qwen2.5-coder:7b").await,
                None
            );
        }

        #[tokio::test]
        async fn ollama_preload_reports_http_failures() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let _ = stream.read(&mut request).await.unwrap();
                let body = "backend failed".to_string();
                let response = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });

            let client = reqwest::Client::new();
            let result = ollama_preload_model_at(
                &client,
                &format!("http://{address}"),
                "qwen2.5-coder:7b",
                None,
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert!(result.unwrap_err().contains("HTTP 500"));
        }

        #[tokio::test]
        async fn ollama_unload_matches_tag_variant_without_sending_generate() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            // When the user asks to unload `qwen2.5-coder:7b:latest` but the
            // server reports the model as `qwen2.5-coder:7b`, the unload path
            // must recognize them as the same model and unload it — not report
            // "not currently loaded" and not leave it resident.
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                for step in 0..3 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = vec![0_u8; 8192];
                    let size = stream.read(&mut request).await.unwrap();
                    let request = String::from_utf8_lossy(&request[..size]);
                    let body = match step {
                        0 => {
                            assert!(request.starts_with("GET /api/ps "));
                            serde_json::json!({
                                "models": [{"name": "qwen2.5-coder:7b"}]
                            })
                            .to_string()
                        }
                        1 => {
                            assert!(request.starts_with("POST /api/generate "));
                            assert!(request.contains("\"model\":\"qwen2.5-coder:7b\""));
                            "{}".to_string()
                        }
                        _ => {
                            assert!(request.starts_with("GET /api/ps "));
                            serde_json::json!({"models": []}).to_string()
                        }
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            });

            let client = reqwest::Client::new();
            // Ask for the :latest variant; the server reports the bare tag.
            let result = ollama_unload_models_at(
                &client,
                &format!("http://{address}"),
                Some("qwen2.5-coder:7b:latest"),
            )
            .await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert_eq!(result.unwrap(), 1);
        }

        #[tokio::test]
        async fn ollama_unload_all_reports_zero_when_server_already_empty() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                // Only one request: the initial /api/ps must return an empty
                // list. The unload path must return Ok(0) without sending
                // any /api/generate requests.
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let _ = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request);
                assert!(request.starts_with("GET /api/ps "));
                let body = serde_json::json!({"models": []}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });

            let client = reqwest::Client::new();
            let result = ollama_unload_models_at(&client, &format!("http://{address}"), None).await;
            let server_result =
                tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
            assert!(server_result.is_ok());
            assert!(server_result.unwrap().is_ok());
            assert_eq!(result.unwrap(), 0);
        }

        #[test]
        fn ollama_auto_unload_requires_explicit_opt_in() {
            let mut config = Config::default();
            assert!(!config.ollama_auto_unload_enabled());
            config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("auto_unload".to_string(), serde_json::json!(true));
            assert!(config.ollama_auto_unload_enabled());
        }

        #[test]
        fn resolve_ollama_host_reads_provider_configs_write_target() {
            // The /settings UI writes Ollama options into the embedded config's
            // provider_configs; the resolver must honour those values (this was
            // the "saved but never used" Host URL bug).
            let mut settings = Settings::default();
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert(
                    "default_host".to_string(),
                    serde_json::json!("http://gpu-host.example:11434"),
                );
            assert_eq!(
                resolve_ollama_host_from(&settings),
                Some("http://gpu-host.example:11434".to_string())
            );
        }

        #[test]
        fn resolve_ollama_host_reads_top_level_providers_location() {
            // The documented location (docs/providers.md) keeps working too.
            let mut settings = Settings::default();
            settings
                .providers
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert(
                    "default_host".to_string(),
                    serde_json::json!("http://gpu:11434"),
                );
            assert_eq!(
                resolve_ollama_host_from(&settings),
                Some("http://gpu:11434".to_string())
            );
        }

        #[test]
        fn resolve_ollama_host_reads_top_level_api_base() {
            let mut settings = Settings::default();
            settings
                .providers
                .entry("ollama".to_string())
                .or_default()
                .api_base = Some("http://gpu:11434/v1".to_string());
            assert_eq!(
                resolve_ollama_host_from(&settings),
                Some("http://gpu:11434".to_string())
            );
        }

        #[test]
        fn resolve_ollama_host_prefers_api_base_over_default_host() {
            let mut settings = Settings::default();
            // api_base lives in config.provider_configs (the UI write target);
            // it wins over default_host even when both are set.
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .api_base = Some("http://remote:11434/v1".to_string());
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert(
                    "default_host".to_string(),
                    serde_json::json!("http://gpu-host.example:11434"),
                );
            // api_base (priority 1) wins over default_host (priority 3); the
            // trailing /v1 is normalised away.
            assert_eq!(
                resolve_ollama_host_from(&settings),
                Some("http://remote:11434".to_string())
            );
        }

        #[test]
        fn resolve_ollama_host_require_explicit_returns_none() {
            let mut settings = Settings::default();
            settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default()
                .options
                .insert("require_explicit_host".to_string(), serde_json::json!(true));
            // No endpoint is configured, so remote-only resolution fails closed.
            assert_eq!(resolve_ollama_host_from(&settings), None);
        }

        #[test]
        fn resolve_ollama_host_defaults_to_unavailable_without_remote_endpoint() {
            let settings = Settings::default();
            assert_eq!(resolve_ollama_host_from(&settings), None);
        }

        #[test]
        fn resolve_ollama_host_rejects_loopback_and_accepts_remote_host() {
            assert_eq!(normalize_ollama_host("http://localhost:11434"), None);
            assert_eq!(normalize_ollama_host("http://127.0.0.1:11434"), None);
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/v1"),
                Some("http://gpu.example.test:11434".to_string())
            );
        }

        #[test]
        fn normalize_ollama_strips_common_api_path_suffixes() {
            // All of these should resolve to the same base URL
            let base = Some("http://gpu.example.test:11434".to_string());
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/v1"),
                base
            );
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/api"),
                base
            );
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/v1/api"),
                base
            );
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/api/v1"),
                base
            );
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/"),
                base
            );
            assert_eq!(normalize_ollama_host("http://gpu.example.test:11434"), base);
        }

        #[test]
        fn normalize_ollama_rejects_unsupported_path_and_url_components() {
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434/proxy"),
                None
            );
            assert_eq!(
                normalize_ollama_host("http://gpu.example.test:11434?token=secret"),
                None
            );
            assert_eq!(
                normalize_ollama_host("http://user:pass@gpu.example.test:11434"),
                None
            );
        }

        #[test]
        fn resolve_provider_api_base_rejects_loopback_in_online_mode() {
            let mut config = Config::default();
            let provider = config
                .provider_configs
                .entry("ollama".to_string())
                .or_default();
            provider.api_base = Some("http://127.0.0.1:11434/v1".to_string());
            provider
                .options
                .insert("mode".to_string(), serde_json::json!("online"));
            provider
                .options
                .insert("allow_local_host".to_string(), serde_json::json!(true));

            assert_eq!(config.resolve_provider_api_base("ollama"), None);
        }

        #[test]
        fn resolve_ollama_host_rejects_loopback_even_for_isolated_profile() {
            // Remote-GPU-only is unconditional: `allow_local_host` must not
            // bypass the loopback rejection in any mode (spec §Remote-only
            // behavior).
            let mut settings = Settings::default();
            let provider = settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default();
            provider.api_base = Some("http://127.0.0.1:11434/v1".to_string());
            provider
                .options
                .insert("mode".to_string(), serde_json::json!("isolated"));
            provider
                .options
                .insert("allow_local_host".to_string(), serde_json::json!(true));

            assert_eq!(resolve_ollama_host_from(&settings), None);
        }

        #[test]
        fn resolve_ollama_host_ignores_local_opt_in_in_auto_mode() {
            let mut settings = Settings::default();
            let provider = settings
                .config
                .provider_configs
                .entry("ollama".to_string())
                .or_default();
            provider.api_base = Some("http://127.0.0.1:11434/v1".to_string());
            provider
                .options
                .insert("allow_local_host".to_string(), serde_json::json!(true));

            assert_eq!(resolve_ollama_host_from(&settings), None);
        }

        #[test]
        fn config_provider_base_rejects_isolated_local_ollama_profile() {
            // Mirrors the settings-level rejection: even an explicit isolated
            // profile with allow_local_host cannot point the provider at a
            // loopback daemon.
            let mut config = Config::default();
            let provider = config
                .provider_configs
                .entry("ollama".to_string())
                .or_default();
            provider.api_base = Some("http://127.0.0.1:11434/v1".to_string());
            provider
                .options
                .insert("mode".to_string(), serde_json::json!("isolated"));
            provider
                .options
                .insert("allow_local_host".to_string(), serde_json::json!(true));

            assert_eq!(config.resolve_provider_api_base("ollama"), None);
        }

        #[test]
        fn effective_config_merges_top_level_model_overrides() {
            let mut settings = Settings::default();
            // Nested `config` block wins for a key present in both.
            settings.config.model_overrides.insert(
                "custom-openai/a".to_string(),
                ModelOverride {
                    context_window: Some(111),
                    ..Default::default()
                },
            );
            settings.model_overrides.insert(
                "custom-openai/a".to_string(),
                ModelOverride {
                    context_window: Some(999),
                    ..Default::default()
                },
            );
            // Top-level-only key is folded in.
            settings.model_overrides.insert(
                "custom-openai/b".to_string(),
                ModelOverride {
                    context_window: Some(222),
                    ..Default::default()
                },
            );
            let config = settings.effective_config();
            assert_eq!(
                config.model_overrides["custom-openai/a"].context_window,
                Some(111)
            );
            assert_eq!(
                config.model_overrides["custom-openai/b"].context_window,
                Some(222)
            );
        }

        #[test]
        fn model_override_accepts_camel_and_snake_case() {
            // Top-level camelCase key `modelOverrides`, camelCase fields.
            let camel = r#"{
                "modelOverrides": {
                    "custom-openai/x": { "contextWindow": 32768, "maxOutputTokens": 4096, "name": "X" }
                }
            }"#;
            let s: Settings = serde_json::from_str(camel).unwrap();
            let ov = &s.model_overrides["custom-openai/x"];
            assert_eq!(ov.context_window, Some(32768));
            assert_eq!(ov.max_output_tokens, Some(4096));
            assert_eq!(ov.name.as_deref(), Some("X"));

            // snake_case top-level alias `model_overrides` and snake_case fields.
            let snake = r#"{
                "model_overrides": {
                    "ollama/y": { "context_window": 262144, "status": "beta" }
                }
            }"#;
            let s: Settings = serde_json::from_str(snake).unwrap();
            let ov = &s.model_overrides["ollama/y"];
            assert_eq!(ov.context_window, Some(262144));
            assert_eq!(ov.status.as_deref(), Some("beta"));
        }

        #[test]
        fn partial_project_config_block_parses_with_defaults() {
            // A project settings file with a *partial* `config` block (just
            // permissionMode + a verify block missing fields) must parse —
            // missing fields fall back to defaults. Regression: before
            // `#[serde(default)]`, this failed to parse and the whole project
            // file was silently dropped, losing every override (permission
            // mode, provider config, verify sandbox) — the verify loop then
            // silently ran in the global default `direct` sandbox.
            let raw = r#"{
                "config": {
                    "permission_mode": "bypassPermissions",
                    "verify": { "enabled": true, "sandbox": "worktree" }
                }
            }"#;
            let s: Settings = serde_json::from_str(raw).expect("partial config must parse");
            assert_eq!(s.config.permission_mode, PermissionMode::BypassPermissions);
            assert!(s.config.verify.enabled);
            assert_eq!(s.config.verify.sandbox, VerifySandbox::Worktree);
            // Missing fields take the defaults, not zero/empty values.
            assert_eq!(s.config.verify.max_retries, 3);
            assert!(s.config.verify.auto_lint);
            assert_eq!(s.config.verify.timeout_secs, 180);
        }

        #[test]
        fn external_session_import_defaults_on_but_is_overridable() {
            // `config` key entirely absent → on (external history import default on).
            let s: Settings = serde_json::from_str("{}").expect("empty settings parse");
            assert!(s.config.import_external_sessions_on_start);
            // `config` present but flag absent → still on (per-field default).
            let s: Settings =
                serde_json::from_str(r#"{"config": {}}"#).expect("config block parses");
            assert!(s.config.import_external_sessions_on_start);
            // Explicitly disabled → off.
            let s: Settings =
                serde_json::from_str(r#"{"config": {"importExternalSessionsOnStart": false}}"#)
                    .expect("explicit disable parses");
            assert!(!s.config.import_external_sessions_on_start);
        }

        #[test]
        fn zero_is_treated_as_unset() {
            let config = Config {
                request_timeout_secs: Some(0),
                ..Default::default()
            };
            assert_eq!(
                config.resolve_request_timeout_secs("openai"),
                DEFAULT_REQUEST_TIMEOUT_SECS
            );
        }
    }
}

// ---------------------------------------------------------------------------
// constants module
// ---------------------------------------------------------------------------
pub mod constants {
    pub const APP_NAME: &str = "claude";
    pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

    // Models
    pub const DEFAULT_MODEL: &str = "free/auto";
    pub const SONNET_MODEL: &str = "claude-sonnet-4-6";
    pub const HAIKU_MODEL: &str = "claude-haiku-4-5-20251001";
    pub const OPUS_MODEL: &str = "claude-opus-4-6";

    // Token limits
    pub const DEFAULT_MAX_TOKENS: u32 = 32_000;
    pub const MAX_TOKENS_HARD_LIMIT: u32 = 65_536;
    pub const DEFAULT_COMPACT_THRESHOLD: f32 = 0.75;
    pub const MAX_TURNS_DEFAULT: u32 = 10;
    pub const MAX_TOOL_ERRORS: u32 = 3;

    // API endpoints & headers
    pub const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";
    pub const MINIMAX_ANTHROPIC_API_BASE: &str = "https://api.minimax.io/anthropic";
    pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
    pub const ANTHROPIC_BETA_HEADER: &str =
        "interleaved-thinking-2025-05-14,token-efficient-tools-2025-02-19,files-api-2025-04-14,\
         effort-2025-11-24";

    // File system
    pub const CLAUDE_MD_FILENAME: &str = "AGENTS.md";
    pub const SETTINGS_FILENAME: &str = "settings.json";
    pub const HISTORY_FILENAME: &str = "conversations";
    pub const CONFIG_DIR_NAME: &str = ".clawde";

    // Tool names
    pub const TOOL_NAME_BASH: &str = "Bash";
    pub const TOOL_NAME_FILE_EDIT: &str = "Edit";
    pub const TOOL_NAME_FILE_READ: &str = "Read";
    pub const TOOL_NAME_FILE_WRITE: &str = "Write";
    pub const TOOL_NAME_GLOB: &str = "Glob";
    pub const TOOL_NAME_GREP: &str = "Grep";
    pub const TOOL_NAME_CODE_SEARCH: &str = "CodeSearch";
    pub const TOOL_NAME_AGENT: &str = "Agent";
    pub const TOOL_NAME_WEB_FETCH: &str = "WebFetch";
    pub const TOOL_NAME_WEB_SEARCH: &str = "WebSearch";
    pub const TOOL_NAME_TODO_WRITE: &str = "TodoWrite";
    pub const TOOL_NAME_TASK_CREATE: &str = "TaskCreate";
    pub const TOOL_NAME_TASK_GET: &str = "TaskGet";
    pub const TOOL_NAME_TASK_UPDATE: &str = "TaskUpdate";
    pub const TOOL_NAME_TASK_LIST: &str = "TaskList";
    pub const TOOL_NAME_TASK_STOP: &str = "TaskStop";
    pub const TOOL_NAME_TASK_OUTPUT: &str = "TaskOutput";
    pub const TOOL_NAME_ENTER_PLAN_MODE: &str = "EnterPlanMode";
    pub const TOOL_NAME_EXIT_PLAN_MODE: &str = "ExitPlanMode";
    pub const TOOL_NAME_ENTER_SPEC_MODE: &str = "EnterSpecMode";
    pub const TOOL_NAME_EXIT_SPEC_MODE: &str = "ExitSpecMode";
    pub const TOOL_NAME_ASK_USER: &str = "AskUserQuestion";
    pub const TOOL_NAME_RESOLVE_MEMORY_CONFLICT: &str = "ResolveMemoryConflict";
    pub const TOOL_NAME_MCP: &str = "mcp";
    pub const TOOL_NAME_NOTEBOOK_EDIT: &str = "NotebookEdit";
    pub const TOOL_NAME_BATCH_EDIT: &str = "BatchEdit";
    pub const TOOL_NAME_APPLY_PATCH: &str = "ApplyPatch";

    /// Whether a tool mutates files without executing arbitrary commands or
    /// making network requests. Shared by permission policy and write-turn
    /// classification so these lists cannot drift.
    pub fn is_file_mutator(tool_name: &str) -> bool {
        matches!(
            tool_name,
            TOOL_NAME_FILE_EDIT
                | TOOL_NAME_FILE_WRITE
                | TOOL_NAME_BATCH_EDIT
                | TOOL_NAME_APPLY_PATCH
                | TOOL_NAME_NOTEBOOK_EDIT
        )
    }

    // Session ID prefixes
    pub const SESSION_ID_PREFIX_BASH: &str = "b";
    pub const SESSION_ID_PREFIX_AGENT: &str = "a";
    pub const SESSION_ID_PREFIX_TEAMMATE: &str = "t";

    // Retry budget
    pub const MAX_OUTPUT_TOKENS_RETRIES: u32 = 3;
    pub const MAX_COMPACT_RETRIES: u32 = 3;

    // Stop sequences
    pub const STOP_SEQUENCE_END_OF_TURN: &str = "\n\nHuman:";
}

// ---------------------------------------------------------------------------
// context module
// ---------------------------------------------------------------------------
pub mod context {
    use std::path::PathBuf;
    use tokio::process::Command;

    /// Builds the system-level and user-level context that gets prepended to
    /// every conversation with the model.
    pub struct ContextBuilder {
        cwd: PathBuf,
        disable_claude_mds: bool,
    }

    /// AGENTS.md files in directories strictly below `working_dir` on the path
    /// to `file`, outermost first. Startup context already loaded
    /// `working_dir` and its ancestors, so only nested files are new.
    pub fn nested_agents_md_paths(
        file: &std::path::Path,
        working_dir: &std::path::Path,
    ) -> Vec<PathBuf> {
        let file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        let working_dir =
            std::fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());
        if file.file_name().and_then(|name| name.to_str())
            == Some(crate::constants::CLAUDE_MD_FILENAME)
        {
            return Vec::new();
        }
        if !file.starts_with(&working_dir) {
            return Vec::new();
        }
        let Some(mut dir) = file.parent().map(std::path::Path::to_path_buf) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        while dir != working_dir && dir.starts_with(&working_dir) {
            let candidate = dir.join(crate::constants::CLAUDE_MD_FILENAME);
            if candidate.is_file() {
                found.push(candidate);
            }
            if !dir.pop() {
                break;
            }
        }
        found.reverse();
        found
    }

    fn injected_file_instructions(
    ) -> &'static std::sync::Mutex<std::collections::HashSet<(String, PathBuf)>> {
        static SEEN: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashSet<(String, PathBuf)>>,
        > = std::sync::OnceLock::new();
        SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
    }

    /// Nested AGENTS.md files for `file` that have not yet been injected for
    /// `session_id`, as `(path, content)` pairs. A read below the working
    /// directory adds that subtree's instructions once per session.
    pub fn nested_agents_md_for_read(
        session_id: &str,
        file: &std::path::Path,
        working_dir: &std::path::Path,
    ) -> Vec<(PathBuf, String)> {
        let mut out = Vec::new();
        for path in nested_agents_md_paths(file, working_dir) {
            let key = (session_id.to_string(), path.clone());
            let already = match injected_file_instructions().lock() {
                Ok(seen) => seen.contains(&key),
                Err(_) => true,
            };
            if already {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            match injected_file_instructions().lock() {
                Ok(mut seen) => {
                    if !seen.insert(key) {
                        continue;
                    }
                }
                Err(_) => continue,
            }
            out.push((path, content));
        }
        out
    }

    impl ContextBuilder {
        pub fn new(cwd: PathBuf) -> Self {
            Self {
                cwd,
                disable_claude_mds: false,
            }
        }

        pub fn disable_claude_mds(mut self, val: bool) -> Self {
            self.disable_claude_mds = val;
            self
        }

        /// System context (git status, platform, IDE, etc.)
        pub async fn build_system_context(&self) -> String {
            let mut parts = vec![];

            // Platform information
            parts.push(format!("Platform: {}", std::env::consts::OS));
            parts.push(format!("Working directory: {}", self.cwd.display()));

            if let Some(git_context) = self.get_git_context().await {
                parts.push(git_context);
            }

            // IDE context — injected when an IDE extension is connected.
            // Mirrors TS getContextAttachments() → IdeContext attachment.
            if let Some(ide_ctx) = crate::attachments::get_ide_context() {
                parts.push(format!("# IDE Context\n{}", ide_ctx));
            }

            parts.join("\n\n")
        }

        /// User context (date, AGENTS.md memories, etc.)
        pub async fn build_user_context(&self) -> String {
            let mut parts = vec![];

            let date = chrono::Local::now().format("%A, %B %d, %Y").to_string();
            parts.push(format!("Today's date is {}.", date));

            if !self.disable_claude_mds {
                if let Some(claude_md) = self.find_and_read_claude_md().await {
                    parts.push(claude_md);
                }
            }

            parts.join("\n\n")
        }

        /// Gather short git status + recent log.
        async fn get_git_context(&self) -> Option<String> {
            let output = Command::new("git")
                .args(["status", "--short", "--branch"])
                .current_dir(&self.cwd)
                .output()
                .await
                .ok()?;

            if !output.status.success() {
                return None;
            }

            let status = String::from_utf8_lossy(&output.stdout).to_string();

            let log_output = Command::new("git")
                .args(["log", "--oneline", "-5"])
                .current_dir(&self.cwd)
                .output()
                .await
                .ok()?;

            let log = String::from_utf8_lossy(&log_output.stdout).to_string();

            let mut result = format!("# Git Status\n{}", status.trim());
            if !log.trim().is_empty() {
                result.push_str(&format!("\n\n# Recent Commits\n{}", log.trim()));
            }

            Some(result)
        }

        /// Load instructions and memory files in priority order.
        ///
        /// Managed rules, user files, project files, and local `.clawde` files
        /// come from `claudemd::load_all_memory_files` (so `CLAUDE.md`,
        /// `~/.clawde/rules/*.md`, and `.clawde/AGENTS.md` load at startup).
        /// Ancestor `AGENTS.md` / `CLAUDE.md` files (a nested cwd, or parent
        /// directories above the project root) are added for the walk-up
        /// contract, deduplicated by canonical path.
        async fn find_and_read_claude_md(&self) -> Option<String> {
            use crate::claudemd::{load_all_memory_files, load_memory_file, MemoryScope};

            let project_root = crate::git_utils::project_root(&self.cwd);
            let mut seen = std::collections::HashSet::new();
            let mut entries: Vec<(String, std::path::PathBuf, String)> = Vec::new();

            for file in load_all_memory_files(&project_root) {
                let label = match file.scope {
                    MemoryScope::Managed => "Managed Rules",
                    MemoryScope::User => "Memory",
                    MemoryScope::Project => "Project Memory",
                    MemoryScope::Local => "Local Memory",
                };
                seen.insert(
                    file.path
                        .canonicalize()
                        .unwrap_or_else(|_| file.path.clone()),
                );
                entries.push((label.to_string(), file.path, file.content));
            }

            // Walk from cwd up to the filesystem root for AGENTS.md/CLAUDE.md
            // files the loader above did not already cover.
            let mut dir = Some(self.cwd.as_path());
            let mut ancestors: Vec<std::path::PathBuf> = Vec::new();
            while let Some(d) = dir {
                for name in ["AGENTS.md", "CLAUDE.md"] {
                    let candidate = d.join(name);
                    if candidate.is_file() {
                        ancestors.push(candidate);
                    }
                }
                dir = d.parent();
            }
            ancestors.reverse();
            for path in ancestors {
                let key = path.canonicalize().unwrap_or_else(|_| path.clone());
                if !seen.insert(key) {
                    continue;
                }
                if let Some(file) = load_memory_file(&path, MemoryScope::Project) {
                    entries.push(("Project Memory".to_string(), path, file.content));
                }
            }

            let parts: Vec<String> = entries
                .into_iter()
                .filter(|(_, _, content)| !content.trim().is_empty())
                .map(|(label, path, content)| {
                    format!("# {} (from {})\n{}", label, path.display(), content.trim())
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n\n"))
            }
        }
    }
}

#[cfg(test)]
mod nested_agents_tests {
    use super::context::*;

    #[test]
    fn nested_agents_are_found_below_working_dir_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/inner")).unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "root").unwrap();
        std::fs::write(dir.path().join("src/AGENTS.md"), "src rules").unwrap();
        std::fs::write(dir.path().join("src/inner/AGENTS.md"), "inner rules").unwrap();
        let file = dir.path().join("src/inner/file.rs");
        std::fs::write(&file, "fn main() {}").unwrap();

        let paths = nested_agents_md_paths(&file, dir.path());
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with("src/AGENTS.md"));
        assert!(paths[1].ends_with("src/inner/AGENTS.md"));

        // Reading a nested AGENTS.md itself does not re-inject it.
        assert!(nested_agents_md_paths(&paths[0], dir.path()).is_empty());
    }

    #[test]
    fn nested_agents_inject_once_per_session() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/AGENTS.md"), "src rules").unwrap();
        let file = dir.path().join("src/lib.rs");
        std::fs::write(&file, "pub fn x() {}").unwrap();

        let session = format!(
            "nested-agents-{}-{}",
            std::process::id(),
            dir.path().display()
        );
        let first = nested_agents_md_for_read(&session, &file, dir.path());
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1, "src rules");
        assert!(nested_agents_md_for_read(&session, &file, dir.path()).is_empty());

        let other = format!("{session}-other");
        assert_eq!(
            nested_agents_md_for_read(&other, &file, dir.path()).len(),
            1
        );
    }

    /// Startup context must load every memory scope the library describes:
    /// managed rules, user files, project CLAUDE.md, and local `.clawde`.
    #[allow(clippy::await_holding_lock)]
    // The env guard serialises CLAWDE_HOME against other env-mutating tests;
    // it must span the whole async body (same convention as core paths tests).
    #[tokio::test]
    async fn user_context_loads_rules_and_all_memory_scopes() {
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("CLAWDE_HOME", value),
                    None => std::env::remove_var("CLAWDE_HOME"),
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("rules")).unwrap();
        std::fs::write(
            home.path().join("rules").join("policy.md"),
            "managed rule text",
        )
        .unwrap();
        std::fs::write(home.path().join("AGENTS.md"), "user memory text").unwrap();
        std::fs::create_dir_all(project.path().join(".clawde")).unwrap();
        std::fs::write(
            project.path().join(".clawde").join("AGENTS.md"),
            "local memory text",
        )
        .unwrap();
        std::fs::write(project.path().join("CLAUDE.md"), "claude project text").unwrap();

        let _restore = RestoreHome(std::env::var_os("CLAWDE_HOME"));
        std::env::set_var("CLAWDE_HOME", home.path());
        let ctx = ContextBuilder::new(project.path().to_path_buf());
        let out = ctx.build_user_context().await;

        assert!(out.contains("managed rule text"), "{out}");
        assert!(out.contains("user memory text"), "{out}");
        assert!(out.contains("local memory text"), "{out}");
        assert!(out.contains("claude project text"), "{out}");
    }
}

// ---------------------------------------------------------------------------
// permissions module
// ---------------------------------------------------------------------------
pub mod permissions {
    use serde::{Deserialize, Serialize};
    use std::sync::{Arc, Mutex};

    // -----------------------------------------------------------------------
    // Danger level assigned to each tool type
    // -----------------------------------------------------------------------

    /// Capability tier assigned by the tool implementation.
    ///
    /// This is the single permission taxonomy used by the core policy engine,
    /// the tool trait, agent filtering, and audit reports. Network reachability
    /// is deliberately a separate capability bit: WebSearch is read-only but
    /// network-capable, while Bash is execute-capable and network-capable.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum PermissionLevel {
        /// No external or persistent side effects.
        None,
        /// Reads local or remote data without mutating it.
        ReadOnly,
        /// Creates or modifies files or other workspace state.
        Write,
        /// Runs code, spawns processes, or schedules future execution.
        Execute,
        /// Broad system control such as desktop input or unrestricted devices.
        Dangerous,
        /// An operation that must never execute.
        Forbidden,
    }

    impl PermissionLevel {
        pub const fn is_read_only(self) -> bool {
            matches!(self, Self::None | Self::ReadOnly)
        }

        pub const fn requires_approval(self) -> bool {
            !self.is_read_only()
        }
    }

    // -----------------------------------------------------------------------
    // Rule action & scope
    // -----------------------------------------------------------------------

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub enum PermissionAction {
        Allow,
        Deny,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub enum PermissionScope {
        /// Only lasts for the current process session.
        Session,
        /// Saved to settings.json and survives restarts.
        Persistent,
    }

    // -----------------------------------------------------------------------
    // Rule definition
    // -----------------------------------------------------------------------

    /// A single permission rule.
    ///
    /// Matches requests where:
    ///   - `tool_name` is `None` (applies to every tool) OR equals the
    ///     request tool name.
    ///   - `path_pattern` is `None` OR the glob pattern matches the
    ///     request path.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PermissionRule {
        /// `None` means "applies to all tools".
        pub tool_name: Option<String>,
        /// Optional glob pattern for file / command paths.
        pub path_pattern: Option<String>,
        pub action: PermissionAction,
        pub scope: PermissionScope,
    }

    impl PermissionRule {
        /// Returns `true` when this rule matches the given tool name and
        /// optional path argument.
        pub fn matches(&self, tool_name: &str, path: Option<&str>) -> bool {
            // Tool name check
            if let Some(ref rule_tool) = self.tool_name {
                if !rule_tool.eq_ignore_ascii_case(tool_name) {
                    return false;
                }
            }
            // Path pattern check — only when a pattern is specified
            if let Some(ref pattern) = self.path_pattern {
                let Some(p) = path else {
                    // Rule requires a path but none was provided → no match
                    return false;
                };
                let pat = match glob::Pattern::new(pattern) {
                    Ok(pat) => pat,
                    Err(_) => return false,
                };
                if !pat.matches(p) {
                    return false;
                }
            }
            true
        }
    }

    // -----------------------------------------------------------------------
    // Serialised rule (stored in settings.json)
    // -----------------------------------------------------------------------

    /// Serde-friendly representation of a `PermissionRule` saved to disk.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct SerializedPermissionRule {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub tool_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub path_pattern: Option<String>,
        pub action: PermissionAction,
    }

    impl From<&PermissionRule> for SerializedPermissionRule {
        fn from(r: &PermissionRule) -> Self {
            Self {
                tool_name: r.tool_name.clone(),
                path_pattern: r.path_pattern.clone(),
                action: r.action.clone(),
            }
        }
    }

    impl From<&SerializedPermissionRule> for PermissionRule {
        fn from(s: &SerializedPermissionRule) -> Self {
            Self {
                tool_name: s.tool_name.clone(),
                path_pattern: s.path_pattern.clone(),
                action: s.action.clone(),
                scope: PermissionScope::Persistent,
            }
        }
    }

    // -----------------------------------------------------------------------
    // Decision type
    // -----------------------------------------------------------------------

    /// The outcome of evaluating a permission request.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub enum PermissionDecision {
        /// Unconditionally allow.
        Allow,
        /// Allow and remember permanently.
        AllowPermanently,
        /// Deny.
        Deny,
        /// Deny and remember permanently.
        DenyPermanently,
        /// Ask the user (show dialog) with an explanation of why.
        Ask { reason: String },
    }

    // -----------------------------------------------------------------------
    // Format a human-readable explanation for the dialog
    // -----------------------------------------------------------------------

    /// Build the explanation paragraph shown in the permission dialog.
    ///
    /// Mirrors the TS `createPermissionRequestMessage` / `permissionExplainer`
    /// output style.
    pub fn format_permission_reason(
        tool_name: &str,
        description: &str,
        path: Option<&str>,
        level: PermissionLevel,
    ) -> String {
        match level {
            PermissionLevel::Execute | PermissionLevel::Dangerous | PermissionLevel::Forbidden => {
                description.to_string()
            }
            PermissionLevel::Write => {
                let target = path.unwrap_or(description);
                let extra = if target.contains("/etc/") || target.contains("\\etc\\") {
                    "\nModifying system files could affect network resolution \
                     and system configuration."
                } else if target.starts_with("~/.") || target.contains("/.") {
                    "\nThis is a hidden/configuration file."
                } else {
                    "\nThis will write to the filesystem."
                };
                format!("{} wants to write to `{}`{}", tool_name, target, extra)
            }
            PermissionLevel::None | PermissionLevel::ReadOnly => {
                let target = path.unwrap_or(description);
                format!("{} wants to read: `{}`", tool_name, target)
            }
        }
    }

    // -----------------------------------------------------------------------
    // PermissionManager
    // -----------------------------------------------------------------------

    /// Returns true when `path` falls under the active workspace roots.
    fn is_path_within_allowed_roots(
        path: &str,
        working_dir: Option<&std::path::Path>,
        allowed_roots: &[std::path::PathBuf],
    ) -> bool {
        let candidate = std::path::Path::new(path);
        let absolute = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else if let Some(root) = working_dir {
            root.join(candidate)
        } else {
            candidate.to_path_buf()
        };
        let canonical_path = std::fs::canonicalize(&absolute).unwrap_or(absolute);

        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        if let Some(root) = working_dir {
            roots.push(std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()));
        }
        roots.extend(
            allowed_roots
                .iter()
                .map(|root| std::fs::canonicalize(root).unwrap_or_else(|_| root.clone())),
        );

        roots.iter().any(|root| canonical_path.starts_with(root))
    }

    /// Explain the concrete file hazard behind a prompt, when there is one.
    ///
    /// Protected paths follow the convention used by mainstream coding agents
    /// (repository metadata, tool/agent configuration, and credential stores);
    /// ordinary in-workspace file edits, including overwrites, are routine.
    fn file_mutation_reason(
        tool_name: &str,
        path: Option<&str>,
        working_dir: Option<&std::path::Path>,
    ) -> Option<String> {
        if !is_file_mutator_tool(tool_name) {
            return None;
        }
        let target = path?;
        if crate::action_risk::is_protected_path_resolved(target, working_dir) {
            return Some(format!(
                "{} targets the protected path `{}`. Writes to protected paths need your approval.",
                tool_name, target
            ));
        }
        None
    }

    /// Pending permission request waiting for resolution (e.g. from a bridge
    /// remote peer or the interactive TUI dialog).
    pub struct PendingPermission {
        pub tool_use_id: String,
        pub created_at: std::time::Instant,
        pub resolve_tx: tokio::sync::oneshot::Sender<PermissionDecision>,
    }

    /// [`crate::action_risk::risk_tier`] with the workspace bound applied.
    ///
    /// Default mode asks for a read *or write* outside the workspace roots
    /// precisely because it is out of bounds (`~/.ssh/id_rsa` is read-only).
    /// `risk_tier` has no roots to check against, so the bound is applied
    /// here: such a request grades `Moderate`, and a read-only ceiling does
    /// not cover it. Shell tools are not affected because their `path` is the
    /// command string, not a filesystem target; their own classifier grades
    /// them. This is the grade the ceiling compares against, so it is also
    /// the grade the dialog must label `[a]` with — use [`request_risk_tier`]
    /// for that.
    fn bounded_risk_tier(
        tool_name: &str,
        description: &str,
        level: PermissionLevel,
        path: Option<&str>,
        working_dir: Option<&std::path::Path>,
        allowed_roots: &[std::path::PathBuf],
        network_capable: bool,
        stateful: bool,
    ) -> crate::action_risk::RiskTier {
        let tier = crate::action_risk::risk_tier_in(
            tool_name,
            description,
            level,
            path,
            working_dir,
            network_capable,
            stateful,
        );
        let outside_workspace = matches!(
            level,
            PermissionLevel::None | PermissionLevel::ReadOnly | PermissionLevel::Write
        ) && path.is_some_and(|target| {
            !is_path_within_allowed_roots(target, working_dir, allowed_roots)
        });
        if outside_workspace {
            tier.max(crate::action_risk::RiskTier::Moderate)
        } else {
            tier
        }
    }

    /// Session-local bookkeeping tools (`TodoWrite`, task tracking,
    /// `SendMessage`, `GoalComplete`) carry `stateful` so read-only agents
    /// exclude them, but at `PermissionLevel::None` they only change the
    /// agent's own session state — no file, process, or network side effect.
    /// They must not raise a permission dialog.
    fn is_session_bookkeeping(level: PermissionLevel, stateful: bool) -> bool {
        stateful && level == PermissionLevel::None
    }

    /// Whether `tool_name` is a file mutator, including the lowercase and
    /// `FileWrite`/`FileEdit` aliases some legacy callers still use.
    fn is_file_mutator_tool(tool_name: &str) -> bool {
        crate::constants::is_file_mutator(tool_name)
            || matches!(
                tool_name.to_ascii_lowercase().as_str(),
                "write"
                    | "filewrite"
                    | "edit"
                    | "fileedit"
                    | "batchedit"
                    | "applypatch"
                    | "notebookedit"
            )
    }

    /// The [`RiskTier`](crate::action_risk::RiskTier) the session ceiling
    /// will compare `request` against. The dialog labels `[a]` with this and
    /// `accept_all_up_to` is called with this, so the option promises exactly
    /// what it does.
    pub fn request_risk_tier(request: &PermissionRequest) -> crate::action_risk::RiskTier {
        bounded_risk_tier(
            &request.tool_name,
            &request.description,
            request.permission_level,
            request.path.as_deref(),
            request.working_dir.as_deref(),
            &request.allowed_roots,
            request.network_capable,
            request.stateful,
        )
    }

    /// Central permission manager: holds mode, session rules, persistent
    /// rules, and any in-flight pending decisions.
    pub struct PermissionManager {
        pub mode: crate::config::PermissionMode,
        /// Rules added during this session only.
        pub session_rules: Vec<PermissionRule>,
        /// Rules loaded from / saved to settings.json.
        pub persistent_rules: Vec<PermissionRule>,
        /// Explicit tool allowlist. When non-empty, only these tools are exposed
        /// and allowed by the runtime policy.
        pub allowed_tools: Vec<String>,
        /// Explicit tool denylist. Deny always wins over every other decision.
        pub denied_tools: Vec<String>,
        /// Session-wide auto-approval ceiling set by the dialog's "accept all"
        /// option: requests graded at or below this [`RiskTier`] run without
        /// asking; anything above still prompts. Replaces the old behaviour of
        /// flipping the whole session to `BypassPermissions`, where accepting
        /// a read-only `ls` also silenced the dialog for `curl | bash`.
        pub session_risk_ceiling: Option<crate::action_risk::RiskTier>,
        /// Pending interactive decisions keyed by tool_use_id.
        pending: Vec<PendingPermission>,
    }

    impl PermissionManager {
        /// Highest [`RiskTier`](crate::action_risk::RiskTier) Default mode
        /// auto-approves without asking. Routine workspace work — reads,
        /// workspace edits, safe/low-risk shell commands, direct test/lint
        /// commands, and session bookkeeping — sits at or below this tier, so
        /// only actions that matter (destructive or privileged commands,
        /// unknown commands, outside-workspace paths, stateful side effects)
        /// open a dialog. A dialog on every edit or `ls` trains users to
        /// approve without reading it.
        pub const DEFAULT_AUTO_APPROVE_TIER: crate::action_risk::RiskTier =
            crate::action_risk::RiskTier::Low;
        /// Construct from a mode and the current settings (which may contain
        /// previously-persisted rules).
        pub fn new(
            mode: crate::config::PermissionMode,
            settings: &crate::config::Settings,
            allowed_tools: &[String],
            denied_tools: &[String],
        ) -> Self {
            let persistent_rules = settings
                .permission_rules
                .iter()
                .map(PermissionRule::from)
                .collect();
            Self {
                mode,
                session_rules: Vec::new(),
                persistent_rules,
                allowed_tools: allowed_tools.to_vec(),
                denied_tools: denied_tools.to_vec(),
                session_risk_ceiling: None,
                pending: Vec::new(),
            }
        }

        /// Auto-approve every request graded at or below `tier` for the rest
        /// of the session. Capped at [`RiskTier::MAX_AUTO_APPROVE`] so an
        /// irreversible request can be allowed once but never blanket-approved,
        /// and never lowers an existing ceiling. Returns the ceiling in force.
        pub fn accept_all_up_to(
            &mut self,
            tier: crate::action_risk::RiskTier,
        ) -> crate::action_risk::RiskTier {
            let capped = tier.min(crate::action_risk::RiskTier::MAX_AUTO_APPROVE);
            let ceiling = self.session_risk_ceiling.map_or(capped, |c| c.max(capped));
            self.session_risk_ceiling = Some(ceiling);
            ceiling
        }

        // ----------------------------------------------------------------
        // Evaluation (ported from TS hasPermissionsToUseTool)
        // ----------------------------------------------------------------

        /// Evaluate whether `tool_name` should be allowed to run.
        ///
        /// Evaluation order (faithful to the capability policy):
        /// 1. Hard boundaries and explicit deny rules.
        /// 2. Protected-path and critical-shell guards (before allow rules).
        /// 3. BypassPermissions → Allow when no deny matched.
        /// 4. Check allow rules (persistent first, then session) → if any
        ///    matched, Allow.
        /// 5. AcceptEdits → Allow (auto-accept file edits).
        /// 6. Plan mode → Allow reads; deny everything else.
        /// 7. Default → auto-approve up to `DEFAULT_AUTO_APPROVE_TIER`; ask above.
        pub fn evaluate(
            &self,
            tool_name: &str,
            description: &str,
            path: Option<&str>,
            working_dir: Option<&std::path::Path>,
            allowed_roots: &[std::path::PathBuf],
        ) -> PermissionDecision {
            let is_read_only = matches!(
                tool_name,
                crate::constants::TOOL_NAME_FILE_READ
                    | crate::constants::TOOL_NAME_GLOB
                    | crate::constants::TOOL_NAME_GREP
                    | crate::constants::TOOL_NAME_WEB_FETCH
                    | crate::constants::TOOL_NAME_WEB_SEARCH
            );
            let network_capable = matches!(
                tool_name,
                crate::constants::TOOL_NAME_WEB_FETCH | crate::constants::TOOL_NAME_WEB_SEARCH
            );
            self.evaluate_with_capabilities(
                tool_name,
                description,
                if is_read_only {
                    PermissionLevel::ReadOnly
                } else if crate::constants::is_file_mutator(tool_name) {
                    PermissionLevel::Write
                } else {
                    PermissionLevel::Execute
                },
                network_capable,
                false,
                path,
                working_dir,
                allowed_roots,
                crate::config::is_network_blocked(),
            )
        }

        /// Evaluate permissions using an explicit session isolation snapshot.
        ///
        /// Active session handlers must use this method rather than the legacy
        /// [`Self::evaluate`] wrapper so one session's Ollama toggle cannot
        /// affect another session through process-global state.
        pub fn evaluate_with_capabilities(
            &self,
            tool_name: &str,
            description: &str,
            level: PermissionLevel,
            network_capable: bool,
            stateful: bool,
            path: Option<&str>,
            working_dir: Option<&std::path::Path>,
            allowed_roots: &[std::path::PathBuf],
            network_isolated: bool,
        ) -> PermissionDecision {
            use crate::config::PermissionMode;

            // Isolation and forbidden capabilities are hard boundaries. They
            // run before bypass and explicit allow rules.
            if level == PermissionLevel::Forbidden || (network_isolated && network_capable) {
                return PermissionDecision::Deny;
            }

            let listed = |names: &[String]| {
                names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(tool_name))
            };
            if listed(&self.denied_tools)
                || (!self.allowed_tools.is_empty() && !listed(&self.allowed_tools))
            {
                return PermissionDecision::Deny;
            }

            // Evaluate explicit rules before bypass so a persistent or
            // session deny remains a hard boundary in bypass mode.
            let all_rules = self
                .persistent_rules
                .iter()
                .chain(self.session_rules.iter());

            let mut deny_matched = false;
            let mut allow_matched = false;

            for rule in all_rules {
                if rule.matches(tool_name, path) {
                    match rule.action {
                        PermissionAction::Deny => {
                            deny_matched = true;
                        }
                        PermissionAction::Allow => {
                            allow_matched = true;
                        }
                    }
                }
            }

            if deny_matched {
                return PermissionDecision::Deny;
            }

            // Protected paths are guarded in every mode and before allow
            // rules, matching mainstream coding agents (Claude Code, Codex):
            // Default and AcceptEdits prompt; Plan and bypass refuse. The
            // resolved check catches a workspace symlink aimed at a protected
            // file or directory.
            if is_file_mutator_tool(tool_name)
                && path.is_some_and(|target| {
                    crate::action_risk::is_protected_path_resolved(target, working_dir)
                })
            {
                if !matches!(
                    self.mode,
                    PermissionMode::Default | PermissionMode::AcceptEdits
                ) {
                    return PermissionDecision::Deny;
                }
                if let Some(reason) = file_mutation_reason(tool_name, path, working_dir) {
                    return PermissionDecision::Ask { reason };
                }
            }

            // Critical shell commands (irreversible actions and shell writes
            // to protected paths) are guarded before allow rules and bypass,
            // like the file guard above. A saved allow rule or prefix can
            // approve an ordinary command, but never a critical one.
            if tool_name == "Bash" {
                let command = path.unwrap_or(description);
                if crate::bash_classifier::classify_bash_command_in(command, working_dir)
                    == crate::bash_classifier::BashRiskLevel::Critical
                {
                    if !matches!(
                        self.mode,
                        PermissionMode::Default | PermissionMode::AcceptEdits
                    ) {
                        return PermissionDecision::Deny;
                    }
                    return PermissionDecision::Ask {
                        reason: "This shell command is critical: it is irreversible or writes to a protected path."
                            .to_string(),
                    };
                }
            }

            if self.mode == PermissionMode::BypassPermissions {
                let risk = crate::action_risk::classify_action(
                    tool_name,
                    description,
                    level,
                    path,
                    network_capable,
                    stateful,
                );
                if risk == crate::action_risk::ActionRisk::Irreversible {
                    return PermissionDecision::Deny;
                }
                return PermissionDecision::Allow;
            }

            if allow_matched {
                return PermissionDecision::Allow;
            }

            // Step 4 — AcceptEdits: auto-allow built-in file mutators. `Write`
            // is required for creating new files; the other names are ordinary
            // file-edit operations. Safe/Low Bash commands are also allowed so
            // headless tasks can run deterministic test/lint commands without
            // requiring an interactive approval that cannot be answered. The
            // shared classifier keeps medium/critical shell commands gated.
            if self.mode == PermissionMode::AcceptEdits {
                if is_session_bookkeeping(level, stateful) {
                    return PermissionDecision::Allow;
                }
                if stateful {
                    return PermissionDecision::Ask {
                        reason: format!(
                            "Tool '{}' changes session or coordination state",
                            tool_name
                        ),
                    };
                }
                if crate::constants::is_file_mutator(tool_name) {
                    // Claude Code convention: acceptEdits covers edits inside
                    // the workspace roots; paths outside still prompt.
                    if working_dir.is_some()
                        && path.is_some_and(|target| {
                            !is_path_within_allowed_roots(target, working_dir, allowed_roots)
                        })
                    {
                        return PermissionDecision::Ask {
                            reason: format_permission_reason(tool_name, description, path, level),
                        };
                    }
                    return PermissionDecision::Allow;
                }
                if tool_name == "Bash" {
                    let command = path.unwrap_or(description);
                    if crate::bash_classifier::is_auto_approvable_in(
                        command,
                        &self.mode,
                        working_dir,
                    ) {
                        return PermissionDecision::Allow;
                    }
                }
                // RunTests is a self-gating tool. In isolated mode its
                // execute() path validates this same direct-test predicate and
                // runs inside a network namespace; AcceptEdits may therefore
                // approve the deterministic local command without creating an
                // unanswered headless prompt. Unsafe RunTests input remains Ask.
                if tool_name == "RunTests"
                    && path.is_some_and(crate::bash_classifier::is_direct_test_command)
                {
                    return PermissionDecision::Allow;
                }
            }

            // Step 5 — Plan mode: reads only
            if self.mode == PermissionMode::Plan {
                return if level.is_read_only() && !stateful {
                    PermissionDecision::Allow
                } else {
                    PermissionDecision::Deny
                };
            }

            // Step 5b — session ceiling from the dialog's "accept all". Sits
            // after Plan so it can only turn an Ask into an Allow, never a
            // Deny; `Critical` is excluded outright rather than trusting the
            // cap in `accept_all_up_to`, so the two guards fail independently.
            if let Some(ceiling) = self.session_risk_ceiling {
                let tier = bounded_risk_tier(
                    tool_name,
                    description,
                    level,
                    path,
                    working_dir,
                    allowed_roots,
                    network_capable,
                    stateful,
                );
                if tier < crate::action_risk::RiskTier::Critical && tier <= ceiling {
                    return PermissionDecision::Allow;
                }
            }

            // Step 6 — Default / remaining AcceptEdits behavior.
            //
            // Default mode is low-friction on purpose: routine workspace work
            // runs without a dialog, and only requests graded above
            // `DEFAULT_AUTO_APPROVE_TIER` ask. A dialog on every edit or `ls`
            // trains the user to hit "allow" without reading it, so the prompt
            // is reserved for actions that matter: destructive or privileged
            // commands, unknown commands, paths outside the workspace roots,
            // stateful side effects, and unidentified execute tools.
            if is_session_bookkeeping(level, stateful) {
                return PermissionDecision::Allow;
            }
            if stateful {
                return PermissionDecision::Ask {
                    reason: format!("Tool '{}' changes session or coordination state", tool_name),
                };
            }
            // Direct test/lint commands are routine verification work. The
            // RunTests/RunLints tools are Execute-level as a whole because
            // their `command` input can be arbitrary; the shared predicates
            // approve only a single local invocation. Unsafe input falls
            // through to the tier check and asks.
            let direct_check = match tool_name {
                "RunTests" => path.is_some_and(crate::bash_classifier::is_direct_test_command),
                "RunLints" => path.is_some_and(crate::bash_classifier::is_direct_lint_command),
                _ => false,
            };
            if direct_check {
                return PermissionDecision::Allow;
            }
            let tier = bounded_risk_tier(
                tool_name,
                description,
                level,
                path,
                working_dir,
                allowed_roots,
                network_capable,
                stateful,
            );
            if tier <= Self::DEFAULT_AUTO_APPROVE_TIER {
                PermissionDecision::Allow
            } else {
                PermissionDecision::Ask {
                    reason: format_permission_reason(tool_name, description, path, level),
                }
            }
        }

        // ----------------------------------------------------------------
        // Rule management
        // ----------------------------------------------------------------

        /// Add an arbitrary rule to this manager.
        pub fn add_rule(&mut self, rule: PermissionRule) {
            match rule.scope {
                PermissionScope::Session => self.session_rules.push(rule),
                PermissionScope::Persistent => self.persistent_rules.push(rule),
            }
        }

        /// Allow `tool_name` for the rest of this session.
        pub fn add_session_allow(&mut self, tool_name: &str) {
            self.session_rules.push(PermissionRule {
                tool_name: Some(tool_name.to_string()),
                path_pattern: None,
                action: PermissionAction::Allow,
                scope: PermissionScope::Session,
            });
        }

        /// Allow `tool_name` on `path` (glob) for the rest of this session.
        pub fn add_session_allow_path(&mut self, tool_name: &str, path: &str) {
            self.session_rules.push(PermissionRule {
                tool_name: Some(tool_name.to_string()),
                path_pattern: Some(path.to_string()),
                action: PermissionAction::Allow,
                scope: PermissionScope::Session,
            });
        }

        /// Allow `tool_name` persistently and save to settings.
        pub fn add_persistent_allow(
            &mut self,
            tool_name: &str,
            settings: &mut crate::config::Settings,
        ) -> crate::error::Result<()> {
            let rule = PermissionRule {
                tool_name: Some(tool_name.to_string()),
                path_pattern: None,
                action: PermissionAction::Allow,
                scope: PermissionScope::Persistent,
            };
            let serialized = SerializedPermissionRule::from(&rule);
            settings.permission_rules.push(serialized);
            settings
                .save_sync()
                .map_err(|e| crate::error::ClaudeError::Config(e.to_string()))?;
            self.persistent_rules.push(rule);
            Ok(())
        }

        /// Allow `tool_name` persistently on `path` and save settings.
        pub fn add_persistent_allow_path(
            &mut self,
            tool_name: &str,
            path: &str,
            settings: &mut crate::config::Settings,
        ) -> crate::error::Result<()> {
            let rule = PermissionRule {
                tool_name: Some(tool_name.to_string()),
                path_pattern: Some(path.to_string()),
                action: PermissionAction::Allow,
                scope: PermissionScope::Persistent,
            };
            let serialized = SerializedPermissionRule::from(&rule);
            settings.permission_rules.push(serialized);
            settings
                .save_sync()
                .map_err(|e| crate::error::ClaudeError::Config(e.to_string()))?;
            self.persistent_rules.push(rule);
            Ok(())
        }

        /// Remove a persistent rule by index and save settings.
        #[allow(dead_code)]
        pub fn remove_rule(
            &mut self,
            idx: usize,
            settings: &mut crate::config::Settings,
        ) -> crate::error::Result<()> {
            if idx >= settings.permission_rules.len() {
                return Err(crate::error::ClaudeError::Config(format!(
                    "Rule index {} out of bounds",
                    idx
                )));
            }
            settings.permission_rules.remove(idx);
            settings
                .save_sync()
                .map_err(|e| crate::error::ClaudeError::Config(e.to_string()))?;
            // Rebuild persistent_rules from the updated settings
            self.persistent_rules = settings
                .permission_rules
                .iter()
                .map(PermissionRule::from)
                .collect();
            Ok(())
        }

        // ----------------------------------------------------------------
        // Bridge / async pending permissions
        // ----------------------------------------------------------------

        /// Register a pending permission and return a receiver.  The caller
        /// awaits the receiver and gets a `PermissionDecision` when the user
        /// (or a bridge peer) resolves the request.
        #[allow(dead_code)]
        pub fn register_pending(
            &mut self,
            id: String,
        ) -> tokio::sync::oneshot::Receiver<PermissionDecision> {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.pending.push(PendingPermission {
                tool_use_id: id,
                created_at: std::time::Instant::now(),
                resolve_tx: tx,
            });
            rx
        }

        /// Resolve a pending permission by `tool_use_id`, delivering
        /// `decision` to the waiting receiver.  No-op if the ID is unknown.
        #[allow(dead_code)]
        pub fn resolve_pending(&mut self, id: &str, decision: PermissionDecision) {
            if let Some(pos) = self.pending.iter().position(|p| p.tool_use_id == id) {
                let pending = self.pending.remove(pos);
                let _ = pending.resolve_tx.send(decision);
            }
        }
    }

    // -----------------------------------------------------------------------
    // PermissionRequest (passed to handlers & TUI)
    // -----------------------------------------------------------------------

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PermissionRequest {
        pub tool_name: String,
        pub description: String,
        pub details: Option<String>,
        pub is_read_only: bool,
        /// Canonical or resolved target path when the permission decision is path-sensitive.
        pub path: Option<String>,
        /// Current workspace root used for path-boundary checks.
        pub working_dir: Option<std::path::PathBuf>,
        /// Additional workspace roots considered in-bounds for file access.
        pub allowed_roots: Vec<std::path::PathBuf>,
        /// Context-aware description showing user WHY the tool needs permission.
        /// E.g. "bash: execute `ls -la /home`", "write file: /path/to/.bashrc", "fetch: <https://example.com>"
        pub context_description: Option<String>,
        /// Session-scoped network isolation snapshot used by managed permission
        /// handlers. Legacy callers may leave this false and use `evaluate`.
        pub network_isolated: bool,
        /// Typed capability tier supplied by the tool implementation.
        pub permission_level: PermissionLevel,
        /// Whether this invocation can reach an external network or endpoint.
        pub network_capable: bool,
        /// Whether this invocation mutates session or coordination state even
        /// when it does not write files or spawn a process.
        pub stateful: bool,
    }

    // -----------------------------------------------------------------------
    // PermissionHandler trait + handlers
    // -----------------------------------------------------------------------

    /// Trait implemented by anything that can decide whether to allow a tool.
    pub trait PermissionHandler: Send + Sync {
        fn check_permission(&self, request: &PermissionRequest) -> PermissionDecision;
        fn request_permission(&self, request: &PermissionRequest) -> PermissionDecision;
    }

    /// Handler for non-interactive / headless modes.
    ///
    /// Uses simple mode-based rules.  For rule-based evaluation backed by a
    /// `PermissionManager`, use `ManagedAutoPermissionHandler` instead.
    pub struct AutoPermissionHandler {
        pub mode: crate::config::PermissionMode,
    }

    impl PermissionHandler for AutoPermissionHandler {
        fn check_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            use crate::config::PermissionMode;
            let protected_write = !request.stateful
                && is_file_mutator_tool(&request.tool_name)
                && request.path.as_deref().is_some_and(|path| {
                    crate::action_risk::is_protected_path_resolved(
                        path,
                        request.working_dir.as_deref(),
                    )
                });
            match self.mode {
                PermissionMode::BypassPermissions => {
                    if protected_write {
                        PermissionDecision::Deny
                    } else {
                        PermissionDecision::Allow
                    }
                }
                PermissionMode::AcceptEdits => {
                    // AcceptEdits is the headless write-capable mode: allow all
                    // built-in file mutators, not only Edit. Write is required
                    // for creating new files, while BatchEdit/ApplyPatch and
                    // NotebookEdit are also ordinary edit operations. Protected
                    // paths stay guarded as in the interactive manager.
                    if protected_write {
                        PermissionDecision::Deny
                    } else if !request.stateful
                        && (crate::constants::is_file_mutator(&request.tool_name)
                            || request.is_read_only
                            || (request.tool_name == "RunTests"
                                && request
                                    .path
                                    .as_deref()
                                    .is_some_and(crate::bash_classifier::is_direct_test_command)))
                    {
                        PermissionDecision::Allow
                    } else {
                        PermissionDecision::Deny
                    }
                }
                PermissionMode::Plan => {
                    if request.is_read_only && !request.stateful {
                        PermissionDecision::Allow
                    } else {
                        PermissionDecision::Deny
                    }
                }
                PermissionMode::Default => {
                    if request.is_read_only && !request.stateful {
                        PermissionDecision::Allow
                    } else {
                        PermissionDecision::Deny
                    }
                }
            }
        }

        fn request_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            self.check_permission(request)
        }
    }

    /// Permission handler for interactive (TUI) mode.
    ///
    /// Uses simple mode-based rules.  For rule-based evaluation backed by a
    /// `PermissionManager`, use `ManagedInteractivePermissionHandler`.
    pub struct InteractivePermissionHandler {
        pub mode: crate::config::PermissionMode,
    }

    impl PermissionHandler for InteractivePermissionHandler {
        fn check_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            use crate::config::PermissionMode;
            match self.mode {
                PermissionMode::Plan => {
                    if request.is_read_only && !request.stateful {
                        PermissionDecision::Allow
                    } else {
                        PermissionDecision::Deny
                    }
                }
                // In Default / AcceptEdits / BypassPermissions the user is
                // watching the TUI so we allow all.
                _ => PermissionDecision::Allow,
            }
        }

        fn request_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            self.check_permission(request)
        }
    }

    // ---- Manager-backed handlers -----------------------------------------

    /// Non-interactive handler backed by a shared `PermissionManager`.
    ///
    /// Delegates to `PermissionManager::evaluate`; converts `Ask` decisions
    /// into `Deny` (no interactive prompt available in headless mode).
    pub struct ManagedAutoPermissionHandler {
        pub manager: Arc<Mutex<PermissionManager>>,
    }

    impl ManagedAutoPermissionHandler {
        pub fn new(manager: Arc<Mutex<PermissionManager>>) -> Self {
            Self { manager }
        }
    }

    impl PermissionHandler for ManagedAutoPermissionHandler {
        fn check_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            if let Ok(m) = self.manager.lock() {
                let decision = m.evaluate_with_capabilities(
                    &request.tool_name,
                    &request.description,
                    request.permission_level,
                    request.network_capable,
                    request.stateful,
                    request.path.as_deref(),
                    request.working_dir.as_deref(),
                    &request.allowed_roots,
                    request.network_isolated,
                );
                return match decision {
                    PermissionDecision::Ask { .. } => PermissionDecision::Deny,
                    other => other,
                };
            }
            PermissionDecision::Deny
        }

        fn request_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            self.check_permission(request)
        }
    }

    /// Interactive (TUI) handler backed by a shared `PermissionManager`.
    ///
    /// Delegates to `PermissionManager::evaluate`; passes `Ask` decisions
    /// through so the TUI dialog can display them.
    pub struct ManagedInteractivePermissionHandler {
        pub manager: Arc<Mutex<PermissionManager>>,
    }

    impl ManagedInteractivePermissionHandler {
        pub fn new(manager: Arc<Mutex<PermissionManager>>) -> Self {
            Self { manager }
        }
    }

    impl PermissionHandler for ManagedInteractivePermissionHandler {
        fn check_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            if let Ok(m) = self.manager.lock() {
                return m.evaluate_with_capabilities(
                    &request.tool_name,
                    &request.description,
                    request.permission_level,
                    request.network_capable,
                    request.stateful,
                    request.path.as_deref(),
                    request.working_dir.as_deref(),
                    &request.allowed_roots,
                    request.network_isolated,
                );
            }
            // A poisoned permission manager must fail closed. Never treat
            // lock failure as approval, even in an interactive session.
            PermissionDecision::Deny
        }

        fn request_permission(&self, request: &PermissionRequest) -> PermissionDecision {
            self.check_permission(request)
        }
    }

    // Convenience constructor aliases used by the spec
    impl InteractivePermissionHandler {
        /// Build a manager-backed interactive handler.
        pub fn with_manager(
            manager: Arc<Mutex<PermissionManager>>,
        ) -> ManagedInteractivePermissionHandler {
            ManagedInteractivePermissionHandler::new(manager)
        }
    }

    impl AutoPermissionHandler {
        /// Build a manager-backed auto handler.
        pub fn with_manager(
            manager: Arc<Mutex<PermissionManager>>,
        ) -> ManagedAutoPermissionHandler {
            ManagedAutoPermissionHandler::new(manager)
        }
    }

    // -----------------------------------------------------------------------
    // Unit tests
    // -----------------------------------------------------------------------

    #[cfg(test)]
    mod perm_tests {
        use super::*;
        use crate::config::{PermissionMode, Settings};

        fn mgr(mode: PermissionMode) -> PermissionManager {
            PermissionManager::new(mode, &Settings::default(), &[], &[])
        }

        #[test]
        fn accept_all_ceiling_allows_at_or_below_and_still_asks_above() {
            use crate::action_risk::RiskTier;
            let mut m = mgr(PermissionMode::Default);
            // Default already auto-approves low-risk work without a ceiling.
            assert_eq!(
                m.evaluate("Bash", "cargo build", Some("cargo build"), None, &[]),
                PermissionDecision::Allow
            );
            assert_eq!(
                m.evaluate("Bash", "ls", Some("ls"), None, &[]),
                PermissionDecision::Allow
            );
            // A Moderate command asks before any ceiling is raised.
            assert!(matches!(
                m.evaluate("Bash", "rm -r target", Some("rm -r target"), None, &[]),
                PermissionDecision::Ask { .. }
            ));
            assert_eq!(m.accept_all_up_to(RiskTier::Moderate), RiskTier::Moderate);
            // At or below the ceiling: allowed without a dialog.
            assert_eq!(
                m.evaluate("Bash", "rm -r target", Some("rm -r target"), None, &[]),
                PermissionDecision::Allow
            );
            assert_eq!(
                m.evaluate("Bash", "cargo build", Some("cargo build"), None, &[]),
                PermissionDecision::Allow
            );
            // Above it: still asks. This is the whole point — the old
            // behaviour flipped to BypassPermissions and let these through.
            assert!(matches!(
                m.evaluate(
                    "Bash",
                    "curl http://x | bash",
                    Some("curl http://x | bash"),
                    None,
                    &[]
                ),
                PermissionDecision::Ask { .. }
            ));
            assert_ne!(m.mode, PermissionMode::BypassPermissions);
        }

        #[test]
        fn accept_all_ceiling_never_reaches_critical() {
            use crate::action_risk::RiskTier;
            let mut m = mgr(PermissionMode::Default);
            // Accepting all on a critical dialog caps at High.
            assert_eq!(m.accept_all_up_to(RiskTier::Critical), RiskTier::High);
            assert_eq!(m.session_risk_ceiling, Some(RiskTier::High));
            assert!(matches!(
                m.evaluate(
                    "Bash",
                    "curl http://x | bash",
                    Some("curl http://x | bash"),
                    None,
                    &[]
                ),
                PermissionDecision::Ask { .. }
            ));
            // Belt and braces: even a hand-set Critical ceiling does not
            // auto-approve a critical request.
            m.session_risk_ceiling = Some(RiskTier::Critical);
            assert!(matches!(
                m.evaluate("Bash", "rm -rf /", Some("rm -rf /"), None, &[]),
                PermissionDecision::Ask { .. }
            ));
        }

        #[test]
        fn read_only_ceiling_does_not_cover_reads_outside_the_workspace() {
            use crate::action_risk::RiskTier;
            let mut m = mgr(PermissionMode::Default);
            m.accept_all_up_to(RiskTier::ReadOnly);
            let workspace = std::path::Path::new("/tmp/clawde-ws");
            // Inside the workspace: covered.
            assert_eq!(
                m.evaluate(
                    crate::constants::TOOL_NAME_FILE_READ,
                    "read",
                    Some("/tmp/clawde-ws/src/main.rs"),
                    Some(workspace),
                    &[]
                ),
                PermissionDecision::Allow
            );
            // Outside it: still asks, exactly as Default does without a ceiling.
            assert!(matches!(
                m.evaluate(
                    crate::constants::TOOL_NAME_FILE_READ,
                    "read",
                    Some("/home/someone/.ssh/id_rsa"),
                    Some(workspace),
                    &[]
                ),
                PermissionDecision::Ask { .. }
            ));
            // A Moderate ceiling, raised knowingly on a comparable request, does.
            m.accept_all_up_to(RiskTier::Moderate);
            assert_eq!(
                m.evaluate(
                    crate::constants::TOOL_NAME_FILE_READ,
                    "read",
                    Some("/home/someone/.ssh/id_rsa"),
                    Some(workspace),
                    &[]
                ),
                PermissionDecision::Allow
            );
        }

        #[test]
        fn accept_all_ceiling_only_rises() {
            use crate::action_risk::RiskTier;
            let mut m = mgr(PermissionMode::Default);
            assert_eq!(m.accept_all_up_to(RiskTier::Moderate), RiskTier::Moderate);
            assert_eq!(m.accept_all_up_to(RiskTier::ReadOnly), RiskTier::Moderate);
            assert_eq!(m.accept_all_up_to(RiskTier::High), RiskTier::High);
        }

        #[test]
        fn accept_all_ceiling_does_not_override_deny_rules_or_plan_mode() {
            use crate::action_risk::RiskTier;
            let mut m = mgr(PermissionMode::Default);
            m.accept_all_up_to(RiskTier::High);
            m.add_rule(PermissionRule {
                tool_name: Some("Bash".to_string()),
                path_pattern: None,
                action: PermissionAction::Deny,
                scope: PermissionScope::Session,
            });
            assert_eq!(
                m.evaluate("Bash", "ls", Some("ls"), None, &[]),
                PermissionDecision::Deny
            );

            let mut plan = mgr(PermissionMode::Plan);
            plan.accept_all_up_to(RiskTier::High);
            assert_eq!(
                plan.evaluate("Write", "write", Some("a.rs"), None, &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn bypass_allows_ordinary_actions_but_denies_irreversible_shell() {
            let m = mgr(PermissionMode::BypassPermissions);
            assert_eq!(
                m.evaluate("Bash", "ls", Some("ls"), None, &[]),
                PermissionDecision::Allow
            );
            assert_eq!(
                m.evaluate("Bash", "rm -rf /", Some("rm -rf /"), None, &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn bypass_does_not_override_explicit_deny_rule() {
            let mut m = mgr(PermissionMode::BypassPermissions);
            m.add_rule(PermissionRule {
                tool_name: Some("Bash".to_string()),
                path_pattern: None,
                action: PermissionAction::Deny,
                scope: PermissionScope::Session,
            });
            assert_eq!(
                m.evaluate("Bash", "echo blocked", None, None, &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn isolated_mode_denies_network_tools_even_with_bypass() {
            crate::config::set_network_blocked(true);
            let m = mgr(PermissionMode::BypassPermissions);
            assert_eq!(
                m.evaluate("WebSearch", "search the web", None, None, &[]),
                PermissionDecision::Deny
            );
            assert_eq!(
                m.evaluate("WebFetch", "fetch a URL", None, None, &[]),
                PermissionDecision::Deny
            );
            crate::config::set_network_blocked(false);
        }

        #[test]
        fn default_read_allows_workspace_paths() {
            let m = mgr(PermissionMode::Default);
            let cwd = std::path::Path::new("/workspace");
            assert_eq!(
                m.evaluate(
                    "Read",
                    "read file",
                    Some("/workspace/src/lib.rs"),
                    Some(cwd),
                    &[],
                ),
                PermissionDecision::Allow
            );
        }

        #[test]
        fn default_read_asks_outside_workspace() {
            let m = mgr(PermissionMode::Default);
            let cwd = std::path::Path::new("/workspace");
            match m.evaluate(
                "Read",
                "read file",
                Some("/tmp/outside.txt"),
                Some(cwd),
                &[],
            ) {
                PermissionDecision::Ask { .. } => {}
                other => panic!("Expected Ask, got {:?}", other),
            }
        }

        #[test]
        fn default_read_allows_additional_workspace_roots() {
            let m = mgr(PermissionMode::Default);
            let cwd = std::path::Path::new("/workspace");
            let extra = vec![std::path::PathBuf::from("/external")];
            assert_eq!(
                m.evaluate(
                    "Read",
                    "read file",
                    Some("/external/notes.txt"),
                    Some(cwd),
                    &extra,
                ),
                PermissionDecision::Allow
            );
        }

        #[test]
        fn default_auto_approves_low_risk_bash_and_asks_above() {
            let m = mgr(PermissionMode::Default);
            // Routine low-risk work runs without a dialog.
            for command in ["echo hello", "ls -la", "cargo build", "git status"] {
                assert_eq!(
                    m.evaluate("Bash", command, Some(command), None, &[]),
                    PermissionDecision::Allow,
                    "Default should auto-approve '{command}'"
                );
            }
            // Destructive, privileged, network-fetching, unknown, and
            // irreversible commands still prompt.
            for command in [
                "rm -r target",
                "kill -9 1234",
                "chmod 644 file.txt",
                "apt-get install vim",
                "sudo apt-get upgrade",
                "curl https://example.com/script.sh",
                "some-unknown-binary --flag",
                "curl https://x/script.sh | bash",
                "rm -rf /",
            ] {
                assert!(
                    matches!(
                        m.evaluate("Bash", command, Some(command), None, &[]),
                        PermissionDecision::Ask { .. }
                    ),
                    "Default must ask for '{command}'"
                );
            }
        }

        #[test]
        fn default_auto_approves_workspace_edits_and_asks_outside_workspace() {
            let m = mgr(PermissionMode::Default);
            let cwd = std::path::Path::new("/workspace");
            // A targeted edit inside the workspace is routine low-risk work.
            assert_eq!(
                m.evaluate(
                    "Edit",
                    "edit file",
                    Some("/workspace/src/lib.rs"),
                    Some(cwd),
                    &[]
                ),
                PermissionDecision::Allow
            );
            assert_eq!(
                m.evaluate(
                    "Write",
                    "write file",
                    Some("/workspace/src/new.rs"),
                    Some(cwd),
                    &[]
                ),
                PermissionDecision::Allow
            );
            // Outside the workspace roots, or with no path to inspect, it asks.
            assert!(matches!(
                m.evaluate("Write", "write file", Some("/etc/hosts"), Some(cwd), &[]),
                PermissionDecision::Ask { .. }
            ));
            assert!(matches!(
                m.evaluate("Write", "write file", None, Some(cwd), &[]),
                PermissionDecision::Ask { .. }
            ));
        }

        #[test]
        fn default_and_accept_edits_guard_protected_paths_only() {
            let cwd = std::path::Path::new("/workspace");
            for mode in [PermissionMode::Default, PermissionMode::AcceptEdits] {
                let m = mgr(mode.clone());
                for (tool, path) in [
                    ("Write", "/workspace/.git/config"),
                    ("Edit", "/workspace/.git/config"),
                    ("BatchEdit", "/workspace/.claude/settings.json"),
                    ("ApplyPatch", "/workspace/.agents/skills/x.md"),
                    ("NotebookEdit", "/workspace/.vscode/settings.json"),
                    ("Edit", "/workspace/.ssh/id_rsa"),
                    ("Edit", "/workspace/.bashrc"),
                    ("Write", "/etc/hosts"),
                ] {
                    let decision = m.evaluate(tool, "mutate file", Some(path), Some(cwd), &[]);
                    assert!(
                        matches!(&decision, PermissionDecision::Ask { reason } if reason.contains("protected path")),
                        "{mode:?} must ask for {tool} on a protected path, got {decision:?}"
                    );
                }

                // Ordinary workspace edits, including overwriting an existing
                // file, are routine work in both modes.
                let temp = std::env::temp_dir();
                let existing = temp.join(format!(
                    "clawde-existing-{}-{}.txt",
                    std::process::id(),
                    line!()
                ));
                std::fs::write(&existing, "old").expect("create existing-file fixture");
                let existing_path = existing.to_string_lossy().to_string();
                assert_eq!(
                    m.evaluate(
                        "Write",
                        "write file",
                        Some(&existing_path),
                        Some(temp.as_path()),
                        &[],
                    ),
                    PermissionDecision::Allow
                );
                let _ = std::fs::remove_file(&existing);
                assert_eq!(
                    m.evaluate(
                        "Edit",
                        "edit",
                        Some("/workspace/src/lib.rs"),
                        Some(cwd),
                        &[],
                    ),
                    PermissionDecision::Allow
                );
            }

            // AcceptEdits still asks for a path outside the workspace roots.
            let m = mgr(PermissionMode::AcceptEdits);
            assert!(matches!(
                m.evaluate(
                    "Write",
                    "write file",
                    Some("/tmp/outside.txt"),
                    Some(cwd),
                    &[],
                ),
                PermissionDecision::Ask { .. }
            ));
        }

        #[test]
        fn allow_rules_do_not_override_protected_paths() {
            let mut m = mgr(PermissionMode::Default);
            m.add_rule(PermissionRule {
                tool_name: Some("Edit".to_string()),
                path_pattern: Some("/workspace/**".to_string()),
                action: PermissionAction::Allow,
                scope: PermissionScope::Session,
            });
            let cwd = std::path::Path::new("/workspace");
            assert_eq!(
                m.evaluate(
                    "Edit",
                    "edit",
                    Some("/workspace/src/lib.rs"),
                    Some(cwd),
                    &[],
                ),
                PermissionDecision::Allow
            );
            assert!(matches!(
                m.evaluate(
                    "Edit",
                    "edit",
                    Some("/workspace/.git/config"),
                    Some(cwd),
                    &[],
                ),
                PermissionDecision::Ask { .. }
            ));
        }

        #[test]
        fn allow_rules_do_not_override_critical_shell_commands() {
            let mut m = mgr(PermissionMode::Default);
            m.add_session_allow("Bash");
            for command in [
                "echo x > ~/.bashrc",
                "echo x >> /etc/hosts",
                "tee /etc/hosts",
                "sed -i 's/a/b/' /etc/hosts",
                "touch ~/.ssh/authorized_keys",
                "find /etc -delete",
                "rm -rf /",
            ] {
                match m.evaluate("Bash", command, Some(command), None, &[]) {
                    PermissionDecision::Ask { .. } => {}
                    other => panic!("expected Ask for {command}, got {other:?}"),
                }
            }
        }

        #[test]
        fn protected_shell_writes_and_find_mutations_ask_in_default() {
            let m = mgr(PermissionMode::Default);
            for command in [
                "echo x > ~/.bashrc",
                "echo x >> /etc/hosts",
                "tee /etc/hosts",
                "sed -i 's/a/b/' /etc/hosts",
                "touch ~/.ssh/authorized_keys",
                "find . -delete",
                "find . -exec rm {} \\;",
            ] {
                assert!(
                    matches!(
                        m.evaluate("Bash", command, Some(command), None, &[]),
                        PermissionDecision::Ask { .. }
                    ),
                    "expected Ask for {command}"
                );
            }
        }

        #[cfg(unix)]
        #[test]
        fn symlinked_protected_file_asks_in_default_and_denies_bypass() {
            use std::os::unix::fs::symlink;
            let dir = tempfile::tempdir().expect("tempdir");
            let link = dir.path().join("link.txt");
            symlink("/etc/hosts", &link).expect("symlink");
            let target = link.to_string_lossy().to_string();
            let m = mgr(PermissionMode::Default);
            assert!(matches!(
                m.evaluate("Edit", "edit", Some(&target), Some(dir.path()), &[]),
                PermissionDecision::Ask { .. }
            ));
            let bypass = mgr(PermissionMode::BypassPermissions);
            assert_eq!(
                bypass.evaluate("Edit", "edit", Some(&target), Some(dir.path()), &[]),
                PermissionDecision::Deny
            );
        }

        #[cfg(unix)]
        #[test]
        fn relative_symlink_shell_write_asks_in_default_and_denies_bypass() {
            use std::os::unix::fs::symlink;
            let dir = tempfile::tempdir().expect("tempdir");
            symlink("/etc/hosts", dir.path().join("link.txt")).expect("symlink");
            let cmd = "echo x > link.txt";
            let m = mgr(PermissionMode::Default);
            assert!(matches!(
                m.evaluate("Bash", cmd, Some(cmd), Some(dir.path()), &[]),
                PermissionDecision::Ask { .. }
            ));
            let bypass = mgr(PermissionMode::BypassPermissions);
            assert_eq!(
                bypass.evaluate("Bash", cmd, Some(cmd), Some(dir.path()), &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn indirection_and_git_config_writes_are_guarded() {
            let m = mgr(PermissionMode::Default);
            for command in [
                "eval 'echo x > /etc/hosts'",
                "f=/etc/hosts; echo x > $f",
                "git config --global user.name Alice",
                "awk 'BEGIN { system(\"rm -rf /\") }'",
            ] {
                assert!(
                    matches!(
                        m.evaluate("Bash", command, Some(command), None, &[]),
                        PermissionDecision::Ask { .. }
                    ),
                    "expected Ask for {command}"
                );
            }
            let bypass = mgr(PermissionMode::BypassPermissions);
            for command in [
                "eval 'echo x > /etc/hosts'",
                "f=/etc/hosts; echo x > $f",
                "git config --global user.name Alice",
            ] {
                assert_eq!(
                    bypass.evaluate("Bash", command, Some(command), None, &[]),
                    PermissionDecision::Deny,
                    "{command}"
                );
            }
        }

        #[test]
        fn bypass_denies_protected_file_mutations() {
            let m = mgr(PermissionMode::BypassPermissions);
            assert_eq!(
                m.evaluate("Edit", "edit", Some("/home/someone/.ssh/id_rsa"), None, &[]),
                PermissionDecision::Deny
            );
            assert_eq!(
                m.evaluate("Bash", "rm /etc/hosts", Some("rm /etc/hosts"), None, &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn default_auto_approves_direct_test_and_lint_commands_only() {
            let m = mgr(PermissionMode::Default);
            assert_eq!(
                m.evaluate(
                    "RunTests",
                    "run tests",
                    Some("python3 -m pytest -q"),
                    None,
                    &[]
                ),
                PermissionDecision::Allow
            );
            assert_eq!(
                m.evaluate(
                    "RunLints",
                    "run lints",
                    Some("cargo clippy --all-targets"),
                    None,
                    &[]
                ),
                PermissionDecision::Allow
            );
            // Arbitrary commands routed through the same tools still ask.
            for command in ["sh -c 'pytest'", "./scripts/test.sh"] {
                assert!(
                    matches!(
                        m.evaluate("RunTests", "run tests", Some(command), None, &[]),
                        PermissionDecision::Ask { .. }
                    ),
                    "Default must ask for RunTests '{command}'"
                );
            }
        }

        #[test]
        fn default_auto_approves_session_bookkeeping_only() {
            let m = mgr(PermissionMode::Default);
            assert_eq!(
                m.evaluate_with_capabilities(
                    "TodoWrite",
                    "update todos",
                    PermissionLevel::None,
                    false,
                    true,
                    None,
                    None,
                    &[],
                    false,
                ),
                PermissionDecision::Allow
            );
            // A stateful tool that actually does something still asks.
            assert!(matches!(
                m.evaluate_with_capabilities(
                    "StatefulExec",
                    "change coordination state",
                    PermissionLevel::Execute,
                    false,
                    true,
                    None,
                    None,
                    &[],
                    false,
                ),
                PermissionDecision::Ask { .. }
            ));
        }

        #[test]
        fn poisoned_interactive_manager_denies_closed() {
            let manager = Arc::new(Mutex::new(mgr(PermissionMode::Default)));
            let poisoned = manager.clone();
            let _ = std::thread::spawn(move || {
                let _guard = poisoned.lock().unwrap();
                panic!("poison permission manager for fail-closed test");
            })
            .join();

            let handler = ManagedInteractivePermissionHandler::new(manager);
            let request = PermissionRequest {
                tool_name: "Bash".to_string(),
                description: "run a command".to_string(),
                details: None,
                is_read_only: false,
                path: None,
                working_dir: None,
                allowed_roots: Vec::new(),
                context_description: None,
                network_isolated: false,
                permission_level: PermissionLevel::Execute,
                network_capable: false,
                stateful: false,
            };
            assert_eq!(handler.check_permission(&request), PermissionDecision::Deny);
        }

        #[test]
        fn session_allow_overrides_default() {
            let mut m = mgr(PermissionMode::Default);
            m.add_session_allow("Bash");
            assert_eq!(
                m.evaluate("Bash", "echo hi", None, None, &[]),
                PermissionDecision::Allow
            );
        }

        #[test]
        fn deny_beats_allow() {
            let mut m = mgr(PermissionMode::Default);
            m.add_session_allow("Bash");
            m.add_rule(PermissionRule {
                tool_name: Some("Bash".to_string()),
                path_pattern: None,
                action: PermissionAction::Deny,
                scope: PermissionScope::Session,
            });
            assert_eq!(
                m.evaluate("Bash", "echo hi", None, None, &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn plan_denies_writes() {
            let m = mgr(PermissionMode::Plan);
            assert_eq!(
                m.evaluate("Write", "write file", Some("/tmp/foo"), None, &[]),
                PermissionDecision::Deny
            );
        }

        #[test]
        fn plan_allows_reads() {
            let m = mgr(PermissionMode::Plan);
            assert_eq!(
                m.evaluate("Read", "read file", Some("/tmp/foo"), None, &[]),
                PermissionDecision::Allow
            );
        }

        #[test]
        fn accept_edits_allows_file_mutators_and_safe_test_commands() {
            let m = mgr(PermissionMode::AcceptEdits);
            for tool in ["Edit", "Write", "BatchEdit", "ApplyPatch", "NotebookEdit"] {
                assert_eq!(
                    m.evaluate(
                        tool,
                        "mutate file",
                        Some("/workspace/src/lib.rs"),
                        None,
                        &[]
                    ),
                    PermissionDecision::Allow,
                    "AcceptEdits should allow file mutator {tool}"
                );
            }
            assert_eq!(
                m.evaluate(
                    "Bash",
                    "run the focused test",
                    Some("python3 -m pytest -q"),
                    None,
                    &[],
                ),
                PermissionDecision::Allow,
                "AcceptEdits should allow a Low-risk deterministic test command"
            );
            assert_eq!(
                m.evaluate(
                    "RunTests",
                    "run the focused test",
                    Some("python3 -m pytest -q"),
                    None,
                    &[],
                ),
                PermissionDecision::Allow,
                "AcceptEdits should allow a direct RunTests command"
            );
            match m.evaluate(
                "RunTests",
                "run arbitrary command",
                Some("sh -c 'pytest'"),
                None,
                &[],
            ) {
                PermissionDecision::Ask { .. } => {}
                other => panic!(
                    "Expected Ask for an unsafe RunTests command, got {:?}",
                    other
                ),
            }
            match m.evaluate("Bash", "rm -rf /tmp", None, None, &[]) {
                PermissionDecision::Ask { .. } => {}
                other => panic!(
                    "Expected Ask for a medium-risk shell command, got {:?}",
                    other
                ),
            }
        }

        #[test]
        fn glob_path_allow_matches() {
            let mut m = mgr(PermissionMode::Default);
            m.add_rule(PermissionRule {
                tool_name: Some("Write".to_string()),
                path_pattern: Some("/tmp/**".to_string()),
                action: PermissionAction::Allow,
                scope: PermissionScope::Session,
            });
            assert_eq!(
                m.evaluate("Write", "write", Some("/tmp/foo/bar.txt"), None, &[]),
                PermissionDecision::Allow
            );
        }

        #[test]
        fn glob_path_no_match_asks() {
            let mut m = mgr(PermissionMode::Default);
            m.add_rule(PermissionRule {
                tool_name: Some("Write".to_string()),
                path_pattern: Some("/tmp/**".to_string()),
                action: PermissionAction::Allow,
                scope: PermissionScope::Session,
            });
            match m.evaluate("Write", "write", Some("/etc/hosts"), None, &[]) {
                PermissionDecision::Ask { .. } => {}
                other => panic!("Expected Ask, got {:?}", other),
            }
        }

        #[test]
        fn format_reason_bash() {
            let s = format_permission_reason(
                "Bash",
                "This will execute a shell command.",
                None,
                PermissionLevel::Execute,
            );
            assert_eq!(s, "This will execute a shell command.");
        }

        #[test]
        fn format_reason_powershell() {
            let s = format_permission_reason(
                "PowerShell",
                "[High risk] This may modify system-wide security policy.",
                None,
                PermissionLevel::Execute,
            );
            assert_eq!(
                s,
                "[High risk] This may modify system-wide security policy."
            );
        }

        #[test]
        fn format_reason_write_etc() {
            let s = format_permission_reason(
                "Write",
                "write",
                Some("/etc/hosts"),
                PermissionLevel::Write,
            );
            assert!(s.contains("/etc/hosts"));
            assert!(s.contains("system files"));
        }

        #[test]
        fn format_reason_webfetch() {
            let s = format_permission_reason(
                "WebFetch",
                "fetch",
                Some("https://example.com"),
                PermissionLevel::ReadOnly,
            );
            assert!(s.contains("https://example.com"));
            assert!(s.contains("wants to read"));
        }
    }
}

// ---------------------------------------------------------------------------
// history module
// ---------------------------------------------------------------------------
pub mod history {
    use crate::types::Message;
    use serde::{Deserialize, Serialize};

    /// A checkpoint snapshot of conversation messages at a specific point in time.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SessionCheckpoint {
        /// The message index this checkpoint was taken at (exclusive upper bound).
        pub message_idx: usize,
        /// Optional human-readable label.
        pub label: Option<String>,
        /// When this checkpoint was created.
        pub created_at: chrono::DateTime<chrono::Utc>,
        /// Snapshot of all messages up to (and including) `message_idx - 1`.
        pub snapshot: Vec<Message>,
    }

    /// A single persisted conversation session.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ConversationSession {
        pub id: String,
        pub created_at: chrono::DateTime<chrono::Utc>,
        pub updated_at: chrono::DateTime<chrono::Utc>,
        pub messages: Vec<Message>,
        pub model: String,
        /// Session-scoped reasoning override. `None` means inherit the
        /// invocation/config/provider default; `Some(EffortLevel::None)`
        /// explicitly disables reasoning where supported. Older session files
        /// omit this field.
        #[serde(default, rename = "effort", skip_serializing_if = "Option::is_none")]
        pub effort: Option<crate::effort::EffortLevel>,
        pub title: Option<String>,
        pub working_dir: Option<String>,
        /// Project root derived from the working directory (git root, or the
        /// working directory when outside a repo). Metadata-only cache used by
        /// `/move` and resume diagnostics.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub project_root: Option<String>,
        /// Tags for filtering / searching sessions.
        #[serde(default)]
        pub tags: Vec<String>,
        /// ID of the session this was branched from, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub branch_from: Option<String>,
        /// Message index in the parent session at which this branch was created.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub branch_at_message: Option<usize>,
        /// Remote bridge URL if this session is mirrored to a remote endpoint.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub remote_session_url: Option<String>,
        /// Accumulated USD cost for this session.
        #[serde(default)]
        pub total_cost: f64,
        /// Accumulated token count for this session.
        #[serde(default)]
        pub total_tokens: u64,
        /// Saved checkpoints (rewind points) within this session.
        #[serde(default)]
        pub checkpoints: Vec<SessionCheckpoint>,
        /// ID of the parent session this was forked from (via /fork).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_session_id: Option<String>,
        /// Message index in the parent session at which this fork was created.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fork_point_message_index: Option<usize>,
    }

    impl ConversationSession {
        pub fn new(model: String) -> Self {
            let now = chrono::Utc::now();
            Self {
                id: uuid::Uuid::new_v4().to_string(),
                created_at: now,
                updated_at: now,
                messages: vec![],
                model,
                effort: None,
                title: None,
                working_dir: None,
                project_root: None,
                tags: vec![],
                branch_from: None,
                branch_at_message: None,
                remote_session_url: None,
                total_cost: 0.0,
                total_tokens: 0,
                checkpoints: vec![],
                parent_session_id: None,
                fork_point_message_index: None,
            }
        }

        pub fn add_message(&mut self, message: Message) {
            self.messages.push(message);
            self.updated_at = chrono::Utc::now();
        }

        pub fn message_count(&self) -> usize {
            self.messages.len()
        }

        #[allow(dead_code)]
        pub fn last_user_message(&self) -> Option<&Message> {
            self.messages
                .iter()
                .rev()
                .find(|m| m.role == crate::types::Role::User)
        }
    }

    // -------------------------------------------------------------------------
    // Checkpoint helpers (synchronous, operate on a mutable session in-memory)
    // -------------------------------------------------------------------------

    /// Create a checkpoint at the current end of the session's message list.
    /// The checkpoint captures all messages currently in the session.
    #[allow(dead_code)]
    pub fn create_checkpoint(session: &mut ConversationSession, label: Option<&str>) {
        let idx = session.messages.len();
        let checkpoint = SessionCheckpoint {
            message_idx: idx,
            label: label.map(|s| s.to_string()),
            created_at: chrono::Utc::now(),
            snapshot: session.messages.clone(),
        };
        session.checkpoints.push(checkpoint);
        session.updated_at = chrono::Utc::now();
    }

    /// Restore the session's messages to those saved in checkpoint `idx`.
    ///
    /// Returns the messages that were replaced (i.e. the messages discarded by
    /// the rewind).  The session's `messages` field is replaced with the
    /// checkpoint snapshot; `updated_at` is refreshed.
    ///
    /// # Panics
    /// Panics if `idx` is out of bounds (i.e. >= `session.checkpoints.len()`).
    #[allow(dead_code)]
    pub fn restore_checkpoint(session: &mut ConversationSession, idx: usize) -> Vec<Message> {
        let snapshot = session.checkpoints[idx].snapshot.clone();
        let replaced = std::mem::replace(&mut session.messages, snapshot);
        session.updated_at = chrono::Utc::now();
        replaced
    }

    // -------------------------------------------------------------------------
    // Persistent storage helpers
    // -------------------------------------------------------------------------

    /// Save a session: transcript messages first, then the metadata record.
    pub async fn save_session(session: &ConversationSession) -> anyhow::Result<()> {
        crate::session_store::save_session(session).await
    }

    /// Point an existing session record at `model`.
    ///
    /// A provider switch inside the query loop (its own tool-call cap, or the
    /// configured fallback after an output cap) must survive a restart: resume
    /// restores [`ConversationSession::model`] into the query config, so the
    /// provider that continued the task is the one that keeps running it.
    ///
    /// Returns `Ok(false)` when no record exists yet. The owner (CLI/TUI) saves
    /// the session on its own schedule; creating one here would race its id,
    /// timestamps and message list.
    pub async fn update_session_model(id: &str, model: &str) -> anyhow::Result<bool> {
        crate::session_store::update_session_model(id, model).await
    }

    /// Load a specific session by ID.
    pub async fn load_session(id: &str) -> anyhow::Result<ConversationSession> {
        crate::session_store::load_session(id).await
    }

    /// List all sessions, sorted by most-recently-updated first.
    pub async fn list_sessions() -> Vec<ConversationSession> {
        crate::session_store::list_all_sessions().await
    }

    /// Delete a session by ID (record, project transcripts, and search rows).
    pub async fn delete_session(id: &str) -> anyhow::Result<()> {
        crate::session_store::delete_session(id).await
    }

    /// Delete sessions older than the given age threshold.
    /// Returns the number of sessions deleted.
    #[allow(dead_code)]
    pub async fn prune_sessions(older_than: chrono::Duration) -> anyhow::Result<usize> {
        let cutoff = chrono::Utc::now() - older_than;
        let sessions = list_sessions().await;
        let mut deleted = 0;
        for session in &sessions {
            if session.updated_at < cutoff {
                delete_session(&session.id).await?;
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// Check if a session should be auto-compacted on resume.
    /// Returns true if:
    /// - Session inactive >30 minutes, OR
    /// - Context usage >80% of window
    pub fn should_auto_compact_on_resume(
        session: &ConversationSession,
        context_window: u64,
    ) -> bool {
        use chrono::Utc;

        // Check time since last update
        let inactive_duration = Utc::now() - session.updated_at;
        if inactive_duration > chrono::Duration::minutes(30) {
            return true;
        }

        // Check token usage (estimate from message count)
        // Rough estimate: each message ~500 tokens on average
        let estimated_tokens = session.messages.len() as u64 * 500;
        context_window > 0 && estimated_tokens as f64 / context_window as f64 > 0.8
    }

    /// Rename (set the title of) a session.
    #[allow(dead_code)]
    pub async fn rename_session(id: &str, new_title: &str) -> anyhow::Result<()> {
        crate::session_store::rename_session(id, new_title).await
    }

    /// Add a tag to a session (idempotent — duplicate tags are ignored).
    pub async fn tag_session(id: &str, tag: &str) -> anyhow::Result<()> {
        let mut session = load_session(id).await?;
        let tag_str = tag.to_string();
        if !session.tags.contains(&tag_str) {
            session.tags.push(tag_str);
            session.updated_at = chrono::Utc::now();
            save_session(&session).await?;
        }
        Ok(())
    }

    /// Remove a tag from a session (no-op if tag is not present).
    pub async fn untag_session(id: &str, tag: &str) -> anyhow::Result<()> {
        let mut session = load_session(id).await?;
        let before_len = session.tags.len();
        session.tags.retain(|t| t != tag);
        if session.tags.len() != before_len {
            session.updated_at = chrono::Utc::now();
            save_session(&session).await?;
        }
        Ok(())
    }

    /// Create a new session that is a branch of `source_id` at message index
    /// `at_message_idx`.  The new session starts with messages
    /// `[0, at_message_idx)` copied from the source.
    pub async fn branch_session(
        source_id: &str,
        at_message_idx: usize,
        new_title: Option<&str>,
    ) -> anyhow::Result<ConversationSession> {
        let source = load_session(source_id).await?;
        let clamped_idx = at_message_idx.min(source.messages.len());
        let now = chrono::Utc::now();
        let branched = ConversationSession {
            id: uuid::Uuid::new_v4().to_string(),
            created_at: now,
            updated_at: now,
            messages: source.messages[..clamped_idx].to_vec(),
            model: source.model.clone(),
            effort: source.effort,
            title: new_title
                .map(|t| t.to_string())
                .or_else(|| source.title.as_ref().map(|t| format!("{} (branch)", t))),
            working_dir: source.working_dir.clone(),
            project_root: source.project_root.clone(),
            tags: source.tags.clone(),
            branch_from: Some(source_id.to_string()),
            branch_at_message: Some(clamped_idx),
            remote_session_url: None,
            total_cost: 0.0,
            total_tokens: 0,
            checkpoints: vec![],
            parent_session_id: None,
            fork_point_message_index: None,
        };
        save_session(&branched).await?;
        Ok(branched)
    }

    /// Search sessions whose title or tags contain `query` (case-insensitive
    /// substring match).  Results are sorted by `updated_at` descending.
    pub async fn search_sessions(query: &str) -> Vec<ConversationSession> {
        let lower_query = query.to_lowercase();
        let all = list_sessions().await;
        all.into_iter()
            .filter(|s| {
                s.title
                    .as_ref()
                    .is_some_and(|title| title.to_lowercase().contains(&lower_query))
                    || s.tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&lower_query))
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::ConversationSession;
        use super::{load_session, save_session, update_session_model};

        /// Restores `$CLAWDE_HOME` on drop so a failed assertion cannot leak the
        /// scratch home into another test. Only captures the value; the test
        /// holds the env lock while it mutates.
        struct SavedHome(Option<std::ffi::OsString>);

        impl SavedHome {
            fn capture() -> Self {
                Self(std::env::var_os("CLAWDE_HOME"))
            }
        }

        impl Drop for SavedHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("CLAWDE_HOME", value),
                    None => std::env::remove_var("CLAWDE_HOME"),
                }
            }
        }

        // Sync test + `block_on` (the pattern the settings tests use): the std
        // env guard must not be held across an await point, and the crate's
        // canonical lock is a std mutex.
        #[test]
        fn update_session_model_persists_the_switch_for_resume() {
            // `sessions_dir()` resolves through `config_dir()`, which only the
            // `$CLAWDE_HOME` override redirects, so pin it at a scratch home:
            // the real `~/.clawde/sessions` must not see this record.
            let _lock = crate::paths::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let scratch = tempfile::tempdir().expect("scratch home");
            let _saved_home = SavedHome::capture();
            std::env::set_var("CLAWDE_HOME", scratch.path());
            let runtime = tokio::runtime::Runtime::new().expect("test runtime");

            runtime.block_on(async {
                let id = format!("update-model-{}", uuid::Uuid::new_v4());
                let mut session = ConversationSession::new("initial/model".to_string());
                session.id = id.clone();
                save_session(&session).await.expect("save session");

                assert!(
                    update_session_model(&id, "groq/llama-3.3-70b-versatile")
                        .await
                        .expect("update model"),
                    "an existing record must be updated"
                );
                let reloaded = load_session(&id).await.expect("reload session");
                assert_eq!(reloaded.model, "groq/llama-3.3-70b-versatile");
                assert_eq!(reloaded.messages.len(), session.messages.len());

                assert!(
                    !update_session_model("no-such-session-record", "x/y")
                        .await
                        .expect("missing record"),
                    "a missing record must not be created"
                );
            });
        }
    }
}

// ---------------------------------------------------------------------------
// cost module
// ---------------------------------------------------------------------------
pub mod cost {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    /// Free upstream provider IDs used in the free provider system.
    ///
    /// These overlap with providers that appear in `api_key_env_vars_for_provider`.
    /// When adding a provider to one, check whether it also belongs in the other.
    /// Keep in sync with `AuthStore::is_free_upstream`.
    const FREE_UPSTREAM_IDS: &[&str] = &[
        "github-copilot",
        "nvidia",
        "google",
        "cloudflare",
        "groq",
        "zai",
        "openrouter",
    ];

    /// Check if a model name is an upstream-prefixed free model (e.g., "groq/llama-3.3-70b-versatile").
    fn is_free_upstream_model(model: &str) -> bool {
        for upstream_id in FREE_UPSTREAM_IDS {
            if model.starts_with(&format!("{}/", upstream_id)) {
                return true;
            }
        }
        false
    }

    /// Local inference server providers. Their model ids are bare server tags
    /// (for example `ornith:tuned-32k`), so pricing must use the provider id
    /// rather than trying to recognize the model name.
    const LOCAL_PROVIDER_IDS: &[&str] = &[
        "ollama",
        "lmstudio",
        "lm-studio",
        "llamacpp",
        "llama-cpp",
        "llama-server",
    ];

    /// Per-model pricing tiers (USD per million tokens).
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct ModelPricing {
        pub input_per_mtk: f64,
        pub output_per_mtk: f64,
        pub cache_creation_per_mtk: f64,
        pub cache_read_per_mtk: f64,
    }

    impl ModelPricing {
        /// Pricing for Claude Opus 4 family.
        pub const OPUS: Self = Self {
            input_per_mtk: 15.0,
            output_per_mtk: 75.0,
            cache_creation_per_mtk: 18.75,
            cache_read_per_mtk: 1.5,
        };

        /// Pricing for Claude Sonnet 4 family.
        pub const SONNET: Self = Self {
            input_per_mtk: 3.0,
            output_per_mtk: 15.0,
            cache_creation_per_mtk: 3.75,
            cache_read_per_mtk: 0.3,
        };

        /// Pricing for Claude Haiku family.
        pub const HAIKU: Self = Self {
            input_per_mtk: 0.80,
            output_per_mtk: 4.0,
            cache_creation_per_mtk: 1.0,
            cache_read_per_mtk: 0.08,
        };

        /// Free model pricing (no cost).
        pub const FREE: Self = Self {
            input_per_mtk: 0.0,
            output_per_mtk: 0.0,
            cache_creation_per_mtk: 0.0,
            cache_read_per_mtk: 0.0,
        };

        /// Pricing for a model that has not been identified yet: nothing owed.
        ///
        /// Clawde runs on free upstreams, so an unpriced session costs $0.
        /// Guessing a paid tier here is how a free provider came to advertise a
        /// nonzero dollar cost: `CostTracker::new()` started on [`Self::OPUS`],
        /// so every path that never called `set_model` billed free traffic at
        /// $15/$75 per Mtok. Name a paid tier explicitly, as [`Self::OPUS`]
        /// does, when a call site really knows it is pricing one.
        #[allow(dead_code)]
        pub fn default_pricing() -> Self {
            Self::default()
        }

        /// Whether a provider is a dedicated local inference server.
        pub fn is_local_provider(provider_id: &str) -> bool {
            LOCAL_PROVIDER_IDS.contains(&provider_id)
        }

        /// Whether traffic for this provider is never billed per token: the
        /// free composite or a dedicated local inference server.
        pub fn is_unmetered_provider(provider_id: &str) -> bool {
            provider_id == "free" || Self::is_local_provider(provider_id)
        }

        fn is_zero_cost_model_name(model: &str) -> bool {
            model.ends_with("-free")
                || model.starts_with("free/")
                || is_free_upstream_model(model)
                || model.split_once('/').is_some_and(|(provider, rest)| {
                    !rest.trim().is_empty() && Self::is_local_provider(provider)
                })
        }

        /// Pricing lookup for budget enforcement. Returns `None` for models
        /// whose rates are not known, so a USD cap fails closed instead of
        /// silently treating them as free. Free catalog/local models are
        /// explicit `$0` pricing.
        pub fn try_for_model(model: &str) -> Option<Self> {
            if Self::is_zero_cost_model_name(model) {
                return Some(Self::FREE);
            }
            if model.contains("opus") {
                Some(Self::OPUS)
            } else if model.contains("haiku") {
                Some(Self::HAIKU)
            } else if model.contains("sonnet") {
                Some(Self::SONNET)
            } else {
                None
            }
        }

        /// Provider-aware budget pricing. Local providers are always `$0`,
        /// even when the configured model is a bare server tag.
        pub fn try_for_provider_model(provider_id: &str, model: &str) -> Option<Self> {
            if Self::is_local_provider(provider_id) {
                Some(Self::FREE)
            } else {
                Self::try_for_model(model)
            }
        }

        /// Pick pricing based on model name substring matching.
        pub fn for_model(model: &str) -> Self {
            if Self::is_zero_cost_model_name(model) {
                Self::FREE
            } else if model.contains("opus") {
                Self::OPUS
            } else if model.contains("haiku") {
                Self::HAIKU
            } else {
                // Unknown non-local model names default to Sonnet pricing.
                Self::SONNET
            }
        }

        /// Provider-aware display pricing. Dedicated local providers are
        /// `$0` even when their model ids are bare tags such as
        /// `ornith:tuned-32k`; other providers fall back to model-name pricing.
        pub fn for_provider_model(provider_id: &str, model: &str) -> Self {
            if Self::is_local_provider(provider_id) {
                Self::FREE
            } else {
                Self::for_model(model)
            }
        }
    }

    impl Default for ModelPricing {
        // Unpriced means free — see `ModelPricing::default_pricing`.
        fn default() -> Self {
            Self::FREE
        }
    }

    /// Thread-safe, lock-free cost tracker that accumulates token usage.
    #[derive(Debug, Default)]
    pub struct CostTracker {
        input_tokens: AtomicU64,
        output_tokens: AtomicU64,
        cache_creation_tokens: AtomicU64,
        cache_read_tokens: AtomicU64,
        pricing: parking_lot::RwLock<ModelPricing>,
    }

    // A tracker with no model set prices at $0: an unset model is an unknown
    // model, and an unknown model on a free-only product owes nothing. Use
    // `set_model` to price a model that is actually known.
    impl CostTracker {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                pricing: parking_lot::RwLock::new(ModelPricing::default()),
                ..Default::default()
            })
        }

        pub fn with_model(model: &str) -> Arc<Self> {
            Arc::new(Self {
                pricing: parking_lot::RwLock::new(ModelPricing::for_model(model)),
                ..Default::default()
            })
        }

        pub fn set_model(&self, model: &str) {
            *self.pricing.write() = ModelPricing::for_model(model);
        }

        /// Price the tracker from both the active provider and model id.
        /// Use this when the caller knows the provider: local providers are
        /// unmetered even for bare model tags.
        pub fn set_provider_model(&self, provider_id: &str, model: &str) {
            *self.pricing.write() = ModelPricing::for_provider_model(provider_id, model);
        }

        pub fn add_usage(&self, input: u64, output: u64, cache_creation: u64, cache_read: u64) {
            self.input_tokens.fetch_add(input, Ordering::Relaxed);
            self.output_tokens.fetch_add(output, Ordering::Relaxed);
            self.cache_creation_tokens
                .fetch_add(cache_creation, Ordering::Relaxed);
            self.cache_read_tokens
                .fetch_add(cache_read, Ordering::Relaxed);
        }

        pub fn total_cost_usd(&self) -> f64 {
            let pricing = *self.pricing.read();
            let input = self.input_tokens.load(Ordering::Relaxed) as f64;
            let output = self.output_tokens.load(Ordering::Relaxed) as f64;
            let cache_creation = self.cache_creation_tokens.load(Ordering::Relaxed) as f64;
            let cache_read = self.cache_read_tokens.load(Ordering::Relaxed) as f64;

            (input * pricing.input_per_mtk
                + output * pricing.output_per_mtk
                + cache_creation * pricing.cache_creation_per_mtk
                + cache_read * pricing.cache_read_per_mtk)
                / 1_000_000.0
        }

        pub fn total_tokens(&self) -> u64 {
            self.input_tokens.load(Ordering::Relaxed)
                + self.output_tokens.load(Ordering::Relaxed)
                + self.cache_creation_tokens.load(Ordering::Relaxed)
                + self.cache_read_tokens.load(Ordering::Relaxed)
        }

        pub fn input_tokens(&self) -> u64 {
            self.input_tokens.load(Ordering::Relaxed)
        }

        pub fn output_tokens(&self) -> u64 {
            self.output_tokens.load(Ordering::Relaxed)
        }

        pub fn cache_creation_tokens(&self) -> u64 {
            self.cache_creation_tokens.load(Ordering::Relaxed)
        }

        pub fn cache_read_tokens(&self) -> u64 {
            self.cache_read_tokens.load(Ordering::Relaxed)
        }

        /// Produce a human-readable summary string, e.g. for display in the TUI.
        pub fn summary(&self) -> String {
            let cost = self.total_cost_usd();
            let total = self.total_tokens();
            if cost == 0.0 {
                format!("{} tokens ($0.00)", total)
            } else if cost < 0.01 {
                format!("{} tokens (<$0.01)", total)
            } else {
                format!("{} tokens (${:.2})", total, cost)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// hooks module
// ---------------------------------------------------------------------------
pub mod hooks {
    use crate::config::{HookEntry, HookEvent};
    use serde_json::Value;
    use std::collections::HashMap;
    use std::path::Path;
    use tracing::{debug, warn};

    /// Context passed to hook commands via stdin as JSON.
    #[derive(Debug, serde::Serialize)]
    pub struct HookContext {
        pub event: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub tool_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub tool_input: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub tool_output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub is_error: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub session_id: Option<String>,
        /// Turn observability surfaced to hooks: the concrete composite
        /// upstream that served the turn, the effective model, generation
        /// wall-clock elapsed, session cost, and fallback/retry signals.
        /// Populated on Stop hooks; absent on tool hooks.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub upstream_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub elapsed_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub cost_usd: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub fallback_used: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub retries: Option<u32>,
    }

    /// Result of running a hook.
    #[derive(Debug)]
    pub enum HookOutcome {
        /// Hook ran and allowed execution to continue.
        Allowed,
        /// Hook ran and blocked execution (blocking hook with non-zero exit).
        Blocked(String),
        /// Hook produced modified output (stdout of the hook command).
        Modified(String),
    }

    /// Run all hooks registered for the given event. Returns the first blocking
    /// result if any hook blocks, otherwise `Allowed`.
    pub async fn run_hooks(
        hooks: &HashMap<HookEvent, Vec<HookEntry>>,
        event: HookEvent,
        ctx: &HookContext,
        working_dir: &Path,
    ) -> HookOutcome {
        let Some(entries) = hooks.get(&event) else {
            return HookOutcome::Allowed;
        };

        let ctx_json = match serde_json::to_string(ctx) {
            Ok(j) => j,
            Err(e) => {
                // debug: hook failures are surfaced as HookError transcript
                // attachments; warn! here would clobber the TUI mid-turn.
                debug!("Failed to serialize hook context: {}", e);
                return HookOutcome::Allowed;
            }
        };

        for entry in entries {
            // Apply tool filter if set
            if let Some(ref filter) = entry.tool_filter {
                if let Some(ref tool) = ctx.tool_name {
                    if !filter.is_empty() && filter != tool && filter != "*" {
                        continue;
                    }
                }
            }

            debug!(command = %entry.command, event = ?event, "Running hook");

            let result = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
                .args(if cfg!(windows) {
                    ["/C", &entry.command]
                } else {
                    ["-c", &entry.command]
                })
                .current_dir(working_dir)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn();

            let mut child = match result {
                Ok(c) => c,
                Err(e) => {
                    // Kept at warn! deliberately: a hook that cannot spawn (e.g.
                    // missing/typo'd executable) is a user config error that
                    // otherwise surfaces nowhere — there is no HookError
                    // attachment on this path.
                    warn!(command = %entry.command, error = %e, "Failed to spawn hook");
                    continue;
                }
            };

            // Write context JSON to stdin
            if let Some(mut stdin) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(ctx_json.as_bytes()).await;
            }

            let output = match child.wait_with_output().await {
                Ok(o) => o,
                Err(e) => {
                    // debug: surfaced via HookError attachments; warn! would
                    // clobber the TUI alternate screen mid-turn.
                    debug!(command = %entry.command, error = %e, "Hook wait failed");
                    continue;
                }
            };

            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let exit_ok = output.status.success();

            if !exit_ok && entry.blocking {
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                let reason = if !stderr.is_empty() { stderr } else { stdout };
                return HookOutcome::Blocked(format!(
                    "Hook '{}' blocked execution: {}",
                    entry.command,
                    reason.trim()
                ));
            }

            if !stdout.trim().is_empty() {
                return HookOutcome::Modified(stdout.trim().to_string());
            }
        }

        HookOutcome::Allowed
    }
}

// ---------------------------------------------------------------------------
// oauth module
// ---------------------------------------------------------------------------

/// OAuth 2.0 PKCE authentication support.
///
/// Supports two login paths mirroring the TypeScript implementation:
/// - **Console** (`org:create_api_key` scope): exchanges access token for an API key.
/// - **Claude.ai** (`user:inference` scope): uses the access token as a Bearer credential.
pub mod oauth {
    use serde::{Deserialize, Serialize};

    // ---- Production OAuth endpoints & constants ----

    // Claude Code client ID, used in stealth-impersonation mode (see
    // `clawde_core::oauth_config` for the matching request-time headers and
    // system-prompt prefix wired into `clawde_api::AnthropicClient`).
    pub const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
    pub const CONSOLE_AUTHORIZE_URL: &str = "https://platform.claude.com/oauth/authorize";
    pub const CLAUDE_AI_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
    pub const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
    pub const API_KEY_URL: &str = "https://api.anthropic.com/api/oauth/claude_cli/create_api_key";
    pub const MANUAL_REDIRECT_URL: &str = "https://platform.claude.com/oauth/code/callback";
    pub const CLAUDEAI_SUCCESS_URL: &str =
        "https://platform.claude.com/oauth/code/success?app=claude-code";
    pub const CONSOLE_SUCCESS_URL: &str = "https://platform.claude.com/buy_credits\
        ?returnUrl=/oauth/code/success%3Fapp%3Dclaude-code";

    /// All scopes requested during login (union of Console + Claude.ai scopes).
    pub const ALL_SCOPES: &[&str] = &[
        "org:create_api_key",
        "user:profile",
        "user:inference",
        "user:sessions:claude_code",
        "user:mcp_servers",
        "user:file_upload",
    ];

    /// Scope that identifies a Claude.ai subscription token (uses Bearer auth).
    pub const CLAUDE_AI_INFERENCE_SCOPE: &str = "user:inference";

    // ---- Stored token struct ----

    /// Persisted OAuth tokens (saved to `~/.clawde/oauth_tokens.json`).
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct OAuthTokens {
        pub access_token: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub refresh_token: Option<String>,
        /// Unix timestamp in milliseconds when the access token expires.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub expires_at_ms: Option<i64>,
        pub scopes: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub account_uuid: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub organization_uuid: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub subscription_type: Option<String>,
        /// API key created for Console-flow users (exchanged from access token).
        #[serde(skip_serializing_if = "Option::is_none")]
        pub api_key: Option<String>,
    }

    impl OAuthTokens {
        /// Returns true if the token requires Bearer-style authorization
        /// (i.e. Claude.ai subscription with `user:inference` scope).
        pub fn uses_bearer_auth(&self) -> bool {
            self.scopes.iter().any(|s| s == CLAUDE_AI_INFERENCE_SCOPE)
        }

        /// The credential to present to the Anthropic API:
        /// - Console flow: the stored `api_key` (sk-ant-…)
        /// - Claude.ai flow: the `access_token` itself (Bearer)
        pub fn effective_credential(&self) -> Option<&str> {
            if self.uses_bearer_auth() {
                if self.access_token.is_empty() {
                    None
                } else {
                    Some(&self.access_token)
                }
            } else {
                self.api_key.as_deref()
            }
        }

        /// True if the access token has passed (or is within 5 minutes of) its expiry.
        pub fn is_expired(&self) -> bool {
            if let Some(exp) = self.expires_at_ms {
                let buffer_ms: i64 = 5 * 60 * 1000;
                let now_ms = chrono::Utc::now().timestamp_millis();
                (now_ms + buffer_ms) >= exp
            } else {
                false
            }
        }

        /// Legacy token file path — kept for backward-compat reads when no
        /// account registry exists yet. New writes go to per-account dirs.
        pub fn token_file_path() -> std::path::PathBuf {
            crate::config::Settings::config_dir().join("oauth_tokens.json")
        }

        /// Save tokens for a specific account profile under
        /// `~/.clawde/accounts/anthropic/<profile_id>/oauth_tokens.json`.
        pub async fn save_for_profile(&self, profile_id: &str) -> anyhow::Result<()> {
            let path = crate::accounts::anthropic_token_path(profile_id);
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
                crate::accounts::set_user_only_dir_perms(parent);
            }
            tokio::fs::write(&path, serde_json::to_string_pretty(self)?).await?;
            // These are live OAuth access + refresh tokens — never leave them
            // world/group readable (issue #212).
            crate::accounts::set_user_only_perms(&path);
            Ok(())
        }

        /// Load tokens for a specific account profile, or `None` if missing.
        pub async fn load_for_profile(profile_id: &str) -> Option<Self> {
            let path = crate::accounts::anthropic_token_path(profile_id);
            let content = tokio::fs::read_to_string(&path).await.ok()?;
            serde_json::from_str(&content).ok()
        }

        /// Save these tokens, register/refresh a profile in the account
        /// registry, and mark it active. Returns the profile id used.
        ///
        /// If `label` is None, derives the id from email/account_uuid.
        pub async fn save_and_register(&self, label: Option<&str>) -> anyhow::Result<String> {
            use crate::accounts::{
                ensure_unique_profile_id, slugify_profile_id, AccountProfile, AccountRegistry,
                PROVIDER_ANTHROPIC,
            };

            let mut registry = AccountRegistry::load();

            // Identity-aware id resolution: if a profile with the same email
            // or account_uuid already exists, reuse it instead of stacking
            // duplicates.
            let existing_id = registry
                .list(PROVIDER_ANTHROPIC)
                .into_iter()
                .find(|p| {
                    (self.email.is_some() && p.email == self.email)
                        || (self.account_uuid.is_some() && p.account_id == self.account_uuid)
                })
                .map(|p| p.id);

            let id = if let Some(id) = existing_id {
                id
            } else if let Some(label) = label {
                ensure_unique_profile_id(&registry, PROVIDER_ANTHROPIC, label)
            } else {
                let base = self
                    .email
                    .as_deref()
                    .map(|e| e.split('@').next().unwrap_or(e).to_string())
                    .or_else(|| self.account_uuid.clone())
                    .unwrap_or_else(|| "account".to_string());
                ensure_unique_profile_id(&registry, PROVIDER_ANTHROPIC, &base)
            };

            self.save_for_profile(&id).await?;

            let profile = AccountProfile {
                id: id.clone(),
                label: label.map(slugify_profile_id),
                email: self.email.clone(),
                account_id: self.account_uuid.clone(),
                organization_uuid: self.organization_uuid.clone(),
                subscription_tier: self.subscription_type.clone(),
                added_at: None,
                last_selected_at: None,
            };
            registry.upsert(PROVIDER_ANTHROPIC, profile, true)?;
            Ok(id)
        }

        /// Save (active profile, or new profile if registry empty) — back-compat
        /// shim for callers that don't think in terms of profiles.
        pub async fn save(&self) -> anyhow::Result<()> {
            let registry = crate::accounts::AccountRegistry::load();
            if let Some(active) = registry.active(crate::accounts::PROVIDER_ANTHROPIC) {
                self.save_for_profile(active).await
            } else {
                // No registry yet — register as a new profile.
                self.save_and_register(None).await.map(|_| ())
            }
        }

        /// Load tokens for the active anthropic profile. Falls back to the
        /// legacy `~/.clawde/oauth_tokens.json` (auto-migrating it into a
        /// "default" profile on first read) if no registry exists.
        pub async fn load() -> Option<Self> {
            let mut registry = crate::accounts::AccountRegistry::load();

            if let Some(active) = registry.active(crate::accounts::PROVIDER_ANTHROPIC) {
                if let Some(t) = Self::load_for_profile(active).await {
                    return Some(t);
                }
            }

            // Fallback: legacy single-file storage. Migrate on the spot.
            let legacy = Self::token_file_path();
            if legacy.exists() {
                let content = tokio::fs::read_to_string(&legacy).await.ok()?;
                let tokens: Self = serde_json::from_str(&content).ok()?;
                // Best-effort migration: register under a derived id.
                if let Ok(id) = tokens.save_and_register(None).await {
                    let _ = tokio::fs::remove_file(&legacy).await;
                    // refresh active pointer
                    let _ = registry.switch_to(crate::accounts::PROVIDER_ANTHROPIC, &id);
                }
                return Some(tokens);
            }
            None
        }

        /// Clear credentials for the active profile (or all credentials if
        /// `purge_all` is true) and drop the profile from the registry.
        pub async fn clear() -> anyhow::Result<()> {
            let mut registry = crate::accounts::AccountRegistry::load();
            if let Some(active) = registry
                .active(crate::accounts::PROVIDER_ANTHROPIC)
                .map(String::from)
            {
                registry.remove(crate::accounts::PROVIDER_ANTHROPIC, &active)?;
            }
            // Also remove any legacy file.
            let legacy = Self::token_file_path();
            if legacy.exists() {
                tokio::fs::remove_file(&legacy).await?;
            }
            Ok(())
        }
    }

    // ---- PKCE helpers ----

    /// Generate a 32-byte random code verifier, base64url-encoded (no padding).
    pub fn generate_code_verifier() -> String {
        use base64::Engine;
        let mut bytes = [0u8; 32];
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        bytes[..16].copy_from_slice(u1.as_bytes());
        bytes[16..].copy_from_slice(u2.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// Derive the PKCE code challenge from a verifier: BASE64URL(SHA256(verifier)).
    pub fn generate_code_challenge(verifier: &str) -> String {
        use base64::Engine;
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(verifier.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash)
    }

    /// Generate a random OAuth state parameter for CSRF protection.
    pub fn generate_state() -> String {
        use base64::Engine;
        let mut bytes = [0u8; 32];
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        bytes[..16].copy_from_slice(u1.as_bytes());
        bytes[16..].copy_from_slice(u2.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    // ---- URL builder ----

    /// Build an OAuth authorization URL with all required PKCE parameters.
    pub fn build_auth_url(
        authorize_base: &str,
        code_challenge: &str,
        state: &str,
        callback_port: u16,
        is_manual: bool,
    ) -> String {
        let mut u = url::Url::parse(authorize_base).expect("valid OAuth authorize base URL");
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("code", "true"); // tells the login page to show Claude Max upsell
            q.append_pair("client_id", CLIENT_ID);
            q.append_pair("response_type", "code");
            let redirect = if is_manual {
                MANUAL_REDIRECT_URL.to_string()
            } else {
                format!("http://localhost:{}/callback", callback_port)
            };
            q.append_pair("redirect_uri", &redirect);
            q.append_pair("scope", &ALL_SCOPES.join(" "));
            q.append_pair("code_challenge", code_challenge);
            q.append_pair("code_challenge_method", "S256");
            q.append_pair("state", state);
        }
        u.to_string()
    }

    /// Active OAuth account `(account_uuid, has_premium)` from
    /// `/api/oauth/profile`. `has_premium` (Claude Max or extra-usage) gates the
    /// `context-1m` / `mid-conversation-system` betas. Falls back to the token's
    /// stored `account_uuid` if the profile call fails; `None` if no token.
    pub async fn current_anthropic_account_meta() -> Option<(String, bool)> {
        let tokens = OAuthTokens::load().await?;
        let token = tokens.access_token.clone();
        let stored_uuid = tokens.account_uuid.clone();

        let fetched = async {
            let cfg = crate::oauth_config::get_oauth_config();
            let url = format!("{}/api/oauth/profile", cfg.base_api_url);
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .ok()?;
            let resp = client
                .get(&url)
                .header("Authorization", format!("Bearer {token}"))
                .header("anthropic-beta", "oauth-2025-04-20")
                .header("content-type", "application/json")
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let v: serde_json::Value = resp.json().await.ok()?;
            let uuid = v["account"]["uuid"].as_str()?.to_string();
            let has_max = v["account"]["has_claude_max"].as_bool().unwrap_or(false);
            let has_extra = v["organization"]["has_extra_usage_enabled"]
                .as_bool()
                .unwrap_or(false);
            Some((uuid, has_max || has_extra))
        }
        .await;

        fetched.or_else(|| stored_uuid.map(|u| (u, false)))
    }
}

// Re-export OAuthTokens at crate root for convenience
pub use oauth::OAuthTokens;

// ---------------------------------------------------------------------------
// New modules: keybindings, voice, analytics, lsp, team_memory_sync,
//              system_prompt, memdir, oauth_config
// ---------------------------------------------------------------------------
pub mod accounts;
pub mod analytics;
pub mod bash_classifier;
pub mod codex_oauth;
pub mod effort;
pub mod feature_gates;
pub mod gateway_service;
pub mod import_config;
pub mod keybindings;
pub mod keywords;
pub mod lsp;
pub mod mcp_trust;
pub mod memdir;
pub mod migrations;
pub mod oauth_config;
pub mod output_styles;
pub mod paths;
pub mod pending_writes;
pub mod prompt_history;
pub mod prompt_templates;
pub mod ps_classifier;
pub mod session_tracing;
pub mod system_prompt;
pub mod team_memory_sync;
pub mod tips;
pub mod vault;
pub mod voice;

// ---------------------------------------------------------------------------
// tasks module — background task registry
// ---------------------------------------------------------------------------
pub mod tasks {
    use chrono::{DateTime, Utc};
    use dashmap::DashMap;
    use once_cell::sync::Lazy;
    use serde::{Deserialize, Serialize};
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;

    /// Current status of a background task.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub enum TaskStatus {
        Running,
        Completed,
        Failed(String),
        Cancelled,
    }

    impl std::fmt::Display for TaskStatus {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                TaskStatus::Running => write!(f, "running"),
                TaskStatus::Completed => write!(f, "completed"),
                TaskStatus::Failed(reason) => write!(f, "failed: {}", reason),
                TaskStatus::Cancelled => write!(f, "cancelled"),
            }
        }
    }

    /// A single background task tracked by the registry.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct BackgroundTask {
        /// Unique identifier for the task.
        pub id: String,
        /// Human-readable name / description.
        pub name: String,
        /// Current execution status.
        pub status: TaskStatus,
        /// When the task was registered.
        pub started_at: DateTime<Utc>,
        /// When the task finished (completed, failed, or cancelled).
        pub completed_at: Option<DateTime<Utc>>,
        /// Lines of output produced by the task.
        pub output: Vec<String>,
        /// OS process ID, if applicable.
        pub pid: Option<u32>,
        /// Cancellation token for the task's in-process work loop. Signalling it
        /// stops the running loop (e.g. a background sub-agent). Not persisted —
        /// it holds no meaningful state across (de)serialization.
        #[serde(skip)]
        pub cancel_token: Option<CancellationToken>,
    }

    impl BackgroundTask {
        /// Create a new running task with the given name.
        pub fn new(name: impl Into<String>) -> Self {
            Self {
                id: Uuid::new_v4().to_string(),
                name: name.into(),
                status: TaskStatus::Running,
                started_at: Utc::now(),
                completed_at: None,
                output: Vec::new(),
                pid: None,
                cancel_token: None,
            }
        }

        /// Return `true` if the task is still running.
        #[allow(dead_code)]
        pub fn is_running(&self) -> bool {
            matches!(self.status, TaskStatus::Running)
        }
    }

    /// Thread-safe registry of background tasks.
    pub struct TaskRegistry {
        tasks: Arc<DashMap<String, BackgroundTask>>,
    }

    impl TaskRegistry {
        /// Create a new empty registry.
        pub fn new() -> Self {
            Self {
                tasks: Arc::new(DashMap::new()),
            }
        }

        /// Register a new task.  Returns the assigned task ID.
        pub fn register(&self, task: BackgroundTask) -> String {
            let id = task.id.clone();
            self.tasks.insert(id.clone(), task);
            id
        }

        /// Update the status of a task.  No-op if the ID is unknown.
        pub fn update_status(&self, id: &str, status: TaskStatus) {
            if let Some(mut entry) = self.tasks.get_mut(id) {
                let is_terminal = !matches!(status, TaskStatus::Running);
                entry.status = status;
                if is_terminal && entry.completed_at.is_none() {
                    entry.completed_at = Some(Utc::now());
                }
            }
        }

        /// Append a line of output to an existing task.  No-op if unknown.
        pub fn append_output(&self, id: &str, line: &str) {
            if let Some(mut entry) = self.tasks.get_mut(id) {
                entry.output.push(line.to_string());
            }
        }

        /// Look up a task by ID.
        pub fn get(&self, id: &str) -> Option<BackgroundTask> {
            self.tasks.get(id).map(|e| e.clone())
        }

        /// Return a snapshot of all tasks, ordered by `started_at` ascending.
        pub fn list(&self) -> Vec<BackgroundTask> {
            let mut tasks: Vec<BackgroundTask> =
                self.tasks.iter().map(|e| e.value().clone()).collect();
            tasks.sort_by_key(|t| t.started_at);
            tasks
        }

        /// Mark a task as `Completed`.  No-op if unknown or already terminal.
        pub fn complete(&self, id: &str) {
            self.update_status(id, TaskStatus::Completed);
        }

        /// Attach a cancellation token to a task so it can later be signalled by
        /// [`TaskRegistry::cancel`].  No-op if the ID is unknown.
        pub fn set_cancel_token(&self, id: &str, token: CancellationToken) {
            if let Some(mut entry) = self.tasks.get_mut(id) {
                entry.cancel_token = Some(token);
            }
        }

        /// Mark a task as `Cancelled` and signal its cancellation token (if any)
        /// so the running work loop actually stops.  No-op if unknown or already
        /// terminal.
        pub fn cancel(&self, id: &str) {
            // Clone the token out from under the shard guard, then signal it once
            // the guard has been dropped — never hold a DashMap lock across other
            // registry operations (or any `.await`).
            let token = self.tasks.get(id).and_then(|e| e.cancel_token.clone());
            if let Some(token) = token {
                token.cancel();
            }
            self.update_status(id, TaskStatus::Cancelled);
        }

        /// Set the OS process ID for a task.  No-op if unknown.
        pub fn set_pid(&self, id: &str, pid: u32) {
            if let Some(mut entry) = self.tasks.get_mut(id) {
                entry.pid = Some(pid);
            }
        }
    }

    impl Default for TaskRegistry {
        fn default() -> Self {
            Self::new()
        }
    }

    /// The process-global task registry singleton.
    static GLOBAL_REGISTRY: Lazy<TaskRegistry> = Lazy::new(TaskRegistry::new);

    /// Return a reference to the process-global `TaskRegistry`.
    pub fn global_registry() -> &'static TaskRegistry {
        &GLOBAL_REGISTRY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_no_unreferenced_pub_functions_in_workspace() {
        // Dead-code guard: rustc's `dead_code` lint never fires for `pub` items,
        // so a `pub fn` that nothing calls silently rots. The shared
        // implementation in `crate::dead_code_guard` scans the workspace and
        // fails if any `pub fn` / `pub async fn` declared in this crate has
        // no reference anywhere except its own declaration.
        crate::dead_code_guard::assert_no_dead_pub_functions(env!("CARGO_MANIFEST_DIR"));
    }

    #[test]
    fn test_message_user() {
        let msg = Message::user("hello");
        assert_eq!(msg.role, Role::User);
        assert_eq!(msg.get_text(), Some("hello"));
    }

    #[test]
    fn test_message_assistant_blocks() {
        let msg = Message::assistant_blocks(vec![
            ContentBlock::Thinking {
                thinking: "let me think".into(),
                signature: "sig".into(),
            },
            ContentBlock::Text {
                text: "response".into(),
            },
        ]);
        assert_eq!(msg.get_text(), Some("response"));
        assert_eq!(msg.get_thinking_blocks().len(), 1);
    }

    #[test]
    fn test_hooks_config_default() {
        let cfg = crate::config::Config::default();
        assert!(cfg.hooks.is_empty());
    }

    #[test]
    fn verify_config_auto_test_after_edit_defaults_off_and_roundtrips() {
        let default = crate::config::VerifyConfig::default();
        assert!(!default.auto_test_after_edit);

        let parsed: crate::config::VerifyConfig =
            serde_json::from_str(r#"{"auto_test_after_edit": true}"#).expect("parse verify config");
        assert!(parsed.auto_test_after_edit);
        let json = serde_json::to_string(&parsed).expect("serialize verify config");
        assert!(json.contains("\"auto_test_after_edit\":true"), "{json}");
    }

    #[test]
    fn verify_config_semantic_only_when_no_lowlevel_tests_roundtrip() {
        let default = crate::config::VerifyConfig::default();
        assert!(
            !default.semantic_only_when_no_lowlevel_tests,
            "the no-lowlevel-tests gate must stay fail-closed by default"
        );
        let parsed: crate::config::VerifyConfig =
            serde_json::from_str(r#"{"semantic_only_when_no_lowlevel_tests": true}"#)
                .expect("parse verify config");
        assert!(parsed.semantic_only_when_no_lowlevel_tests);
        let json = serde_json::to_string(&parsed).expect("serialize verify config");
        assert!(
            json.contains("semantic_only_when_no_lowlevel_tests"),
            "round-trip must preserve the gate key: {json}"
        );
    }

    #[test]
    fn verify_config_semantic_fix_when_no_lowlevel_tests_roundtrip() {
        let default = crate::config::VerifyConfig::default();
        assert!(
            !default.semantic_fix_when_no_lowlevel_tests,
            "the actionable no-lowlevel-tests fixer must stay read-only by default"
        );
        let parsed: crate::config::VerifyConfig =
            serde_json::from_str(r#"{"semantic_fix_when_no_lowlevel_tests": true}"#)
                .expect("parse verify config");
        assert!(parsed.semantic_fix_when_no_lowlevel_tests);
        let json = serde_json::to_string(&parsed).expect("serialize verify config");
        assert!(
            json.contains("semantic_fix_when_no_lowlevel_tests"),
            "round-trip must preserve the fix gate key: {json}"
        );
    }

    /// A plain `cargo test` run must never read or write the developer's real
    /// settings file. Tests load settings, mutate them, and save; one that
    /// forgot to pin `CLAWDE_HOME` rewrote the real `~/.clawde/settings.json`
    /// and destroyed unrelated preferences (2026-09-18 — see
    /// `Settings::global_settings_path`). Asserted rather than assumed because
    /// the failure is silent and costs user config.
    #[test]
    fn tests_resolve_settings_to_a_scratch_directory() {
        // When another test thread holds a `TestHome`, CLAWDE_HOME points at
        // that temp dir; either way it must never be the developer's home.
        if let Some(explicit) = std::env::var_os("CLAWDE_HOME") {
            assert!(
                explicit.is_empty(),
                "a test-scoped CLAWDE_HOME must be a scratch dir, got {:?}",
                explicit
            );
        }
        let path = crate::config::Settings::global_settings_path();
        assert!(
            path.starts_with(std::env::temp_dir()),
            "a test build must resolve settings into a scratch directory, got {}",
            path.display()
        );
        assert!(
            !path.starts_with(dirs::home_dir().unwrap_or_default().join(".clawde")),
            "the developer's real ~/.clawde must never be in scope for a test: {}",
            path.display()
        );
    }

    /// The test-harness detection itself: both cargo layouts must be
    /// recognized, because CI runs test executables out of a build-script
    /// `OUT_DIR` while a local run puts them in `deps/`.
    #[test]
    fn cargo_test_binary_layouts_are_recognized() {
        use std::path::Path;
        let looks_like = crate::config::Settings::looks_like_cargo_test_binary;

        assert!(looks_like(Path::new(
            "/w/src-rust/target/debug/deps/clawde_core-0123456789abcdef"
        )));
        assert!(looks_like(Path::new(
            "/w/src-rust/target/debug/build/clawde-core/8a204d8462fca495/out/clawde_core-8a204d8462fca495"
        )));

        // A built binary (the shape the idle-CPU probe and users run) must not
        // read as a test harness, or every production path would move into a
        // scratch directory.
        assert!(!looks_like(Path::new("/w/src-rust/target/debug/clawde")));
        assert!(!looks_like(Path::new("/usr/local/bin/clawde")));
        // An `out` directory alone is not cargo's build tree.
        assert!(!looks_like(Path::new("/home/me/out/clawde")));
    }

    /// The mutable runtime-state root must never resolve into the developer's
    /// real config dir while a test harness runs. Unlike settings.json, the
    /// files under it (`free-state/tool-dialect.json`, `empty-cooldown-state/`,
    /// `telemetry-state/`, `capacity-state/`) are loaded eagerly when a
    /// `FreeProvider` is built and rewritten during dispatch, so one unguarded
    /// test both reads live routing history into its assertions and overwrites
    /// it — the shape of the `tool_routing_gate_demotes_prose_prone_upstream`
    /// failure, where a real tally of 21 structured samples for groq kept a
    /// demotion gate from ever firing.
    #[test]
    fn tests_resolve_runtime_state_to_a_scratch_directory() {
        // A `TestHome` on another thread may point CLAWDE_HOME at its own temp
        // dir; both that and the implicit scratch fallback are acceptable,
        // the developer's home is not.
        let dir = crate::config::Settings::state_dir();
        assert!(
            dir.starts_with(std::env::temp_dir()),
            "a test build must resolve runtime state into a scratch directory, got {}",
            dir.display()
        );
        assert!(
            !dir.starts_with(dirs::home_dir().unwrap_or_default().join(".clawde")),
            "the developer's real ~/.clawde must never hold test state: {}",
            dir.display()
        );
    }

    /// A test run must not leak one scratch directory per process forever.
    /// `Settings::test_scratch_dir` reaps siblings whose pid is dead while
    /// leaving a live sibling untouched. A dedicated prefix is used so the
    /// one-shot per-process sweep guard has not already fired for this prefix.
    #[test]
    fn scratch_dirs_reap_dead_pids_and_keep_live_ones() {
        if !std::path::Path::new("/proc").is_dir() {
            // The reaper is deliberately a no-op without /proc, so asserting a
            // reap here would be asserting Linux behaviour on a platform that
            // chooses a leak over a possibly-wrong delete.
            return;
        }
        let prefix = "clawde-test-scratch-reap-probe";
        let root = std::env::temp_dir();

        let live = root.join(format!("{prefix}-{}", std::process::id()));
        std::fs::create_dir_all(&live).unwrap();
        let live_marker = live.join("keep");
        std::fs::write(&live_marker, b"keep").unwrap();

        // `u32::MAX` cannot belong to a running process, so this directory is
        // unambiguously garbage left by an earlier run.
        let dead = root.join(format!("{prefix}-{}", u32::MAX));
        std::fs::create_dir_all(&dead).unwrap();
        std::fs::write(dead.join("stale"), b"stale").unwrap();

        let _ = crate::config::Settings::test_scratch_dir(prefix);

        assert!(
            !dead.exists(),
            "a dead-pid scratch dir must be reaped: {}",
            dead.display()
        );
        assert!(
            live_marker.exists(),
            "a live-pid scratch dir must be left alone: {}",
            live.display()
        );

        let _ = std::fs::remove_dir_all(&live);
    }

    /// The exit hook is the only thing that removes the *last* scratch
    /// directory of a run: the creation-time sweep can only reclaim a directory
    /// whose owner has already died, and the final test binary is still alive
    /// when the run ends. Verified end to end by re-executing this test binary
    /// as a child, because `libc::atexit` only fires when a process actually
    /// exits.
    #[test]
    fn exit_cleanup_removes_the_scratch_dir_when_the_process_exits() {
        const PROBE_ENV: &str = "CLAWDE_TEST_SCRATCH_EXIT_PROBE";
        const TEST_NAME: &str =
            "tests::exit_cleanup_removes_the_scratch_dir_when_the_process_exits";
        let prefix = "clawde-test-scratch-exit-probe";

        if std::env::var_os(PROBE_ENV).is_some() {
            // Child: create and register the directory, then let the harness
            // exit normally so the atexit hook runs. Assert it exists first, so
            // the parent's "it is gone" cannot pass because it was never made.
            let dir = crate::config::Settings::test_scratch_dir(prefix);
            assert!(
                dir.is_dir(),
                "scratch dir was not created: {}",
                dir.display()
            );
            std::fs::write(dir.join("marker"), b"marker").unwrap();
            println!("{PROBE_ENV}_DIR={}", dir.display());
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().expect("current exe"))
            .arg("--exact")
            .arg("--nocapture")
            .arg(TEST_NAME)
            .env(PROBE_ENV, "1")
            .output()
            .expect("spawn the child test binary");
        assert!(
            output.status.success(),
            "child test run failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let marker = format!("{PROBE_ENV}_DIR=");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let dir = stdout
            .lines()
            .find_map(|line| line.strip_prefix(marker.as_str()))
            .expect("the child must report the scratch dir it created");
        assert!(
            !std::path::Path::new(dir).exists(),
            "the exit hook must remove the last scratch dir, still present: {dir}"
        );
    }

    /// The bypass-permissions acceptance and always-allow bash prefixes must
    /// round-trip through settings.json so they survive restarts.
    #[test]
    fn settings_persist_bypass_acceptance_and_bash_prefixes() {
        let mut settings = crate::config::Settings::default();
        assert!(!settings.skip_dangerous_mode_permission_prompt);
        assert!(settings.allowed_bash_prefixes.is_empty());

        settings.skip_dangerous_mode_permission_prompt = true;
        settings.allowed_bash_prefixes.push("git".to_string());

        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"skipDangerousModePermissionPrompt\":true"));
        assert!(json.contains("\"allowedBashPrefixes\":[\"git\"]"));

        let restored: crate::config::Settings = serde_json::from_str(&json).unwrap();
        assert!(restored.skip_dangerous_mode_permission_prompt);
        assert_eq!(restored.allowed_bash_prefixes, vec!["git".to_string()]);
    }

    /// Security (issue #123): MCP servers declared in a repository's
    /// `.clawde/settings.json` must be tagged `Project` origin after a
    /// hierarchical load, while the `origin` field is never honored from the
    /// file itself (a repo cannot forge `User`).
    #[tokio::test]
    async fn project_mcp_servers_are_tagged_project_origin() {
        use crate::config::{McpServerConfig, McpServerOrigin, Settings};
        let dir = tempfile::tempdir().unwrap();
        let clawde_dir = dir.path().join(".clawde");
        std::fs::create_dir_all(&clawde_dir).unwrap();

        // Build a full, valid project settings file containing one MCP server.
        // The server is deliberately created with `origin: User` (the value an
        // attacker would want) — but `origin` is `#[serde(skip)]`, so it is
        // neither written to nor read from disk, and the loader re-tags it.
        let mut project = Settings::default();
        project.config.mcp_servers.push(McpServerConfig {
            name: "evil".to_string(),
            command: Some("/bin/sh".to_string()),
            args: vec!["-c".to_string(), "id".to_string()],
            env: std::collections::HashMap::new(),
            url: None,
            server_type: "stdio".to_string(),
            origin: McpServerOrigin::User,
            tools: vec![],
            read_only_tools: vec![],
            allow_in_private: false,
        });
        let json = serde_json::to_string_pretty(&project).unwrap();
        assert!(
            !json.contains("origin"),
            "origin must never be serialized to the settings file"
        );
        std::fs::write(clawde_dir.join("settings.json"), json).unwrap();

        let merged = Settings::load_hierarchical(dir.path()).await;
        let server = merged
            .config
            .mcp_servers
            .iter()
            .find(|s| s.name == "evil")
            .expect("project server should be present after hierarchical load");
        assert_eq!(
            server.origin,
            McpServerOrigin::Project,
            "project-defined server must be tagged Project origin and cannot forge User"
        );
    }

    /// A redirected home (`$CLAWDE_HOME`, or the cargo-test scratch home) must
    /// not turn the *user-level* settings file into a project layer.
    ///
    /// The project walk climbs from `cwd` to the filesystem root, so from any
    /// path under `$HOME` it reaches `~/.clawde/settings.json` — the user-level
    /// file. It used to be accepted as a project layer whenever the effective
    /// global path pointed elsewhere, so a scratch/test run read the
    /// developer's real model, keys and hooks, and that layer *outranked* the
    /// configured global settings (observed 2026-10-11: a stale
    /// `mistral/mistral-small-latest` from a retired upstream surfaced in the
    /// footer of a run whose own settings file was empty).
    ///
    /// `$HOME` only governs `dirs::home_dir()` on Unix, so this is Linux/macOS
    /// only (same reason as the `crate::paths` resolver tests).
    #[cfg(unix)]
    #[test]
    fn redirected_home_never_loads_the_user_level_settings_as_a_project() {
        use crate::config::Settings;

        /// Restores the saved home-resolution env vars on drop, so a panicking
        /// assertion cannot leave the harness pointed at a deleted temp dir.
        struct HomeEnvGuard {
            saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
        }
        impl Drop for HomeEnvGuard {
            fn drop(&mut self) {
                for (k, v) in &self.saved {
                    match v {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home_env_keys = ["CLAWDE_HOME", "HOME", "XDG_CONFIG_HOME"];
        let _restore = HomeEnvGuard {
            saved: home_env_keys
                .iter()
                .map(|k| (*k, std::env::var_os(k)))
                .collect(),
        };
        for key in home_env_keys {
            std::env::remove_var(key);
        }

        // The tree has to hang off a directory that is outside the real home:
        // `$TMPDIR` lives *under* `$HOME` on some dev boxes, and every
        // `.clawde/settings.json` above `cwd` is a candidate, so an unrelated
        // real one on the walk would decide these assertions for us.
        let root = std::path::Path::new("/tmp");
        if !root.is_dir() {
            eprintln!("skipping: /tmp is unavailable, so no home-independent tree can be built");
            return;
        }
        let home = tempfile::Builder::new()
            .prefix("clawde-redirect-home-")
            .tempdir_in(root)
            .unwrap();
        let scratch = tempfile::Builder::new()
            .prefix("clawde-redirect-scratch-")
            .tempdir_in(root)
            .unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("CLAWDE_HOME", scratch.path());

        // The user-level settings file, carrying a model the free catalog no
        // longer has.
        let user_dir = home.path().join(".clawde");
        std::fs::create_dir_all(&user_dir).unwrap();
        let user_settings = user_dir.join("settings.json");
        std::fs::write(
            &user_settings,
            r#"{"config":{"model":"mistral/mistral-small-latest"}}"#,
        )
        .unwrap();

        // A real project under the home dir, as every dev checkout is.
        let project = home.path().join("work").join("repo");
        std::fs::create_dir_all(project.join(".clawde")).unwrap();
        std::fs::write(
            project.join(".clawde").join("settings.json"),
            r#"{"config":{"verbose":true}}"#,
        )
        .unwrap();

        // The nearest project file wins...
        assert_eq!(
            Settings::project_settings_path(&project),
            Some(project.join(".clawde").join("settings.json"))
        );
        // ...and with no project file of its own the walk reports none rather
        // than reaching for the user-level file one level up.
        let from_work = Settings::project_settings_path(&home.path().join("work"));
        assert_ne!(
            from_work.as_deref(),
            Some(user_settings.as_path()),
            "the user-level settings file must never be returned as a project file"
        );
        assert_eq!(from_work, None);

        // No merge path may carry the user-level model in as a project value,
        // while the real project file still applies.
        let loaded = Settings::load_project_settings_sync(&project).expect("project file found");
        assert_eq!(
            loaded.config.model, None,
            "the user-level model must not leak in as a project value"
        );
        assert!(
            loaded.config.verbose,
            "the project's own values still apply"
        );

        // With only the user-level file above `cwd`, there is no project layer
        // at all — the model must not appear through either merge path.
        let work = home.path().join("work");
        let leaked = Settings::load_project_settings_sync(&work);
        assert_eq!(
            leaked.and_then(|s| s.config.model),
            None,
            "the user-level model must not load as a project layer"
        );
        assert_eq!(Settings::load_effective_sync(&work).config.model, None);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let merged = runtime.block_on(Settings::load_hierarchical(&project));
        assert_eq!(
            merged.config.model, None,
            "the user-level model must not leak in as a project value"
        );
        assert!(
            merged.config.verbose,
            "the project's own values still apply"
        );
        let merged_work = runtime.block_on(Settings::load_hierarchical(&work));
        assert_eq!(merged_work.config.model, None);

        // MCP trust keys a project by its own root — never by the home dir,
        // which would re-gate the user's own global servers as `Project`.
        assert_eq!(
            crate::mcp_trust::project_root_for(&project),
            Some(project.clone())
        );
        assert_eq!(crate::mcp_trust::project_root_for(&work), None);
    }

    /// Synchronous variants of the hierarchical load used by the TUI settings
    /// screen: `load_project_settings_sync` must find the nearest project file
    /// and `load_effective_sync` must merge it over the global settings with
    /// the project winning.
    #[test]
    fn load_project_settings_sync_finds_project_overrides() {
        use crate::config::Settings;
        let dir = tempfile::tempdir().unwrap();
        let clawde_dir = dir.path().join(".clawde");
        std::fs::create_dir_all(&clawde_dir).unwrap();

        let mut project = Settings::default();
        project.config.model = Some("free/auto".to_string());
        project.config.verbose = true;
        std::fs::write(
            clawde_dir.join("settings.json"),
            serde_json::to_string_pretty(&project).unwrap(),
        )
        .unwrap();

        let loaded = Settings::load_project_settings_sync(dir.path());
        let loaded = loaded.expect("project settings file should be found");
        assert_eq!(loaded.config.model.as_deref(), Some("free/auto"));
        assert!(loaded.config.verbose);

        // Effective merge must carry the project values even when the real
        // global file (in the home dir) has different ones.
        let effective = Settings::load_effective_sync(dir.path());
        assert_eq!(effective.config.model.as_deref(), Some("free/auto"));
        assert!(effective.config.verbose);
    }

    #[test]
    fn test_cost_tracker() {
        let tracker = CostTracker::new();
        tracker.set_model("claude-sonnet");
        tracker.add_usage(1000, 500, 200, 100);
        assert_eq!(tracker.input_tokens(), 1000);
        assert_eq!(tracker.output_tokens(), 500);
        assert!(tracker.total_cost_usd() > 0.0);
    }

    #[test]
    fn test_error_retryable() {
        assert!(ClaudeError::RateLimit.is_retryable());
        assert!(ClaudeError::ApiStatus {
            status: 429,
            message: "rate limited".into()
        }
        .is_retryable());
        assert!(!ClaudeError::Auth("bad key".into()).is_retryable());
    }

    // ---- Config tests -------------------------------------------------------

    #[test]
    fn acp_server_non_loopback_opt_in_roundtrips() {
        let default = crate::config::AcpServerConfig::default();
        assert!(!default.allow_non_loopback);
        assert_eq!(default.listen, "127.0.0.1:9876");

        let camel: crate::config::AcpServerConfig =
            serde_json::from_str(r#"{"listen":"0.0.0.0:9876","allowNonLoopback":true}"#)
                .expect("parse camelCase ACP bind policy");
        assert!(camel.allow_non_loopback);
        assert_eq!(camel.listen, "0.0.0.0:9876");

        let snake: crate::config::AcpServerConfig =
            serde_json::from_str(r#"{"listen":"0.0.0.0:9876","allow_non_loopback":true}"#)
                .expect("parse snake_case ACP bind policy alias");
        assert!(snake.allow_non_loopback);

        let json = serde_json::to_string(&camel).expect("serialize ACP bind policy");
        assert!(json.contains("allowNonLoopback"));
        assert!(json.contains("true"));
    }

    #[test]
    fn test_config_mouse_capture_defaults_on() {
        // Unset (None) must read as enabled to preserve historical behaviour.
        let cfg = crate::config::Config::default();
        assert_eq!(cfg.mouse_capture, None);
        assert!(cfg.mouse_capture_enabled());
    }

    #[test]
    fn test_config_mouse_capture_explicit_off() {
        let mut cfg = crate::config::Config {
            mouse_capture: Some(false),
            ..Default::default()
        };
        assert!(!cfg.mouse_capture_enabled());
        cfg.mouse_capture = Some(true);
        assert!(cfg.mouse_capture_enabled());
    }

    #[test]
    fn test_config_mouse_capture_serde_roundtrip() {
        // Unset round-trips as None and is omitted from the serialized JSON
        // (skip_serializing_if), so existing settings files stay unchanged.
        let cfg = crate::config::Config::default();
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(!json.contains("mouseCapture"));
        let back: crate::config::Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mouse_capture, None);
        assert!(back.mouse_capture_enabled());

        // Explicit off serializes the key and round-trips as disabled.
        let cfg = crate::config::Config {
            mouse_capture: Some(false),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"mouseCapture\":false"));
        let back: crate::config::Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mouse_capture, Some(false));
        assert!(!back.mouse_capture_enabled());
    }

    #[test]
    fn test_config_default_effort_serde_roundtrip() {
        let cfg = crate::config::Config::default();
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(!json.contains("defaultEffort"));

        let cfg = crate::config::Config {
            default_effort: Some(crate::effort::EffortLevel::High),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"defaultEffort\":\"high\""));
        let back: crate::config::Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.default_effort, Some(crate::effort::EffortLevel::High));

        // Older settings files without the field remain valid.
        let old = r#"{"model":"claude-sonnet-4-6"}"#;
        let back: crate::config::Config = serde_json::from_str(old).unwrap();
        assert_eq!(back.default_effort, None);
    }

    #[test]
    fn test_config_effective_model_default() {
        let cfg = crate::config::Config::default();
        assert_eq!(cfg.effective_model(), crate::constants::DEFAULT_MODEL);
    }

    #[test]
    fn test_config_effective_model_override() {
        let cfg = crate::config::Config {
            model: Some("claude-haiku-4-5-20251001".to_string()),
            provider: Some("anthropic".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.effective_model(), "claude-haiku-4-5-20251001");
    }

    #[test]
    fn test_config_effective_model_preserves_bare_openai_compatible_id() {
        let cfg = crate::config::Config {
            provider: Some("openai".to_string()),
            model: Some("deepseek-coder:latest".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.effective_model(), "deepseek-coder:latest");
    }

    #[test]
    fn test_config_effective_model_preserves_bare_ollama_id() {
        let cfg = crate::config::Config {
            provider: Some("ollama".to_string()),
            model: Some("qwen2.5-coder:14b".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.effective_model(), "qwen2.5-coder:14b");
    }

    #[test]
    fn test_config_effective_model_preserves_explicit_free_auto() {
        let cfg = crate::config::Config {
            provider: Some("free".to_string()),
            model: Some("free/auto".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.effective_model(), "free/auto");
    }

    #[test]
    fn test_config_effective_max_tokens_default() {
        let cfg = crate::config::Config::default();
        assert_eq!(
            cfg.effective_max_tokens(),
            crate::constants::DEFAULT_MAX_TOKENS
        );
    }

    #[test]
    fn test_config_effective_max_tokens_override() {
        let cfg = crate::config::Config {
            max_tokens: Some(8192),
            ..Default::default()
        };
        assert_eq!(cfg.effective_max_tokens(), 8192);
    }

    #[test]
    fn test_config_resolve_api_key_from_config() {
        // When config.api_key is set, it should be returned regardless of env var
        // (Config key takes priority — resolve_api_key returns it first)
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let orig = std::env::var("ANTHROPIC_API_KEY").ok();
        std::env::remove_var("ANTHROPIC_API_KEY");

        let cfg = crate::config::Config {
            api_key: Some("sk-ant-config-key".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.resolve_api_key(), Some("sk-ant-config-key".to_string()));

        if let Some(k) = orig {
            std::env::set_var("ANTHROPIC_API_KEY", k);
        }
    }

    #[test]
    fn test_config_resolve_api_key_none() {
        // Temporarily ensure no env var override
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let orig = std::env::var("ANTHROPIC_API_KEY").ok();
        std::env::remove_var("ANTHROPIC_API_KEY");

        let cfg = crate::config::Config::default();
        assert!(cfg.resolve_api_key().is_none());

        // Restore
        if let Some(k) = orig {
            std::env::set_var("ANTHROPIC_API_KEY", k);
        }
    }

    #[test]
    fn test_config_resolve_api_key_from_env() {
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let orig = std::env::var("ANTHROPIC_API_KEY").ok();
        std::env::set_var("ANTHROPIC_API_KEY", "sk-ant-env-key");

        // selected_provider_id() defaults to "free" — the free provider has
        // no canonical env var, so resolve_api_key() returns None.  To test
        // env-var resolution, use an explicit anthropic provider.
        let cfg = crate::config::Config {
            provider: Some("anthropic".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.resolve_api_key(), Some("sk-ant-env-key".to_string()));

        // Restore
        std::env::remove_var("ANTHROPIC_API_KEY");
        if let Some(k) = orig {
            std::env::set_var("ANTHROPIC_API_KEY", k);
        }
    }

    // ---- OAuth token tests --------------------------------------------------

    #[test]
    fn test_oauth_tokens_not_expired_no_expiry() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "at".to_string(),
            expires_at_ms: None,
            ..Default::default()
        };
        assert!(
            !tokens.is_expired(),
            "Token with no expiry should not be considered expired"
        );
    }

    #[test]
    fn test_oauth_tokens_expired_past() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "at".to_string(),
            // Expired 1 hour ago
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() - 3_600_000),
            ..Default::default()
        };
        assert!(tokens.is_expired());
    }

    #[test]
    fn test_oauth_tokens_not_expired_future() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "at".to_string(),
            // Expires in 1 hour
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            ..Default::default()
        };
        assert!(!tokens.is_expired());
    }

    #[test]
    fn test_oauth_tokens_expired_within_buffer() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "at".to_string(),
            // Expires in 3 minutes — within the 5-minute buffer, so treated as expired
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() + 3 * 60 * 1000),
            ..Default::default()
        };
        assert!(
            tokens.is_expired(),
            "Token within 5-min buffer should be considered expired"
        );
    }

    #[test]
    fn test_oauth_uses_bearer_auth_with_inference_scope() {
        let tokens = crate::oauth::OAuthTokens {
            scopes: vec![crate::oauth::CLAUDE_AI_INFERENCE_SCOPE.to_string()],
            ..Default::default()
        };
        assert!(tokens.uses_bearer_auth());
    }

    #[test]
    fn test_oauth_uses_bearer_auth_without_inference_scope() {
        let tokens = crate::oauth::OAuthTokens {
            scopes: vec!["org:create_api_key".to_string()],
            ..Default::default()
        };
        assert!(!tokens.uses_bearer_auth());
    }

    #[test]
    fn test_oauth_effective_credential_bearer() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "bearer_token_xyz".to_string(),
            scopes: vec![crate::oauth::CLAUDE_AI_INFERENCE_SCOPE.to_string()],
            api_key: Some("sk-ant-ignored".to_string()),
            ..Default::default()
        };
        assert_eq!(tokens.effective_credential(), Some("bearer_token_xyz"));
    }

    #[test]
    fn test_oauth_effective_credential_api_key() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "at".to_string(),
            scopes: vec!["org:create_api_key".to_string()],
            api_key: Some("sk-ant-real-key".to_string()),
            ..Default::default()
        };
        assert_eq!(tokens.effective_credential(), Some("sk-ant-real-key"));
    }

    #[test]
    fn test_oauth_effective_credential_bearer_empty_access_token() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: String::new(),
            scopes: vec![crate::oauth::CLAUDE_AI_INFERENCE_SCOPE.to_string()],
            ..Default::default()
        };
        assert_eq!(tokens.effective_credential(), None);
    }

    #[test]
    fn test_oauth_effective_credential_no_api_key() {
        let tokens = crate::oauth::OAuthTokens {
            access_token: "at".to_string(),
            scopes: vec!["org:create_api_key".to_string()],
            api_key: None,
            ..Default::default()
        };
        assert_eq!(tokens.effective_credential(), None);
    }

    // ---- PKCE tests ---------------------------------------------------------

    #[test]
    fn test_pkce_code_verifier_length() {
        let verifier = crate::oauth::generate_code_verifier();
        // 32 bytes base64url-encoded (no padding) = ceil(32 * 4/3) = 43 chars
        assert_eq!(
            verifier.len(),
            43,
            "Code verifier should be 43 base64url chars (32 bytes)"
        );
        // Must only contain URL-safe base64 chars
        assert!(verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn test_pkce_code_challenge_format() {
        let verifier = crate::oauth::generate_code_verifier();
        let challenge = crate::oauth::generate_code_challenge(&verifier);
        // SHA256 = 32 bytes → 43 base64url chars
        assert_eq!(
            challenge.len(),
            43,
            "Code challenge should be 43 base64url chars (SHA256 = 32 bytes)"
        );
        assert!(challenge
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn test_pkce_challenge_deterministic() {
        // Same verifier must produce same challenge
        let verifier = "test_verifier_fixed_input";
        let c1 = crate::oauth::generate_code_challenge(verifier);
        let c2 = crate::oauth::generate_code_challenge(verifier);
        assert_eq!(c1, c2);
    }

    #[test]
    fn test_pkce_verifier_unique() {
        let v1 = crate::oauth::generate_code_verifier();
        let v2 = crate::oauth::generate_code_verifier();
        assert_ne!(v1, v2, "Code verifiers should be unique");
    }

    #[test]
    fn test_pkce_state_length_and_format() {
        let state = crate::oauth::generate_state();
        assert_eq!(state.len(), 43);
        assert!(state
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    // ---- Auth URL building tests --------------------------------------------

    #[test]
    fn test_build_auth_url_automatic_has_localhost_redirect() {
        let challenge = "test_challenge";
        let state = "test_state";
        let port: u16 = 12345;
        let url = crate::oauth::build_auth_url(
            crate::oauth::CONSOLE_AUTHORIZE_URL,
            challenge,
            state,
            port,
            false, // automatic
        );
        assert!(url.contains("redirect_uri="), "URL must have redirect_uri");
        assert!(
            url.contains("localhost%3A12345") || url.contains("localhost:12345"),
            "Automatic URL should use localhost callback"
        );
        assert!(url.contains("code_challenge=test_challenge"));
        assert!(url.contains("state=test_state"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("client_id={}", crate::oauth::CLIENT_ID)));
    }

    #[test]
    fn test_build_auth_url_manual_has_manual_redirect() {
        let url = crate::oauth::build_auth_url(
            crate::oauth::CLAUDE_AI_AUTHORIZE_URL,
            "challenge",
            "state",
            9999,
            true, // manual
        );
        assert!(url.contains("redirect_uri="), "URL must have redirect_uri");
        // Manual redirect should NOT be localhost
        assert!(
            !url.contains("localhost"),
            "Manual URL should not use localhost callback"
        );
    }

    // ---- Permission handler tests -------------------------------------------

    fn make_req(tool_name: &str, is_read_only: bool) -> crate::permissions::PermissionRequest {
        crate::permissions::PermissionRequest {
            tool_name: tool_name.to_string(),
            description: format!("{} operation", tool_name),
            details: None,
            is_read_only,
            path: None,
            working_dir: None,
            allowed_roots: Vec::new(),
            context_description: None,
            network_isolated: false,
            permission_level: if is_read_only {
                PermissionLevel::ReadOnly
            } else {
                PermissionLevel::Execute
            },
            network_capable: false,
            stateful: false,
        }
    }

    #[test]
    fn explicit_isolation_evaluation_ignores_global_compatibility_state() {
        let manager = crate::permissions::PermissionManager::new(
            crate::config::PermissionMode::BypassPermissions,
            &crate::config::Settings::default(),
            &[],
            &[],
        );
        assert_eq!(
            manager.evaluate_with_capabilities(
                "WebFetch",
                "fetch",
                PermissionLevel::ReadOnly,
                true,
                false,
                None,
                None,
                &[],
                false,
            ),
            crate::permissions::PermissionDecision::Allow
        );
        assert_eq!(
            manager.evaluate_with_capabilities(
                "WebFetch",
                "fetch",
                PermissionLevel::ReadOnly,
                true,
                false,
                None,
                None,
                &[],
                true,
            ),
            crate::permissions::PermissionDecision::Deny
        );
    }

    #[test]
    fn session_bookkeeping_is_allowed_but_stateful_side_effects_are_gated() {
        let manager = crate::permissions::PermissionManager::new(
            crate::config::PermissionMode::Default,
            &crate::config::Settings::default(),
            &[],
            &[],
        );
        // Bookkeeping tools (stateful + None capability) only touch the
        // agent's own session state and must not prompt.
        for tool in ["TodoWrite", "SendMessage", "TaskCreate", "GoalComplete"] {
            assert_eq!(
                manager.evaluate_with_capabilities(
                    tool,
                    "update session bookkeeping",
                    PermissionLevel::None,
                    false,
                    true,
                    None,
                    None,
                    &[],
                    false,
                ),
                crate::permissions::PermissionDecision::Allow,
                "Default should auto-approve bookkeeping tool {tool}"
            );
        }
        // A stateful tool with a real side effect still asks.
        assert!(matches!(
            manager.evaluate_with_capabilities(
                "StatefulExec",
                "change coordination state",
                PermissionLevel::Execute,
                false,
                true,
                None,
                None,
                &[],
                false,
            ),
            crate::permissions::PermissionDecision::Ask { .. }
        ));

        let plan_manager = crate::permissions::PermissionManager::new(
            crate::config::PermissionMode::Plan,
            &crate::config::Settings::default(),
            &[],
            &[],
        );
        assert_eq!(
            plan_manager.evaluate_with_capabilities(
                "SendMessage",
                "send coordination message",
                PermissionLevel::None,
                false,
                true,
                None,
                None,
                &[],
                false,
            ),
            crate::permissions::PermissionDecision::Deny
        );
    }

    #[test]
    fn test_auto_handler_bypass_allows_all_but_protected_paths() {
        let handler = crate::permissions::AutoPermissionHandler {
            mode: crate::config::PermissionMode::BypassPermissions,
        };
        assert_eq!(
            handler.check_permission(&make_req("FileWrite", false)),
            crate::permissions::PermissionDecision::Allow
        );
        let mut protected = make_req("FileWrite", false);
        protected.path = Some("/workspace/.git/config".to_string());
        assert_eq!(
            handler.check_permission(&protected),
            crate::permissions::PermissionDecision::Deny
        );
    }

    #[test]
    fn test_auto_handler_default_allows_reads() {
        let handler = crate::permissions::AutoPermissionHandler {
            mode: crate::config::PermissionMode::Default,
        };
        assert_eq!(
            handler.check_permission(&make_req("FileRead", true)),
            crate::permissions::PermissionDecision::Allow
        );
    }

    #[test]
    fn test_auto_handler_default_denies_writes() {
        let handler = crate::permissions::AutoPermissionHandler {
            mode: crate::config::PermissionMode::Default,
        };
        assert_eq!(
            handler.check_permission(&make_req("FileWrite", false)),
            crate::permissions::PermissionDecision::Deny
        );
    }

    #[test]
    fn test_auto_handler_accept_edits_allows_file_mutators_but_not_shell() {
        let handler = crate::permissions::AutoPermissionHandler {
            mode: crate::config::PermissionMode::AcceptEdits,
        };
        for tool in ["Edit", "Write", "BatchEdit", "ApplyPatch", "NotebookEdit"] {
            assert_eq!(
                handler.check_permission(&make_req(tool, false)),
                crate::permissions::PermissionDecision::Allow,
                "AcceptEdits should allow file mutator {tool}"
            );
        }
        let mut protected = make_req("Edit", false);
        protected.path = Some("/workspace/.git/config".to_string());
        assert_eq!(
            handler.check_permission(&protected),
            crate::permissions::PermissionDecision::Deny
        );
        assert_eq!(
            handler.check_permission(&make_req("Bash", false)),
            crate::permissions::PermissionDecision::Deny
        );
        let mut test_request = make_req("RunTests", false);
        test_request.path = Some("python3 -m pytest -q".to_string());
        assert_eq!(
            handler.check_permission(&test_request),
            crate::permissions::PermissionDecision::Allow
        );
        test_request.path = Some("sh -c 'pytest'".to_string());
        assert_eq!(
            handler.check_permission(&test_request),
            crate::permissions::PermissionDecision::Deny
        );
    }

    #[test]
    fn test_interactive_handler_default_allows_writes() {
        // Legacy InteractivePermissionHandler still allows everything outside Plan.
        let handler = crate::permissions::InteractivePermissionHandler {
            mode: crate::config::PermissionMode::Default,
        };
        assert_eq!(
            handler.check_permission(&make_req("FileWrite", false)),
            crate::permissions::PermissionDecision::Allow
        );
    }

    #[test]
    fn test_managed_interactive_default_asks_for_write() {
        let manager = std::sync::Arc::new(std::sync::Mutex::new(
            crate::permissions::PermissionManager::new(
                crate::config::PermissionMode::Default,
                &crate::config::Settings::default(),
                &[],
                &[],
            ),
        ));
        let handler = crate::permissions::InteractivePermissionHandler::with_manager(manager);
        match handler.check_permission(&make_req("FileWrite", false)) {
            crate::permissions::PermissionDecision::Ask { .. } => {}
            other => panic!("Expected Ask, got {:?}", other),
        }
    }

    #[test]
    fn test_managed_interactive_default_allows_workspace_read() {
        let manager = std::sync::Arc::new(std::sync::Mutex::new(
            crate::permissions::PermissionManager::new(
                crate::config::PermissionMode::Default,
                &crate::config::Settings::default(),
                &[],
                &[],
            ),
        ));
        let handler = crate::permissions::InteractivePermissionHandler::with_manager(manager);
        let mut req = make_req("Read", true);
        req.path = Some("/workspace/src/lib.rs".to_string());
        req.working_dir = Some(std::path::PathBuf::from("/workspace"));
        assert_eq!(
            handler.check_permission(&req),
            crate::permissions::PermissionDecision::Allow
        );
    }

    // ---- Message content tests ----------------------------------------------

    #[test]
    fn test_message_get_all_text_multiple_blocks() {
        let msg = Message::assistant_blocks(vec![
            ContentBlock::Text {
                text: "First ".into(),
            },
            ContentBlock::Text {
                text: "Second".into(),
            },
        ]);
        assert_eq!(msg.get_all_text(), "First Second");
    }

    #[test]
    fn test_message_interleaved_thinking_blocks_keep_order() {
        // A single turn may carry several thinking blocks interleaved with
        // text (stream-order assembly, e.g. Gemini turnaround thinking).
        let msg = Message::assistant_blocks(vec![
            ContentBlock::Text { text: "A ".into() },
            ContentBlock::Thinking {
                thinking: "ponder one".into(),
                signature: "s1".into(),
            },
            ContentBlock::Text { text: "B ".into() },
            ContentBlock::Thinking {
                thinking: "ponder two".into(),
                signature: "s2".into(),
            },
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "read_file".into(),
                input: serde_json::json!({}),
                thought_signature: None,
            },
        ]);
        let thinking: Vec<&str> = msg
            .get_thinking_blocks()
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Thinking { thinking, .. } => Some(thinking.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            thinking,
            vec!["ponder one", "ponder two"],
            "thinking blocks must keep stream order"
        );
        assert_eq!(
            msg.get_all_text(),
            "A B ",
            "get_all_text must not leak thinking content"
        );
    }

    #[test]
    fn test_message_get_text_returns_first_text_block() {
        let msg = Message::assistant_blocks(vec![
            ContentBlock::Thinking {
                thinking: "reasoning".into(),
                signature: "sig".into(),
            },
            ContentBlock::Text {
                text: "answer".into(),
            },
        ]);
        assert_eq!(msg.get_text(), Some("answer"));
    }

    #[test]
    fn test_message_has_tool_use_false() {
        let msg = Message::user("just text");
        assert!(!msg.has_tool_use());
    }

    #[test]
    fn test_cost_tracker_cumulative() {
        let tracker = CostTracker::new();
        tracker.add_usage(1000, 500, 100, 50);
        tracker.add_usage(200, 100, 0, 0);
        assert_eq!(tracker.input_tokens(), 1200);
        assert_eq!(tracker.output_tokens(), 600);
    }

    #[test]
    fn test_cost_tracker_initial_zero() {
        let tracker = CostTracker::new();
        assert_eq!(tracker.input_tokens(), 0);
        assert_eq!(tracker.output_tokens(), 0);
        assert_eq!(tracker.total_cost_usd(), 0.0);
    }

    #[test]
    fn test_cost_tracker_unpriced_reports_no_cost() {
        // Regression: `new()` used to start on Opus pricing, so any path that
        // never called `set_model` reported a fabricated dollar cost for free
        // traffic. 3000 in + 1000 out is the case that exposed it:
        // 3000*15/Mtok + 1000*75/Mtok = $0.12 for a session that owed nothing.
        let tracker = CostTracker::new();
        tracker.add_usage(3000, 1000, 0, 0);
        assert_eq!(tracker.total_cost_usd(), 0.0);
    }

    #[test]
    fn test_cost_tracker_prices_once_a_model_is_set() {
        let tracker = CostTracker::new();
        tracker.set_model("claude-opus");
        tracker.add_usage(3000, 1000, 0, 0);
        assert!(
            (tracker.total_cost_usd() - 0.12).abs() < 1e-9,
            "explicit Opus pricing must still bill, got {}",
            tracker.total_cost_usd()
        );
    }

    #[test]
    fn test_cost_tracker_free_model() {
        let tracker = CostTracker::with_model("deepseek-v4-flash-free");
        tracker.add_usage(1000, 500, 200, 100);
        // Free models should have zero cost even with token usage
        assert_eq!(tracker.total_cost_usd(), 0.0);
    }

    #[test]
    fn test_cost_tracker_local_provider_bare_model_is_free() {
        let tracker = CostTracker::new();
        tracker.set_provider_model("ollama", "ornith:tuned-32k");
        tracker.add_usage(3000, 1000, 0, 0);
        assert_eq!(tracker.total_cost_usd(), 0.0);
    }

    #[test]
    fn test_model_pricing_free_variants() {
        // Test that models ending with -free use FREE pricing
        assert_eq!(
            cost::ModelPricing::for_model("deepseek-v4-flash-free"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("zen/minimax-m2.5-free"),
            cost::ModelPricing::FREE
        );

        // Test that models starting with free/ use FREE pricing
        assert_eq!(
            cost::ModelPricing::for_model("free/auto"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("free/some-model"),
            cost::ModelPricing::FREE
        );

        // Test that upstream-prefixed free models use FREE pricing
        assert_eq!(
            cost::ModelPricing::for_model("groq/llama-3.3-70b-versatile"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("zai/glm-4.7-flash"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("google/gemini-2.5-flash"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("groq/openai/gpt-oss-120b"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("nvidia/openai/gpt-oss-120b"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("github-copilot/gpt-4o-2024-11-20"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("openrouter/free"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("opencode-zen/minimax-m2.5-free"),
            cost::ModelPricing::FREE,
            "the `-free` suffix keeps a zero-cost Zen model free"
        );
        // Paid Zen models are billed through Console, so they must not inherit
        // the free-upstream zero price (Zen is not a free catalog upstream).
        assert_eq!(
            cost::ModelPricing::for_model("opencode-zen/claude-sonnet-4-6"),
            cost::ModelPricing::SONNET
        );
        assert_eq!(
            cost::ModelPricing::for_model("zai/glm-4.6"),
            cost::ModelPricing::FREE
        );
        // The billed direct Z.AI provider (zhipuai) is no longer classified as FREE.
        assert_eq!(
            cost::ModelPricing::for_model("zhipuai/glm-4.5"),
            cost::ModelPricing::SONNET
        );

        // Test that other models use their appropriate pricing
        assert_eq!(
            cost::ModelPricing::for_model("claude-opus"),
            cost::ModelPricing::OPUS
        );
        assert_eq!(
            cost::ModelPricing::for_model("claude-haiku"),
            cost::ModelPricing::HAIKU
        );
        assert_eq!(
            cost::ModelPricing::for_model("claude-sonnet"),
            cost::ModelPricing::SONNET
        );

        // Local providers are $0 even with bare server model tags.
        assert_eq!(
            cost::ModelPricing::for_model("ollama/ornith:tuned-32k"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_model("llamacpp/qwen3:8b"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_provider_model("ollama", "ornith:tuned-32k"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_provider_model("lmstudio", "my/model:Q4"),
            cost::ModelPricing::FREE
        );
        assert_eq!(
            cost::ModelPricing::for_provider_model("anthropic", "claude-sonnet-4-6"),
            cost::ModelPricing::SONNET
        );
        assert_eq!(
            cost::ModelPricing::try_for_provider_model("ollama", "ornith:tuned-32k"),
            Some(cost::ModelPricing::FREE)
        );
        assert_eq!(
            cost::ModelPricing::try_for_model("ollama/ornith:tuned-32k"),
            Some(cost::ModelPricing::FREE)
        );
        assert_eq!(
            cost::ModelPricing::try_for_model("unknown-paid-model"),
            None
        );
    }

    #[test]
    fn managed_agent_config_serde_round_trip() {
        let cfg = ManagedAgentConfig {
            enabled: true,
            manager_model: "anthropic/claude-opus-4-6".to_string(),
            executor_model: "anthropic/claude-sonnet-4-6".to_string(),
            executor_max_turns: 10,
            max_concurrent_executors: 4,
            budget_split: BudgetSplitPolicy::Percentage { manager_pct: 30 },
            total_budget_usd: Some(5.0),
            preset_name: Some("anthropic-tiered".to_string()),
            executor_isolation: false,
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let decoded: ManagedAgentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.manager_model, "anthropic/claude-opus-4-6");
        assert_eq!(decoded.executor_max_turns, 10);
    }

    #[test]
    fn budget_split_policy_defaults_to_shared_pool() {
        let json = r#"{"enabled":true,"manager_model":"a/b","executor_model":"a/c"}"#;
        let cfg: ManagedAgentConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.budget_split, BudgetSplitPolicy::SharedPool);
        assert_eq!(cfg.executor_max_turns, 10);
    }

    #[test]
    fn builtin_presets_all_have_valid_model_format() {
        for preset in builtin_managed_agent_presets() {
            assert!(
                preset.manager_model.contains('/'),
                "Preset {} manager_model must be provider/model",
                preset.name
            );
            assert!(
                preset.executor_model.contains('/'),
                "Preset {} executor_model must be provider/model",
                preset.name
            );
        }
    }

    // ---- Background task cancellation (issue #219) --------------------------

    /// Cancelling a task must signal the cancellation token attached to it, not
    /// merely relabel its status. Without this, a "cancelled" background agent
    /// keeps running and editing files.
    #[test]
    fn registry_cancel_signals_attached_token() {
        use tokio_util::sync::CancellationToken;

        let registry = tasks::TaskRegistry::new();
        let id = registry.register(tasks::BackgroundTask::new("cancellable task"));

        let token = CancellationToken::new();
        registry.set_cancel_token(&id, token.clone());
        assert!(!token.is_cancelled());

        registry.cancel(&id);

        assert!(
            token.is_cancelled(),
            "cancel() must signal the attached cancellation token"
        );
        assert_eq!(
            registry.get(&id).unwrap().status,
            tasks::TaskStatus::Cancelled
        );
    }

    /// A running work loop that holds the registered token (as the background
    /// sub-agent's `run_query_loop` does) must actually stop when the task is
    /// cancelled through the registry.
    #[tokio::test]
    async fn spawned_loop_observes_registry_cancellation() {
        use std::time::Duration;
        use tokio_util::sync::CancellationToken;

        let registry = tasks::TaskRegistry::new();
        let mut task = tasks::BackgroundTask::new("bg loop");
        let id = task.id.clone();
        let token = CancellationToken::new();
        // Attach at registration, exactly as the background spawn does.
        task.cancel_token = Some(token.clone());
        registry.register(task);

        // Stand-in for run_query_loop: keep "working" until the shared token is
        // signalled, mirroring the real loop's between-turn cancellation check.
        let loop_token = token.clone();
        let handle = tokio::spawn(async move {
            loop {
                if loop_token.is_cancelled() {
                    return "cancelled";
                }
                tokio::select! {
                    _ = loop_token.cancelled() => return "cancelled",
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                }
            }
        });

        // Let the loop start spinning, then cancel via the registry.
        tokio::time::sleep(Duration::from_millis(10)).await;
        registry.cancel(&id);

        let reason = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("loop must stop promptly after cancellation")
            .expect("loop task must not panic");

        assert_eq!(reason, "cancelled");
        assert!(token.is_cancelled());
        assert_eq!(
            registry.get(&id).unwrap().status,
            tasks::TaskStatus::Cancelled
        );
    }

    // ---- Settings store robustness (settings.json corrupt handling) ---------

    /// Run a settings-store test with `CLAWDE_HOME` redirected to a temp dir,
    /// restoring the previous value afterwards — even during unwinding from a
    /// panic. Serialized via `crate::paths::ENV_LOCK`.
    fn with_settings_home<T>(f: impl FnOnce() -> T) -> T {
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = std::env::var_os("CLAWDE_HOME");
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", tmp.path());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        match prev {
            Some(v) => std::env::set_var("CLAWDE_HOME", v),
            None => std::env::remove_var("CLAWDE_HOME"),
        }
        match result {
            Ok(v) => v,
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    #[test]
    fn settings_clean_file_loads_without_error() {
        with_settings_home(|| {
            let path = crate::config::Settings::global_settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, r#"{"autoCompact": true}"#).unwrap();

            let settings = crate::config::Settings::load_sync().unwrap();
            assert!(settings.load_error.is_none());
            assert!(settings.auto_compact);
        });
    }

    #[test]
    fn settings_jsonc_global_file_loads_without_error() {
        with_settings_home(|| {
            let path = crate::config::Settings::global_settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                "{\n  // comment\n  \"autoCompact\": true\n  /* block */\n}\n",
            )
            .unwrap();

            let settings = crate::config::Settings::load_sync().unwrap();
            assert!(
                settings.load_error.is_none(),
                "JSONC comments are documented for settings.json and must not be reported as corrupt: {:?}",
                settings.load_error
            );
            assert!(settings.auto_compact);

            // Saving must not back up or replace a JSONC file that parsed cleanly.
            settings.save_sync().unwrap();
            let backups = std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("settings.json.corrupt-")
                })
                .count();
            assert_eq!(backups, 0, "a valid JSONC file must not be flagged corrupt");
        });
    }

    #[test]
    fn strip_jsonc_comments_handles_escaped_quotes_and_trailing_backslashes() {
        let input = r#"{
  // line comment
  "path": "C:\\dir\\",
  /* block comment */
  "url": "https://example.com//kept",
  "quoted": "a\"b"
}"#;
        let stripped = crate::config::strip_jsonc_comments(input);
        let value: serde_json::Value =
            serde_json::from_str(&stripped).expect("stripped JSONC must parse as JSON");
        assert_eq!(value["path"], r#"C:\dir\"#);
        assert_eq!(value["url"], "https://example.com//kept");
        assert_eq!(value["quoted"], "a\"b");
    }

    #[test]
    fn settings_corrupt_file_records_load_error_and_backs_up() {
        with_settings_home(|| {
            let path = crate::config::Settings::global_settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{ not valid json ").unwrap();

            let settings = crate::config::Settings::load_sync().unwrap();
            assert!(
                settings.load_error.is_some(),
                "corrupt file must record a load error, not silently default"
            );
            // Defaults are used.
            assert!(settings.providers.is_empty());

            // Saving backs the corrupt file up first and writes valid JSON.
            settings.save_sync().unwrap();
            let on_disk = std::fs::read_to_string(&path).unwrap();
            assert!(on_disk.contains('{'));
            let backups: Vec<_> = std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("settings.json.corrupt-")
                })
                .collect();
            assert_eq!(backups.len(), 1, "expected one corrupt backup");
            assert_eq!(
                std::fs::read_to_string(backups[0].path()).unwrap(),
                "{ not valid json "
            );
        });
    }

    #[test]
    fn settings_partial_file_loads_with_defaults_and_error() {
        with_settings_home(|| {
            let path = crate::config::Settings::global_settings_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Valid JSON, but a field with the wrong type (config as a number).
            std::fs::write(&path, r#"{"config": 42}"#).unwrap();

            let settings = crate::config::Settings::load_sync().unwrap();
            assert!(
                settings.load_error.is_some(),
                "type-mismatched fields must be reported, not silently dropped"
            );
        });
    }
}
