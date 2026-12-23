// PTY-backed Bash tool: wraps every command in a real pseudo-terminal so that
// programs that query isatty() (npm, cargo, git, pytest, …) behave correctly.
//
// Shell state (cwd + env) is persisted across calls through the same sentinel
// mechanism as the original BashTool, so `cd` and `export` work as expected.
//
// Platform notes
// ──────────────
//  Unix  → portable_pty (native openpty)
//  Windows → falls back to the existing cmd.exe approach; ConPTY is available
//             in portable_pty but adds complexity for minimal gain on Windows.

use crate::{session_shell_state, PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use clawde_core::bash_classifier::{classify_bash_command_in, BashRiskLevel};
use clawde_core::tasks::{global_registry, BackgroundTask};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tracing::debug;

// Unix-only imports used by the shell-state helpers and PTY execution path.
#[cfg(unix)]
use crate::ShellState;
#[cfg(unix)]
use regex::Regex;
#[cfg(unix)]
use std::collections::HashMap;

/// Sentinel appended to the shell wrapper script (Unix only).
#[cfg(unix)]
const SHELL_STATE_SENTINEL: &str = "__CC_SHELL_STATE__";

pub struct PtyBashTool;

#[derive(Debug, Deserialize)]
struct BashInput {
    command: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default = "default_timeout")]
    timeout: u64,
    #[serde(default)]
    run_in_background: bool,
}

fn default_timeout() -> u64 {
    120_000
}

// ---------------------------------------------------------------------------
// Shell state helpers — Unix only (used by the PTY wrapper script)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn parse_shell_state_block(lines: &[String]) -> Option<(PathBuf, HashMap<String, String>)> {
    let mut iter = lines.iter();
    let cwd_line = iter.next()?;
    let cwd = PathBuf::from(cwd_line.trim());

    let mut env_vars = HashMap::new();
    for line in iter {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(eq) = line.find('=') {
            let key = line[..eq].to_string();
            let val = line[eq + 1..].to_string();
            if !key.starts_with('_')
                && ![
                    "SHLVL",
                    "BASH_LINENO",
                    "BASH_SOURCE",
                    "FUNCNAME",
                    "PIPESTATUS",
                    "OLDPWD",
                ]
                .contains(&key.as_str())
            {
                env_vars.insert(key, val);
            }
        }
    }

    Some((cwd, env_vars))
}

#[cfg(unix)]
fn extract_exports_from_command(command: &str) -> HashMap<String, String> {
    static EXPORT_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?m)^\s*export\s+([A-Za-z_][A-Za-z0-9_]*)=(?:"([^"]*)"|'([^']*)'|(\S*))"#)
            .expect("static export regex is valid")
    });
    let re = &*EXPORT_RE;
    let mut map = HashMap::new();
    for cap in re.captures_iter(command) {
        let key = cap[1].to_string();
        let val = cap
            .get(2)
            .or_else(|| cap.get(3))
            .or_else(|| cap.get(4))
            .map(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        map.insert(key, val);
    }
    map
}

// SECURITY (#211): restored env vars are NEVER emitted into this script.
// The script becomes an argv element (`bash -c "<script>"`), which is readable
// by any local user via `ps auxww` / `/proc/<pid>/cmdline`. Instead the restored
// vars are handed to the child through its ENVIRONMENT via `apply_restored_env`
// (portable_pty `CommandBuilder::env`), so secret values never touch a command line.
#[cfg(unix)]
/// The PTY's stdin is pointed at `/dev/null` (see `build_wrapper_script`) so a
/// command that tries to *read* input gets EOF immediately instead of blocking
/// on a tty that nothing ever writes to. That is the primary fix, and it needs
/// no heuristics: `read`, a bare `cat`, a REPL, or a library prompting for a
/// token all exit at once, and the user sees the program's own diagnostic
/// (`sudo: no tty present…`, `read: …`) rather than a synthesized guess.
///
/// It does *not* cover a program that opens `/dev/tty` itself, which bypasses
/// the fd 0 redirect entirely — verified: such a process still blocks. That
/// residue is what the silence heuristic below exists to catch.
fn build_wrapper_script(command: &str, state: &ShellState, base_cwd: &PathBuf) -> String {
    let effective_cwd = state.cwd.as_ref().unwrap_or(base_cwd);
    let cwd_escaped: String = effective_cwd.to_string_lossy().replace('\'', "'\\''");

    format!(
        r#"set -e
cd '{cwd}'
set +e
exec 0</dev/null
{user_cmd}
__CC_EXIT_CODE=$?
echo '{sentinel}'
pwd
env | grep -E '^[A-Za-z_][A-Za-z0-9_]*=' || true
exit $__CC_EXIT_CODE
"#,
        cwd = cwd_escaped,
        user_cmd = command,
        sentinel = SHELL_STATE_SENTINEL,
    )
}

/// Plumb the persisted shell env vars into the child process's environment
/// (NOT its argv). Each var is set with `CommandBuilder::env`, so the child
/// inherits it exactly as `export` would have — but the value never appears on
/// any command line. This is the sole path through which restored values reach
/// the child (#211).
#[cfg(unix)]
fn apply_restored_env(cmd: &mut portable_pty::CommandBuilder, env_vars: &HashMap<String, String>) {
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
}

/// Pager environment defaults for agent-driven commands.
///
/// The wrapper always runs under a real PTY, so `isatty(1)` is true. Programs
/// that page their output on a tty (`git diff`, `git log`, `git show`, `man`,
/// `systemctl status`, `journalctl`, `bat`, `delta`) therefore hand off to the
/// system pager — `/usr/bin/pager` → `less` on Debian — and then block forever
/// waiting for a keypress. Nothing ever writes to the PTY master (the tool only
/// *reads* it), so the child can only escape via the turn timeout, and the
/// whole agent turn stalls (observed on `git diff <file>` during the trimux
/// evaluation, 2026-09-26).
///
/// These are set BEFORE [`apply_restored_env`] so an explicit `export
/// GIT_PAGER=…` from the user's shell still wins — the defaults only cover the
/// unset case.
#[cfg(unix)]
const NONINTERACTIVE_PAGER_ENV: [(&str, &str); 6] = [
    ("PAGER", "cat"),
    // `git` consults GIT_PAGER ahead of any `pager.<cmd>` / `core.pager` config.
    ("GIT_PAGER", "cat"),
    ("SYSTEMD_PAGER", "cat"),
    ("MANPAGER", "cat"),
    ("BAT_PAGER", "cat"),
    ("DELTA_PAGER", "cat"),
];

/// Apply the pager defaults above. Must be called before `apply_restored_env`
/// so a user-exported pager variable overrides the default.
#[cfg(unix)]
fn apply_noninteractive_pager_env(cmd: &mut portable_pty::CommandBuilder) {
    for (k, v) in NONINTERACTIVE_PAGER_ENV {
        cmd.env(k, v);
    }
}

// ---------------------------------------------------------------------------
// Background execution (identical to bash.rs — no PTY needed for background)
// ---------------------------------------------------------------------------

async fn run_in_background(command: String, cwd: PathBuf, timeout_ms: u64) -> ToolResult {
    let task_name = format!("bg: {}", &command[..command.len().min(60)]);
    let mut task = BackgroundTask::new(&task_name);
    task.pid = None;
    let task_id = global_registry().register(task);
    let task_id_clone = task_id.clone();
    let command_clone = command.clone();

    tokio::spawn(async move {
        let result = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
            // kill_on_drop: when the timeout drops this future the child must die
            // with it, otherwise a timed-out background command leaks (#220).
            let child = if cfg!(windows) {
                Command::new("cmd")
                    .arg("/C")
                    .arg(&command_clone)
                    .current_dir(&cwd)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .stdin(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
            } else {
                Command::new("bash")
                    .arg("-c")
                    .arg(&command_clone)
                    .current_dir(&cwd)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .stdin(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
            };

            match child {
                Ok(mut c) => {
                    if let Some(pid) = c.id() {
                        global_registry().set_pid(&task_id_clone, pid);
                    }
                    let stdout = c.stdout.take();
                    let stderr = c.stderr.take();
                    if let Some(out) = stdout {
                        let mut lines = BufReader::new(out).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            global_registry().append_output(&task_id_clone, &line);
                        }
                    }
                    if let Some(err) = stderr {
                        let mut lines = BufReader::new(err).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            global_registry()
                                .append_output(&task_id_clone, &format!("STDERR: {}", line));
                        }
                    }
                    match c.wait().await {
                        Ok(status) if status.success() => {
                            global_registry().complete(&task_id_clone);
                        }
                        Ok(status) => {
                            let code = status.code().unwrap_or(-1);
                            global_registry().update_status(
                                &task_id_clone,
                                clawde_core::tasks::TaskStatus::Failed(format!(
                                    "exit code {}",
                                    code
                                )),
                            );
                        }
                        Err(e) => {
                            global_registry().update_status(
                                &task_id_clone,
                                clawde_core::tasks::TaskStatus::Failed(e.to_string()),
                            );
                        }
                    }
                }
                Err(e) => {
                    global_registry().update_status(
                        &task_id_clone,
                        clawde_core::tasks::TaskStatus::Failed(e.to_string()),
                    );
                }
            }
        })
        .await;

        if result.is_err() {
            global_registry().update_status(
                &task_id_clone,
                clawde_core::tasks::TaskStatus::Failed(format!("timed out after {}ms", timeout_ms)),
            );
        }
    });

    ToolResult::success(format!(
        "Command started in background.\nTask ID: {}\nCommand: {}",
        task_id, command
    ))
}

// ---------------------------------------------------------------------------
// ANSI stripping (Unix only — PTY output only happens on Unix)
// ---------------------------------------------------------------------------

/// Remove ANSI/VT escape sequences from PTY output, producing clean text.
#[cfg(unix)]
fn strip_ansi(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next(); // consume '['
                                  // CSI: consume parameter + intermediate bytes, stop at final byte
                    for c in &mut chars {
                        if c.is_ascii_alphabetic() || c == '@' {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: consume until ST (ESC \) or BEL
                    chars.next(); // consume ']'
                    let mut prev = '\0';
                    for c in &mut chars {
                        if c == '\x07' {
                            break; // BEL terminates OSC
                        }
                        if prev == '\x1b' && c == '\\' {
                            break; // ST = ESC \ terminates OSC
                        }
                        prev = c;
                    }
                }
                Some('(') | Some(')') | Some('*') | Some('+') => {
                    chars.next(); // consume designator introducer
                    chars.next(); // consume charset code
                }
                _ => {
                    // Two-character escape (ESC X): skip next char
                    chars.next();
                }
            }
        } else if ch == '\r' {
            // CR without LF: treat as line reset (discard pending partial line)
            // CR+LF is fine: LF will follow and push the newline
        } else {
            result.push(ch);
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Unix PTY execution
// ---------------------------------------------------------------------------

/// Outcome of a single foreground PTY run.
#[cfg(unix)]
#[derive(Debug)]
enum PtyOutcome {
    /// The command finished; carries (raw PTY output, exit code).
    Completed(String, i32),
    /// The command exceeded its timeout. The child has been KILLED (#220).
    TimedOut,
    /// The PTY could not be set up / the command could not be spawned.
    Failed(String),
    /// The command went silent after printing what looks like a prompt, so it
    /// was blocked on input the read-only PTY can never supply. Carries the
    /// prompt fragment it stopped at, plus the output produced before that.
    BlockedOnInput { prompt: String, output: String },
}

/// Guard that guarantees the PTY child is killed if the running future is
/// dropped before the command completes — e.g. the turn is cancelled or the
/// task is aborted mid-command. This is the PTY analogue of tokio's
/// `kill_on_drop(true)`: portable_pty's child is NOT killed on drop, so without
/// this a cancelled command would orphan its child (#220).
///
/// The guard is disarmed on normal completion and fired explicitly on timeout.
#[cfg(unix)]
struct PtyKillGuard {
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    armed: bool,
}

#[cfg(unix)]
impl PtyKillGuard {
    fn new(killer: Box<dyn portable_pty::ChildKiller + Send + Sync>) -> Self {
        Self {
            killer,
            armed: true,
        }
    }

    /// The command finished on its own — there is nothing left to kill.
    fn disarm(&mut self) {
        self.armed = false;
    }

    /// Kill the child now (timeout path) and disarm so `Drop` is a no-op.
    fn kill_now(&mut self) {
        if self.armed {
            let _ = self.killer.kill();
            self.armed = false;
        }
    }
}

#[cfg(unix)]
impl Drop for PtyKillGuard {
    fn drop(&mut self) {
        if self.armed {
            // Future dropped before completion (cancel / abort): don't leak the child.
            let _ = self.killer.kill();
        }
    }
}

#[cfg(unix)]
async fn run_in_pty(
    script: &str,
    working_dir: &str,
    env_vars: &HashMap<String, String>,
    timeout: Duration,
) -> PtyOutcome {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};

    let pty_system = native_pty_system();

    let pair = match pty_system.openpty(PtySize {
        rows: 50,
        cols: 220,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(p) => p,
        Err(e) => return PtyOutcome::Failed(format!("Failed to open PTY: {}", e)),
    };

    let mut cmd = CommandBuilder::new("bash");
    cmd.args(["-c", script]);
    cmd.cwd(working_dir);
    // Pager defaults first: a PTY makes every pager-using command block on a
    // keypress nothing ever sends (see `NONINTERACTIVE_PAGER_ENV`).
    apply_noninteractive_pager_env(&mut cmd);
    // Restored shell vars go through the child's ENVIRONMENT, never its argv (#211).
    apply_restored_env(&mut cmd, env_vars);

    let child = match pair.slave.spawn_command(cmd) {
        Ok(c) => c,
        Err(e) => return PtyOutcome::Failed(format!("Failed to spawn in PTY: {}", e)),
    };

    // Grab the reader *before* dropping slave so the fd stays valid.
    let reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(e) => return PtyOutcome::Failed(format!("Failed to clone PTY reader: {}", e)),
    };

    // A killer handle cloned from the child. This is how a timed-out or
    // cancelled command is explicitly KILLED (portable_pty does not kill on
    // drop, so without this the child would orphan) (#220).
    let killer = child.clone_killer();

    // Drop slave after spawn — once the child's controlling terminal is gone,
    // the master side will see EOF when the child exits.
    drop(pair.slave);
    // Keep master alive (inside the read thread) until reading is done.
    let master = pair.master;

    // Read all PTY output in a blocking thread (portable_pty reader is sync) and
    // reap the child there so we can return its exit code. drive_pty_child stops
    // reading as soon as the DIRECT child exits rather than waiting for pty EOF,
    // which a detached grandchild would hold open forever (#184).
    let read_handle = tokio::task::spawn_blocking(move || {
        let master_fd = master.as_raw_fd();
        let result = drive_pty_child(child, reader, master_fd);
        // Keep the master fd alive until reading + reaping is complete.
        drop(master);
        result
    });

    // Kill-on-drop guard: if this future is dropped mid-command (turn cancelled)
    // the guard fires and kills the child instead of leaking it (#220).
    let mut guard = PtyKillGuard::new(killer);

    match tokio::time::timeout(timeout, read_handle).await {
        Ok(Ok(PtyDrive::Completed(output, exit_code))) => {
            guard.disarm();
            PtyOutcome::Completed(output, exit_code)
        }
        Ok(Ok(PtyDrive::BlockedOnInput { output, prompt })) => {
            // The read thread already killed and reaped the child, so there is
            // nothing left for the guard to do.
            guard.disarm();
            PtyOutcome::BlockedOnInput { prompt, output }
        }
        Ok(Err(e)) => {
            guard.disarm();
            PtyOutcome::Failed(format!("PTY read thread panicked: {}", e))
        }
        Err(_) => {
            // Timed out: explicitly KILL the child so it can't linger as an
            // orphan (#220). The read thread then observes the exit and finishes.
            guard.kill_now();
            PtyOutcome::TimedOut
        }
    }
}

/// Poll interval used to wake the PTY read loop so it can notice that the direct
/// child has exited even while a detached grandchild still holds the pty open.
#[cfg(unix)]
const PTY_POLL_INTERVAL_MS: i32 = 20;

/// How long an interactive PTY command may produce no output before silence is
/// treated as "blocked on a prompt".
///
/// The PTY master is read-only by design (only `try_clone_reader` is taken, so
/// the agent never types into a child process), which means a command that asks
/// a question can never be answered and would otherwise block for the entire
/// turn timeout — 120s by default — with nothing on screen to explain it. This
/// bounds that to seconds instead. It is deliberately generous because it only
/// applies to the interactive PTY path; the plain non-PTY bash tool is
/// untouched.
#[cfg(unix)]
const PTY_PROMPT_SILENCE_MS: u64 = 10_000;

/// Longest trailing fragment [`tail_looks_like_prompt`] will consider. A real
/// prompt is short; a progress bar or log stream is not.
#[cfg(unix)]
const PTY_PROMPT_MAX_CHARS: usize = 120;

/// Does the tail of `output` look like a program waiting for an answer?
///
/// Silence alone is never enough: a large `tar`, a `sleep`, a quiet test suite
/// and a `cargo` progress bar are all legitimately silent, and killing those
/// would break real work. So this also requires the *shape* of a prompt — a
/// short, unterminated trailing fragment (no closing newline) that reads like a
/// question. That is what an interactive prompt actually looks like on a tty:
/// it writes the question and then waits with the cursor sitting mid-line.
#[cfg(unix)]
fn tail_looks_like_prompt(output: &str) -> bool {
    // The fragment after the last newline, with carriage returns stripped: a
    // progress bar redraws in place with `\r`, which would otherwise read as one
    // long unterminated tail.
    let tail = output.rsplit('\n').next().unwrap_or_default();
    let tail = tail.trim_end_matches('\r').trim();
    if tail.is_empty() || tail.chars().count() > PTY_PROMPT_MAX_CHARS {
        return false;
    }
    // Require real words, so a bare `>` or `: ` does not count as a prompt.
    if !tail.chars().any(char::is_alphabetic) {
        return false;
    }
    let lower = tail.to_ascii_lowercase();
    // Explicit yes/no affordances, in either bracketing style.
    if lower.contains("[y/n]") || lower.contains("(y/n)") {
        return true;
    }
    const PROMPT_WORDS: [&str; 8] = [
        "password",
        "passphrase",
        "username",
        "continue",
        "proceed",
        "overwrite",
        "confirm",
        "yes/no",
    ];
    if PROMPT_WORDS.iter().any(|w| lower.contains(w)) {
        return true;
    }
    // A trailing question or label marker: "Password for user: ", "Are you
    // sure? ", "user@host's password:".
    matches!(tail.chars().last(), Some(':') | Some('?') | Some('>'))
}

/// Result of driving a PTY child to completion.
#[cfg(unix)]
enum PtyDrive {
    /// The direct child exited on its own; carries (output, exit code).
    Completed(String, i32),
    /// The child was killed because it went silent after emitting what looks
    /// like a prompt. Carries the output so far and the prompt it stopped at.
    BlockedOnInput { output: String, prompt: String },
}

/// Wait up to `timeout_ms` for `fd` to become readable. Returns `true` when the
/// caller should attempt a read — data ready, EOF/hangup, or a poll error we'd
/// rather surface through `read` — and `false` on a clean timeout with nothing
/// pending.
#[cfg(unix)]
fn poll_readable(fd: std::os::unix::io::RawFd, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let rc = unsafe { libc::poll(&mut pfd as *mut libc::pollfd, 1, timeout_ms) };
        if rc < 0 {
            // Retry on EINTR; on any other error let the subsequent `read` surface it.
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return true;
        }
        // rc == 0 → clean timeout, nothing ready. rc > 0 → POLLIN/POLLHUP/POLLERR.
        return rc > 0;
    }
}

/// Drive a spawned PTY child to completion: read its output while it runs, reap
/// it, and return `(output, exit_code)`.
///
/// Crucially — and mirroring bash.rs's `drive_child` — the loop stops as soon as
/// the DIRECT child exits rather than waiting for pty EOF. A grandchild that
/// detached into its own session (`setsid`) inherits the pty slave and would
/// otherwise hold it open indefinitely, hanging the tool for the grandchild's
/// full lifetime (#184). `poll_readable` lets the blocking read wake up
/// periodically so we can re-check `try_wait()` without spinning.
#[cfg(unix)]
fn drive_pty_child(
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    mut reader: Box<dyn std::io::Read + Send>,
    master_fd: Option<std::os::unix::io::RawFd>,
) -> PtyDrive {
    use std::io::Read;

    let mut output = String::new();
    let mut buf = [0u8; 4096];
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    let mut total = 0usize;
    // When we last saw bytes from the child, for prompt-blocked detection.
    let mut last_output_at = std::time::Instant::now();

    // Set once the direct child has exited. We then drain any already-buffered
    // pty output and stop — we never block waiting for EOF that a detached
    // grandchild would hold open forever (#184).
    let mut child_exited = false;

    loop {
        // Wait briefly for data. When we can poll, this lets the loop wake up to
        // re-check the child's liveness even while the pty is held open elsewhere.
        let data_ready = match master_fd {
            Some(fd) => poll_readable(fd, PTY_POLL_INTERVAL_MS),
            None => true, // can't poll — fall back to a plain blocking read
        };

        if data_ready {
            match reader.read(&mut buf) {
                Ok(0) => break, // EOF: every pty writer (incl. the child) is gone
                Ok(n) => {
                    total += n;
                    if total > MAX_BYTES {
                        output.push_str("\n[output truncated at 2 MB limit]");
                        break;
                    }
                    output.push_str(&String::from_utf8_lossy(&buf[..n]));
                    last_output_at = std::time::Instant::now();
                    continue; // keep draining while bytes remain
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }

        // Nothing was ready this cycle.
        if child_exited {
            // Direct child already exited and the pty is now idle → stop instead
            // of hanging on a detached grandchild still holding it open (#184).
            break;
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                // Direct child is done. Loop once more to drain any final buffered
                // bytes; the `child_exited` guard above then breaks us out.
                child_exited = true;
            }
            Ok(None) => {
                // Alive, but nothing to read. If it has been silent long enough
                // AND the tail reads like a question, it is blocked on input
                // that a read-only PTY can never supply. Kill it now and report
                // why, instead of burning the whole turn timeout (120s by
                // default) and returning a bare "timed out".
                if last_output_at.elapsed() >= Duration::from_millis(PTY_PROMPT_SILENCE_MS)
                    && tail_looks_like_prompt(&output)
                {
                    let _ = child.kill();
                    // Reap, so a killed child does not linger as a zombie.
                    let _ = child.wait();
                    let prompt = output
                        .rsplit('\n')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    return PtyDrive::BlockedOnInput { output, prompt };
                }
            } // still running
            Err(_) => break, // can't observe the child — bail rather than spin
        }
    }

    let exit_code = match child.wait() {
        Ok(status) => status.exit_code() as i32,
        Err(_) => -1,
    };
    PtyDrive::Completed(output, exit_code)
}

// ---------------------------------------------------------------------------
// Windows fallback (cmd.exe, no PTY)
// ---------------------------------------------------------------------------

#[cfg(windows)]
async fn run_windows_fallback(
    command: &str,
    effective_cwd: &PathBuf,
    timeout_dur: Duration,
    timeout_ms: u64,
) -> ToolResult {
    let mut child = match Command::new("cmd")
        .arg("/C")
        .arg(command)
        .current_dir(effective_cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return ToolResult::error(format!("Failed to spawn command: {}", e)),
    };

    let stdout_handle = child.stdout.take();
    let stderr_handle = child.stderr.take();

    let result = tokio::time::timeout(timeout_dur, async {
        let mut stdout_lines = Vec::new();
        let mut stderr_lines = Vec::new();

        if let Some(stdout) = stdout_handle {
            let reader = BufReader::new(stdout);
            let mut lines = reader.lines();
            while let Ok(Some(line)) = lines.next_line().await {
                stdout_lines.push(line);
            }
        }
        if let Some(stderr) = stderr_handle {
            let reader = BufReader::new(stderr);
            let mut lines = reader.lines();
            while let Ok(Some(line)) = lines.next_line().await {
                stderr_lines.push(line);
            }
        }
        let status = child.wait().await;
        (stdout_lines, stderr_lines, status)
    })
    .await;

    match result {
        Ok((stdout_lines, stderr_lines, status)) => {
            let exit_code = status.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
            let mut output = String::new();
            if !stdout_lines.is_empty() {
                output.push_str(&stdout_lines.join("\n"));
            }
            if !stderr_lines.is_empty() {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str("STDERR:\n");
                output.push_str(&stderr_lines.join("\n"));
            }
            if output.is_empty() {
                output = "(no output)".to_string();
            }
            truncate_output(output, exit_code)
        }
        Err(_) => {
            let _ = child.kill().await;
            ToolResult::error(format!("Command timed out after {}ms", timeout_ms))
        }
    }
}

// ---------------------------------------------------------------------------
// Shared output truncation helper
// ---------------------------------------------------------------------------

fn truncate_output(mut output: String, exit_code: i32) -> ToolResult {
    const MAX_OUTPUT_LEN: usize = 100_000;
    if output.len() > MAX_OUTPUT_LEN {
        let half = MAX_OUTPUT_LEN / 2;
        let start = output[..half].to_string();
        let end = output[output.len() - half..].to_string();
        output = format!(
            "{}\n\n... ({} characters truncated) ...\n\n{}",
            start,
            output.len() - MAX_OUTPUT_LEN,
            end
        );
    }

    if exit_code != 0 {
        ToolResult::error(format!(
            "Command exited with code {}\n{}",
            exit_code, output
        ))
    } else {
        ToolResult::success(output)
    }
}

// ---------------------------------------------------------------------------
// Tool implementation
// ---------------------------------------------------------------------------

#[async_trait]
impl Tool for PtyBashTool {
    // Gates itself: calls `ctx.check_permission*` in `execute()` (#210).
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        clawde_core::constants::TOOL_NAME_BASH
    }

    fn description(&self) -> &str {
        "Executes a given bash command in a real terminal (PTY) and returns its output. \
         The working directory persists between commands. Supports interactive programs, \
         colored output (stripped for readability), and terminal-aware tools like npm, \
         cargo, git, and pytest. Use for running shell commands, scripts, git operations, \
         and system tasks."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::Execute
    }

    fn network_capable(&self) -> bool {
        // A shell can invoke curl, package managers, or arbitrary network
        // clients, so isolated mode must remove it from the active tool set.
        true
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The bash command to execute"
                },
                "description": {
                    "type": "string",
                    "description": "Clear, concise description of what this command does"
                },
                "timeout": {
                    "type": "number",
                    "description": "Optional timeout in milliseconds (max 600000, default 120000)"
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Set to true to run command in the background"
                }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        let params: BashInput = match serde_json::from_value(input) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        // Permission check
        let reason = params
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("This will execute a shell command.")
            .to_string();

        if let Err(e) = ctx.check_permission_for_tool_path(
            self,
            &reason,
            std::path::PathBuf::from(&params.command),
            false,
        ) {
            return ToolResult::error(e.to_string());
        }

        // Security classifier — block Critical-risk commands unconditionally.
        if classify_bash_command_in(&params.command, Some(ctx.working_dir.as_path()))
            == BashRiskLevel::Critical
        {
            return ToolResult::error(format!(
                "Command blocked: classified as Critical risk by the bash security classifier.\n\
                 Refusing to execute: {}",
                params.command
            ));
        }

        let timeout_ms = params.timeout.min(600_000);
        let timeout_dur = Duration::from_millis(timeout_ms);
        let shell_state_arc = session_shell_state(&ctx.session_id);

        // ── Background path ──────────────────────────────────────────────────
        if params.run_in_background {
            let cwd = {
                let state = shell_state_arc.lock();
                state.cwd.clone().unwrap_or_else(|| ctx.working_dir.clone())
            };
            return run_in_background(params.command, cwd, timeout_ms).await;
        }

        debug!(command = %params.command, "Executing bash command via PTY");

        // ── Windows path (no PTY — use cmd.exe fallback) ─────────────────────
        #[cfg(windows)]
        {
            let effective_cwd = {
                let state = shell_state_arc.lock();
                state.cwd.clone().unwrap_or_else(|| ctx.working_dir.clone())
            };
            return run_windows_fallback(&params.command, &effective_cwd, timeout_dur, timeout_ms)
                .await;
        }

        // ── Unix PTY path ────────────────────────────────────────────────────
        #[cfg(unix)]
        {
            // Build the wrapper script that restores cwd + captures shell state.
            // Restored env vars are cloned out and later injected into the child's
            // environment (never its argv) — see `apply_restored_env` (#211).
            let (script, restored_env, working_dir_str) = {
                let state = shell_state_arc.lock();
                let script = build_wrapper_script(&params.command, &state, &ctx.working_dir);
                let restored_env = state.env_vars.clone();
                let wd = ctx.working_dir.to_string_lossy().into_owned();
                (script, restored_env, wd)
            };

            // run_in_pty owns the timeout so it can KILL the child when it fires
            // (a bare outer timeout would just drop the future and orphan it) (#220).
            let outcome = run_in_pty(&script, &working_dir_str, &restored_env, timeout_dur).await;

            match outcome {
                PtyOutcome::Completed(raw_output, exit_code) => {
                    // Strip ANSI escape codes from PTY output
                    let cleaned = strip_ansi(&raw_output);

                    // Split into user-visible lines and state block
                    let all_lines: Vec<String> = cleaned.lines().map(|l| l.to_string()).collect();

                    let sentinel_pos = all_lines
                        .iter()
                        .rposition(|l| l.trim() == SHELL_STATE_SENTINEL);

                    let (user_lines, state_lines) = match sentinel_pos {
                        Some(pos) => (&all_lines[..pos], &all_lines[pos + 1..]),
                        None => (all_lines.as_slice(), &[][..]),
                    };

                    // Update persistent shell state
                    if !state_lines.is_empty() {
                        if let Some((new_cwd, env_delta)) = parse_shell_state_block(state_lines) {
                            let mut state = shell_state_arc.lock();
                            state.cwd = Some(new_cwd);
                            for (k, v) in env_delta {
                                state.env_vars.insert(k, v);
                            }
                        }
                    }

                    // Fast-path export capture
                    {
                        let exports = extract_exports_from_command(&params.command);
                        if !exports.is_empty() {
                            let mut state = shell_state_arc.lock();
                            for (k, v) in exports {
                                state.env_vars.insert(k, v);
                            }
                        }
                    }

                    let mut output = user_lines.join("\n");
                    if output.is_empty() {
                        output = "(no output)".to_string();
                    }

                    truncate_output(output, exit_code)
                }
                PtyOutcome::Failed(e) => ToolResult::error(format!("PTY execution failed: {}", e)),
                PtyOutcome::BlockedOnInput { prompt, output } => {
                    // Name the prompt the command stopped at, plus whatever it
                    // managed to print first, so the user can see the cause
                    // instead of an unexplained stall or a bare timeout.
                    let context = strip_ansi(&output);
                    let tail: Vec<&str> = context.lines().rev().take(20).collect();
                    let mut message = format!(
                        "Command is waiting for input and cannot continue — the agent's \
                         terminal never answers prompts. It stopped at: {}",
                        if prompt.is_empty() {
                            "(no prompt text)"
                        } else {
                            &prompt
                        }
                    );
                    if !tail.is_empty() {
                        let mut shown: Vec<&str> = tail;
                        shown.reverse();
                        message.push_str("\n\nOutput before it blocked:\n");
                        message.push_str(&shown.join("\n"));
                    }
                    message.push_str(
                        "\n\nRe-run it non-interactively: pass a flag that skips the \
                         prompt, pre-authenticate, or set CI=1 / DEBIAN_FRONTEND=noninteractive.",
                    );
                    ToolResult::error(message)
                }
                PtyOutcome::TimedOut => {
                    ToolResult::error(format!("Command timed out after {}ms", timeout_ms))
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    /// #211: restored env values (secrets) must NOT be baked into the wrapper
    /// script, because that script becomes an argv element of `bash -c`, which is
    /// visible to any local user via `ps auxww` / `/proc/<pid>/cmdline`.
    #[test]
    fn wrapper_script_never_embeds_restored_env_values() {
        let mut state = ShellState::new();
        state
            .env_vars
            .insert("SECRET".to_string(), "topsecret".to_string());
        state.env_vars.insert(
            "AWS_SECRET_ACCESS_KEY".to_string(),
            "aws-argv-leak".to_string(),
        );

        let base = PathBuf::from("/tmp");
        let script = build_wrapper_script("echo hi", &state, &base);

        // The secret VALUES must never appear in the script string / argv.
        assert!(
            !script.contains("topsecret"),
            "secret value leaked into wrapper script (argv):\n{script}"
        );
        assert!(
            !script.contains("aws-argv-leak"),
            "AWS secret leaked into wrapper script (argv):\n{script}"
        );
        // And there must be no re-exported `export KEY=` lines for restored vars.
        assert!(
            !script.contains("export SECRET="),
            "restored var was re-exported into the script (argv):\n{script}"
        );
        assert!(
            !script.contains("export AWS_SECRET_ACCESS_KEY="),
            "restored var was re-exported into the script (argv):\n{script}"
        );
    }

    /// #211: the value IS delivered to the child — but through its environment
    /// (`CommandBuilder::env`), which is not part of argv. This exercises the
    /// env-plumbing function directly.
    #[test]
    fn restored_env_reaches_child_via_env_map_not_argv() {
        use portable_pty::CommandBuilder;

        let mut env_vars = HashMap::new();
        env_vars.insert("SECRET".to_string(), "topsecret".to_string());

        let mut cmd = CommandBuilder::new("bash");
        cmd.args(["-c", "true"]);
        apply_restored_env(&mut cmd, &env_vars);

        // Value is present in the child's environment...
        assert_eq!(cmd.get_env("SECRET"), Some(OsStr::new("topsecret")));
        // ...and NOT in argv (only `bash -c true`).
        for arg in cmd.get_argv() {
            assert!(
                !arg.to_string_lossy().contains("topsecret"),
                "secret value leaked into CommandBuilder argv: {arg:?}"
            );
        }
    }

    /// A pager-using command must never block the turn: the PTY child inherits
    /// `PAGER`/`GIT_PAGER`/… pinned to `cat`, so `git diff` prints and exits
    /// instead of handing off to `less` and waiting for a keypress nothing
    /// sends. Regression test for the `git diff` deadlock.
    #[test]
    fn pager_env_defaults_suppress_interactive_pagers() {
        use portable_pty::CommandBuilder;

        let mut cmd = CommandBuilder::new("bash");
        cmd.args(["-c", "true"]);
        apply_noninteractive_pager_env(&mut cmd);

        for (key, value) in NONINTERACTIVE_PAGER_ENV {
            assert_eq!(
                cmd.get_env(key),
                Some(OsStr::new(value)),
                "{key} must be pinned to {value} so a tty does not engage a pager"
            );
        }
    }

    /// An explicit `export GIT_PAGER=…` from the user wins: the defaults are
    /// applied first, then the persisted shell env is layered on top.
    #[test]
    fn restored_pager_export_overrides_the_default() {
        use portable_pty::CommandBuilder;

        let mut cmd = CommandBuilder::new("bash");
        cmd.args(["-c", "true"]);
        apply_noninteractive_pager_env(&mut cmd);

        let mut env_vars = HashMap::new();
        env_vars.insert("GIT_PAGER".to_string(), "delta".to_string());
        apply_restored_env(&mut cmd, &env_vars);

        assert_eq!(cmd.get_env("GIT_PAGER"), Some(OsStr::new("delta")));
        // Untouched defaults survive.
        assert_eq!(cmd.get_env("PAGER"), Some(OsStr::new("cat")));
    }

    // -----------------------------------------------------------------------
    // Execution tests (#220 / #184) — exercise the live PTY path end-to-end.
    // -----------------------------------------------------------------------

    /// Permission handler that allows everything — for exercising `execute`.
    struct AllowAllHandler;

    impl clawde_core::permissions::PermissionHandler for AllowAllHandler {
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

    fn allow_all_context() -> ToolContext {
        ToolContext {
            working_dir: std::env::temp_dir(),
            permission_mode: clawde_core::config::PermissionMode::Default,
            permission_handler: std::sync::Arc::new(AllowAllHandler),
            cost_tracker: clawde_core::cost::CostTracker::new(),
            session_id: "pty-bash-test".to_string(),
            file_history: std::sync::Arc::new(parking_lot::Mutex::new(
                clawde_core::file_history::FileHistory::new(),
            )),
            current_turn: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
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

    /// #220: a command that exceeds its timeout must have its child KILLED, not
    /// merely dropped. portable_pty does not kill the child on drop, so before
    /// the fix a timed-out command left an orphaned process running to its
    /// natural end. We time out a long `sleep` and then assert the process is
    /// gone.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn timeout_kills_the_child() {
        let tool = PtyBashTool;
        let ctx = allow_all_context();

        // A distinctive duration doubles as a searchable marker for the process.
        let marker = "sleep 31337";
        let input = json!({
            "command": marker,
            "timeout": 500u64, // ms — far shorter than the sleep
        });

        let started = std::time::Instant::now();
        let result = tool.execute(input, &ctx).await;
        let elapsed = started.elapsed();

        assert!(
            result.is_error,
            "a timed-out command should be an error, got: {}",
            result.content
        );
        assert!(
            result.content.contains("timed out"),
            "expected a timeout message, got: {}",
            result.content
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "execute should return shortly after the 500ms timeout, took {:?}",
            elapsed
        );

        // Give the kill a moment to propagate, then assert the sleep is gone.
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Ok(out) = std::process::Command::new("pgrep")
            .arg("-f")
            .arg(marker)
            .output()
        {
            let pids = String::from_utf8_lossy(&out.stdout);
            let lingering: Vec<&str> = pids.split_whitespace().collect();
            assert!(
                lingering.is_empty(),
                "timed-out child `{marker}` was not killed; still running (pids: {lingering:?})",
            );
        }
    }

    /// Regression test for #184: a tool command that spawns a child which
    /// detaches into its own session (`setsid`) inherits the pty slave. The
    /// read loop must stop once the *direct* child exits instead of blocking on
    /// pty EOF held open by the detached grandchild — otherwise the tool (and the
    /// agent turn) hangs for the grandchild's full lifetime.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn foreground_does_not_hang_on_detached_grandchild() {
        let tool = PtyBashTool;
        let ctx = allow_all_context();

        // `setsid sleep 30` runs in a brand-new session but inherits the pty;
        // `&` lets the wrapper shell return immediately without waiting.
        let input = json!({
            "command": "setsid sleep 30 & echo spawned",
            "timeout": 120000u64,
        });

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(10), tool.execute(input, &ctx)).await;
        let elapsed = started.elapsed();

        let result = result
            .expect("execute hung waiting on the detached grandchild's pty (regression of #184)");
        assert!(
            !result.is_error,
            "command should have succeeded, got: {}",
            result.content
        );
        assert!(
            result.content.contains("spawned"),
            "expected the parent command's output, got: {}",
            result.content
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "execute should return promptly after the direct child exits, took {:?}",
            elapsed
        );
    }

    /// End-to-end regression test for the `git diff` deadlock: the pager
    /// environment must reach the *actually spawned* PTY child, not just a
    /// `CommandBuilder` built in a unit test. Before the fix, `git diff` inside
    /// the PTY handed off to `less` and blocked until the turn timeout because
    /// nothing ever writes to the PTY master.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn spawned_child_sees_pager_pinned_to_cat() {
        let tool = PtyBashTool;
        let ctx = allow_all_context();

        let input = json!({
            "command": "printf 'PAGER=%s GIT_PAGER=%s\\n' \"${PAGER:-unset}\" \"${GIT_PAGER:-unset}\"",
            "timeout": 15_000u64,
        });

        let result = tool.execute(input, &ctx).await;

        assert!(
            !result.is_error,
            "printing the pager vars should succeed, got: {}",
            result.content
        );
        assert!(
            result.content.contains("PAGER=cat GIT_PAGER=cat"),
            "spawned PTY child must inherit PAGER=cat/GIT_PAGER=cat; got: {}",
            result.content
        );
    }

    /// The observable half of the same bug: a command that would page on a tty
    /// must return output instead of stalling. `git log` uses `less` whenever
    /// stdout is a tty and the output exceeds one screen.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn pager_using_command_does_not_stall_the_turn() {
        let tool = PtyBashTool;
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();

        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .output()
        };
        if run(&["init", "-q"]).is_err() {
            // No git on PATH — nothing to assert here.
            return;
        }
        let _ = run(&["config", "user.email", "test@example.com"]);
        let _ = run(&["config", "user.name", "Test"]);
        // Enough commits that `git log` output far exceeds one screen.
        for i in 0..40 {
            std::fs::write(repo.join("f.txt"), format!("{i}\n")).expect("write fixture");
            let _ = run(&["add", "f.txt"]);
            let _ = run(&["commit", "-q", "-m", &format!("commit number {i}")]);
        }

        let mut ctx = allow_all_context();
        ctx.working_dir = repo.to_path_buf();
        // A unique session id: the persistent shell state is keyed per session,
        // and the sibling PTY tests share this process — a stale cwd from one of
        // them would silently override `working_dir` here.
        ctx.session_id = format!("pty-bash-pager-{}", repo.display());

        let input = json!({
            "command": "git log --oneline",
            "timeout": 20_000u64,
        });

        let started = std::time::Instant::now();
        let result = tool.execute(input, &ctx).await;
        let elapsed = started.elapsed();

        assert!(
            !result.is_error,
            "git log should not page; got: {}",
            result.content
        );
        assert!(
            result.content.contains("commit number 39"),
            "expected the log body, got: {}",
            result.content
        );
        assert!(
            elapsed < Duration::from_secs(15),
            "git log must not block on a pager, took {elapsed:?}"
        );
    }

    // ---- prompt-blocked detection ------------------------------------------

    /// Real prompts on a tty are recognized. Each of these would otherwise hang
    /// for the full 120s turn timeout with nothing on screen.
    #[test]
    fn prompt_shaped_tails_are_detected() {
        for out in [
            "[sudo] password for user: ",
            "user@github.com's password: ",
            "Enter passphrase for key '/home/user/.ssh/id_ed25519': ",
            "Username for 'https://github.com': ",
            "Overwrite file? [y/N] ",
            "Proceed? [y/N] ",
            "Are you sure you want to continue",
            "File exists. Overwrite? (y/n) ",
            "continue? ",
        ] {
            assert!(
                tail_looks_like_prompt(out),
                "should be treated as a prompt: {out:?}"
            );
        }
    }

    /// The false-positive guard — this is the whole reason silence alone is not
    /// enough. Legitimately silent work must be left alone: a `sleep`, a big
    /// `tar`, a quiet test run, and a `cargo` progress bar all look similar from
    /// the outside, and killing those would break real work.
    #[test]
    fn silent_but_legitimate_work_is_not_mistaken_for_a_prompt() {
        // Longer than the prompt tail limit: log spam, not a question.
        let log_spam = "x".repeat(PTY_PROMPT_MAX_CHARS + 1);
        for out in [
            "",
            "\n",
            "   \n",
            // Progress bar redraws in place with `\r` and never emits a newline.
            "   Compiling serde v1.0.200\r   Compiling tokio v1.38.0\r",
            "downloading 45%\r",
            // Finished cleanly on a line boundary: not waiting for anything.
            "build succeeded\n",
            log_spam.as_str(),
            // Punctuation-only tail carries no question.
            "> ",
            ": ",
        ] {
            assert!(
                !tail_looks_like_prompt(out),
                "must NOT be treated as a prompt: {out:?}"
            );
        }
    }

    /// A prompt that follows real output is still found — the check looks at
    /// only the fragment after the last newline.
    #[test]
    fn prompt_is_found_after_earlier_output() {
        let out = "Cloning into 'repo'...\nremote: Enumerating objects\nPassword for 'https://x': ";
        assert!(tail_looks_like_prompt(out));
    }

    /// A prompt preceded by a `\r`-redrawn progress bar is still found, since
    /// only the trailing `\r` is stripped rather than the whole line.
    #[test]
    fn prompt_is_found_after_a_carriage_return_redraw() {
        let out = "Building 90%\rPassword for 'https://x': ";
        assert!(tail_looks_like_prompt(out));
    }

    /// The real thing, end to end, through the tool: a command that asks a
    /// question and then waits must be killed and the user must be told why,
    /// rather than the turn freezing and then reporting a bare timeout. This
    /// exercises the production `PTY_PROMPT_SILENCE_MS`, so it genuinely waits
    /// out the grace period — the point is that it returns in seconds.
    #[tokio::test]
    async fn blocked_command_is_killed_and_explained() {
        let tool = PtyBashTool;
        let dir = tempfile::tempdir().expect("tempdir");
        let mut ctx = allow_all_context();
        ctx.working_dir = dir.path().to_path_buf();
        // Unique session id: shell state is keyed per session and sibling PTY
        // tests share this process, so a stale cwd would leak in.
        ctx.session_id = format!("pty-bash-blocked-{}", dir.path().display());

        let input = json!({
            "command": "printf 'Password for user: '; sleep 300",
            "timeout": 120_000u64,
        });

        let started = std::time::Instant::now();
        let result = tool.execute(input, &ctx).await;
        let elapsed = started.elapsed();

        // The whole point: seconds, not the full 120s timeout.
        assert!(
            elapsed < Duration::from_secs(25),
            "should have failed fast, took {elapsed:?}"
        );
        assert!(result.is_error, "expected an error result");
        // The user-facing text has to name the cause, not just say "timed out".
        assert!(
            result.content.contains("waiting for input"),
            "error should explain the block, got: {}",
            result.content
        );
        assert!(
            result.content.contains("Password for user"),
            "error should quote the prompt it stopped at, got: {}",
            result.content
        );
        assert!(
            result.content.contains("Re-run it non-interactively"),
            "error should say what to do instead, got: {}",
            result.content
        );
        assert!(
            !result.content.contains("timed out"),
            "this is not a timeout, it is a blocked prompt: {}",
            result.content
        );
    }

    /// A long silent command that is NOT a prompt must still be allowed to run
    /// to completion. This is the regression guard for the false-positive risk:
    /// the detector must not shorten ordinary work.
    #[tokio::test]
    async fn slow_silent_command_is_allowed_to_finish() {
        let outcome = tokio::time::timeout(
            Duration::from_secs(60),
            run_in_pty(
                "sleep 3; printf 'done\\n'",
                "/tmp",
                &HashMap::new(),
                Duration::from_secs(55),
            ),
        )
        .await
        .expect("should complete within its own timeout");

        match outcome {
            PtyOutcome::Completed(out, code) => {
                assert_eq!(code, 0, "stderr/stdout was: {out}");
                assert!(out.contains("done"), "got: {out}");
            }
            other => panic!("slow silent command must not be killed, got {other:?}"),
        }
    }

    /// The primary fix: the wrapper must point fd 0 at `/dev/null` so a command
    /// that reads stdin gets EOF instead of blocking on a tty nobody writes to.
    /// It has to come before the user command, otherwise it protects nothing.
    #[test]
    fn wrapper_points_stdin_at_devnull_before_the_user_command() {
        let state = ShellState::new();
        let script = build_wrapper_script("echo hi", &state, &PathBuf::from("/tmp"));
        let redirect = script
            .find("exec 0</dev/null")
            .expect("wrapper must redirect stdin from /dev/null");
        let user_cmd = script
            .find("echo hi")
            .expect("wrapper must still contain the user command");
        assert!(
            redirect < user_cmd,
            "the redirect must precede the user command, got:\n{script}"
        );
    }

    /// End to end: a command that reads stdin now returns promptly with the
    /// program's own EOF behaviour, instead of hanging for the turn timeout.
    /// This is the case the text heuristic alone could never catch — a bare
    /// `read` prints no prompt to match against.
    #[tokio::test]
    async fn command_that_reads_stdin_gets_eof_instead_of_hanging() {
        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            run_in_pty(
                "printf 'Value: '; read v; echo \"got=[$v]\"",
                "/tmp",
                &HashMap::new(),
                Duration::from_secs(120),
            ),
        )
        .await
        .expect("read must EOF rather than block for the turn timeout");

        match outcome {
            // Either the command completed (read EOF'd) or the backstop caught
            // it. What must NOT happen is a 120s stall.
            PtyOutcome::Completed(out, _) => {
                assert!(out.contains("got=[]"), "read should see EOF: {out}");
            }
            PtyOutcome::BlockedOnInput { prompt, .. } => {
                assert!(prompt.contains("Value"), "got prompt: {prompt:?}");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    /// A program that opens `/dev/tty` directly bypasses the fd 0 redirect and
    /// still blocks — verified experimentally. That residue is precisely what
    /// the silence heuristic is for, so this test pins the two layers together:
    /// the redirect handles fd-0 readers, the heuristic handles the rest.
    #[tokio::test]
    async fn dev_tty_reader_is_still_caught_by_the_backstop() {
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(40),
            run_in_pty(
                // Reads the controlling terminal, not fd 0 — fd 0 is /dev/null.
                "exec 3</dev/tty; printf 'sudo password: '; read line <&3",
                "/tmp",
                &HashMap::new(),
                Duration::from_secs(120),
            ),
        )
        .await
        .expect("must not wait for the full turn timeout");

        assert!(
            started.elapsed() < Duration::from_secs(30),
            "backstop should have fired, took {:?}",
            started.elapsed()
        );
        match outcome {
            PtyOutcome::BlockedOnInput { prompt, .. } => {
                assert!(prompt.contains("sudo password"), "got prompt: {prompt:?}");
            }
            other => panic!("expected the backstop to catch it, got {other:?}"),
        }
    }
}
