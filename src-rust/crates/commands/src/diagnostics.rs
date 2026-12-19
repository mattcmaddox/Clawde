// Diagnostic commands: `/btw`, `/ctx-viz`, `/diagnostics`, `/heapdump`, `/insights`.
//
// Extracted from lib.rs (issue #232).

use super::*;
use async_trait::async_trait;

pub struct BtwCommand;
pub struct CtxVizCommand;
pub struct DiagnosticsCommand;
pub struct HeapdumpCommand;
pub struct InsightsCommand;

// ---- /btw ----------------------------------------------------------------

#[async_trait]
impl SlashCommand for BtwCommand {
    fn name(&self) -> &str {
        "btw"
    }
    fn description(&self) -> &str {
        "Ask a side question without adding it to conversation history"
    }
    fn help(&self) -> &str {
        "Usage: /btw <question>\n\n\
         Submits a background question to the model without it becoming part of\n\
         the main conversation context. The response is shown inline but not\n\
         stored in the message history.\n\n\
         Example:\n\
           /btw what is the capital of France?"
    }

    async fn execute(&self, args: &str, _ctx: &mut CommandContext) -> CommandResult {
        let question = args.trim();
        if question.is_empty() {
            return CommandResult::Error(
                "Usage: /btw <question>  — provide a question after /btw".to_string(),
            );
        }

        // Surface as a special user message tagged as a side-question so the
        // REPL/TUI can handle it as a non-history query. We inject a system tag
        // that tells the backend to answer but not record the exchange.
        CommandResult::UserMessage(format!(
            "[/btw side-question — answer inline, do not store in history]: {}",
            question
        ))
    }
}

// ---- /ctx-viz (context visualizer) ---------------------------------------
// In interactive mode the TUI intercepts /ctx-viz and opens the real-time
// overlay (see app.rs intercept_slash_command).  This command only runs in
// headless/non-TUI mode and returns a compact one-line summary.

#[async_trait]
impl SlashCommand for CtxVizCommand {
    fn name(&self) -> &str {
        "ctx-viz"
    }
    fn aliases(&self) -> Vec<&str> {
        vec!["context-visualizer", "ctx"]
    }
    fn description(&self) -> &str {
        "Open the context window & usage overlay (or print summary in headless mode)"
    }
    fn help(&self) -> &str {
        "Usage: /ctx-viz\n\n\
         Opens an interactive overlay showing context-window usage, category\n\
         breakdown, rate limits, message counts, tool-call stats, and session cost.\n\
         In headless mode, prints a compact summary plus category breakdown."
    }

    async fn execute(&self, _args: &str, ctx: &mut CommandContext) -> CommandResult {
        let model = ctx.config.effective_model().to_string();
        let provider_id = ctx.config.selected_provider_id();
        crate::refresh_ollama_defaults_for_display(&ctx.config, provider_id, &model).await;
        let registry = clawde_api::ModelRegistry::new();
        let context_window = clawde_query::compact::resolve_context_window_for_config(
            Some(&registry),
            &ctx.config,
            provider_id,
            &model,
        );

        let analysis = clawde_query::context_analyzer::analyze_context(None, None, &ctx.messages);
        let context_tokens = analysis.total_tokens;
        let total_cost = ctx.cost_tracker.total_cost_usd();

        let msg_count = ctx.messages.len();
        let user_msgs = ctx
            .messages
            .iter()
            .filter(|m| m.role == clawde_core::types::Role::User)
            .count();
        let assistant_msgs = ctx
            .messages
            .iter()
            .filter(|m| m.role == clawde_core::types::Role::Assistant)
            .count();
        let tool_calls: usize = ctx
            .messages
            .iter()
            .flat_map(|m| m.get_tool_use_blocks())
            .count();

        let pct = if context_window > 0 {
            (context_tokens as f64 / context_window as f64) * 100.0
        } else {
            0.0
        };
        let breakdown = clawde_query::context_analyzer::format_ctx_viz(&analysis, context_window);

        // Last-seen GitHub API quota (populated by update checks / /update).
        let gh_line = clawde_core::github::last_rate_limit()
            .map(|rl| {
                format!(
                    " — GitHub API: {}/{} requests ({})",
                    rl.remaining,
                    rl.limit,
                    clawde_core::github::format_reset(
                        rl.reset_unix,
                        clawde_core::github::unix_now()
                    )
                )
            })
            .unwrap_or_default();

        CommandResult::Message(format!(
            "Context: ~{total:.0}K / {window:.0}K tokens ({pct:.1}%) — \
             {msgs} msgs ({user}U/{asst}A, {tc} tools) — ${cost:.4}{gh_line}\n\n{breakdown}",
            total = context_tokens as f64 / 1000.0,
            window = context_window as f64 / 1000.0,
            pct = pct,
            msgs = msg_count,
            user = user_msgs,
            asst = assistant_msgs,
            tc = tool_calls,
            cost = total_cost,
        ))
    }
}

// ---- /diagnostics (durable execution journal) -----------------------------

fn format_run_diagnostics(
    session_id: &str,
    state: &clawde_core::session_storage::RunJournalState,
) -> String {
    if state.run_id.is_none() && state.latest_checkpoint.is_none() {
        return format!(
            "Run Diagnostics\n\
             ─────────────────────────────\n\
             Session        : {session_id}\n\
             Run state      : no run journal yet"
        );
    }

    let mut lines = vec![
        format!("  Session           : {session_id}"),
        format!(
            "  Latest run        : {}",
            state.run_id.as_deref().unwrap_or("(none)")
        ),
        format!("  Run state         : {}", state.status.as_str()),
        format!(
            "  Recovery reason   : {}",
            state.recovery_reason.as_deref().unwrap_or("none")
        ),
    ];
    if let Some(error) = state.last_error.as_deref() {
        lines.push(format!("  Last error        : {error}"));
    }
    lines.push(format!(
        "  Attempts          : {} ({} failed)",
        state.attempts, state.failed_attempts
    ));
    lines.push(format!(
        "  Tool checkpoints  : {}",
        state.checkpointed_tools
    ));
    if let Some(blocked) = state.blocked_tool.as_deref() {
        lines.push(format!("  Blocked tool      : {blocked}"));
    }
    if let Some(incomplete) = state.incomplete_tool.as_ref() {
        lines.push(format!(
            "  Incomplete tool   : {} ({}) [{}]",
            incomplete.tool_name,
            incomplete.tool_use_id,
            incomplete.status.as_str()
        ));
    }
    if let Some(checkpoint) = state.latest_checkpoint.as_ref() {
        let paths = if checkpoint.file_paths.is_empty() {
            String::new()
        } else {
            format!(" — {}", checkpoint.file_paths.join(", "))
        };
        lines.push(format!(
            "  Latest checkpoint : {} {} [{}]{paths}",
            checkpoint.tool_name,
            checkpoint.tool_use_id,
            checkpoint.status.as_str()
        ));
    }
    if let Some(updated) = state.updated_at.as_deref() {
        lines.push(format!("  Updated           : {updated}"));
    }
    format!(
        "Run Diagnostics\n─────────────────────────────\n{}",
        lines.join("\n")
    )
}

#[async_trait]
impl SlashCommand for DiagnosticsCommand {
    fn name(&self) -> &str {
        "diagnostics"
    }
    fn description(&self) -> &str {
        "Show latest run state and recovery reason"
    }
    fn help(&self) -> &str {
        "Usage: /diagnostics\n\n\
         Shows the durable execution journal for the current session:\n\
         latest run id and state, recovery reason, provider attempts,\n\
         mutating-tool checkpoints, and any blocked incomplete tool call."
    }

    async fn execute(&self, _args: &str, ctx: &mut CommandContext) -> CommandResult {
        match clawde_core::session_store::load_run_journal(&ctx.working_dir, &ctx.session_id).await
        {
            Ok(state) => CommandResult::Message(format_run_diagnostics(&ctx.session_id, &state)),
            Err(error) => CommandResult::Error(format!(
                "Could not load run journal for session '{}': {error}",
                ctx.session_id
            )),
        }
    }
}

// ---- /heapdump -----------------------------------------------------------

#[async_trait]
impl SlashCommand for HeapdumpCommand {
    fn name(&self) -> &str {
        "heapdump"
    }
    fn description(&self) -> &str {
        "Show process memory and diagnostic information"
    }
    fn help(&self) -> &str {
        "Usage: /heapdump\n\n\
         Displays a diagnostic snapshot of the current process:\n\
         process ID, platform, architecture, and available memory info.\n\
         On Linux, reads /proc/self/status for RSS/VmPeak figures.\n\
         On other platforms, reports what is available from the OS."
    }

    async fn execute(&self, _args: &str, _ctx: &mut CommandContext) -> CommandResult {
        let pid = std::process::id();
        let platform = std::env::consts::OS;
        let arch = std::env::consts::ARCH;

        let mut lines: Vec<String> = Vec::new();
        lines.push(format!("  Process ID : {}", pid));
        lines.push(format!("  Platform   : {}", platform));
        lines.push(format!("  Arch       : {}", arch));

        // On Linux, pull memory figures from /proc/self/status
        #[cfg(target_os = "linux")]
        {
            match std::fs::read_to_string("/proc/self/status") {
                Ok(status) => {
                    for line in status.lines() {
                        let key = line.split(':').next().unwrap_or("").trim();
                        if matches!(key, "VmPeak" | "VmRSS" | "VmSize" | "VmData" | "Threads") {
                            let value = line.split(':').nth(1).unwrap_or("").trim();
                            lines.push(format!("  {:10} : {}", key, value));
                        }
                    }
                }
                Err(e) => {
                    lines.push(format!("  (could not read /proc/self/status: {})", e));
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            lines.push("  Memory stats: not available on this platform".to_string());
            lines.push("  (Linux /proc/self/status required for detailed figures)".to_string());
        }

        let body = lines.join("\n");
        CommandResult::Message(format!(
            "Heap Diagnostic\n\
             ─────────────────────────────\n\
             {body}"
        ))
    }
}

// ---- /insights -----------------------------------------------------------

#[async_trait]
impl SlashCommand for InsightsCommand {
    fn name(&self) -> &str {
        "insights"
    }
    fn description(&self) -> &str {
        "Generate a session analysis report with conversation statistics"
    }
    fn help(&self) -> &str {
        "Usage: /insights\n\n\
         Analyses the current conversation and prints a statistics report:\n\
         turn count, token usage, tools invoked, most-used tool, and more."
    }

    async fn execute(&self, _args: &str, ctx: &mut CommandContext) -> CommandResult {
        let messages = &ctx.messages;

        // Count turns (user / assistant pairs)
        let user_turns: usize = messages
            .iter()
            .filter(|m| matches!(m.role, clawde_core::types::Role::User))
            .count();
        let assistant_turns: usize = messages
            .iter()
            .filter(|m| matches!(m.role, clawde_core::types::Role::Assistant))
            .count();
        let total_turns = user_turns.min(assistant_turns);

        // Count tool_use blocks and track frequency
        let mut tool_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for msg in messages {
            for block in msg.get_tool_use_blocks() {
                if let clawde_core::types::ContentBlock::ToolUse { name, .. } = block {
                    *tool_counts.entry(name.clone()).or_insert(0) += 1;
                }
            }
        }
        let total_tool_calls: usize = tool_counts.values().sum();
        let most_frequent_tool = tool_counts
            .iter()
            .max_by_key(|(_, &v)| v)
            .map(|(k, v)| format!("{} ({} calls)", k, v))
            .unwrap_or_else(|| "none".to_string());

        // Token stats from cost_tracker
        let input_tokens = ctx.cost_tracker.input_tokens();
        let output_tokens = ctx.cost_tracker.output_tokens();
        let total_tokens = ctx.cost_tracker.total_tokens();
        let total_cost = ctx.cost_tracker.total_cost_usd();

        let avg_tokens_per_turn = if total_turns > 0 {
            total_tokens / total_turns as u64
        } else {
            0
        };

        CommandResult::Message(format!(
            "Session Insights\n\
             ──────────────────────────────────────\n\
             Conversation\n\
             ├─ User turns          : {user_turns}\n\
             ├─ Assistant turns     : {assistant_turns}\n\
             └─ Completed exchanges : {total_turns}\n\
             \n\
             Tokens\n\
             ├─ Input               : {input_tokens}\n\
             ├─ Output              : {output_tokens}\n\
             ├─ Total               : {total_tokens}\n\
             └─ Avg per exchange    : {avg_tokens_per_turn}\n\
             \n\
             Cost\n\
             └─ Estimated USD       : ${total_cost:.4}\n\
             \n\
             Tools\n\
             ├─ Total calls         : {total_tool_calls}\n\
             └─ Most used           : {most_frequent_tool}",
            user_turns = user_turns,
            assistant_turns = assistant_turns,
            total_turns = total_turns,
            input_tokens = input_tokens,
            output_tokens = output_tokens,
            total_tokens = total_tokens,
            avg_tokens_per_turn = avg_tokens_per_turn,
            total_cost = total_cost,
            total_tool_calls = total_tool_calls,
            most_frequent_tool = most_frequent_tool,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::session_storage::{RunJournalState, RunJournalStatus};

    #[test]
    fn diagnostics_formats_latest_run_state_and_recovery_reason() {
        let state = RunJournalState {
            run_id: Some("run-42".to_string()),
            status: RunJournalStatus::Blocked,
            recovery_reason: Some(
                "incomplete mutating tool call 'Write' (tool_use_id call-1); resume failed closed"
                    .to_string(),
            ),
            attempts: 3,
            failed_attempts: 2,
            blocked_tool: Some("Write".to_string()),
            ..Default::default()
        };
        let output = format_run_diagnostics("sess-diag", &state);
        assert!(output.contains("Latest run        : run-42"));
        assert!(output.contains("Run state         : blocked"));
        assert!(output.contains("Recovery reason   : incomplete mutating tool call 'Write'"));
        assert!(output.contains("Attempts          : 3 (2 failed)"));
        assert!(output.contains("Blocked tool      : Write"));
    }

    #[test]
    fn diagnostics_reports_empty_journal() {
        let output = format_run_diagnostics("sess-empty", &RunJournalState::default());
        assert!(output.contains("no run journal yet"));
    }
}
