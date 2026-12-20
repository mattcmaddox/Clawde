// tool_exec.rs — Shared parallel tool-execution core (refactor-loop-health
// Phase A).
//
// The query loop's two request paths (provider dispatch and explicit
// Anthropic) each used to carry their own Phase 1/2/3 tool executor, so every
// loop-health change was a two-site edit and the sites drifted
// (docs/refactor-loop-health.md §3b). This module is the single shared
// implementation:
//
//   - `prepare_tool_batch` — Phase 1: ToolStart events, write/signature
//     tracking, PreToolUse hooks (config + plugins), malformed-args fallback.
//   - `execute_tool_batch`  — Phase 2/3: parallel dispatch raced against the
//     cancel token, PostToolUse hooks, deterministic check observation, error
//     classification, ToolEnd events, result blocks, repeat-tool reminders.
//   - `TurnToolState`       — per-turn accumulator consumed by the no-progress
//     detector and plan evidence, replacing the scattered loop locals.
//
// Deliberate unifications pinned by the drift audit:
//   - PostToolUse hooks are skipped when the batch was cancelled (they run
//     external commands and would defeat the point of returning promptly).
//   - Hook/plugin blocks carry `PermissionDenied` (B1) so the no-progress
//     detector treats them as recoverable, not unclassified hard-fatal.
//   - ToolResult blocks use the canonical wire form: `is_error` omitted on
//     success.

use serde_json::Value;
use tokio::sync::mpsc;
use tracing::warn;

use clawde_tools::{Tool, ToolContext, ToolErrorCode, ToolResult};

use crate::repeat_guard::RepeatCallDetector;
use crate::runner::tools::{execute_tool_for_task, run_tool_batch};
use crate::{deterministic_check_observation, is_write_tool, QueryEvent};

/// Per-turn tool-health accumulator, replacing the scattered loop locals
/// (refactor-loop-health Phase A / W2). Lives across the turn; `clear_turn`
/// is called when a continuation starts a fresh verification scope.
#[derive(Debug, Default)]
pub(crate) struct TurnToolState {
    /// Signatures of every tool call prepared this logical turn, in order.
    pub(crate) signatures: Vec<String>,
    /// Total error results observed this turn.
    pub(crate) error_count: u32,
    /// Errors whose code is fatal (`!is_recoverable()` or unclassified).
    pub(crate) fatal_error_count: u32,
    /// Fatal errors that are NOT deterministic check failures (RunTests/
    /// RunLints) — the "uncorrectable" class for the stop message.
    pub(crate) hard_fatal_error_count: u32,
    /// Whether a deterministic check tool ran this turn.
    pub(crate) check_run: bool,
    /// Whether a deterministic check tool failed or timed out this turn.
    pub(crate) check_failed: bool,
}

impl TurnToolState {
    /// Classify one tool result into the turn counters. `check_failed`
    /// (RunTests/RunLints failing or timing out) is excluded from the
    /// hard-fatal bucket because test failures are fixable by writing code —
    /// the write would reset the no-progress streak, so the stop message must
    /// not call them "uncorrectable".
    pub(crate) fn observe(&mut self, name: &str, result: &ToolResult) {
        let (check_run, check_failed) = deterministic_check_observation(name, result);
        self.check_run |= check_run;
        self.check_failed |= check_failed;
        if result.is_error {
            self.error_count += 1;
            if result.error_code.is_none_or(|code| !code.is_recoverable()) {
                self.fatal_error_count += 1;
                if !check_failed {
                    self.hard_fatal_error_count += 1;
                }
            }
        }
    }

    /// Reset per-turn accumulation (continuation boundary / new turn).
    pub(crate) fn clear_turn(&mut self) {
        self.signatures.clear();
        self.error_count = 0;
        self.fatal_error_count = 0;
        self.hard_fatal_error_count = 0;
        self.check_run = false;
        self.check_failed = false;
    }
}

/// A tool call prepared for execution. `blocked_result` is `Some` when a
/// PreToolUse hook, a plugin veto, or the malformed-args fallback prevented
/// execution — the result is synthesized without ever running the tool.
pub(crate) struct PreparedTool {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) input: Value,
    pub(crate) blocked_result: Option<ToolResult>,
}

/// Immutable execution dependencies bundled so `execute_tool_batch` keeps a
/// readable signature (refactor-loop-health R1).
pub(crate) struct ToolExecCtx<'a> {
    pub(crate) tools: &'a [Box<dyn Tool>],
    pub(crate) tool_ctx: &'a ToolContext,
    pub(crate) active_task_id: Option<&'a str>,
    pub(crate) cancel_token: &'a tokio_util::sync::CancellationToken,
    pub(crate) event_tx: Option<&'a mpsc::UnboundedSender<QueryEvent>>,
    /// Durable journal for mutating-tool checkpoints. `None` when the loop is
    /// not the session owner (sub-agents must not write the parent journal).
    pub(crate) run_journal: Option<&'a crate::run_journal::RunJournal>,
}

/// Phase 1: sequential pre-hook pass over the turn's tool calls.
///
/// For each call: emit `ToolStart`, record the no-progress signature, run
/// PreToolUse hooks (config then plugins — a veto blocks execution), and fall
/// back to the malformed-args error for calls whose streamed JSON failed to
/// parse (`malformed` is empty for stream handlers that do not detect them,
/// e.g. the Anthropic path — D6). Also advances the goal re-anchor counter so
/// the milestone moves on both request paths.
pub(crate) async fn prepare_tool_batch(
    tool_calls: &[(String, String, Value)],
    tool_ctx: &ToolContext,
    event_tx: Option<&mpsc::UnboundedSender<QueryEvent>>,
    malformed: &std::collections::HashSet<String>,
    state: &mut TurnToolState,
    total_tool_calls: &mut u32,
) -> Vec<PreparedTool> {
    let mut prepared = Vec::with_capacity(tool_calls.len());
    for (tool_id, tool_name, tool_input) in tool_calls {
        if let Some(tx) = event_tx {
            let _ = tx.send(QueryEvent::ToolStart {
                tool_name: tool_name.clone(),
                tool_id: tool_id.clone(),
                input_json: tool_input.to_string(),
            });
        }
        state.signatures.push(format!(
            "{}:{}",
            tool_name,
            serde_json::to_string(tool_input).unwrap_or_default()
        ));

        // PreToolUse hooks (config + plugins). A hook veto takes priority over
        // the malformed-args fallback: a blocked call is never executed.
        let hooks = &tool_ctx.config.hooks;
        let hook_ctx = clawde_core::hooks::HookContext {
            event: "PreToolUse".to_string(),
            tool_name: Some(tool_name.clone()),
            tool_input: Some(tool_input.clone()),
            tool_output: None,
            is_error: None,
            session_id: Some(tool_ctx.session_id.clone()),
            upstream_id: None,
            model: None,
            elapsed_ms: None,
            cost_usd: None,
            fallback_used: None,
            retries: None,
        };
        let pre_outcome = clawde_core::hooks::run_hooks(
            hooks,
            clawde_core::config::HookEvent::PreToolUse,
            &hook_ctx,
            &tool_ctx.working_dir,
        )
        .await;

        let plugin_pre_outcome = clawde_plugins::run_global_pre_tool_hook(tool_name, tool_input);

        // B1: hook/plugin blocks carry `PermissionDenied` so the no-progress
        // detector classifies them as recoverable (real signature, headroom to
        // iterate) instead of an unclassified hard-fatal "uncorrectable" error.
        let blocked_result = if let clawde_core::hooks::HookOutcome::Blocked(reason) = pre_outcome {
            warn!(tool = %tool_name, reason = %reason, "PreToolUse hook blocked execution");
            Some(ToolResult::error_with_code(
                ToolErrorCode::PermissionDenied,
                format!("Blocked by hook: {}", reason),
            ))
        } else if let clawde_plugins::HookOutcome::Deny(reason) = plugin_pre_outcome {
            warn!(tool = %tool_name, reason = %reason, "Plugin PreToolUse hook blocked execution");
            Some(ToolResult::error_with_code(
                ToolErrorCode::PermissionDenied,
                format!("Blocked by plugin hook: {}", reason),
            ))
        } else if malformed.contains(tool_id) {
            Some(ToolResult::error_with_code(
                ToolErrorCode::InvalidInput,
                format!(
                    "Tool call '{}' was not executed: its arguments were malformed or truncated JSON. {}",
                    tool_name,
                    ToolErrorCode::InvalidInput.recovery_hint()
                ),
            ))
        } else {
            None
        };
        prepared.push(PreparedTool {
            id: tool_id.clone(),
            name: tool_name.clone(),
            input: tool_input.clone(),
            blocked_result,
        });
    }
    // Goal re-anchoring counts every prepared call (blocked included), so the
    // milestone advances identically on both request paths.
    *total_tool_calls += prepared.len() as u32;
    prepared
}

/// Phase 2/3: dispatch the prepared batch and post-process the results.
///
/// Blocked tools yield a ready future with their pre-computed result; the
/// rest execute concurrently via `run_tool_batch`, raced against the cancel
/// token (issue #218) so in-flight tools are abandoned promptly on
/// cancellation and a cancelled ToolResult is synthesized for EVERY tool —
/// each tool_use still gets a matching tool_result and the history stays
/// well-formed. Returns `(result_blocks, batch_cancelled)`; the caller owns
/// the cancelled-return / message-push control flow.
pub(crate) async fn execute_tool_batch(
    ctx: &ToolExecCtx<'_>,
    prepared: &[PreparedTool],
    state: &mut TurnToolState,
    wrote_files: &mut bool,
    repeat_detector: &mut RepeatCallDetector,
) -> (Vec<clawde_core::types::ContentBlock>, bool) {
    // Durable checkpoints: write `started` before any mutating tool runs so a
    // crash mid-tool is visible on resume. Only tools that actually execute
    // (not pre-blocked calls) are checkpointed.
    let mut checkpointed = vec![false; prepared.len()];
    if let Some(journal) = ctx.run_journal {
        for (index, p) in prepared.iter().enumerate() {
            if p.blocked_result.is_none()
                && crate::run_journal::is_mutating_tool(ctx.tools, &p.name)
            {
                checkpointed[index] = true;
                journal
                    .record_checkpoint(
                        &p.id,
                        &p.name,
                        clawde_core::session_storage::RunCheckpointStatus::Started,
                        crate::run_journal::file_paths_from_input(&p.input),
                        "",
                    )
                    .await;
            }
        }
    }

    let exec_futures: Vec<_> = prepared
        .iter()
        .map(|p| {
            let task_id = ctx.active_task_id;
            if let Some(ref r) = p.blocked_result {
                let r = r.clone();
                futures::future::Either::Left(async move { r })
            } else {
                let name = p.name.clone();
                let input = p.input.clone();
                futures::future::Either::Right(async move {
                    execute_tool_for_task(&name, &input, ctx.tools, ctx.tool_ctx, task_id).await
                })
            }
        })
        .collect();

    let (exec_results, batch_cancelled) = run_tool_batch(exec_futures, ctx.cancel_token).await;

    // Phase 3: post-hooks, event emission, and result block assembly. When the
    // batch was cancelled we skip the awaiting PostToolUse hooks (they run
    // external commands and would defeat the point of returning promptly) but
    // still emit ToolEnd + build every result block so the conversation and
    // TUI stay consistent.
    let mut result_blocks: Vec<clawde_core::types::ContentBlock> =
        Vec::with_capacity(prepared.len());
    for (index, (p, result)) in prepared.iter().zip(exec_results).enumerate() {
        state.observe(&p.name, &result);
        if checkpointed.get(index).copied().unwrap_or(false) {
            if let Some(journal) = ctx.run_journal {
                let status = if batch_cancelled {
                    clawde_core::session_storage::RunCheckpointStatus::Interrupted
                } else if result.is_error {
                    clawde_core::session_storage::RunCheckpointStatus::Failed
                } else {
                    clawde_core::session_storage::RunCheckpointStatus::Completed
                };
                let summary = if result.is_error || batch_cancelled {
                    crate::run_journal::truncate_checkpoint_summary(&result.content)
                } else {
                    String::new()
                };
                journal
                    .record_checkpoint(
                        &p.id,
                        &p.name,
                        status,
                        crate::run_journal::file_paths_from_input(&p.input),
                        &summary,
                    )
                    .await;
            }
        }
        if !result.is_error && is_write_tool(&p.name) {
            *wrote_files = true;
        }

        if !batch_cancelled {
            let hooks = &ctx.tool_ctx.config.hooks;
            let post_ctx = clawde_core::hooks::HookContext {
                event: "PostToolUse".to_string(),
                tool_name: Some(p.name.clone()),
                tool_input: Some(p.input.clone()),
                tool_output: Some(result.content.clone()),
                is_error: Some(result.is_error),
                session_id: Some(ctx.tool_ctx.session_id.clone()),
                upstream_id: None,
                model: None,
                elapsed_ms: None,
                cost_usd: None,
                fallback_used: None,
                retries: None,
            };
            clawde_core::hooks::run_hooks(
                hooks,
                clawde_core::config::HookEvent::PostToolUse,
                &post_ctx,
                &ctx.tool_ctx.working_dir,
            )
            .await;

            clawde_plugins::run_global_post_tool_hook(
                &p.name,
                &p.input,
                &result.content,
                result.is_error,
            );
        }

        if let Some(tx) = ctx.event_tx {
            let _ = tx.send(QueryEvent::ToolEnd {
                tool_name: p.name.clone(),
                tool_id: p.id.clone(),
                result: result.content.clone(),
                is_error: result.is_error,
                error_code: result.error_code.map(|code| code.as_str().to_string()),
            });
        }

        // Compare raw results, not the model-facing text after adding notices.
        // Append to the existing result: a tool_use must have exactly one reply.
        let reminder = if batch_cancelled {
            None
        } else {
            repeat_detector.observe_result(
                &p.name,
                &p.input,
                &result.content,
                result.is_error,
                is_write_tool(&p.name),
            )
        };
        let mut content = result.content;
        if let Some(reminder) = reminder {
            if let Some(tx) = ctx.event_tx {
                let _ = tx.send(QueryEvent::Status(reminder.clone()));
            }
            content.push_str(&format!("\n[SYSTEM NOTICE: {reminder}]"));
        }
        // Bound oversized output, save it as an artifact, and mark every tool
        // result as untrusted data before it reaches the model.
        let content = crate::tool_output::render_tool_result_for_model(
            &p.name,
            &p.id,
            &content,
            result.is_error,
            &ctx.tool_ctx.session_id,
        )
        .await;
        // A tool that captured or rendered an image (screenshot, chart, MCP
        // image result) returns it as image blocks next to the text. Every
        // provider's tool_result encoder already understands `Blocks`; sending
        // the bytes as text made the model unable to see the image at all.
        let content = if result.images.is_empty() {
            clawde_core::types::ToolResultContent::Text(content)
        } else {
            let mut blocks = vec![clawde_core::types::ContentBlock::Text { text: content }];
            blocks.extend(
                result
                    .images
                    .iter()
                    .cloned()
                    .map(|source| clawde_core::types::ContentBlock::Image { source }),
            );
            clawde_core::types::ToolResultContent::Blocks(blocks)
        };
        result_blocks.push(clawde_core::types::ContentBlock::ToolResult {
            tool_use_id: p.id.clone(),
            content,
            // Canonical wire form: omit is_error on success.
            is_error: if result.is_error { Some(true) } else { None },
        });
    }

    (result_blocks, batch_cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::types::ContentBlock;
    use std::sync::Arc;

    /// Minimal permission handler that allows everything (non-interactive
    /// headless tests never surface prompts).
    struct AllowHandler;
    impl clawde_core::permissions::PermissionHandler for AllowHandler {
        fn check_permission(
            &self,
            _request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            clawde_core::permissions::PermissionDecision::Allow
        }
        fn request_permission(
            &self,
            _request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            clawde_core::permissions::PermissionDecision::Allow
        }
    }

    fn test_ctx() -> ToolContext {
        ToolContext {
            working_dir: std::path::PathBuf::from("/workspace"),
            permission_mode: clawde_core::config::PermissionMode::Default,
            permission_handler: Arc::new(AllowHandler),
            cost_tracker: clawde_core::cost::CostTracker::new(),
            session_id: "tool-exec-test".to_string(),
            file_history: Arc::new(parking_lot::Mutex::new(
                clawde_core::file_history::FileHistory::new(),
            )),
            current_turn: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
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
        }
    }

    /// Minimal tool returning a scripted result.
    struct FakeTool {
        name: &'static str,
        result: ToolResult,
    }

    #[async_trait::async_trait]
    impl Tool for FakeTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "fake tool"
        }
        fn permission_level(&self) -> clawde_tools::PermissionLevel {
            clawde_tools::PermissionLevel::ReadOnly
        }
        fn self_gates(&self) -> bool {
            false
        }
        fn stateful(&self) -> bool {
            false
        }
        fn input_schema(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult {
            self.result.clone()
        }
    }

    /// Tool that never completes — makes `run_tool_batch`'s cancelled branch
    /// win deterministically when the token is pre-cancelled (a ready tool
    /// future would race the cancelled branch non-deterministically).
    struct HangingTool;

    #[async_trait::async_trait]
    impl Tool for HangingTool {
        fn name(&self) -> &str {
            "hanging_tool"
        }
        fn description(&self) -> &str {
            "hangs forever"
        }
        fn permission_level(&self) -> clawde_tools::PermissionLevel {
            clawde_tools::PermissionLevel::ReadOnly
        }
        fn self_gates(&self) -> bool {
            false
        }
        fn stateful(&self) -> bool {
            false
        }
        fn input_schema(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult {
            std::future::pending::<ToolResult>().await
        }
    }

    fn prepared(id: &str, name: &str, blocked: Option<ToolResult>) -> PreparedTool {
        PreparedTool {
            id: id.to_string(),
            name: name.to_string(),
            input: serde_json::json!({"arg": 1}),
            blocked_result: blocked,
        }
    }

    fn exec_ctx<'a>(
        tools: &'a [Box<dyn Tool>],
        tool_ctx: &'a ToolContext,
        tx: &'a mpsc::UnboundedSender<QueryEvent>,
    ) -> ToolExecCtx<'a> {
        ToolExecCtx {
            tools,
            tool_ctx,
            active_task_id: None,
            cancel_token: &tool_ctx.cancel_token,
            event_tx: Some(tx),
            run_journal: None,
        }
    }

    #[test]
    fn observe_classifies_recoverable_fatal_and_check_failures() {
        // Recoverable (InvalidInput): error + fatal counters stay 0.
        let mut state = TurnToolState::default();
        state.observe(
            "Bash",
            &ToolResult::error_with_code(ToolErrorCode::InvalidInput, "bad args"),
        );
        assert_eq!(state.error_count, 1);
        assert_eq!(state.fatal_error_count, 0, "recoverable must not be fatal");
        assert_eq!(state.hard_fatal_error_count, 0);

        // Unclassified error (None code): conservative fatal + hard fatal.
        state.observe("Bash", &ToolResult::error("spawn failed"));
        assert_eq!(state.error_count, 2);
        assert_eq!(state.fatal_error_count, 1);
        assert_eq!(state.hard_fatal_error_count, 1);

        // Check failure (RunTests + TestFailed): fatal, but NOT hard fatal —
        // the stop message must say "ran checks", not "uncorrectable errors".
        state.observe(
            "RunTests",
            &ToolResult::error_with_code(ToolErrorCode::TestFailed, "tests failed: 2/14"),
        );
        assert_eq!(state.error_count, 3);
        assert_eq!(state.fatal_error_count, 2);
        assert_eq!(
            state.hard_fatal_error_count, 1,
            "check failures are fixable by writing"
        );
        assert!(state.check_run);
        assert!(state.check_failed);

        // A passing check clears the failed flag for the turn.
        let mut state2 = TurnToolState::default();
        state2.observe("RunTests", &ToolResult::success("tests passed: 14/14"));
        assert!(state2.check_run);
        assert!(!state2.check_failed);
    }

    #[tokio::test]
    async fn execute_tool_batch_builds_blocks_and_counts_errors() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(FakeTool {
            name: "ok_tool",
            result: ToolResult::success("ran"),
        })];
        let tool_ctx = test_ctx();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let exec_ctx = exec_ctx(&tools, &tool_ctx, &tx);
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        let (blocks, cancelled) = execute_tool_batch(
            &exec_ctx,
            &[prepared("t1", "ok_tool", None)],
            &mut state,
            &mut wrote_files,
            &mut detector,
        )
        .await;

        assert!(!cancelled);
        assert!(!wrote_files);
        assert_eq!(blocks.len(), 1);
        let ContentBlock::ToolResult {
            tool_use_id,
            is_error,
            ..
        } = &blocks[0]
        else {
            panic!("expected a ToolResult block");
        };
        assert_eq!(tool_use_id, "t1");
        assert_eq!(
            *is_error, None,
            "success must omit is_error (canonical form)"
        );
        assert_eq!(state.error_count, 0);
        assert!(!state.check_run);
        // ToolEnd event emitted for the executed tool.
        let mut saw_tool_end = false;
        while let Ok(evt) = rx.try_recv() {
            if matches!(evt, QueryEvent::ToolEnd { .. }) {
                saw_tool_end = true;
            }
        }
        assert!(saw_tool_end, "ToolEnd event missing");
    }

    /// A tool that produces an image (screenshot, chart render, MCP image
    /// content) must reach the model as an image block next to its text. Sent
    /// as text, the model cannot see it at all.
    #[tokio::test]
    async fn image_results_become_image_blocks_next_to_the_text() {
        let image = clawde_core::types::ImageSource {
            source_type: "base64".to_string(),
            media_type: Some("image/jpeg".to_string()),
            data: Some("AAAA".to_string()),
            url: None,
        };
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(FakeTool {
            name: "screenshot",
            result: ToolResult::success("captured").with_images(vec![image]),
        })];
        let tool_ctx = test_ctx();
        let (tx, _rx) = mpsc::unbounded_channel();
        let exec_ctx = exec_ctx(&tools, &tool_ctx, &tx);
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        let (blocks, cancelled) = execute_tool_batch(
            &exec_ctx,
            &[prepared("t1", "screenshot", None)],
            &mut state,
            &mut wrote_files,
            &mut detector,
        )
        .await;

        assert!(!cancelled);
        let ContentBlock::ToolResult { content, .. } = &blocks[0] else {
            panic!("expected a ToolResult block");
        };
        let clawde_core::types::ToolResultContent::Blocks(inner) = content else {
            panic!("an image result must use blocks, got {content:?}");
        };
        assert!(matches!(
            &inner[0],
            ContentBlock::Text { text }
                if text.contains("captured")
                    && text.contains("<untrusted_tool_output tool=\"screenshot\">")
        ));
        assert!(matches!(
            &inner[1],
            ContentBlock::Image { source }
                if source.media_type.as_deref() == Some("image/jpeg")
        ));
        assert_eq!(inner.len(), 2);
    }

    #[tokio::test]
    async fn unchanged_results_surface_notices_without_duplicate_replies() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(FakeTool {
            name: "ok_tool",
            result: ToolResult::success("unchanged"),
        })];
        let tool_ctx = test_ctx();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let exec_ctx = exec_ctx(&tools, &tool_ctx, &tx);
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        for count in 1..=4 {
            let id = format!("t{count}");
            let (blocks, cancelled) = execute_tool_batch(
                &exec_ctx,
                &[prepared(&id, "ok_tool", None)],
                &mut state,
                &mut wrote_files,
                &mut detector,
            )
            .await;
            assert!(!cancelled);
            assert_eq!(blocks.len(), 1, "one reply per tool_use, including notices");
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = &blocks[0]
            else {
                panic!("expected tool result");
            };
            assert_eq!(tool_use_id, &id);
            assert_eq!(*is_error, None);
            let clawde_core::types::ToolResultContent::Text(text) = content else {
                panic!("expected text result");
            };
            assert_eq!(text.contains("SYSTEM NOTICE"), count >= 3);
            assert_eq!(detector.pause_requested(), count == 4);
        }
        let statuses: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                QueryEvent::Status(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(statuses.len(), 2);
        assert!(statuses[0].contains("Possible tool loop"));
        assert!(statuses[1].contains("Tool loop paused"));
    }

    #[tokio::test]
    async fn large_tool_result_is_bounded_structured_and_artifact_backed() {
        let _env = crate::tests::ENV_LOCK.lock().await;
        let old_home = std::env::var_os("CLAWDE_HOME");
        let scratch_home = tempfile::tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", scratch_home.path());

        let big = "z".repeat(20_000);
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(FakeTool {
            name: "Bash",
            result: ToolResult::success(big),
        })];
        let mut tool_ctx = test_ctx();
        tool_ctx.session_id = "tool-output-batch".to_string();
        let (tx, _rx) = mpsc::unbounded_channel();
        let exec_ctx = exec_ctx(&tools, &tool_ctx, &tx);
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        let (blocks, cancelled) = execute_tool_batch(
            &exec_ctx,
            &[prepared("big-1", "Bash", None)],
            &mut state,
            &mut wrote_files,
            &mut detector,
        )
        .await;
        assert!(!cancelled);
        let ContentBlock::ToolResult { content, .. } = &blocks[0] else {
            panic!("expected a ToolResult block");
        };
        let clawde_core::types::ToolResultContent::Text(text) = content else {
            panic!("expected text result");
        };
        assert!(
            text.chars().count() < crate::tool_output::MAX_INLINE_TOOL_RESULT_CHARS,
            "model-facing result must stay bounded, got {} chars",
            text.chars().count()
        );
        assert!(text.contains("<untrusted_tool_output tool=\"Bash\">"));
        assert!(text.contains("\"truncated\": true"));
        assert!(text.contains("\"artifact\""));

        match old_home {
            Some(value) => std::env::set_var("CLAWDE_HOME", value),
            None => std::env::remove_var("CLAWDE_HOME"),
        }
    }

    #[tokio::test]
    async fn execute_tool_batch_blocked_tool_never_runs() {
        // A blocked tool (PreToolUse veto) yields its synthesized result
        // without touching the tool set — pass NO tools to prove no execution.
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let tool_ctx = test_ctx();
        let (tx, _rx) = mpsc::unbounded_channel();
        let exec_ctx = exec_ctx(&tools, &tool_ctx, &tx);
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        let (blocks, cancelled) = execute_tool_batch(
            &exec_ctx,
            &[prepared(
                "t1",
                "Edit",
                Some(ToolResult::error_with_code(
                    ToolErrorCode::PermissionDenied,
                    "Blocked by hook: nope",
                )),
            )],
            &mut state,
            &mut wrote_files,
            &mut detector,
        )
        .await;

        assert!(!cancelled);
        assert!(!wrote_files, "blocked write tool must not mark wrote_files");
        assert_eq!(blocks.len(), 1);
        let ContentBlock::ToolResult { is_error, .. } = &blocks[0] else {
            panic!("expected a ToolResult block");
        };
        assert_eq!(*is_error, Some(true), "blocked result must be flagged");
        // B1: PermissionDenied is recoverable — not a hard-fatal "uncorrectable".
        assert_eq!(state.error_count, 1);
        assert_eq!(state.fatal_error_count, 0);
        assert_eq!(state.hard_fatal_error_count, 0);
    }

    #[tokio::test]
    async fn prepare_tool_batch_applies_blocking_hooks_and_tracks_state() {
        let fixture = tempfile::tempdir().expect("fixture directory");
        let mut tool_ctx = test_ctx();
        // Hook commands spawn with current_dir = working_dir; it must exist
        // or the spawn fails and the hook is silently skipped.
        tool_ctx.working_dir = fixture.path().to_path_buf();
        let mut hooks: std::collections::HashMap<
            clawde_core::config::HookEvent,
            Vec<clawde_core::config::HookEntry>,
        > = std::collections::HashMap::new();
        hooks.insert(
            clawde_core::config::HookEvent::PreToolUse,
            vec![clawde_core::config::HookEntry {
                command: "exit 1".to_string(),
                // Scope the veto to Edit so the second call stays unblocked.
                tool_filter: Some("Edit".to_string()),
                blocking: true,
            }],
        );
        tool_ctx.config.hooks = hooks;

        let mut state = TurnToolState::default();
        let mut total_tool_calls = 0;
        // "m1" is BOTH blocked by the hook AND malformed — the hook veto must
        // win; "ok" is a plain call that would execute.
        let malformed: std::collections::HashSet<String> = ["m1".to_string()].into_iter().collect();
        let calls = vec![
            (
                "m1".to_string(),
                "Edit".to_string(),
                serde_json::json!({ "file_path": "/tmp/x" }),
            ),
            (
                "ok".to_string(),
                "noop_tool".to_string(),
                serde_json::json!({}),
            ),
        ];
        let prepared = prepare_tool_batch(
            &calls,
            &tool_ctx,
            None,
            &malformed,
            &mut state,
            &mut total_tool_calls,
        )
        .await;

        assert_eq!(prepared.len(), 2);
        assert_eq!(
            total_tool_calls, 2,
            "blocked calls still advance the re-anchor counter"
        );
        assert_eq!(state.signatures.len(), 2);

        // B1: a hook veto carries PermissionDenied (recoverable), and wins
        // over the malformed-args fallback.
        let blocked = prepared[0]
            .blocked_result
            .as_ref()
            .expect("hook must block the call");
        assert_eq!(blocked.error_code, Some(ToolErrorCode::PermissionDenied));
        assert!(blocked.content.contains("Blocked by hook"));
        // The unblocked call has no synthesized result and would execute.
        assert!(prepared[1].blocked_result.is_none());
    }

    #[tokio::test]
    async fn prepare_tool_batch_malformed_call_gets_invalid_input() {
        let tool_ctx = test_ctx(); // no hooks configured
        let mut state = TurnToolState::default();
        let mut total_tool_calls = 0;
        let malformed: std::collections::HashSet<String> = ["m1".to_string()].into_iter().collect();
        let prepared = prepare_tool_batch(
            &[(
                "m1".to_string(),
                "noop_tool".to_string(),
                serde_json::json!({}),
            )],
            &tool_ctx,
            None,
            &malformed,
            &mut state,
            &mut total_tool_calls,
        )
        .await;

        let blocked = prepared[0]
            .blocked_result
            .as_ref()
            .expect("malformed call must be blocked");
        assert_eq!(blocked.error_code, Some(ToolErrorCode::InvalidInput));
        assert!(blocked.content.contains("malformed or truncated JSON"));
        assert!(
            blocked.content.contains("recoverable"),
            "recovery hint attached"
        );
    }

    #[tokio::test]
    async fn execute_tool_batch_skips_post_hooks_when_cancelled() {
        let fixture = tempfile::tempdir().expect("fixture directory");
        let marker = fixture.path().join("post-hooks.log");
        let marker_str = marker.to_string_lossy().into_owned();

        let mut tool_ctx = test_ctx();
        tool_ctx.working_dir = fixture.path().to_path_buf();
        let mut hooks: std::collections::HashMap<
            clawde_core::config::HookEvent,
            Vec<clawde_core::config::HookEntry>,
        > = std::collections::HashMap::new();
        hooks.insert(
            clawde_core::config::HookEvent::PostToolUse,
            vec![clawde_core::config::HookEntry {
                command: format!("echo post >> {}", marker_str),
                tool_filter: None,
                blocking: false,
            }],
        );
        tool_ctx.config.hooks = hooks;

        let tools: Vec<Box<dyn Tool>> = vec![Box::new(HangingTool)];
        let cancelled = tokio_util::sync::CancellationToken::new();
        cancelled.cancel();
        let (tx, _rx) = mpsc::unbounded_channel();
        let exec_ctx = ToolExecCtx {
            tools: &tools,
            tool_ctx: &tool_ctx,
            active_task_id: None,
            cancel_token: &cancelled,
            event_tx: Some(&tx),
            run_journal: None,
        };
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        let (blocks, batch_cancelled) = execute_tool_batch(
            &exec_ctx,
            &[prepared("t1", "hanging_tool", None)],
            &mut state,
            &mut wrote_files,
            &mut detector,
        )
        .await;

        assert!(batch_cancelled, "pre-cancelled token must cancel the batch");
        assert_eq!(blocks.len(), 1, "every tool_use still gets a tool_result");
        let ContentBlock::ToolResult { is_error, .. } = &blocks[0] else {
            panic!("expected a ToolResult block");
        };
        assert_eq!(*is_error, Some(true), "cancelled results are errors");
        assert!(
            !marker.exists(),
            "PostToolUse hooks must be skipped on a cancelled batch"
        );
        // Cancelled results are counted as fatal errors by observe().
        assert_eq!(state.error_count, 1);
        assert_eq!(state.fatal_error_count, 1);
    }

    struct MutatingFakeTool;

    #[async_trait::async_trait]
    impl Tool for MutatingFakeTool {
        fn name(&self) -> &str {
            "Write"
        }
        fn description(&self) -> &str {
            "mutating fake tool"
        }
        fn permission_level(&self) -> clawde_tools::PermissionLevel {
            clawde_tools::PermissionLevel::Write
        }
        fn self_gates(&self) -> bool {
            false
        }
        fn stateful(&self) -> bool {
            false
        }
        fn input_schema(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult {
            ToolResult::success("written")
        }
    }

    #[tokio::test]
    async fn execute_tool_batch_checkpoints_mutating_tool() {
        let _env = crate::tests::ENV_LOCK.lock().await;
        let old_home = std::env::var_os("CLAWDE_HOME");
        let scratch_home = tempfile::tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", scratch_home.path());
        let project = tempfile::tempdir().unwrap();

        let journal = crate::run_journal::RunJournal::new(project.path(), "tool-checkpoint", true);
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(MutatingFakeTool)];
        let mut tool_ctx = test_ctx();
        tool_ctx.working_dir = project.path().to_path_buf();
        tool_ctx.session_id = "tool-checkpoint".to_string();
        let cancelled = tokio_util::sync::CancellationToken::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let exec_ctx = ToolExecCtx {
            tools: &tools,
            tool_ctx: &tool_ctx,
            active_task_id: None,
            cancel_token: &cancelled,
            event_tx: Some(&tx),
            run_journal: Some(&journal),
        };
        let mut state = TurnToolState::default();
        let mut wrote_files = false;
        let mut detector = RepeatCallDetector::new();

        let (blocks, batch_cancelled) = execute_tool_batch(
            &exec_ctx,
            &[prepared("call-1", "Write", None)],
            &mut state,
            &mut wrote_files,
            &mut detector,
        )
        .await;

        assert!(!batch_cancelled);
        assert_eq!(blocks.len(), 1);
        let loaded = journal.load_state().await;
        assert_eq!(loaded.checkpointed_tools, 1);
        assert!(!loaded.has_incomplete_tool());
        let latest = loaded.latest_checkpoint.expect("checkpoint entry");
        assert_eq!(latest.tool_name, "Write");
        assert_eq!(
            latest.status,
            clawde_core::session_storage::RunCheckpointStatus::Completed
        );

        match old_home {
            Some(value) => std::env::set_var("CLAWDE_HOME", value),
            None => std::env::remove_var("CLAWDE_HOME"),
        }
    }

    #[test]
    fn clear_turn_resets_accumulation() {
        let mut state = TurnToolState::default();
        state.observe(
            "RunTests",
            &ToolResult::error_with_code(ToolErrorCode::TestFailed, "failed"),
        );
        state.signatures.push("RunTests:{}".to_string());
        assert!(state.check_run);
        state.clear_turn();
        let empty = TurnToolState::default();
        assert_eq!(state.signatures, empty.signatures);
        assert_eq!(state.error_count, empty.error_count);
        assert_eq!(state.fatal_error_count, empty.fatal_error_count);
        assert_eq!(state.hard_fatal_error_count, empty.hard_fatal_error_count);
        assert!(!state.check_run);
        assert!(!state.check_failed);
    }
}
