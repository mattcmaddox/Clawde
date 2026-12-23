// REPLTool: Executes code in a persistent interpreter session.
//
// Tool name: "REPL" (matches TypeScript REPL_TOOL_NAME constant)
//
// The same interpreter process stays alive across multiple tool calls within
// a session. Supports: python3, node, bash (default).
//
// Input: { language?: "python"|"javascript"|"bash", code: string }
// Output: stdout/stderr from the interpreter
//
// Implementation uses per-(session, language) child processes kept alive in a
// global registry.  Code is injected over stdin; a known sentinel string is
// printed after each block so we know when output is complete.

use crate::{PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use clawde_core::bash_classifier::{classify_bash_command_in, BashRiskLevel};
use dashmap::DashMap;
use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tracing::debug;

// ---------------------------------------------------------------------------
// Session registry
// ---------------------------------------------------------------------------

/// The interpreter's stdin/stdout pipes. Guarded by its own mutex so an
/// in-flight command's read loop (which holds the lock across `.await` for
/// the whole read timeout) never contends with session teardown.
struct ReplStreams {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

struct ReplSession {
    // Process handle, guarded by its own mutex. Nothing but teardown ever
    // locks it, so `kill_repl_sessions` kills the interpreter immediately
    // without waiting on an in-flight command. The two locks are deliberately
    // split so teardown can never block on a read loop awaiting up to 30s.
    child: Mutex<Child>,
    streams: Mutex<ReplStreams>,
}

/// Key: (session_id, language)
///
/// Interpreter processes are intentionally kept alive across tool calls so
/// variables/state persist. Entries are removed when an interpreter dies, on
/// the error path of the next call, or by `kill_repl_sessions` — which is
/// wired into the app's session-end teardown (`teardown_session` in lib.rs),
/// so a finished session's interpreters are killed and never leak. The
/// permission gate in `execute` (#209) runs before any interpreter is
/// spawned.
static REPL_SESSIONS: Lazy<Arc<DashMap<(String, String), Arc<ReplSession>>>> =
    Lazy::new(|| Arc::new(DashMap::new()));

/// Kill every live interpreter owned by `session_id` and drop its entry.
///
/// Called on session-end teardown so a finished session never leaks an
/// orphaned interpreter process. Safe to call repeatedly / with unknown ids.
///
/// Snapshot-based: entries are collected up front, so an interpreter spawned
/// concurrently with this call (after the snapshot) survives this pass. Not
/// reachable in the current flows — teardown runs between user turns (`/new`,
/// resume) or after the main loop ends (exit) — but a future caller that
/// tears down while tools can be mid-flight must account for it.
pub async fn kill_repl_sessions(session_id: &str) {
    let keys: Vec<(String, String)> = REPL_SESSIONS
        .iter()
        .filter(|ref_multi| ref_multi.key().0 == session_id)
        .map(|ref_multi| ref_multi.key().clone())
        .collect();

    for key in keys {
        if let Some((_, session)) = REPL_SESSIONS.remove(&key) {
            // Lock only the child handle: an in-flight command may be holding
            // the `streams` lock (its read loop awaits up to the 30s timeout),
            // but nothing else ever locks `child`, so this acquires
            // immediately and we always kill — no try_lock, no silent leak.
            // kill() sends the signal then reaps the child (matching
            // pty_bash / run_tests / powershell).
            let mut guard = session.child.lock().await;
            let _ = guard.kill().await;
        }
    }
}

// ---------------------------------------------------------------------------
// Sentinel values
// The interpreter prints this after executing user code so we know output is done.
// ---------------------------------------------------------------------------

const SENTINEL: &str = "__REPL_DONE_7f3a9b__";

/// Return the command + args to spawn for a given language.
fn interpreter_for(language: &str) -> Option<(&'static str, Vec<&'static str>)> {
    match language {
        "python" | "python3" => Some(("python3", vec!["-u", "-i"])),
        "javascript" | "node" => Some(("node", vec![])),
        "bash" | "" => Some(("bash", vec!["--norc", "--noprofile"])),
        _ => None,
    }
}

/// Build the code block + sentinel emission for the given language.
fn wrap_code(language: &str, code: &str) -> String {
    match language {
        "python" | "python3" => {
            // Wrap in exec() so multi-line blocks work inside `-i` mode.
            // After execution, print the sentinel unconditionally.
            format!(
                "import sys as _sys\ntry:\n    exec({:?})\nexcept Exception as _e:\n    print(repr(_e), file=_sys.stderr)\nprint({:?})\n",
                code, SENTINEL
            )
        }
        "javascript" | "node" => {
            // Node REPL (.load) can't do this inline; use eval via --input-type
            // but since we spawned a bare `node` process we use process.stdout.write.
            format!(
                "try {{ {} }} catch(e) {{ process.stderr.write(String(e) + '\\n') }}\nprocess.stdout.write({:?} + '\\n')\n",
                code, SENTINEL
            )
        }
        _ => {
            // bash: run code, echo sentinel at end
            format!("{}\necho {:?}\n", code, SENTINEL)
        }
    }
}

async fn get_or_spawn_session(
    session_id: &str,
    language: &str,
) -> Result<Arc<ReplSession>, String> {
    let key = (session_id.to_string(), language.to_string());

    // Fast path: session already exists
    if let Some(entry) = REPL_SESSIONS.get(&key) {
        return Ok(entry.clone());
    }

    // Spawn a new interpreter
    let (cmd, args) =
        interpreter_for(language).ok_or_else(|| format!("Unsupported language: {}", language))?;

    let mut child = tokio::process::Command::new(cmd)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn '{}': {}", cmd, e))?;

    let stdin = child.stdin.take().ok_or("No stdin")?;
    let stdout = child.stdout.take().ok_or("No stdout")?;

    let session = Arc::new(ReplSession {
        child: Mutex::new(child),
        streams: Mutex::new(ReplStreams {
            stdin,
            stdout: BufReader::new(stdout),
        }),
    });

    REPL_SESSIONS.insert(key, session.clone());
    Ok(session)
}

/// Execute code in a session, returning collected output up to the sentinel.
async fn run_in_session(
    session: &Arc<ReplSession>,
    language: &str,
    code: &str,
) -> Result<String, String> {
    let wrapped = wrap_code(language, code);

    let mut guard = session.streams.lock().await;
    guard
        .stdin
        .write_all(wrapped.as_bytes())
        .await
        .map_err(|e| format!("Write to interpreter stdin failed: {}", e))?;
    guard
        .stdin
        .flush()
        .await
        .map_err(|e| format!("Flush interpreter stdin failed: {}", e))?;

    // Read lines until we see the sentinel, with a timeout
    let mut output_lines: Vec<String> = Vec::new();
    let read_timeout = Duration::from_secs(30);

    loop {
        let mut line = String::new();
        let line_fut = guard.stdout.read_line(&mut line);
        match timeout(read_timeout, line_fut).await {
            Err(_) => {
                return Err(format!(
                    "Interpreter timed out after {}s waiting for output.",
                    read_timeout.as_secs()
                ))
            }
            Ok(Err(e)) => return Err(format!("Read error: {}", e)),
            Ok(Ok(0)) => {
                // EOF — interpreter exited
                return Err("Interpreter exited unexpectedly.".to_string());
            }
            Ok(Ok(_)) => {
                let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
                if trimmed == SENTINEL {
                    break;
                }
                // Strip the Python `>>>` / `...` prompts that -i mode emits
                let clean = trimmed
                    .trim_start_matches(">>> ")
                    .trim_start_matches("... ");
                output_lines.push(clean.to_string());
            }
        }
    }

    Ok(output_lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Tool implementation
// ---------------------------------------------------------------------------

pub struct ReplTool;

#[derive(Debug, Deserialize)]
struct ReplInput {
    code: String,
    #[serde(default)]
    language: Option<String>,
}

#[async_trait]
impl Tool for ReplTool {
    // Gates itself: calls `ctx.check_permission` in `execute()` (#210).
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "REPL"
    }

    fn description(&self) -> &str {
        "Execute code in a persistent interpreter session. The same interpreter process \
         stays alive across multiple tool calls so variables, imports, and state persist \
         between invocations. Supports bash (default), python, and javascript (node)."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::Execute
    }

    fn network_capable(&self) -> bool {
        // Persistent bash/Python/Node interpreters can open sockets or spawn
        // network clients, so isolated mode must remove REPL entirely.
        true
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "The code to execute in the interpreter session"
                },
                "language": {
                    "type": "string",
                    "enum": ["bash", "python", "javascript"],
                    "description": "Interpreter language. Defaults to bash."
                }
            },
            "required": ["code"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        let params: ReplInput = match serde_json::from_value(input) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        let language = params.language.as_deref().unwrap_or("bash").to_lowercase();

        // ── Security gate (issue #209) ───────────────────────────────────────
        // REPL executes arbitrary, model-supplied code in a live interpreter, so
        // it must pass the same permission gate as the Bash tool BEFORE any
        // interpreter is spawned or any code is run.  `execute_tool` does not gate
        // on our behalf, so we gate here.  `is_read_only = false` ensures the
        // action is treated as arbitrary execution (never auto-approved in
        // Default/Plan/AcceptEdits modes).
        let preview: String = params
            .code
            .chars()
            .take(80)
            .collect::<String>()
            .replace('\n', " ");
        let reason = format!("REPL ({}): {}", language, preview);
        if let Err(e) = ctx.check_permission_for_tool(self, &reason, false) {
            return ToolResult::error(e.to_string());
        }

        // For shell languages, additionally block Critical-risk commands
        // unconditionally — exactly like the PTY Bash tool does.
        if matches!(language.as_str(), "bash" | "sh" | "")
            && classify_bash_command_in(&params.code, Some(ctx.working_dir.as_path()))
                == BashRiskLevel::Critical
        {
            return ToolResult::error(format!(
                "Command blocked: classified as Critical risk by the bash security classifier.\n\
                 Refusing to execute REPL code: {}",
                preview
            ));
        }

        debug!(
            session = %ctx.session_id,
            language = %language,
            "ReplTool execute"
        );

        let session = match get_or_spawn_session(&ctx.session_id, &language).await {
            Ok(s) => s,
            Err(e) => return ToolResult::error(format!("Failed to start REPL session: {}", e)),
        };

        match run_in_session(&session, &language, &params.code).await {
            Ok(output) => ToolResult::success(output),
            Err(e) => {
                // Drop the dead/timed-out session so the next call spawns a
                // fresh interpreter — and best-effort kill the old one. On a
                // read timeout the interpreter is still alive, and dropping
                // the Child handle without kill() would orphan a live
                // process; killing an already-dead child is a no-op. The
                // entry is removed atomically, so we only ever touch the
                // session this call ran on, never a freshly spawned one.
                let key = (ctx.session_id.clone(), language.clone());
                if let Some((_, session)) = REPL_SESSIONS.remove(&key) {
                    let mut guard = session.child.lock().await;
                    let _ = guard.kill().await;
                }
                ToolResult::error(format!("REPL error: {}", e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    /// Handler that always asks; combined with `non_interactive = true` this
    /// resolves to a permission denial (mirrors `AskPermissionHandler` in lib.rs).
    struct DenyHandler;
    impl clawde_core::permissions::PermissionHandler for DenyHandler {
        fn check_permission(
            &self,
            _request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            clawde_core::permissions::PermissionDecision::Ask {
                reason: "denied in test".to_string(),
            }
        }
        fn request_permission(
            &self,
            request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            self.check_permission(request)
        }
    }

    /// Handler that allows everything — used to exercise the Critical-block path.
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

    fn ctx_with(
        handler: Arc<dyn clawde_core::permissions::PermissionHandler>,
        session_id: &str,
    ) -> ToolContext {
        ToolContext {
            working_dir: std::env::temp_dir(),
            permission_mode: clawde_core::config::PermissionMode::Default,
            permission_handler: handler,
            cost_tracker: clawde_core::cost::CostTracker::new(),
            session_id: session_id.to_string(),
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
        }
    }

    #[test]
    fn repl_requires_execute_permission_level() {
        assert_eq!(ReplTool.permission_level(), PermissionLevel::Execute);
    }

    #[tokio::test]
    async fn repl_denied_permission_blocks_execution() {
        let ctx = ctx_with(Arc::new(DenyHandler), "repl-deny-test");
        let result = ReplTool
            .execute(
                json!({ "language": "python", "code": "print('should not run')" }),
                &ctx,
            )
            .await;

        assert!(result.is_error, "denied REPL must return an error result");
        // No interpreter should have been spawned for this session/language.
        assert!(
            REPL_SESSIONS
                .get(&("repl-deny-test".to_string(), "python".to_string()))
                .is_none(),
            "no REPL session must be spawned when permission is denied"
        );
    }

    #[tokio::test]
    async fn repl_blocks_critical_bash_even_when_allowed() {
        let ctx = ctx_with(Arc::new(AllowHandler), "repl-critical-test");
        let result = ReplTool
            .execute(json!({ "language": "bash", "code": "rm -rf /" }), &ctx)
            .await;

        assert!(result.is_error, "Critical bash must be blocked");
        assert!(
            result.content.contains("Critical"),
            "block message should mention the Critical classification, got: {}",
            result.content
        );
        assert!(
            REPL_SESSIONS
                .get(&("repl-critical-test".to_string(), "bash".to_string()))
                .is_none(),
            "no bash REPL session must be spawned for a Critical command"
        );
    }

    #[tokio::test]
    async fn kill_repl_sessions_terminates_spawned_interpreter() {
        // Spawn a real interpreter through the registry, then assert that
        // teardown both removes the map entry AND actually reaps the child.
        // Regression test for the fire-and-forget `tokio::spawn` that returned
        // before the kill ran (resulting in a leaked orphaned interpreter).
        let session_id = "repl-kill-test";
        let session = get_or_spawn_session(session_id, "python").await.unwrap();

        assert!(
            REPL_SESSIONS
                .get(&(session_id.to_string(), "python".to_string()))
                .is_some(),
            "interpreter must be registered before teardown"
        );

        super::kill_repl_sessions(session_id).await;

        assert!(
            REPL_SESSIONS
                .get(&(session_id.to_string(), "python".to_string()))
                .is_none(),
            "teardown must remove the session from the registry"
        );

        // Holding the same Arc the tool had, the child must now be reaped:
        // try_wait() returns the exit status instead of None.
        let mut guard = session.child.lock().await;
        assert!(
            guard.try_wait().unwrap().is_some(),
            "interpreter must actually be terminated by teardown"
        );
    }

    #[tokio::test]
    async fn kill_repl_sessions_does_not_block_on_inflight_command() {
        // Regression test for the split-lock design: an in-flight command
        // holds the `streams` lock across its read timeout, but teardown only
        // touches the `child` lock, so killing must never wait on the command.
        let session_id = "repl-kill-nonblock-test";
        let session = get_or_spawn_session(session_id, "python").await.unwrap();

        // Simulate an in-flight command that is mid-read (holds the streams
        // lock) while teardown runs.
        let _streams_guard = session.streams.lock().await;

        // Bound the teardown so a regression to lock contention fails loudly
        // instead of deadlocking the test runtime forever.
        tokio::time::timeout(
            Duration::from_secs(5),
            super::kill_repl_sessions(session_id),
        )
        .await
        .expect("teardown must not block on an in-flight command's streams lock");

        assert!(
            REPL_SESSIONS
                .get(&(session_id.to_string(), "python".to_string()))
                .is_none(),
            "teardown must remove the session from the registry"
        );

        let mut guard = session.child.lock().await;
        assert!(
            guard.try_wait().unwrap().is_some(),
            "interpreter must be killed even while a command holds the streams lock"
        );
    }
}
