//! Durable execution journal for the query loop.
//!
//! Records run lifecycle, provider-attempt lifecycle, and checkpoints around
//! mutating tool calls as transcript metadata (never as conversation messages).
//! The journal is best-effort on writes and fails closed on resume when a
//! mutating tool checkpoint is still incomplete.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use clawde_core::session_storage::{RunCheckpointStatus, RunEvent, RunJournalState};
use serde_json::Value;
use uuid::Uuid;

use crate::QueryOutcome;

pub(crate) struct RunJournal {
    working_dir: Option<PathBuf>,
    session_id: String,
    run_id: String,
    msg_index: Option<u32>,
    attempt_seq: AtomicU32,
    /// Set when the resume guard blocks the run, so the terminal outcome
    /// recorder does not overwrite the `blocked` journal state with `failed`.
    suppress_terminal: AtomicBool,
}

impl RunJournal {
    pub(crate) fn new(working_dir: &Path, session_id: &str, enabled: bool) -> Self {
        Self {
            working_dir: enabled.then(|| working_dir.to_path_buf()),
            session_id: session_id.to_string(),
            run_id: Uuid::new_v4().to_string(),
            msg_index: None,
            attempt_seq: AtomicU32::new(0),
            suppress_terminal: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_message_index(&mut self, idx: u32) {
        self.msg_index = Some(idx);
    }

    async fn write_event(&self, event: RunEvent) {
        let Some(working_dir) = self.working_dir.as_deref() else {
            return;
        };
        let _ = clawde_core::session_store::append_run_event(
            working_dir,
            &self.session_id,
            &self.run_id,
            event,
            self.msg_index,
        )
        .await;
    }

    pub(crate) async fn load_state(&self) -> RunJournalState {
        let Some(working_dir) = self.working_dir.as_deref() else {
            return RunJournalState::default();
        };
        clawde_core::session_store::load_run_journal(working_dir, &self.session_id)
            .await
            .unwrap_or_default()
    }

    /// Fail closed when the previous run left a mutating tool checkpoint in an
    /// incomplete state. The incomplete checkpoint is marked abandoned so a
    /// later explicit prompt can continue after the user inspects the workspace.
    pub(crate) async fn check_resume_guard(&self) -> Result<(), String> {
        let prior = self.load_state().await;
        let Some(incomplete) = prior.incomplete_tool else {
            return Ok(());
        };
        let reason = format!(
            "incomplete mutating tool call '{}' (tool_use_id {}) from run {}; resume failed closed",
            incomplete.tool_name, incomplete.tool_use_id, incomplete.run_id
        );
        self.suppress_terminal.store(true, Ordering::SeqCst);
        self.write_event(RunEvent::RecoveryBlocked {
            reason: reason.clone(),
            tool_use_id: Some(incomplete.tool_use_id.clone()),
            tool_name: Some(incomplete.tool_name.clone()),
        })
        .await;
        self.record_checkpoint(
            &incomplete.tool_use_id,
            &incomplete.tool_name,
            RunCheckpointStatus::Abandoned,
            incomplete.file_paths.clone(),
            "abandoned after incomplete mutating tool call on resume",
        )
        .await;
        Err(format!(
            "Recovery blocked: {reason}. The previous run stopped before the tool reached a known final state. Inspect the workspace for partial changes before retrying. The checkpoint was marked abandoned; send the prompt again to continue."
        ))
    }

    pub(crate) async fn record_run_started(&self) {
        self.write_event(RunEvent::RunStarted).await;
    }

    pub(crate) async fn record_outcome(&self, outcome: &QueryOutcome) {
        if self.suppress_terminal.load(Ordering::SeqCst) {
            return;
        }
        let event = match outcome {
            QueryOutcome::EndTurn { .. } => RunEvent::RunCompleted {
                outcome: "end_turn".to_string(),
            },
            QueryOutcome::MaxTokens { .. } => RunEvent::RunCompleted {
                outcome: "max_tokens".to_string(),
            },
            QueryOutcome::BudgetExceeded { .. } => RunEvent::RunCompleted {
                outcome: "budget_exceeded".to_string(),
            },
            QueryOutcome::Cancelled => RunEvent::RunInterrupted {
                reason: "cancelled".to_string(),
            },
            QueryOutcome::Error(error) => RunEvent::RunFailed {
                recovery: claude_error_recovery(error).to_string(),
                message: error.to_string(),
            },
        };
        self.write_event(event).await;
    }

    pub(crate) async fn start_attempt(&self, provider: &str, model: &str) -> u32 {
        let attempt = self.attempt_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.write_event(RunEvent::AttemptStarted {
            attempt,
            provider: provider.to_string(),
            model: model.to_string(),
        })
        .await;
        attempt
    }

    pub(crate) async fn fail_attempt(
        &self,
        attempt: u32,
        provider: &str,
        model: &str,
        recovery: &str,
        retryable: bool,
        visible_output: bool,
    ) {
        self.write_event(RunEvent::AttemptFailed {
            attempt,
            provider: provider.to_string(),
            model: model.to_string(),
            recovery: recovery.to_string(),
            retryable,
            visible_output,
        })
        .await;
    }

    pub(crate) async fn succeed_attempt(
        &self,
        attempt: u32,
        provider: &str,
        model: &str,
        upstream: Option<&str>,
    ) {
        self.write_event(RunEvent::AttemptSucceeded {
            attempt,
            provider: provider.to_string(),
            model: model.to_string(),
            upstream: upstream.map(str::to_string),
        })
        .await;
    }

    pub(crate) async fn record_checkpoint(
        &self,
        tool_use_id: &str,
        tool_name: &str,
        status: RunCheckpointStatus,
        file_paths: Vec<String>,
        summary: &str,
    ) {
        let Some(working_dir) = self.working_dir.as_deref() else {
            return;
        };
        let _ = clawde_core::session_store::append_run_checkpoint(
            working_dir,
            &self.session_id,
            &self.run_id,
            tool_use_id,
            tool_name,
            status,
            file_paths,
            summary,
            self.msg_index,
        )
        .await;
    }
}

/// True when executing the named tool can mutate workspace or process state.
pub(crate) fn is_mutating_tool(tools: &[Box<dyn clawde_tools::Tool>], name: &str) -> bool {
    if let Some(tool) = tools.iter().find(|tool| tool.name() == name) {
        return !tool.permission_level().is_read_only();
    }
    clawde_core::constants::is_file_mutator(name)
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "bash" | "shell" | "powershell" | "powershelltool" | "notebookedit" | "notebook_edit"
        )
}

/// Paths named by a tool input, for checkpoint diagnostics.
pub(crate) fn file_paths_from_input(input: &Value) -> Vec<String> {
    input
        .get("file_path")
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
        .map(|path| vec![path.to_string()])
        .unwrap_or_default()
}

pub(crate) fn truncate_checkpoint_summary(text: &str) -> String {
    text.chars().take(240).collect()
}

/// Coarse recovery label for errors from the native Anthropic client path.
pub(crate) fn claude_error_recovery(error: &clawde_core::error::ClaudeError) -> &'static str {
    let message = error.to_string().to_lowercase();
    if matches!(
        error,
        clawde_core::error::ClaudeError::ContextWindowExceeded
    ) || clawde_api::is_context_overflow(&message)
    {
        "context_overflow"
    } else if message.contains("overloaded") || message.contains("529") {
        "overloaded"
    } else if message.contains("rate_limit") || message.contains("429") {
        "rate_limited"
    } else if message.contains("timeout") || message.contains("timed out") {
        "timeout"
    } else {
        "error"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::session_storage::{active_branch_messages, load_transcript, RunJournalStatus};
    use clawde_core::types::Message;

    struct TestHome {
        _lock: tokio::sync::MutexGuard<'static, ()>,
        _tmp: tempfile::TempDir,
        prev: Option<std::ffi::OsString>,
    }

    impl TestHome {
        async fn new() -> Self {
            let lock = crate::tests::ENV_LOCK.lock().await;
            let prev = std::env::var_os("CLAWDE_HOME");
            let tmp = tempfile::tempdir().unwrap();
            std::env::set_var("CLAWDE_HOME", tmp.path());
            Self {
                _lock: lock,
                _tmp: tmp,
                prev,
            }
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(value) => std::env::set_var("CLAWDE_HOME", value),
                None => std::env::remove_var("CLAWDE_HOME"),
            }
        }
    }

    #[tokio::test]
    async fn resume_guard_fails_closed_and_abandons_incomplete_checkpoint() {
        let _home = TestHome::new().await;
        let project = tempfile::tempdir().unwrap();
        let journal = RunJournal::new(project.path(), "sess-journal", true);
        journal.record_run_started().await;
        journal
            .record_checkpoint(
                "tool-1",
                "Write",
                RunCheckpointStatus::Started,
                vec!["src/main.rs".to_string()],
                "",
            )
            .await;

        let blocked = journal.check_resume_guard().await;
        assert!(
            blocked.is_err(),
            "incomplete mutating checkpoint must block"
        );
        let message = blocked.unwrap_err();
        assert!(message.contains("Recovery blocked"));
        assert!(message.contains("Write"));

        let state = journal.load_state().await;
        assert_eq!(state.status, RunJournalStatus::Blocked);
        assert!(state.recovery_reason.as_deref().unwrap().contains("Write"));
        assert!(
            !state.has_incomplete_tool(),
            "blocked checkpoint is abandoned"
        );

        // A second prompt can proceed once the checkpoint is abandoned.
        assert!(journal.check_resume_guard().await.is_ok());
    }

    #[tokio::test]
    async fn failed_attempts_stay_out_of_committed_messages_and_keep_recovery_reason() {
        let _home = TestHome::new().await;
        let project = tempfile::tempdir().unwrap();
        let journal = RunJournal::new(project.path(), "sess-attempts", true);
        journal.record_run_started().await;
        let first = journal.start_attempt("free", "free/auto").await;
        journal
            .fail_attempt(first, "free", "free/auto", "rate_limited", true, false)
            .await;
        let second = journal.start_attempt("free", "fallback/model").await;
        journal
            .succeed_attempt(second, "free", "fallback/model", Some("groq"))
            .await;
        journal
            .record_outcome(&QueryOutcome::EndTurn {
                message: Message::user("unused"),
                usage: Default::default(),
            })
            .await;

        let root = clawde_core::git_utils::project_root(project.path());
        let path = clawde_core::session_storage::transcript_path(&root, "sess-attempts").unwrap();
        let entries = load_transcript(&path).await.unwrap();
        assert!(
            active_branch_messages(&entries).is_empty(),
            "journal metadata must never appear as conversation messages"
        );
        let state = journal.load_state().await;
        assert_eq!(state.status, RunJournalStatus::Completed);
        assert_eq!(state.attempts, 2);
        assert_eq!(state.failed_attempts, 1);
        assert_eq!(state.recovery_reason.as_deref(), Some("rate_limited"));
    }
}
