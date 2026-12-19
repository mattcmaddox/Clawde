// Auto-compact service for cc-query.
//
// When the conversation context window fills up (~75%+), we automatically
// summarise older messages to free space. This mirrors the TypeScript
// autoCompact / compact service behaviour.
//
// Strategy:
//   1. Keep as many recent messages as fit a `KEEP_RECENT_TOKENS` budget
//      verbatim (mirrors pi's `keepRecentTokens`), rather than a fixed message
//      COUNT. The cut is snapped to a tool_use↔tool_result-safe round boundary.
//   2. Summarise everything older than that recent tail.
//   3. Replace the head of the conversation with a single synthetic
//      <compact-summary> user message, followed by the recent tail.
//
// The summary is generated in a single non-agentic API call so it doesn't
// trigger another compaction recursively.
//
// MicroCompact strategy (partial compaction):
//   When context is above `trigger_threshold` but not yet at the full
//   auto-compact level, we summarise only the oldest messages while keeping
//   the most recent `keep_recent_messages` intact.  This is lighter than a
//   full compaction and can fire proactively at 75 % capacity.

use clawde_api::{LlmProvider, ProviderRequest, SystemPrompt};
use clawde_core::effort::EffortLevel;
use clawde_core::error::ClaudeError;
use clawde_core::types::{ContentBlock, Message, MessageContent, Role};
use serde_json::Value;
use std::collections::BTreeSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Extract text from all Text content blocks (summariser output is plain text).
fn compact_text_from_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

// ---------------------------------------------------------------------------
// Constants (mirrors TypeScript autoCompact.ts)
// ---------------------------------------------------------------------------

/// We target keeping this many context tokens free after compaction.
#[allow(dead_code)]
const AUTOCOMPACT_BUFFER_TOKENS: u64 = 13_000;

/// Start warning when this many tokens remain in the context window.
const WARNING_THRESHOLD_BUFFER_TOKENS: u64 = 20_000;

/// Fraction of the context window at which auto-compact triggers.
/// 0.75 is the research-backed optimal quality point (Chroma 2025):
/// sessions compacting at 90% produce lower-quality code with more bugs;
/// the remaining 25% is working memory for reasoning.
/// This is the DEFAULT; the user-facing `compact_threshold` config setting
/// (0.0–1.0) overrides it when set.
pub const AUTOCOMPACT_TRIGGER_FRACTION: f64 = 0.75;

/// Token budget for the recent tail we preserve verbatim after compaction.
///
/// Instead of keeping a fixed COUNT of recent messages, we keep as many recent
/// messages as fit within this many tokens (mirrors pi's `keepRecentTokens`,
/// which defaults to 20k). Keeping the tail token-budgeted means a handful of
/// huge tool results don't blow the kept context, and many tiny turns aren't
/// prematurely summarised. The cut is always snapped to a
/// tool_use↔tool_result-safe boundary via [`compute_keep_split_index`].
const KEEP_RECENT_TOKENS: u64 = 16_000;

/// Max consecutive auto-compact failures before giving up (circuit breaker).
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

// Percentage thresholds for token warning states (mirrors TS autoCompact.ts)
const WARNING_PCT: f64 = 0.80; // 80 % full → yellow warning
const CRITICAL_PCT: f64 = 0.95; // 95 % full → red critical

// ---- Debounce / hysteresis: prevent auto-compact thrashing ----

/// Minimum turn gap between two auto-compactions.
///
/// When context usage hovers right at the trigger threshold (e.g. 90 %),
/// compacting every turn would waste API calls and churn the transcript.
/// This gate ensures the conversation has at least this many uninterrupted
/// turns before another compaction fires.
const MIN_COMPACT_TURN_GAP: u32 = 5;

/// Minimum wall-clock seconds between two auto-compactions.
///
/// Time-based guard that catches edge cases where turns happen very quickly
/// (e.g. a few short tool calls) while still near the threshold.
const MIN_COMPACT_TIME_GAP_SECS: u64 = 60;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Tracks auto-compact state across turns.
#[derive(Debug, Default, Clone)]
pub struct AutoCompactState {
    /// Total compactions performed this session.
    pub compaction_count: u32,
    /// Consecutive failures (reset on success).
    pub consecutive_failures: u32,
    /// Whether the circuit breaker is open (too many failures).
    pub disabled: bool,
    /// Turns since last successful compaction (debounce: prevents thrashing).
    pub turns_since_last_compact: u32,
    /// When the last compaction completed (time-based debounce).
    pub last_compact_at: Option<std::time::Instant>,
}

impl AutoCompactState {
    /// Record a successful compaction.
    pub fn on_success(&mut self) {
        self.compaction_count += 1;
        self.consecutive_failures = 0;
        self.turns_since_last_compact = 0;
        self.last_compact_at = Some(std::time::Instant::now());
    }

    /// Record a failed compaction; open circuit breaker if too many.
    pub fn on_failure(&mut self) {
        self.consecutive_failures += 1;
        if self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
            warn!(
                failures = self.consecutive_failures,
                "Auto-compact circuit breaker opened – disabling for this session"
            );
            self.disabled = true;
        }
    }
}

/// Token-usage state relative to the context window.
/// Matches the TypeScript TokenWarningState semantics:
///   Ok      = below 80 % of context window
///   Warning = 80–95 % ("yellow" in TUI)
///   Critical= above 95 % ("red" in TUI)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenWarningState {
    /// Plenty of space left.
    Ok,
    /// Getting close – warn the user (≥ 80 %).
    Warning,
    /// Critical – compact now (≥ 95 %).
    Critical,
}

// ---------------------------------------------------------------------------
// Message grouping (from TypeScript grouping.ts)
// ---------------------------------------------------------------------------

/// A semantically coherent chunk of messages suitable for individual
/// summarisation.  Groups are formed at API-round boundaries: one group per
/// assistant response, which naturally pairs every tool_use with its result.
#[derive(Debug, Clone)]
pub struct MessageGroup {
    pub messages: Vec<Message>,
    /// First file path or tool name mentioned in this group, if any.
    pub topic_hint: Option<String>,
    /// Rough token estimate for the group (chars / 4, padded by 4/3).
    pub token_estimate: usize,
}

impl MessageGroup {
    fn from_messages(messages: Vec<Message>) -> Self {
        let topic_hint = extract_topic_hint(&messages);
        let token_estimate = estimate_tokens_for_messages(&messages);
        Self {
            messages,
            topic_hint,
            token_estimate,
        }
    }
}

/// Extract a short "topic hint" from a group: first file path or tool name
/// mentioned in any tool_use or tool_result block.
fn extract_topic_hint(messages: &[Message]) -> Option<String> {
    for msg in messages {
        let blocks = match &msg.content {
            MessageContent::Blocks(b) => b,
            _ => continue,
        };
        for block in blocks {
            if let ContentBlock::ToolUse { name, input, .. } = block {
                // Try to get a file_path from input, else use tool name
                if let Some(fp) = input.get("file_path").and_then(|v| v.as_str()) {
                    return Some(fp.to_string());
                }
                if let Some(cmd) = input.get("command").and_then(|v| v.as_str()) {
                    // Use first word of command as hint
                    let first_word = cmd.split_whitespace().next().unwrap_or(cmd);
                    return Some(first_word.to_string());
                }
                return Some(name.clone());
            }
        }
    }
    None
}

/// Rough token estimate: sum of character lengths divided by 4, padded by 4/3.
fn estimate_tokens_for_messages(messages: &[Message]) -> usize {
    let chars: usize = messages
        .iter()
        .map(|m| match &m.content {
            MessageContent::Text(t) => t.len(),
            MessageContent::Blocks(blocks) => blocks.iter().map(estimate_block_chars).sum(),
        })
        .sum();
    // chars / 4 = rough tokens, then * 4/3 padding
    (chars / 4) * 4 / 3
}

fn estimate_block_chars(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text { text } => text.len(),
        ContentBlock::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
        ContentBlock::ToolResult { content, .. } => match content {
            clawde_core::types::ToolResultContent::Text(t) => t.len(),
            clawde_core::types::ToolResultContent::Blocks(blocks) => {
                blocks.iter().map(estimate_block_chars).sum()
            }
        },
        ContentBlock::Thinking { thinking, .. } => thinking.len(),
        ContentBlock::RedactedThinking { data } => data.len(),
        // Images are not text, but they are not free either: an image-heavy
        // turn must be able to trigger compaction. Documents stay at the small
        // default (their text is usually summarised separately).
        ContentBlock::Image { .. } => clawde_core::message_utils::IMAGE_TOKEN_EQUIVALENT_CHARS,
        _ => 200, // default for documents and unknown blocks
    }
}

/// Group messages at API-round boundaries: one group per assistant response.
/// This mirrors `groupMessagesByApiRound` from TypeScript grouping.ts.
///
/// Each group represents one complete API round:
///   [user_messages..., assistant_response]
///
/// Boundary detection:
/// - When messages have UUIDs, a new group fires at the START of each new
///   assistant message whose UUID differs from the previous one.
/// - When messages lack UUIDs (local / test messages), boundaries fire
///   when an assistant message follows a PREVIOUS assistant in the current
///   group — i.e. each assistant turn closes its own group.
///
/// The result is that user messages are grouped with the SUBSEQUENT assistant
/// response that replies to them (matching TypeScript round semantics).
pub fn group_messages_for_compact(messages: &[Message]) -> Vec<MessageGroup> {
    let mut groups: Vec<MessageGroup> = Vec::new();
    let mut current: Vec<Message> = Vec::new();

    for msg in messages {
        if msg.role == Role::Assistant {
            // Add this assistant message to the current group (with any
            // accumulated user messages from this round).
            current.push(msg.clone());

            // Close the group: the next user message(s) belong to the next round.
            groups.push(MessageGroup::from_messages(current.clone()));
            current.clear();
        } else {
            current.push(msg.clone());
        }
    }

    // Any trailing non-assistant messages (shouldn't happen in practice)
    // form their own group.
    if !current.is_empty() {
        groups.push(MessageGroup::from_messages(current));
    }

    groups
}

// ---------------------------------------------------------------------------
// Compaction prompt (matches TypeScript prompt.ts)
// ---------------------------------------------------------------------------

/// The critical preamble that prevents the summariser from making tool calls.
const NO_TOOLS_PREAMBLE: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: an <analysis> block followed by a <summary> block.\n\
\n";

/// The trailing reminder that reinforces the no-tools instruction.
const NO_TOOLS_TRAILER: &str =
    "\n\nREMINDER: Do NOT call any tools. Respond with plain text only — \
an <analysis> block followed by a <summary> block. \
Tool calls will be rejected and you will fail the task.";

/// The base compaction prompt (mirrors BASE_COMPACT_PROMPT from TypeScript prompt.ts).
const BASE_COMPACT_PROMPT: &str = "Your task is to create a detailed summary of the conversation \
so far, paying close attention to the user's explicit requests and your previous actions.\n\
This summary should be thorough in capturing technical details, code patterns, and architectural \
decisions that would be essential for continuing development work without losing context.\n\
\n\
Before providing your final summary, wrap your analysis in <analysis> tags to organize your \
thoughts and ensure you've covered all necessary points. In your analysis process:\n\
\n\
1. Chronologically analyze each message and section of the conversation. For each section \
thoroughly identify:\n\
   - The user's explicit requests and intents\n\
   - Your approach to addressing the user's requests\n\
   - Key decisions, technical concepts and code patterns\n\
   - Specific details like:\n\
     - file names\n\
     - full code snippets\n\
     - function signatures\n\
     - file edits\n\
   - Errors that you ran into and how you fixed them\n\
   - Pay special attention to specific user feedback that you received, especially if the user \
told you to do something differently.\n\
2. Double-check for technical accuracy and completeness, addressing each required element \
thoroughly.\n\
\n\
Your summary should include the following sections:\n\
\n\
1. Primary Request and Intent: Capture all of the user's explicit requests and intents in detail\n\
2. Key Technical Concepts: List all important technical concepts, technologies, and frameworks \
discussed.\n\
3. Files and Code Sections: Enumerate specific files and code sections examined, modified, or \
created. Pay special attention to the most recent messages and include full code snippets where \
applicable and include a summary of why this file read or edit is important.\n\
4. Errors and fixes: List all errors that you ran into, and how you fixed them. Pay special \
attention to specific user feedback that you received, especially if the user told you to do \
something differently.\n\
5. Problem Solving: Document problems solved and any ongoing troubleshooting efforts.\n\
6. All user messages: List ALL user messages that are not tool results. These are critical for \
understanding the users' feedback and changing intent.\n\
7. Pending Tasks: Outline any pending tasks that you have explicitly been asked to work on.\n\
8. Current Work: Describe in detail precisely what was being worked on immediately before this \
summary request, paying special attention to the most recent messages from both user and \
assistant. Include file names and code snippets where applicable.\n\
9. Optional Next Step: List the next step that you will take that is related to the most recent \
work you were doing. IMPORTANT: ensure that this step is DIRECTLY in line with the user's most \
recent explicit requests, and the task you were working on immediately before this summary \
request. If your last task was concluded, then only list next steps if they are explicitly in \
line with the users request. Do not start on tangential requests or really old requests that \
were already completed without confirming with the user first.\n\
                       If there is a next step, include direct quotes from the most recent \
conversation showing exactly what task you were working on and where you left off. This should \
be verbatim to ensure there's no drift in task interpretation.\n\
\n\
THE MOST IMPORTANT REQUIREMENT — the user's latest instruction must survive this summary.\n\
In section 1, after the description, add a \"Current instruction:\" line containing the user's\n\
most recent substantive (non-tool-result, non-continuation) request VERBATIM, followed by a\n\
\"Constraints:\" bullet list capturing every explicit constraint (do/don't/never/keep/only/\n\
unless/at least/at most). If the user gave a newer instruction that supersedes an earlier one,\n\
the latest is authoritative. A later turn reads this line to stay on task: losing or\n\
paraphrasing it causes instruction drift.\n\
\
Format your output as:\n\
\n\
<analysis>\n\
[Your thought process, ensuring all points are covered thoroughly and accurately]\n\
</analysis>\n\
\n\
<summary>\n\
1. Primary Request and Intent:\n\
   [Detailed description]\n\
   Current instruction: [the user's most recent substantive request, VERBATIM]\n\
   Constraints:\n\
   - [every explicit constraint: do/don't/never/keep/only/unless/at least/at most]\n\
\n\
2. Key Technical Concepts:\n\
   - [Concept 1]\n\
   - [Concept 2]\n\
\n\
3. Files and Code Sections:\n\
   - [File Name 1]\n\
      - [Summary of why this file is important]\n\
      - [Summary of the changes made to this file, if any]\n\
      - [Important Code Snippet]\n\
\n\
4. Errors and fixes:\n\
    - [Detailed description of error 1]:\n\
      - [How you fixed the error]\n\
\n\
5. Problem Solving:\n\
   [Description of solved problems and ongoing troubleshooting]\n\
\n\
6. All user messages:\n\
    - [Detailed non tool use user message]\n\
\n\
7. Pending Tasks:\n\
   - [Task 1]\n\
\n\
8. Current Work:\n\
   [Precise description of current work]\n\
\n\
9. Optional Next Step:\n\
   [Optional Next step to take]\n\
</summary>\n\
\n\
Please provide your summary based on the conversation so far, following this structure and \
ensuring precision and thoroughness in your response.";

/// The iterative UPDATE compaction prompt (mirrors UPDATE_SUMMARIZATION_PROMPT
/// from the TypeScript reference). Used when a prior `<compact-summary>` already
/// exists in the history: instead of re-summarising everything from scratch, the
/// model folds the NEW activity into the PREVIOUS summary (provided in
/// `<previous-summary>` tags), preserving the exact same structured sections.
const UPDATE_COMPACT_PROMPT: &str = "Your task is to UPDATE an existing conversation summary by folding in \
the new activity since it was written. The previous summary is provided in <previous-summary> tags; the new \
messages to incorporate are in the <conversation_to_summarize> block.\n\
\n\
Do NOT re-summarise from scratch. Instead:\n\
- PRESERVE all still-relevant information from the previous summary verbatim (file names, code snippets, \\nfunction signatures, decisions, user messages, error fixes).\\n\n- ALWAYS preserve the previous summary's \"Current instruction:\" line and its Constraints bullet \\nlist verbatim; refresh them ONLY when the new activity contains a newer substantive user \\ninstruction (then restate that one verbatim with its constraints).\\n\
- ADD new progress, decisions, files, errors, and user messages from the new activity.\n\
- UPDATE the state: move finished items out of Pending Tasks / Current Work; refresh Optional Next Step to \
reflect what is happening NOW.\n\
- You may drop something only if it is clearly no longer relevant.\n\
- Preserve exact file paths, function names, and error messages.\n\
\n\
Before providing your final summary, wrap your reasoning in <analysis> tags: reconcile the previous summary \
with the new messages, note what changed, what completed, and what is now pending.\n\
\n\
Your summary MUST use the SAME sections as before:\n\
\n\
1. Primary Request and Intent: Preserve existing intent; add new requests if the task expanded.\n\
2. Key Technical Concepts: Preserve existing; add newly-introduced concepts.\n\
3. Files and Code Sections: Preserve existing entries; add newly examined/modified/created files with full \
code snippets where applicable and why each matters.\n\
4. Errors and fixes: Preserve existing; add new errors and how they were fixed, plus any user feedback.\n\
5. Problem Solving: Update with newly-solved problems and ongoing troubleshooting.\n\
6. All user messages: Preserve the existing list AND append every new non-tool-result user message.\n\
7. Pending Tasks: Update — remove completed tasks, add newly-requested ones.\n\
8. Current Work: Replace with a precise description of what was being worked on immediately before this \
summary request.\n\
9. Optional Next Step: Update to the next step directly in line with the user's most recent explicit request. \
Include verbatim quotes from the most recent conversation where applicable.\n\
\n\
Format your output as:\n\
\n\
<analysis>\n\
[Reconciliation of the previous summary with the new activity]\n\
</analysis>\n\
\n\
<summary>\n\
1. Primary Request and Intent:\n\
   [Detailed description]\n\
   Current instruction: [the user's most recent substantive request, VERBATIM]\n\
   Constraints:\n\
   - [every explicit constraint: do/don't/never/keep/only/unless/at least/at most]\n\
\n\
2. Key Technical Concepts:\n\
   - [Concept 1]\n\
\n\
3. Files and Code Sections:\n\
   - [File Name 1]\n\
      - [Why important]\n\
      - [Changes made, if any]\n\
      - [Important Code Snippet]\n\
\n\
4. Errors and fixes:\n\
    - [Error]: [How fixed]\n\
\n\
5. Problem Solving:\n\
   [Solved problems and ongoing troubleshooting]\n\
\n\
6. All user messages:\n\
    - [Non-tool-use user message]\n\
\n\
7. Pending Tasks:\n\
   - [Task 1]\n\
\n\
8. Current Work:\n\
   [Precise description of current work]\n\
\n\
9. Optional Next Step:\n\
   [Optional next step]\n\
</summary>\n\
\n\
Please provide the UPDATED summary now, following this structure and preserving the previous summary's content.";

/// Build the compaction prompt, optionally with custom instructions appended.
///
/// When `previous_summary` is a non-empty prior summary, the iterative
/// `UPDATE_COMPACT_PROMPT` variant is selected so the model folds the previous
/// summary forward rather than re-summarising from scratch. Otherwise the
/// from-scratch `BASE_COMPACT_PROMPT` is used.
pub fn get_compact_prompt(
    custom_instructions: Option<&str>,
    previous_summary: Option<&str>,
) -> String {
    let is_update = previous_summary
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let base = if is_update {
        UPDATE_COMPACT_PROMPT
    } else {
        BASE_COMPACT_PROMPT
    };
    let mut prompt = format!("{}{}", NO_TOOLS_PREAMBLE, base);

    if let Some(instructions) = custom_instructions {
        let trimmed = instructions.trim();
        if !trimmed.is_empty() {
            prompt.push_str(&format!("\n\nAdditional Instructions:\n{}", trimmed));
        }
    }

    prompt.push_str(NO_TOOLS_TRAILER);
    prompt
}

/// Scan a slice of messages for the most recent `<compact-summary>…</compact-summary>`
/// block and return its inner text. This is how a compaction detects that a
/// PRIOR summary already exists in the history (injected by an earlier
/// compaction), so it can fold it forward via the UPDATE prompt instead of
/// re-summarising from zero.
fn extract_previous_summary(messages: &[Message]) -> Option<String> {
    const OPEN: &str = "<compact-summary>";
    const CLOSE: &str = "</compact-summary>";
    // Search newest-first so the most recent summary wins.
    for msg in messages.iter().rev() {
        let text = msg.get_all_text();
        if let (Some(start), Some(end)) = (text.find(OPEN), text.find(CLOSE)) {
            if end > start {
                let inner = text[start + OPEN.len()..end].trim();
                if !inner.is_empty() {
                    return Some(inner.to_string());
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Files-touched manifest (mirrors extractFileOperations / formatFileOperations)
// ---------------------------------------------------------------------------

/// Set of files the agent read / wrote / edited across a batch of history.
///
/// Sorted (`BTreeSet`) so the emitted manifest is deterministic, and unioned
/// across successive compactions so the agent never forgets what it worked on.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct FileOps {
    read: BTreeSet<String>,
    written: BTreeSet<String>,
    edited: BTreeSet<String>,
}

impl FileOps {
    fn is_empty(&self) -> bool {
        self.read.is_empty() && self.written.is_empty() && self.edited.is_empty()
    }

    /// Merge another manifest into this one (used to carry a prior manifest
    /// forward across compactions).
    fn union(&mut self, other: &FileOps) {
        self.read.extend(other.read.iter().cloned());
        self.written.extend(other.written.iter().cloned());
        self.edited.extend(other.edited.iter().cloned());
    }

    /// Compute the final `(read_only, modified)` lists: a file that was written
    /// or edited is "modified" (and dropped from the read-only list even if it
    /// was also read). Mirrors pi's `computeFileLists`.
    fn computed_lists(&self) -> (Vec<String>, Vec<String>) {
        let mut modified: BTreeSet<String> = self.edited.clone();
        modified.extend(self.written.iter().cloned());
        let read_only: Vec<String> = self
            .read
            .iter()
            .filter(|f| !modified.contains(*f))
            .cloned()
            .collect();
        (read_only, modified.into_iter().collect())
    }
}

/// Cap on how many files to list per bucket in the manifest; the overflow is
/// summarised as "(+N more)" so the manifest stays bounded across compactions.
const MAX_MANIFEST_FILES: usize = 20;

/// Header line that introduces the files-touched manifest inside a summary.
const FILES_TOUCHED_HEADER: &str = "Files touched:";

/// Delimiter between file paths in a manifest line. A ` | ` separator keeps the
/// manifest re-parseable (paths effectively never contain it).
const MANIFEST_SEP: &str = " | ";

/// Extract file read/write/edit operations from the tool calls in `messages`.
///
/// Classifies by tool name (`Read` → read, `Write` → written, `Edit` /
/// `BatchEdit` / `NotebookEdit` / `ApplyPatch` → edited) and pulls the path from
/// the tool input (`file_path`, falling back to `path` / `notebook_path`, and
/// the per-edit `file_path`s inside a `BatchEdit`).
fn extract_file_operations(messages: &[Message]) -> FileOps {
    let mut ops = FileOps::default();
    for msg in messages {
        if let MessageContent::Blocks(blocks) = &msg.content {
            for block in blocks {
                if let ContentBlock::ToolUse { name, input, .. } = block {
                    collect_file_op(name, input, &mut ops);
                }
            }
        }
    }
    ops
}

/// Pull the file path(s) touched by a single tool call into `ops`.
fn collect_file_op(name: &str, input: &Value, ops: &mut FileOps) {
    use clawde_core::constants::{
        TOOL_NAME_APPLY_PATCH, TOOL_NAME_BATCH_EDIT, TOOL_NAME_FILE_EDIT, TOOL_NAME_FILE_READ,
        TOOL_NAME_FILE_WRITE, TOOL_NAME_NOTEBOOK_EDIT,
    };

    // BatchEdit carries an array of edits, each with its own file_path.
    if name == TOOL_NAME_BATCH_EDIT {
        if let Some(edits) = input.get("edits").and_then(|v| v.as_array()) {
            for edit in edits {
                if let Some(p) = edit.get("file_path").and_then(|v| v.as_str()) {
                    ops.edited.insert(p.to_string());
                }
            }
        }
        return;
    }

    let path = input
        .get("file_path")
        .and_then(|v| v.as_str())
        .or_else(|| input.get("path").and_then(|v| v.as_str()))
        .or_else(|| input.get("notebook_path").and_then(|v| v.as_str()));
    let path = match path {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => return,
    };

    match name {
        TOOL_NAME_FILE_READ => {
            ops.read.insert(path);
        }
        TOOL_NAME_FILE_WRITE => {
            ops.written.insert(path);
        }
        TOOL_NAME_FILE_EDIT | TOOL_NAME_NOTEBOOK_EDIT | TOOL_NAME_APPLY_PATCH => {
            ops.edited.insert(path);
        }
        _ => {}
    }
}

/// Render one bounded, capped manifest line from a sorted file list.
fn format_manifest_line(files: &[String]) -> String {
    if files.len() <= MAX_MANIFEST_FILES {
        files.join(MANIFEST_SEP)
    } else {
        let shown = files[..MAX_MANIFEST_FILES].join(MANIFEST_SEP);
        format!("{} (+{} more)", shown, files.len() - MAX_MANIFEST_FILES)
    }
}

/// Format a compact "Files touched" manifest to append to a summary, or an
/// empty string when no files were touched. Bounded via [`MAX_MANIFEST_FILES`].
fn format_files_touched(ops: &FileOps) -> String {
    let (read_only, modified) = ops.computed_lists();
    if read_only.is_empty() && modified.is_empty() {
        return String::new();
    }
    let mut out = format!("\n\n{}\n", FILES_TOUCHED_HEADER);
    if !modified.is_empty() {
        out.push_str(&format!("Modified: {}\n", format_manifest_line(&modified)));
    }
    if !read_only.is_empty() {
        out.push_str(&format!("Read: {}\n", format_manifest_line(&read_only)));
    }
    out.trim_end().to_string()
}

/// Split a manifest line's value back into paths, dropping any `(+N more)` tail.
fn split_manifest_line(rest: &str) -> impl Iterator<Item = String> + '_ {
    let core = match rest.rfind("(+") {
        Some(idx) => rest[..idx].trim_end(),
        None => rest.trim(),
    };
    core.split(MANIFEST_SEP)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Parse a previously-emitted "Files touched" manifest out of a summary so it
/// can be carried forward and unioned with the current batch. Only the capped
/// (visible) entries survive — that is what keeps the manifest bounded.
fn parse_files_touched(summary: &str) -> FileOps {
    let mut ops = FileOps::default();
    let mut in_section = false;
    for line in summary.lines() {
        let trimmed = line.trim();
        if trimmed == FILES_TOUCHED_HEADER {
            in_section = true;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Modified:") {
            ops.edited.extend(split_manifest_line(rest));
        } else if let Some(rest) = trimmed.strip_prefix("Read:") {
            ops.read.extend(split_manifest_line(rest));
        } else {
            // Any other line (blank or the start of a new section) ends it.
            in_section = false;
        }
    }
    ops
}

/// Drop a trailing "Files touched" manifest from a summary. Used to keep the
/// prior manifest out of the UPDATE prompt (it is re-appended deterministically
/// from the parsed + unioned `FileOps`, so echoing it would only risk drift).
fn strip_files_touched_section(summary: &str) -> String {
    match summary.find(FILES_TOUCHED_HEADER) {
        Some(idx) => summary[..idx].trim_end().to_string(),
        None => summary.to_string(),
    }
}

/// Format the raw compact summary by stripping `<analysis>` and cleaning up
/// `<summary>` XML tags.  Mirrors `formatCompactSummary` from TypeScript
/// prompt.ts.
pub fn format_compact_summary(raw: &str) -> String {
    // Strip <analysis>…</analysis> block (scratchpad, not useful in context)
    let without_analysis = {
        if let (Some(start), Some(end)) = (raw.find("<analysis>"), raw.find("</analysis>")) {
            let before = &raw[..start];
            let after = &raw[end + "</analysis>".len()..];
            format!("{}{}", before, after)
        } else {
            raw.to_string()
        }
    };

    // Extract and reformat <summary>…</summary>
    let formatted = if let (Some(start), Some(end)) = (
        without_analysis.find("<summary>"),
        without_analysis.find("</summary>"),
    ) {
        let before = &without_analysis[..start];
        let content = without_analysis[start + "<summary>".len()..end].trim();
        let after = &without_analysis[end + "</summary>".len()..];
        format!("{}Summary:\n{}{}", before, content, after)
    } else {
        without_analysis
    };

    // Collapse multiple blank lines
    let mut result = String::new();
    let mut blank_count = 0usize;
    for line in formatted.lines() {
        if line.trim().is_empty() {
            blank_count += 1;
            if blank_count <= 1 {
                result.push('\n');
            }
        } else {
            blank_count = 0;
            result.push_str(line);
            result.push('\n');
        }
    }

    result.trim().to_string()
}

// ---------------------------------------------------------------------------
// Threshold helpers
// ---------------------------------------------------------------------------

/// Return the effective context-window size in tokens for the given model.
/// These are approximate; the API enforces the real limits server-side.
///
/// This is a Claude-centric heuristic and only recognises Anthropic models —
/// every other provider collapses to the ~100k default. Prefer
/// [`resolve_context_window`], which consults the models.dev-backed registry
/// first and only falls back to this heuristic.
pub fn context_window_for_model(model: &str) -> u64 {
    if model.contains("opus-4")
        || model.contains("sonnet-4")
        || model.contains("haiku-4")
        || model.contains("claude-3-5")
        || model.contains("claude-3.5")
    {
        200_000
    } else {
        100_000
    }
}

/// Smallest registry context-window value we treat as real.
///
/// When models.dev omits a limit, `ModelRegistry` stores a `4096` placeholder
/// (see `model_registry.rs`). Compacting a live session at ~3.7k tokens would
/// be absurd, so any registry value below this threshold is treated as
/// "unknown" and we fall back to the model-name heuristic instead.
const MIN_PLAUSIBLE_REGISTRY_WINDOW: u64 = 8192;

/// Look up a plausible context-window value in the registry for a given
/// `(provider, model_id)` pair. Returns `None` when there is no entry or the
/// stored window is an implausible placeholder.
fn registry_context_window(
    registry: &clawde_api::ModelRegistry,
    provider: &str,
    model_id: &str,
) -> Option<u64> {
    let window = registry.get(provider, model_id)?.info.context_window as u64;
    (window >= MIN_PLAUSIBLE_REGISTRY_WINDOW).then_some(window)
}

/// Resolve the effective context window for the active provider + model.
///
/// The models.dev-backed [`clawde_api::ModelRegistry`] is the source of truth:
/// it carries real per-model context windows for *every* provider (Gemini/GPT
/// 1M windows, 32k local models, …), so we prefer it. We fall back to the
/// Claude-only [`context_window_for_model`] heuristic only when the registry is
/// absent, has no matching entry, or only holds a placeholder value.
///
/// `model` may be either a bare model id (`"gemini-3-pro"`) or a canonical
/// `"provider/model"` string; both forms are handled.
pub fn resolve_context_window(
    registry: Option<&clawde_api::ModelRegistry>,
    provider: &str,
    model: &str,
) -> u64 {
    if let Some(registry) = registry {
        // The registry is keyed by bare model id, so strip a matching
        // `"<provider>/"` prefix if the caller passed a canonical string.
        let stripped = model
            .strip_prefix(&format!("{}/", provider))
            .unwrap_or(model);
        if let Some(window) = registry_context_window(registry, provider, stripped) {
            return window;
        }
        // Fall back to interpreting the model string itself as
        // `"provider/model"` (e.g. when no explicit provider was supplied).
        if let Some((embedded_provider, embedded_model)) = model.split_once('/') {
            if let Some(window) =
                registry_context_window(registry, embedded_provider, embedded_model)
            {
                return window;
            }
        }
    }
    context_window_for_model(model)
}

/// Resolve the effective context window using explicit Ollama options.
///
/// Ollama clamps the server window to `options.num_ctx`; when Clawde sends
/// `num_ctx`, that value is the real limit the model sees and must outrank
/// the models.dev registry (which cannot know the user's local override).
pub fn resolve_context_window_with_options(
    registry: Option<&clawde_api::ModelRegistry>,
    provider: &str,
    model: &str,
    ollama_options: Option<&std::collections::HashMap<String, serde_json::Value>>,
) -> u64 {
    if provider == "ollama" {
        if let Some(window) = ollama_options.and_then(clawde_core::config::ollama_num_ctx_value) {
            return window;
        }
    }
    resolve_context_window(registry, provider, model)
}

/// Config-aware context window resolution: for the Ollama provider, an
/// explicit `provider_configs["ollama"].options.num_ctx` wins, then the
/// model's server-reported default `num_ctx` from `/api/show` (cached after a
/// probe), then the registry/fallback. The server default matters: a model
/// can advertise a 262144 architecture ceiling while Ollama actually runs it
/// at `num_ctx 32768`, and sizing context against the ceiling lets Ollama
/// silently truncate prompts.
pub fn resolve_context_window_for_config(
    registry: Option<&clawde_api::ModelRegistry>,
    config: &clawde_core::config::Config,
    provider: &str,
    model: &str,
) -> u64 {
    let ollama_options = (provider == "ollama")
        .then(|| {
            config
                .provider_configs
                .get("ollama")
                .map(|provider| &provider.options)
        })
        .flatten();
    if provider == "ollama"
        && ollama_options
            .and_then(clawde_core::config::ollama_num_ctx_value)
            .is_none()
    {
        if let Some(window) = clawde_core::config::cached_ollama_num_ctx_for(config, model) {
            return window;
        }
    }
    resolve_context_window_with_options(registry, provider, model, ollama_options)
}

/// Best-effort estimate of the CURRENT context size in tokens.
///
/// Prefers the REAL context-token count the provider reported for the last
/// assistant turn (`last_real_usage`, typically `UsageInfo::total_input()` =
/// input + cache-read + cache-creation), because that is what the model
/// actually saw. The chars/4 heuristic can be off by a wide margin, and with
/// prompt caching the bare `input_tokens` field massively *undercounts* — the
/// bulk of the context is billed as cache reads. We fall back to the chars/4
/// estimate (`estimate_tokens_for_messages`) only before the first response,
/// or when the provider reported no usage (`None` / `0`).
///
/// Mirrors pi's `estimateContextTokens`, which likewise prefers the last
/// assistant usage and only estimates when it is absent.
pub fn estimate_context_tokens(messages: &[Message], last_real_usage: Option<u64>) -> u64 {
    match last_real_usage {
        Some(tokens) if tokens > 0 => tokens,
        _ => estimate_tokens_for_messages(messages) as u64,
    }
}

/// Determine token-warning state given current input token count and model.
///
/// Convenience wrapper that derives the window from the model-name heuristic.
/// Prefer [`calculate_token_warning_state_for_window`] with a window resolved
/// via [`resolve_context_window`] so non-Claude providers size correctly.
pub fn calculate_token_warning_state(input_tokens: u64, model: &str) -> TokenWarningState {
    calculate_token_warning_state_for_window(input_tokens, context_window_for_model(model))
}

/// Determine token-warning state against an explicit context window.
///
/// Thresholds (mirrors TypeScript autoCompact.ts):
///   ≥ 95 % → Critical (red warning)
///   ≥ 80 % → Warning  (yellow warning)
///   <  80 % → Ok
pub fn calculate_token_warning_state_for_window(
    input_tokens: u64,
    window: u64,
) -> TokenWarningState {
    let pct = input_tokens as f64 / window as f64;

    if pct >= CRITICAL_PCT {
        TokenWarningState::Critical
    } else if pct >= WARNING_PCT
        || window.saturating_sub(input_tokens) <= WARNING_THRESHOLD_BUFFER_TOKENS
    {
        TokenWarningState::Warning
    } else {
        TokenWarningState::Ok
    }
}

/// Return `true` when auto-compaction should fire.
///
/// Convenience wrapper that derives the window from the model-name heuristic.
/// Prefer [`should_auto_compact_for_window`] with a resolved window.
pub fn should_auto_compact(input_tokens: u64, model: &str, state: &AutoCompactState) -> bool {
    should_auto_compact_for_window(
        input_tokens,
        context_window_for_model(model),
        state,
        AUTOCOMPACT_TRIGGER_FRACTION,
    )
}

/// Return `true` when auto-compaction should fire, against an explicit window
/// and a trigger fraction. `trigger_fraction` is the fraction of the context
/// window at which compaction fires — the user-facing `compact_threshold`
/// setting (0.0–1.0, unset → the research-backed default).
pub fn should_auto_compact_for_window(
    input_tokens: u64,
    window: u64,
    state: &AutoCompactState,
    trigger_fraction: f64,
) -> bool {
    if state.disabled {
        return false;
    }
    let threshold = (window as f64 * trigger_fraction) as u64;
    input_tokens >= threshold
}

// ---------------------------------------------------------------------------
// Core compaction logic
// ---------------------------------------------------------------------------

/// Summarise `messages[..split_at]` using the Anthropic API using the
/// carefully crafted compaction prompt from TypeScript prompt.ts.
/// Returns a new conversation: [summary user msg] + messages[split_at..].
async fn summarise_head(
    provider: &dyn LlmProvider,
    messages: &[Message],
    split_at: usize,
    model: &str,
    max_summary_tokens: u32,
    effort: Option<EffortLevel>,
    cancel: &CancellationToken,
) -> Result<Vec<Message>, ClaudeError> {
    if split_at == 0 {
        return Ok(messages.to_vec());
    }
    if cancel.is_cancelled() {
        return Err(ClaudeError::Cancelled);
    }

    let head = &messages[..split_at];

    // Iterative UPDATE mode: if a prior <compact-summary> already lives in the
    // head, fold it forward instead of re-summarising from scratch. Keep the
    // full previous summary (used later for the files-touched manifest) and a
    // manifest-stripped copy for the prompt so the model doesn't echo it.
    let previous_summary = extract_previous_summary(head);

    // Build a transcript string for the summarisation prompt.
    let mut transcript = String::new();
    let original_count = head.len();
    let original_token_estimate = estimate_tokens_for_messages(head);

    for msg in head {
        let role_label = match msg.role {
            Role::User => "Human",
            Role::Assistant => "Assistant",
        };
        let text = msg.get_all_text();
        // Skip the prior compact summary itself — it is fed separately in a
        // <previous-summary> block, so rendering it here would duplicate it.
        if !text.is_empty() && !text.contains("<compact-summary>") {
            transcript.push_str(&format!("{}: {}\n\n", role_label, text));
        }
        // Also render tool use/result blocks
        if let MessageContent::Blocks(blocks) = &msg.content {
            for block in blocks {
                match block {
                    ContentBlock::ToolUse {
                        name, input, id, ..
                    } => {
                        transcript.push_str(&format!(
                            "[Tool Call: {} (id={})]\nInput: {}\n\n",
                            name, id, input
                        ));
                    }
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        let result_text = match content {
                            clawde_core::types::ToolResultContent::Text(t) => {
                                t.as_str().to_string()
                            }
                            clawde_core::types::ToolResultContent::Blocks(_) => {
                                "[complex content]".to_string()
                            }
                        };
                        let error_flag = if is_error.unwrap_or(false) {
                            " [ERROR]"
                        } else {
                            ""
                        };
                        transcript.push_str(&format!(
                            "[Tool Result (id={}){}]\n{}\n\n",
                            tool_use_id, error_flag, result_text
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    // Feed the prior summary WITHOUT its files-touched manifest: the manifest is
    // re-appended deterministically below (parsed + unioned), so echoing it in
    // the prompt would only risk the model drifting the file list.
    let previous_summary_for_prompt = previous_summary.as_deref().map(strip_files_touched_section);

    // Select the UPDATE prompt variant when a prior summary is present.
    let compact_prompt = get_compact_prompt(None, previous_summary_for_prompt.as_deref());

    let user_content = if let Some(prev) = previous_summary_for_prompt.as_deref() {
        format!(
            "{}\n\n<previous-summary>\n{}\n</previous-summary>\n\n<conversation_to_summarize original_messages=\"{}\" estimated_tokens=\"{}\">\n{}\n</conversation_to_summarize>",
            compact_prompt, prev, original_count, original_token_estimate, transcript
        )
    } else {
        format!(
            "{}\n\n<conversation_to_summarize original_messages=\"{}\" estimated_tokens=\"{}\">\n{}\n</conversation_to_summarize>",
            compact_prompt, original_count, original_token_estimate, transcript
        )
    };

    let request = ProviderRequest {
        model: model.to_string(),
        messages: vec![Message::user(user_content)],
        system_prompt: Some(SystemPrompt::Text(
            "You are a helpful assistant that creates concise yet thorough conversation summaries. \
             Preserve all technical details, file names, code snippets, and decisions that would \
             be important for continuing the work. Follow the structured format exactly."
                .to_string(),
        )),
        tools: vec![],
        max_tokens: max_summary_tokens,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: vec![],
        thinking: None,
        effort_level: effort,
        provider_options: Default::default(),
        strict_route: false, routing_hints: Default::default(),
    };

    let response = tokio::select! {
        response = provider.create_message(request) => {
            response.map_err(|e| ClaudeError::Api(e.to_string()))?
        }
        _ = cancel.cancelled() => return Err(ClaudeError::Cancelled),
    };

    let raw_summary = compact_text_from_blocks(&response.content);

    if raw_summary.is_empty() {
        return Err(ClaudeError::Other("Compact summary was empty".to_string()));
    }

    let formatted_summary = format_compact_summary(&raw_summary);

    // Files-touched manifest: files this batch read/wrote/edited, unioned with
    // any manifest carried in the prior summary so the agent doesn't forget what
    // it worked on across successive compactions. Appended deterministically
    // (bounded via MAX_MANIFEST_FILES) rather than trusting the model.
    let mut file_ops = extract_file_operations(head);
    if let Some(prev) = &previous_summary {
        file_ops.union(&parse_files_touched(prev));
    }
    let formatted_summary = if file_ops.is_empty() {
        formatted_summary
    } else {
        format!("{}{}", formatted_summary, format_files_touched(&file_ops))
    };

    // Build the new conversation:
    //   [user: compact summary preamble] [recent tail messages]
    //
    // The summary is wrapped in <compact-summary> tags so the NEXT compaction can
    // detect it (via extract_previous_summary) and fold it forward in UPDATE mode.
    let compact_notice = Message::user(format!(
        "This session is being continued from a previous conversation that ran out of context. \
         The summary below covers the earlier portion of the conversation (originally {} messages, \
         ~{} tokens).\n\n<compact-summary>\n{}\n</compact-summary>",
        original_count, original_token_estimate, formatted_summary
    ));

    let mut new_messages = vec![compact_notice];
    new_messages.extend_from_slice(&messages[split_at..]);

    Ok(new_messages)
}

/// Does this message carry any `tool_result` blocks?
///
/// A `tool_result` always answers the `tool_use` in the message *immediately
/// before* it, so a compaction cut must never land on such a message: doing so
/// would orphan the result from its call in the kept tail (and, symmetrically,
/// leave a dangling `tool_use` at the end of the summarised head).
fn message_has_tool_result(msg: &Message) -> bool {
    match &msg.content {
        MessageContent::Blocks(blocks) => blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. })),
        _ => false,
    }
}

/// Snap a raw keep-index back to a pairing-safe round boundary.
///
/// A cut at index `k` keeps `messages[k..]` verbatim. It is pairing-safe iff
/// `messages[k]` carries no `tool_result` blocks (see [`message_has_tool_result`]).
/// We walk *backwards* (keeping MORE — never less — than the raw budget asked
/// for) until we land on a safe boundary. This preserves the round-aligned,
/// tool_use↔tool_result-paired history compaction must emit, independent of the
/// separate `sanitize_history` repair pass.
fn snap_to_pairing_boundary(messages: &[Message], idx: usize) -> usize {
    let len = messages.len();
    // Keep-nothing (idx == len): the tail is empty, so there is no boundary
    // message that could be orphaned — leave it as-is.
    let mut idx = idx.min(len);
    while idx > 0 && idx < len && message_has_tool_result(&messages[idx]) {
        idx -= 1;
    }
    idx
}

/// Decide how much of the recent tail to preserve verbatim, driven by a TOKEN
/// budget rather than a fixed message count.
///
/// Returns the split index: everything before it is summarised, everything at or
/// after it is kept verbatim. Larger `keep_recent_tokens` keeps more messages;
/// smaller keeps fewer. The index is snapped to a tool_use↔tool_result-safe
/// boundary so pairing is never broken.
fn compute_keep_split_index(messages: &[Message], keep_recent_tokens: u64) -> usize {
    if messages.is_empty() {
        return 0;
    }
    let raw = calculate_messages_to_keep_index(messages, keep_recent_tokens);
    snap_to_pairing_boundary(messages, raw)
}

/// Compact `messages` in-place, replacing the head with a summary.
/// Returns the new messages vector on success.
pub async fn compact_conversation(
    provider: &dyn LlmProvider,
    messages: &[Message],
    model: &str,
    effort: Option<EffortLevel>,
    cancel: &CancellationToken,
) -> Result<Vec<Message>, ClaudeError> {
    if cancel.is_cancelled() {
        return Err(ClaudeError::Cancelled);
    }

    let total = messages.len();

    // Token-budget keep: summarise everything older than the most recent
    // ~KEEP_RECENT_TOKENS worth of messages, cut on a pairing-safe boundary.
    let split_at = compute_keep_split_index(messages, KEEP_RECENT_TOKENS);

    if split_at == 0 {
        debug!(
            total,
            keep_recent_tokens = KEEP_RECENT_TOKENS,
            "Whole conversation fits the keep-recent budget – keeping everything"
        );
        return Ok(messages.to_vec());
    }

    info!(
        total,
        split_at,
        keep_recent_tokens = KEEP_RECENT_TOKENS,
        "Compacting conversation (token-budget keep)"
    );

    // Use a generous token budget for the summary (20k mirrors TypeScript MAX_OUTPUT_TOKENS_FOR_SUMMARY)
    summarise_head(provider, messages, split_at, model, 20_000, effort, cancel).await
}

/// Compact conversation with memory extraction before compaction.
/// This ensures important facts are preserved before the context is summarized.
/// Compact on resume using Aider's recursive summarization approach.
/// This is used when resuming a stale session to reduce token usage.
#[allow(dead_code)]
pub async fn compact_on_resume(
    provider: &dyn LlmProvider,
    messages: &[Message],
    model: &str,
    max_tokens: u64,
    effort: Option<EffortLevel>,
    cancel: &CancellationToken,
) -> Result<Vec<Message>, ClaudeError> {
    // Check if compaction is needed
    let total_tokens = estimate_context_tokens(messages, None);
    if total_tokens <= max_tokens {
        debug!(total_tokens, max_tokens, "No compaction needed on resume");
        return Ok(messages.to_vec());
    }

    // Use Aider's approach: split at half max tokens, keep tail
    let half_max = max_tokens / 2;
    let split_at = compute_keep_split_index(messages, half_max);

    if split_at == 0 {
        debug!("Whole conversation fits the keep-recent budget – keeping everything");
        return Ok(messages.to_vec());
    }

    info!(
        total_tokens,
        max_tokens, split_at, "Compacting on resume (Aider recursive approach)"
    );

    // Summarize head, keep tail
    summarise_head(provider, messages, split_at, model, 20_000, effort, cancel).await
}

/// Auto-compact `messages` if needed.  Updates `state` in place.
/// Returns `Some(new_messages)` if compaction ran, `None` otherwise.
///
/// `context_window` is the effective window for the active provider+model
/// (resolve it via [`resolve_context_window`]); `model` is still used for the
/// summarisation API call.
pub async fn auto_compact_if_needed(
    provider: &dyn LlmProvider,
    messages: &[Message],
    input_tokens: u64,
    model: &str,
    context_window: u64,
    state: &mut AutoCompactState,
    trigger_fraction: f64,
    effort: Option<EffortLevel>,
    cancel: &CancellationToken,
) -> Option<Vec<Message>> {
    if cancel.is_cancelled()
        || !should_auto_compact_for_window(input_tokens, context_window, state, trigger_fraction)
    {
        return None;
    }

    let turns_before_attempt = state.turns_since_last_compact;

    // Debounce: don't compact too frequently even when the token count says we
    // should.  When context hovers near the threshold, compacting every turn
    // wastes API calls and churns the transcript.  Both a minimum turn gap and
    // a minimum wall-clock time must elapse since the last successful compaction.
    //
    // The gate only fires after the FIRST compaction has occurred — before that
    // there is nothing to throttle (first compaction fires immediately at threshold).
    state.turns_since_last_compact += 1;
    if let Some(last) = state.last_compact_at {
        if state.turns_since_last_compact < MIN_COMPACT_TURN_GAP {
            debug!(
                turns_since = state.turns_since_last_compact,
                min_gap = MIN_COMPACT_TURN_GAP,
                "Auto-compact debounced (turn-gap)"
            );
            return None;
        }
        let elapsed = last.elapsed().as_secs();
        if elapsed < MIN_COMPACT_TIME_GAP_SECS {
            debug!(
                elapsed_secs = elapsed,
                min_gap_secs = MIN_COMPACT_TIME_GAP_SECS,
                "Auto-compact debounced (time-gap)"
            );
            return None;
        }
    }

    info!(
        input_tokens,
        model,
        compaction_count = state.compaction_count,
        "Auto-compact triggered"
    );

    match compact_conversation(provider, messages, model, effort, cancel).await {
        Ok(new_msgs) => {
            state.on_success();
            info!(
                original_count = messages.len(),
                new_count = new_msgs.len(),
                "Auto-compact complete"
            );
            Some(new_msgs)
        }
        Err(ClaudeError::Cancelled) => {
            // Cancellation is user control flow, not a failed attempt. Restore
            // the debounce counter so the state is unchanged by an aborted run.
            state.turns_since_last_compact = turns_before_attempt;
            warn!("Auto-compact was cancelled; conversation preserved");
            None
        }
        Err(e) => {
            warn!(error = %e, "Auto-compact failed");
            state.on_failure();
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Reactive Compact (T1-1) — fires on usage data, not after turn end
// ---------------------------------------------------------------------------
//
// The TypeScript source uses a `ReactiveCompact` class with GrowthBook
// feature flags and a subscription to the streaming API's token-usage
// events.  In the Rust port we model the same behaviour with plain async
// functions and an env-var feature gate (`CLAUDE_REACTIVE_COMPACT=1`).
//
// Phase overview (mirrors reactiveCompact.ts):
//   1. Check usage with `should_compact` / `should_context_collapse`.
//   2. Strip image blocks from the conversation before compacting
//      (reduces the size of the prompt sent to the summariser).
//   3. Call `summarise_head` to generate a compact summary.
//   4. Re-inject recently-modified files (up to 5) as context.
//      (In the Rust port this phase is a no-op stub — the TUI layer owns
//      file-tracking; this file intentionally avoids the filesystem.)

/// Trigger classification for reactive compact.
#[derive(Debug, Clone)]
pub enum CompactTrigger {
    /// Normal 90 %-threshold compact.
    TokenThreshold {
        tokens_used: u64,
        context_limit: u64,
    },
    /// Caller requested an unconditional compact.
    Forced,
}

/// Result returned by `reactive_compact` and `context_collapse`.
#[derive(Debug, Clone)]
pub struct CompactResult {
    /// The new (reduced) message list.
    pub messages: Vec<clawde_core::types::Message>,
    /// Formatted summary text injected at the head of `messages`.
    pub summary: String,
    /// Rough estimate of how many tokens were freed.
    pub tokens_freed: u64,
}

/// Return `true` when reactive compact should fire (≥ trigger fraction of the
/// context window).
///
/// Threshold is intentionally identical to the proactive path's trigger so
/// that exactly one of the two paths (proactive auto-compact vs reactive
/// compact) fires, chosen by the `CLAUDE_REACTIVE_COMPACT` gate.
pub fn should_compact(tokens_used: u64, context_limit: u64, trigger_fraction: f64) -> bool {
    if context_limit == 0 {
        return false;
    }
    let threshold = (context_limit as f64 * trigger_fraction) as u64;
    tokens_used >= threshold
}

/// Return `true` when the emergency context-collapse should fire (≥ 97 %).
///
/// Context-collapse is a last-resort measure: it produces an ultra-short
/// summary and keeps only the most recent user turn so that the next API call
/// can succeed even when the conversation is severely over-limit.
pub fn should_context_collapse(tokens_used: u64, context_limit: u64) -> bool {
    if context_limit == 0 {
        return false;
    }
    let threshold = (context_limit as f64 * CONTEXT_COLLAPSE_THRESHOLD) as u64;
    tokens_used >= threshold
}

/// Snip the middle of the conversation, keeping:
///   - the first message (usually the system/context bootstrap), and
///   - the `keep_n_newest` most-recent messages.
///
/// Returns `(new_messages, rough_tokens_freed)`.
///
/// Mirrors `snipCompact` from TypeScript (no API call required — purely local).
pub fn snip_compact(
    messages: Vec<clawde_core::types::Message>,
    keep_n_newest: usize,
) -> (Vec<clawde_core::types::Message>, u64) {
    let total = messages.len();
    if total <= keep_n_newest + 1 {
        // Nothing to snip.
        return (messages, 0);
    }

    // Keep: messages[0] (first/system message) + messages[total-keep_n_newest..]
    let snip_start = 1usize;
    let snip_end = total.saturating_sub(keep_n_newest);

    if snip_start >= snip_end {
        return (messages, 0);
    }

    // Estimate how many tokens the snipped range held.
    let snipped_tokens = estimate_tokens_for_messages(&messages[snip_start..snip_end]) as u64;

    let mut result = Vec::with_capacity(1 + keep_n_newest);
    result.push(messages[0].clone());
    result.extend_from_slice(&messages[snip_end..]);

    (result, snipped_tokens)
}

/// Compute the index into `messages` such that the tail starting at that
/// index fits within `token_budget` tokens.
///
/// Returns the cut index (0 = keep everything, messages.len() = keep nothing).
/// Iterates from the newest message backwards, accumulating token estimates
/// until the budget is exhausted.
pub fn calculate_messages_to_keep_index(
    messages: &[clawde_core::types::Message],
    token_budget: u64,
) -> usize {
    if messages.is_empty() {
        return 0;
    }

    let mut accumulated: u64 = 0;
    let mut keep_from = messages.len(); // default: keep nothing (index past end)

    for (i, msg) in messages.iter().enumerate().rev() {
        let est = estimate_tokens_for_messages(std::slice::from_ref(msg)) as u64;
        if accumulated + est > token_budget {
            // This message would push us over budget — stop here.
            keep_from = i + 1;
            break;
        }
        accumulated += est;
        keep_from = i;
    }

    keep_from
}

/// How many of the newest messages keep their image blocks through compaction.
///
/// Follow-up work on an attachment ("now click the button in that screenshot")
/// is almost always the next turn or two. Stripping every image made those
/// turns impossible after a compact, and a user cannot re-attach an image the
/// model already saw because it no longer exists for them either. Older images
/// are still stripped — they dominate the token budget and a text summary does
/// not need them.
const KEEP_RECENT_IMAGES: usize = 2;

/// Remove image blocks from all but the newest messages before compacting.
///
/// Image tokens are expensive and carry no information that a text summary
/// needs, so everything older than [`KEEP_RECENT_IMAGES`] messages is stripped
/// (a message that held only images collapses to a placeholder so the
/// conversation stays parseable). The newest messages keep theirs: the model
/// must still be able to answer a question about the screenshot just attached.
fn strip_images(messages: Vec<clawde_core::types::Message>) -> Vec<clawde_core::types::Message> {
    use clawde_core::types::{ContentBlock, MessageContent};

    let keep_from = messages.len().saturating_sub(KEEP_RECENT_IMAGES);
    messages
        .into_iter()
        .enumerate()
        .map(|(idx, mut msg)| {
            if idx >= keep_from {
                return msg;
            }
            if let MessageContent::Blocks(ref mut blocks) = msg.content {
                blocks.retain(|b| !matches!(b, ContentBlock::Image { .. }));
                // If stripping left only an empty block list, collapse to a
                // placeholder text so the conversation remains parseable.
                if blocks.is_empty() {
                    msg.content =
                        MessageContent::Text("[image removed for compaction]".to_string());
                }
            }
            msg
        })
        .collect()
}

/// Run reactive compact: summarise the oldest messages and return a trimmed
/// conversation.
///
/// Feature gate: only call this when
/// `clawde_core::feature_gates::is_feature_enabled("reactive_compact")` is true.
///
/// The `cancel` token is checked before and during the API call so the user
/// can abort a long-running compact.
pub async fn reactive_compact(
    messages: Vec<clawde_core::types::Message>,
    provider: &dyn LlmProvider,
    config: &crate::QueryConfig,
    cancel: tokio_util::sync::CancellationToken,
    recently_modified: &[std::path::PathBuf],
) -> Result<CompactResult, clawde_core::error::ClaudeError> {
    if cancel.is_cancelled() {
        return Err(clawde_core::error::ClaudeError::Cancelled);
    }

    let total = messages.len();
    if total == 0 {
        return Ok(CompactResult {
            messages: vec![],
            summary: String::new(),
            tokens_freed: 0,
        });
    }

    // Phase 2: strip images before the compact API call.
    let stripped = strip_images(messages.clone());

    // Phase 1 + 3: summarise the head (everything older than the ~KEEP_RECENT_TOKENS
    // recent tail, cut on a pairing-safe boundary), then replace the old head with
    // the summary message.
    let split_at = compute_keep_split_index(&stripped, KEEP_RECENT_TOKENS);
    if split_at == 0 {
        // Too few messages; nothing to summarise.
        return Ok(CompactResult {
            messages,
            summary: String::new(),
            tokens_freed: 0,
        });
    }

    let original_token_estimate = estimate_tokens_for_messages(&stripped[..split_at]) as u64;

    let mut new_messages = summarise_head(
        provider,
        &stripped,
        split_at,
        &config.model,
        20_000,
        config.effort_level,
        &cancel,
    )
    .await?;

    // The summary lives as the first message in new_messages.
    let summary_text = new_messages
        .first()
        .map(|m| m.get_all_text())
        .unwrap_or_default();

    // Phase 4: re-inject recently modified file context (up to 5 files, skip >50KB).
    const MAX_FILES: usize = 5;
    const MAX_FILE_BYTES: u64 = 50 * 1024;
    let mut injected = 0;
    for path in recently_modified.iter().take(MAX_FILES * 3) {
        if injected >= MAX_FILES {
            break;
        }
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let file_name = path.display().to_string();
        let text = format!("<file path=\"{}\">\n{}\n</file>", file_name, content);
        new_messages.push(clawde_core::types::Message::user(text));
        injected += 1;
    }

    let tokens_after = estimate_tokens_for_messages(&new_messages) as u64;
    let tokens_freed = original_token_estimate.saturating_sub(tokens_after);

    Ok(CompactResult {
        messages: new_messages,
        summary: summary_text,
        tokens_freed,
    })
}

/// Emergency context collapse: produce an ultra-short summary that distils
/// the entire conversation into the minimum needed to continue, then keep
/// only the most recent user turn.
///
/// Use only when `should_context_collapse()` returns `true` — i.e. the
/// context is at ≥ 97 % capacity and a regular reactive compact is unlikely
/// to free enough space.
pub async fn context_collapse(
    messages: Vec<clawde_core::types::Message>,
    provider: &dyn LlmProvider,
    config: &crate::QueryConfig,
    cancel: &CancellationToken,
) -> Result<CompactResult, clawde_core::error::ClaudeError> {
    if cancel.is_cancelled() {
        return Err(clawde_core::error::ClaudeError::Cancelled);
    }

    let total = messages.len();
    if total == 0 {
        return Ok(CompactResult {
            messages: vec![],
            summary: String::new(),
            tokens_freed: 0,
        });
    }

    let original_tokens = estimate_tokens_for_messages(&messages) as u64;

    // Build a concise transcript for the collapse prompt.
    let mut transcript = String::new();
    for msg in &messages {
        let role = match msg.role {
            clawde_core::types::Role::User => "Human",
            clawde_core::types::Role::Assistant => "Assistant",
        };
        let text = msg.get_all_text();
        if !text.is_empty() {
            transcript.push_str(&format!("{}: {}\n\n", role, text));
        }
    }

    let collapse_prompt = format!(
        "EMERGENCY CONTEXT COLLAPSE — the conversation is at critical capacity.\n\
         Produce an ULTRA-SHORT (max 500 words) emergency summary that captures:\n\
         1. The user's most recent explicit request.\n\
         2. The single most important decision made so far.\n\
         3. Any file names or code snippets that are ESSENTIAL to continue.\n\
         4. What was being worked on immediately before this collapse.\n\
         Respond with plain text only — no XML tags, no tool calls.\n\n\
         <conversation>\n{}\n</conversation>",
        transcript
    );

    let request = ProviderRequest {
        model: config.model.clone(),
        messages: vec![Message::user(collapse_prompt)],
        system_prompt: Some(SystemPrompt::Text(
            "You are a conversation summariser. Produce an emergency ultra-short \
             summary as instructed. Plain text only."
                .to_string(),
        )),
        tools: vec![],
        max_tokens: 1_000,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: vec![],
        thinking: None,
        effort_level: config.effort_level,
        provider_options: Default::default(),
        strict_route: false,
        routing_hints: Default::default(),
    };

    let response = tokio::select! {
        response = provider.create_message(request) => {
            response.map_err(|e| clawde_core::error::ClaudeError::Api(e.to_string()))?
        }
        _ = cancel.cancelled() => {
            return Err(clawde_core::error::ClaudeError::Cancelled);
        }
    };

    let summary_text = compact_text_from_blocks(&response.content);

    if summary_text.is_empty() {
        return Err(clawde_core::error::ClaudeError::Other(
            "Context-collapse summary was empty".to_string(),
        ));
    }

    // Keep only: the synthetic summary + the most recent user turn.
    let collapse_notice = clawde_core::types::Message::user(format!(
        "[EMERGENCY CONTEXT COLLAPSE — conversation condensed to stay within limits]\n\n{}",
        summary_text
    ));

    // Find the last user message in the original list.
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m.role == clawde_core::types::Role::User)
        .cloned();

    let mut new_messages = vec![collapse_notice];
    if let Some(last) = last_user {
        new_messages.push(last);
    }

    let tokens_after = estimate_tokens_for_messages(&new_messages) as u64;
    let tokens_freed = original_tokens.saturating_sub(tokens_after);

    Ok(CompactResult {
        messages: new_messages,
        summary: summary_text,
        tokens_freed,
    })
}

// Threshold constant for context-collapse.
/// Context collapse (emergency) fires at 97 % of the context window.
const CONTEXT_COLLAPSE_THRESHOLD: f64 = 0.97;

// ---------------------------------------------------------------------------
// T4-5: Collapse read/search results (mirrors src/utils/collapseReadSearch.ts)
// ---------------------------------------------------------------------------

/// Replace repeated reads of the same file with a single summary.
///
/// When the same file is read more than once in the conversation, replaces
/// all but the last read with `[Content shown N time(s); showing last occurrence only]`.
pub fn collapse_read_tool_results(messages: &mut [clawde_core::types::Message]) {
    use clawde_core::types::{ContentBlock, MessageContent, ToolResultContent};
    use std::collections::HashMap;

    // Helper: extract a fingerprint string from ToolResultContent.
    fn fingerprint(content: &ToolResultContent) -> Option<String> {
        match content {
            ToolResultContent::Text(t) => Some(t.chars().take(120).collect()),
            ToolResultContent::Blocks(_) => None,
        }
    }

    // First pass: find all file-read tool results and count by fingerprint.
    let mut read_counts: HashMap<String, usize> = HashMap::new();
    for msg in messages.iter() {
        if let MessageContent::Blocks(blocks) = &msg.content {
            for block in blocks {
                if let ContentBlock::ToolResult { content, .. } = block {
                    if let Some(key) = fingerprint(content) {
                        *read_counts.entry(key).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    // Second pass: replace intermediate (non-last) occurrences.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for msg in messages.iter_mut() {
        if let MessageContent::Blocks(ref mut blocks) = msg.content {
            for block in blocks.iter_mut() {
                if let ContentBlock::ToolResult { content, .. } = block {
                    if let Some(key) = fingerprint(content) {
                        let count = read_counts.get(&key).copied().unwrap_or(1);
                        if count > 1 {
                            let seen_count = seen.entry(key).or_insert(0);
                            *seen_count += 1;
                            if *seen_count < count {
                                // Replace intermediate occurrences.
                                *content = ToolResultContent::Text(format!(
                                    "[Content shown {} time(s); showing last occurrence only]",
                                    count
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Deduplicate grep/glob search results that appear multiple times.
///
/// If the same search was run more than once (same query), keep only the
/// most recent result; replace earlier results with a truncation notice.
pub fn collapse_search_results(messages: &mut [clawde_core::types::Message]) {
    use clawde_core::types::{ContentBlock, MessageContent, ToolResultContent};
    use std::collections::HashSet;

    fn fingerprint(content: &ToolResultContent) -> Option<String> {
        match content {
            ToolResultContent::Text(t) => Some(t.chars().take(200).collect()),
            ToolResultContent::Blocks(_) => None,
        }
    }

    let mut seen_results: HashSet<String> = HashSet::new();

    // Iterate in reverse to keep the latest occurrence; replace earlier ones.
    for msg in messages.iter_mut().rev() {
        if let MessageContent::Blocks(ref mut blocks) = msg.content {
            for block in blocks.iter_mut() {
                if let ContentBlock::ToolResult { content, .. } = block {
                    if let Some(fp) = fingerprint(content) {
                        if !seen_results.insert(fp) {
                            *content = ToolResultContent::Text(
                                "[Duplicate search result; content shown in a later turn]"
                                    .to_string(),
                            );
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// T6: Model-free head/tail tool-result pruner
//
// Inspired by deepseek-harness's ToolResultPruner.  Before resorting to an
// expensive LLM-based summarisation call, deterministically truncate oversized
// tool results using head/tail slicing.  This is instant (no API call) and can
// often bring the context below the compaction threshold on its own.
//
// Strategy:
//   - Measure each ToolResult content in Unicode code points.
//   - If it exceeds `max_chars`, keep the first `head_chars` and last
//     `tail_chars`, replacing the middle with a `[pruned N chars]` marker.
//   - Only prune Text content; Blocks content (images, etc.) is left intact.
// ---------------------------------------------------------------------------

/// Default threshold above which a single tool result is pruned (20K chars).
const PRUNE_THRESHOLD_CHARS: usize = 20_000;

/// How many characters to keep from the head and tail when pruning.
const PRUNE_HEAD_CHARS: usize = 8_000;
const PRUNE_TAIL_CHARS: usize = 8_000;

/// Pruner configuration.
#[derive(Debug, Clone)]
pub struct ToolResultPrunerConfig {
    /// Prune tool results whose text content exceeds this many characters.
    pub max_chars: usize,
    /// Characters to retain from the beginning.
    pub head_chars: usize,
    /// Characters to retain from the end.
    pub tail_chars: usize,
}

impl Default for ToolResultPrunerConfig {
    fn default() -> Self {
        Self {
            max_chars: PRUNE_THRESHOLD_CHARS,
            head_chars: PRUNE_HEAD_CHARS,
            tail_chars: PRUNE_TAIL_CHARS,
        }
    }
}

/// Result of pruning — tracks whether any content was modified and how many
/// characters were freed, so the caller can decide whether to re-check token
/// pressure before attempting LLM-based compaction.
#[derive(Debug, Clone, Default)]
pub struct PruneOutcome {
    /// Whether any tool result was pruned.
    pub pruned_any: bool,
    /// Total characters removed across all tool results.
    pub chars_removed: usize,
    /// Number of tool results that were pruned.
    pub pruned_count: usize,
}

/// Truncate a single text string using head/tail slicing with a marker.
///
/// Returns `None` when the text is below the threshold or when head+tail
/// would exceed the text length (no useful pruning possible).
fn prune_text(text: &str, config: &ToolResultPrunerConfig) -> Option<String> {
    let char_count = text.chars().count();
    if char_count <= config.max_chars {
        return None;
    }

    // Guard against misconfiguration where head+tail >= text length.
    if config.head_chars + config.tail_chars >= char_count {
        return None;
    }

    let head: String = text.chars().take(config.head_chars).collect();
    let tail: String = text.chars().skip(char_count - config.tail_chars).collect();
    let removed = char_count - config.head_chars - config.tail_chars;
    Some(format!(
        "{head}

[... pruned {removed} characters ...]

{tail}"
    ))
}

/// Prune oversized tool results in-place.  Returns an outcome describing how
/// much was freed, so the caller can re-check token pressure.
pub fn prune_oversized_tool_results(
    messages: &mut [clawde_core::types::Message],
    config: &ToolResultPrunerConfig,
) -> PruneOutcome {
    use clawde_core::types::{ContentBlock, MessageContent, ToolResultContent};

    let mut outcome = PruneOutcome::default();

    for msg in messages.iter_mut() {
        let blocks = match &mut msg.content {
            MessageContent::Blocks(b) => b,
            _ => continue,
        };

        for block in blocks.iter_mut() {
            let content = match block {
                ContentBlock::ToolResult { content, .. } => content,
                _ => continue,
            };

            // Borrow the text, compute pruned version, only write back if
            // pruning actually happened (avoids mem::take + restore dance).
            let pruned = match content {
                ToolResultContent::Text(t) => prune_text(t, config),
                ToolResultContent::Blocks(_) => continue, // non-text blocks left intact
            };

            if let Some(pruned) = pruned {
                let original_len = match content {
                    ToolResultContent::Text(t) => t.chars().count(),
                    _ => 0,
                };
                let new_len = pruned.chars().count();
                outcome.chars_removed += original_len.saturating_sub(new_len);
                outcome.pruned_count += 1;
                outcome.pruned_any = true;
                *content = ToolResultContent::Text(pruned);
            }
        }
    }

    outcome
}

/// Whether pruning should fire given current token usage.
///
/// We prune when the context is above the micro-compact trigger threshold
/// (default 75%), so that oversized tool results are truncated *before* the
/// more expensive LLM-based summarisation is attempted.
pub fn should_prune(input_tokens: u64, context_window: u64) -> bool {
    if context_window == 0 {
        return false;
    }
    let threshold = (context_window as f64 * 0.75) as u64;
    input_tokens >= threshold
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::types::{Message, ToolResultContent};

    fn make_user(text: &str) -> Message {
        Message::user(text)
    }

    fn make_assistant(text: &str) -> Message {
        // No UUID set — relies on the no-UUID grouping path in group_messages_for_compact.
        Message::assistant(text)
    }

    /// `n` bytes of filler text (≈ `n/4 * 4/3` tokens under the chars/4 estimate).
    fn filler(n: usize) -> String {
        "x".repeat(n)
    }

    /// A user message carrying `text` plus one image block.
    fn user_with_image(text: &str) -> Message {
        Message::user_blocks(vec![
            ContentBlock::Text {
                text: text.to_string(),
            },
            ContentBlock::Image {
                source: clawde_core::types::ImageSource {
                    source_type: "base64".to_string(),
                    media_type: Some("image/png".to_string()),
                    data: Some("AAAA".to_string()),
                    url: None,
                },
            },
        ])
    }

    fn image_count(msg: &Message) -> usize {
        match &msg.content {
            clawde_core::types::MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Image { .. }))
                .count(),
            clawde_core::types::MessageContent::Text(_) => 0,
        }
    }

    /// The newest messages keep their images: a follow-up about the screenshot
    /// just attached must still work after a compact. Everything older loses
    /// them, because they dominate the token budget and the summary does not
    /// need them.
    #[test]
    fn compaction_keeps_the_newest_images_and_strips_older_ones() {
        let messages = vec![
            user_with_image("first screenshot"),
            make_assistant("I see a toolbar."),
            user_with_image("now the second screenshot"),
        ];

        let stripped = strip_images(messages);

        assert_eq!(image_count(&stripped[0]), 0, "old image stripped");
        assert_eq!(image_count(&stripped[2]), 1, "newest image kept");
        // The stripped message keeps its text instead of losing the turn.
        match &stripped[0].content {
            clawde_core::types::MessageContent::Blocks(blocks) => assert!(
                blocks.iter().any(
                    |b| matches!(b, ContentBlock::Text { text } if text == "first screenshot")
                ),
                "the prompt text must survive an image strip"
            ),
            other => panic!("expected blocks, got {other:?}"),
        }
    }

    /// An assistant message carrying a single `tool_use` block.
    fn assistant_tool_use(id: &str, name: &str, input: serde_json::Value) -> Message {
        Message::assistant_blocks(vec![ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
            thought_signature: None,
        }])
    }

    /// A user message carrying a single `tool_result` block answering `id`.
    fn user_tool_result(id: &str, text: &str) -> Message {
        Message::user_blocks(vec![ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content: ToolResultContent::Text(text.to_string()),
            is_error: None,
        }])
    }

    // ---- TokenWarningState --------------------------------------------------

    #[test]
    fn test_warning_state_ok() {
        // 50 % of 200k = 100k tokens — should be Ok
        let state = calculate_token_warning_state(100_000, "claude-sonnet-4-6");
        assert_eq!(state, TokenWarningState::Ok);
    }

    #[test]
    fn test_warning_state_warning() {
        // 85 % of 200k = 170k tokens — should be Warning
        let state = calculate_token_warning_state(170_000, "claude-sonnet-4-6");
        assert_eq!(state, TokenWarningState::Warning);
    }

    #[test]
    fn test_warning_state_critical() {
        // 96 % of 200k = 192k tokens — should be Critical
        let state = calculate_token_warning_state(192_000, "claude-sonnet-4-6");
        assert_eq!(state, TokenWarningState::Critical);
    }

    #[test]
    fn test_warning_state_boundary_80pct() {
        // Exactly 80 % of 200k = 160k tokens — should be Warning (>= threshold)
        let state = calculate_token_warning_state(160_000, "claude-sonnet-4-6");
        assert_eq!(state, TokenWarningState::Warning);
    }

    #[test]
    fn test_warning_state_boundary_95pct() {
        // Exactly 95 % of 200k = 190k tokens — should be Critical
        let state = calculate_token_warning_state(190_000, "claude-sonnet-4-6");
        assert_eq!(state, TokenWarningState::Critical);
    }

    // ---- should_auto_compact ------------------------------------------------

    #[test]
    fn test_should_not_compact_when_disabled() {
        let state = AutoCompactState {
            disabled: true,
            ..Default::default()
        };
        assert!(!should_auto_compact(195_000, "claude-sonnet-4-6", &state));
    }

    #[test]
    fn test_should_compact_at_75pct() {
        let state = AutoCompactState::default();
        // 75 % of 200k = 150k — should trigger
        assert!(should_auto_compact(150_000, "claude-sonnet-4-6", &state));
    }

    #[test]
    fn test_should_not_compact_below_75pct() {
        let state = AutoCompactState::default();
        // 70 % of 200k = 140k — should NOT trigger
        assert!(!should_auto_compact(140_000, "claude-sonnet-4-6", &state));
    }

    // ---- Circuit breaker ----------------------------------------------------

    #[test]
    fn test_circuit_breaker_opens_after_failures() {
        let mut state = AutoCompactState::default();
        assert!(!state.disabled);
        for _ in 0..MAX_CONSECUTIVE_FAILURES {
            state.on_failure();
        }
        assert!(state.disabled);
    }

    #[test]
    fn test_circuit_breaker_resets_on_success() {
        let mut state = AutoCompactState::default();
        state.on_failure();
        state.on_failure();
        state.on_success();
        assert_eq!(state.consecutive_failures, 0);
        assert!(!state.disabled);
    }

    // ---- Message grouping ---------------------------------------------------

    #[test]
    fn test_group_messages_simple() {
        let messages = vec![
            make_user("Hello"),
            make_assistant("Hi there"),
            make_user("How are you?"),
            make_assistant("I'm fine"),
        ];

        let groups = group_messages_for_compact(&messages);
        // Should produce 2 groups: one per assistant turn boundary
        assert_eq!(groups.len(), 2);
        // First group: user + first assistant
        assert_eq!(groups[0].messages.len(), 2);
        // Second group: second user + second assistant
        assert_eq!(groups[1].messages.len(), 2);
    }

    #[test]
    fn test_group_empty() {
        let groups = group_messages_for_compact(&[]);
        assert!(groups.is_empty());
    }

    #[test]
    fn test_group_only_user_messages() {
        // No assistant messages → everything in one group
        let messages = vec![make_user("A"), make_user("B"), make_user("C")];
        let groups = group_messages_for_compact(&messages);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].messages.len(), 3);
    }

    // ---- format_compact_summary --------------------------------------------

    #[test]
    fn test_format_strips_analysis() {
        let raw = "<analysis>This is scratchpad text.</analysis>\n\
                   <summary>This is the real content.</summary>";
        let formatted = format_compact_summary(raw);
        assert!(!formatted.contains("<analysis>"));
        assert!(!formatted.contains("scratchpad text"));
        assert!(formatted.contains("real content"));
    }

    #[test]
    fn test_format_replaces_summary_tags() {
        let raw = "<summary>Content here</summary>";
        let formatted = format_compact_summary(raw);
        assert!(!formatted.contains("<summary>"));
        assert!(formatted.contains("Summary:"));
        assert!(formatted.contains("Content here"));
    }

    #[test]
    fn test_format_passthrough_when_no_tags() {
        let raw = "Plain text summary without any XML tags.";
        let formatted = format_compact_summary(raw);
        assert_eq!(formatted, raw);
    }

    // ---- get_compact_prompt ------------------------------------------------

    #[test]
    fn test_compact_prompt_contains_no_tools_preamble() {
        let prompt = get_compact_prompt(None, None);
        assert!(prompt.contains("CRITICAL: Respond with TEXT ONLY"));
        assert!(prompt.contains("Do NOT call any tools"));
    }

    #[test]
    fn test_compact_prompt_contains_sections() {
        let prompt = get_compact_prompt(None, None);
        assert!(prompt.contains("Primary Request and Intent"));
        assert!(prompt.contains("Key Technical Concepts"));
        assert!(prompt.contains("Files and Code Sections"));
        assert!(prompt.contains("Errors and fixes"));
        assert!(prompt.contains("Pending Tasks"));
        assert!(prompt.contains("Current Work"));
    }

    #[test]
    fn test_compact_prompt_with_custom_instructions() {
        let prompt = get_compact_prompt(Some("Focus on Rust type system changes."), None);
        assert!(prompt.contains("Additional Instructions:"));
        assert!(prompt.contains("Focus on Rust type system changes."));
    }

    #[test]
    fn test_compact_prompt_empty_custom_instructions_ignored() {
        let prompt_none = get_compact_prompt(None, None);
        let prompt_empty = get_compact_prompt(Some("   "), None);
        assert_eq!(prompt_none, prompt_empty);
    }

    // ---- context_window_for_model ------------------------------------------

    #[test]
    fn test_context_window_sonnet4() {
        assert_eq!(context_window_for_model("claude-sonnet-4-6"), 200_000);
    }

    #[test]
    fn test_context_window_opus4() {
        assert_eq!(context_window_for_model("claude-opus-4-0"), 200_000);
    }

    #[test]
    fn test_context_window_legacy() {
        assert_eq!(context_window_for_model("claude-2"), 100_000);
    }

    // ---- resolve_context_window (#216) -------------------------------------

    /// Build an in-memory `ModelRegistry` from a models.dev-style JSON snapshot
    /// by round-tripping it through the real `load_cache` parse path.
    fn registry_from_json(json: &str) -> clawde_api::ModelRegistry {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("models_dev.json");
        std::fs::write(&path, json).expect("write snapshot");
        let mut reg = clawde_api::ModelRegistry::new();
        reg.load_cache(&path);
        reg
    }

    // A fake provider with a genuine 1M window and a placeholder (no-limit)
    // model. Fake ids keep the fixture isolated from the bundled snapshot.
    const TEST_SNAPSHOT: &str = r#"{"testprov":{"id":"testprov","name":"Test Provider","env":[],"models":{"big-context-model":{"id":"big-context-model","name":"Big Context Model","limit":{"context":1000000,"output":65536}},"tiny-model":{"id":"tiny-model","name":"Tiny Model"}}}}"#;

    #[test]
    fn resolve_prefers_registry_for_large_context_model() {
        let reg = registry_from_json(TEST_SNAPSHOT);
        // Sanity: the registry really carries the 1M window.
        assert_eq!(
            reg.get("testprov", "big-context-model")
                .unwrap()
                .info
                .context_window,
            1_000_000
        );
        assert_eq!(
            resolve_context_window(Some(&reg), "testprov", "big-context-model"),
            1_000_000
        );
    }

    #[test]
    fn resolve_handles_canonical_provider_slash_model_string() {
        let reg = registry_from_json(TEST_SNAPSHOT);
        // Model string carries the provider prefix; still resolves to 1M.
        assert_eq!(
            resolve_context_window(Some(&reg), "testprov", "testprov/big-context-model"),
            1_000_000
        );
        // Provider arg is wrong but the "provider/model" string still resolves.
        assert_eq!(
            resolve_context_window(Some(&reg), "anthropic", "testprov/big-context-model"),
            1_000_000
        );
    }

    #[test]
    fn resolve_falls_back_to_heuristic_when_registry_none() {
        // No registry → heuristic. Claude-ish and legacy both come through.
        assert_eq!(
            resolve_context_window(None, "anthropic", "claude-opus-4-8"),
            context_window_for_model("claude-opus-4-8")
        );
        assert_eq!(
            resolve_context_window(None, "anthropic", "claude-opus-4-8"),
            200_000
        );
        assert_eq!(
            resolve_context_window(None, "some-provider", "some-model"),
            100_000
        );
    }

    #[test]
    fn resolve_falls_back_to_heuristic_when_no_registry_entry() {
        let reg = registry_from_json(TEST_SNAPSHOT);
        // Provider/model that isn't in the registry → heuristic default.
        assert_eq!(
            resolve_context_window(Some(&reg), "nope", "ghost-model"),
            context_window_for_model("ghost-model")
        );
        assert_eq!(
            resolve_context_window(Some(&reg), "nope", "ghost-model"),
            100_000
        );
    }

    #[test]
    fn resolve_ignores_placeholder_4096_window() {
        let reg = registry_from_json(TEST_SNAPSHOT);
        // The registry stores the models.dev-omission placeholder (4096)...
        assert_eq!(
            reg.get("testprov", "tiny-model")
                .unwrap()
                .info
                .context_window,
            4096
        );
        // ...but resolve treats it as "unknown" and uses the heuristic instead
        // of compacting a real session at ~3.7k tokens.
        assert_eq!(
            resolve_context_window(Some(&reg), "testprov", "tiny-model"),
            context_window_for_model("tiny-model")
        );
        assert_eq!(
            resolve_context_window(Some(&reg), "testprov", "tiny-model"),
            100_000
        );
    }

    #[test]
    fn ollama_num_ctx_config_overrides_registry_and_fallback() {
        let reg = registry_from_json(TEST_SNAPSHOT);
        let mut config = clawde_core::config::Config::default();
        config
            .provider_configs
            .entry("ollama".to_string())
            .or_default()
            .options
            .insert("num_ctx".to_string(), serde_json::json!("32768"));
        assert_eq!(
            resolve_context_window_for_config(Some(&reg), &config, "ollama", "tiny-model"),
            32_768
        );
        // Another provider must ignore the Ollama option.
        assert_eq!(
            resolve_context_window_for_config(Some(&reg), &config, "testprov", "tiny-model"),
            100_000
        );
        config
            .provider_configs
            .get_mut("ollama")
            .unwrap()
            .options
            .remove("num_ctx");
        assert_eq!(
            resolve_context_window_for_config(Some(&reg), &config, "ollama", "tiny-model"),
            100_000
        );
    }

    #[test]
    fn ollama_server_default_num_ctx_outranks_registry_and_yields_to_config_override() {
        let reg = registry_from_json(TEST_SNAPSHOT);
        let host = "http://ollama-context-test.example:11434";
        let model = "context-test:model";
        clawde_core::config::record_ollama_model_defaults(
            host,
            model,
            clawde_core::config::OllamaModelDefaults {
                params: vec![("num_ctx".to_string(), "32768".to_string())],
                context_length: Some(262_144),
                capabilities: vec![],
                fetched_at: 0,
            },
        );
        let mut config = clawde_core::config::Config::default();
        let provider = config
            .provider_configs
            .entry("ollama".to_string())
            .or_default();
        provider.api_base = Some(format!("{host}/v1"));
        assert_eq!(
            resolve_context_window_for_config(Some(&reg), &config, "ollama", model),
            32_768,
            "server-reported modelfile num_ctx wins over the 262144 architecture ceiling"
        );

        config
            .provider_configs
            .get_mut("ollama")
            .unwrap()
            .options
            .insert("num_ctx".to_string(), serde_json::json!(16_384));
        assert_eq!(
            resolve_context_window_for_config(Some(&reg), &config, "ollama", model),
            16_384,
            "an explicit Clawde num_ctx override still wins"
        );

        // Other providers must never read the Ollama defaults cache.
        assert_eq!(
            resolve_context_window_for_config(Some(&reg), &config, "testprov", model),
            100_000
        );
    }

    // ---- estimate_tokens_for_messages --------------------------------------

    #[test]
    fn test_token_estimate_nonempty() {
        let msgs = vec![make_user("Hello, world!")];
        let est = estimate_tokens_for_messages(&msgs);
        // "Hello, world!" = 13 chars → 13/4 = 3 rough tokens → 3*4/3 = 4 padded
        assert!(est > 0);
    }

    // ---- (1) token-budget keep (#231) --------------------------------------

    fn plain_convo(n: usize, size: usize) -> Vec<Message> {
        (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    Message::user(filler(size))
                } else {
                    Message::assistant(filler(size))
                }
            })
            .collect()
    }

    #[test]
    fn keep_split_keeps_more_as_budget_grows() {
        // Eight plain messages, each filler(4000) ≈ 1333 tokens.
        let msgs = plain_convo(8, 4000);

        // Small budget keeps ~1 message; larger budget keeps ~3.
        let split_small = compute_keep_split_index(&msgs, 2000);
        let split_large = compute_keep_split_index(&msgs, 5000);

        // A larger budget keeps MORE messages ⇒ a smaller split index.
        assert!(
            split_large < split_small,
            "bigger budget must keep more (split_large={split_large}, split_small={split_small})"
        );
        assert_eq!(msgs.len() - split_small, 1, "2k budget keeps 1 message");
        assert_eq!(msgs.len() - split_large, 3, "5k budget keeps 3 messages");

        // Neither cut lands on a tool_result (trivially true for plain text).
        assert!(!message_has_tool_result(&msgs[split_small]));
        assert!(!message_has_tool_result(&msgs[split_large]));
    }

    #[test]
    fn keep_split_snaps_off_tool_result_boundary() {
        // A round whose tool_use is huge, so the raw budget cut lands right on
        // the tool_result — which would orphan it from its call.
        let msgs = vec![
            Message::user(filler(400)), // 0
            assistant_tool_use("t1", "Bash", serde_json::json!({ "command": filler(8000) })), // 1 (BIG)
            user_tool_result("t1", &filler(400)), // 2 (tool_result)
            Message::assistant(filler(400)),      // 3
        ];

        // Raw token-budget index lands ON the tool_result (index 2).
        let raw = calculate_messages_to_keep_index(&msgs, 500);
        assert_eq!(raw, 2, "raw cut should land on the tool_result message");
        assert!(message_has_tool_result(&msgs[raw]));

        // The pairing-safe keep snaps back to the assistant tool_use boundary,
        // so the kept tail contains BOTH the tool_use and its result.
        let split = compute_keep_split_index(&msgs, 500);
        assert_eq!(split, 1);
        assert!(!message_has_tool_result(&msgs[split]));
        // tail = msgs[1..] carries tool_use(t1) AND its tool_result(t1).
        let tail = &msgs[split..];
        assert!(tail.iter().any(|m| !m.get_tool_use_blocks().is_empty()));
        assert!(tail.iter().any(message_has_tool_result));
    }

    #[test]
    fn snap_to_pairing_boundary_handles_keep_nothing() {
        let msgs = plain_convo(3, 100);
        // idx == len (keep nothing) is left as-is — the tail is empty, nothing to orphan.
        assert_eq!(snap_to_pairing_boundary(&msgs, msgs.len()), msgs.len());
    }

    // ---- (2) real-usage trigger (#231) -------------------------------------

    #[test]
    fn context_tokens_prefer_real_usage_over_estimate() {
        let msgs = vec![Message::user(filler(4000))]; // ≈ 1333 estimated tokens
        let estimate = estimate_tokens_for_messages(&msgs) as u64;

        // Real usage present ⇒ used verbatim, ignoring the (much smaller) estimate.
        assert_eq!(estimate_context_tokens(&msgs, Some(150_000)), 150_000);
        assert_ne!(estimate_context_tokens(&msgs, Some(150_000)), estimate);

        // No usage / zero usage ⇒ fall back to the chars/4 estimate.
        assert_eq!(estimate_context_tokens(&msgs, None), estimate);
        assert_eq!(estimate_context_tokens(&msgs, Some(0)), estimate);
    }

    // ---- (3) iterative UPDATE prompt (#231) --------------------------------

    #[test]
    fn extract_previous_summary_finds_compact_summary_block() {
        let notice = Message::user(
            "This session is being continued from a previous conversation.\n\n\
             <compact-summary>\nSummary:\n1. Primary Request: build X\n</compact-summary>",
        );
        let msgs = vec![notice, make_assistant("ok"), make_user("next")];
        let prev = extract_previous_summary(&msgs).expect("should detect prior summary");
        assert!(prev.contains("Primary Request: build X"));
        assert!(!prev.contains("<compact-summary>"));

        // No summary block ⇒ None.
        assert!(extract_previous_summary(&[make_user("hello"), make_assistant("hi")]).is_none());
    }

    /// Both compaction variants must preserve the user's latest instruction
    /// and constraints: the `Current instruction:` line is what a later turn's
    /// instruction pin reads after compaction, so losing it would silently
    /// drop the active task.
    #[test]
    fn both_prompts_preserve_current_instruction() {
        let base = get_compact_prompt(None, None);
        let update = get_compact_prompt(None, Some("Summary:\n1. Primary Request: build X"));
        for p in [&base, &update] {
            assert!(p.contains("Current instruction:"), "missing in: {}", p);
            assert!(p.contains("Constraints:"), "missing in: {}", p);
            assert!(
                p.contains("VERBATIM"),
                "instruction must be preserved verbatim in: {}",
                p
            );
        }
    }

    #[test]
    fn update_prompt_selected_only_with_previous_summary() {
        let base = get_compact_prompt(None, None);
        let update = get_compact_prompt(None, Some("Summary:\n1. Primary Request: build X"));

        // UPDATE variant is distinct and references the previous summary.
        assert!(update.contains("UPDATE an existing conversation summary"));
        assert!(update.contains("<previous-summary>"));
        assert!(!base.contains("UPDATE an existing conversation summary"));

        // A blank previous summary is treated as "no previous summary".
        let blank = get_compact_prompt(None, Some("   "));
        assert_eq!(blank, base);

        // Both variants preserve the structured sections.
        for p in [&base, &update] {
            assert!(p.contains("Primary Request and Intent"));
            assert!(p.contains("Files and Code Sections"));
            assert!(p.contains("Pending Tasks"));
            assert!(p.contains("Optional Next Step"));
        }
    }

    // ---- (4) files-touched manifest (#231) ---------------------------------

    fn read_use(id: &str, path: &str) -> Message {
        assistant_tool_use(id, "Read", serde_json::json!({ "file_path": path }))
    }
    fn edit_use(id: &str, path: &str) -> Message {
        assistant_tool_use(id, "Edit", serde_json::json!({ "file_path": path }))
    }
    fn write_use(id: &str, path: &str) -> Message {
        assistant_tool_use(id, "Write", serde_json::json!({ "file_path": path }))
    }

    #[test]
    fn manifest_lists_read_write_edit_files() {
        let msgs = vec![
            read_use("1", "/repo/a.rs"),
            edit_use("2", "/repo/b.rs"),
            write_use("3", "/repo/c.rs"),
            read_use("4", "/repo/a.rs"), // duplicate read — deduped
        ];
        let ops = extract_file_operations(&msgs);
        let manifest = format_files_touched(&ops);

        assert!(manifest.contains(FILES_TOUCHED_HEADER));
        // b.rs (edit) and c.rs (write) are "Modified"; a.rs is "Read".
        assert!(manifest.contains("Modified:"));
        assert!(manifest.contains("/repo/b.rs"));
        assert!(manifest.contains("/repo/c.rs"));
        assert!(manifest.contains("Read:"));
        assert!(manifest.contains("/repo/a.rs"));
    }

    #[test]
    fn manifest_edit_wins_over_read_for_same_file() {
        // A file that was both read and edited is reported only as Modified.
        let msgs = vec![read_use("1", "/repo/x.rs"), edit_use("2", "/repo/x.rs")];
        let (read_only, modified) = extract_file_operations(&msgs).computed_lists();
        assert_eq!(modified, vec!["/repo/x.rs".to_string()]);
        assert!(read_only.is_empty());
    }

    #[test]
    fn manifest_unions_with_prior_and_roundtrips() {
        // New batch touches new.rs (edit) and read_new.rs (read).
        let msgs = vec![
            edit_use("1", "/repo/new.rs"),
            read_use("2", "/repo/read_new.rs"),
        ];
        let mut ops = extract_file_operations(&msgs);

        // Prior manifest, as it would appear inside a previous <compact-summary>.
        let prior = "Summary:\n1. Primary Request: ...\n\nFiles touched:\n\
                     Modified: /repo/old.rs\nRead: /repo/read_old.rs";
        let parsed = parse_files_touched(prior);
        assert!(parsed.edited.contains("/repo/old.rs"));
        assert!(parsed.read.contains("/repo/read_old.rs"));

        ops.union(&parsed);
        let manifest = format_files_touched(&ops);

        // Both prior and new files survive the carry-forward.
        for f in [
            "/repo/new.rs",
            "/repo/old.rs",
            "/repo/read_new.rs",
            "/repo/read_old.rs",
        ] {
            assert!(manifest.contains(f), "manifest missing {f}:\n{manifest}");
        }

        // strip_files_touched_section removes the manifest for the UPDATE prompt.
        let stripped = strip_files_touched_section(prior);
        assert!(!stripped.contains(FILES_TOUCHED_HEADER));
        assert!(stripped.contains("Primary Request"));
    }

    #[test]
    fn manifest_is_bounded_with_overflow_marker() {
        // 25 edited files ⇒ list is capped at MAX_MANIFEST_FILES (20) with "+5 more".
        let msgs: Vec<Message> = (0..(MAX_MANIFEST_FILES + 5))
            .map(|i| edit_use(&format!("id{i}"), &format!("/repo/file_{i:02}.rs")))
            .collect();
        let manifest = format_files_touched(&extract_file_operations(&msgs));

        assert!(
            manifest.contains("(+5 more)"),
            "expected overflow marker:\n{manifest}"
        );
        // Exactly MAX_MANIFEST_FILES paths are shown before the marker.
        let modified_line = manifest
            .lines()
            .find(|l| l.starts_with("Modified:"))
            .expect("Modified line");
        let listed = modified_line
            .trim_start_matches("Modified:")
            .split(" (+")
            .next()
            .unwrap()
            .matches(MANIFEST_SEP)
            .count()
            + 1;
        assert_eq!(listed, MAX_MANIFEST_FILES);
    }

    // ---- Query-loop gate: mock provider + gate verification ------------------

    /// Mock [`LlmProvider`] that records whether `create_message` was called.
    ///
    /// Used to verify that the query-loop gate (`tool_ctx.config.auto_compact`)
    /// correctly prevents the provider from being invoked when auto-compact is
    /// disabled or threshold is not met.
    struct GateMockProvider {
        called: std::sync::atomic::AtomicBool,
        blocking: bool,
        started: std::sync::Arc<tokio::sync::Notify>,
    }

    impl GateMockProvider {
        fn new() -> Self {
            Self {
                called: std::sync::atomic::AtomicBool::new(false),
                blocking: false,
                started: std::sync::Arc::new(tokio::sync::Notify::new()),
            }
        }

        fn blocking() -> Self {
            Self {
                called: std::sync::atomic::AtomicBool::new(false),
                blocking: true,
                started: std::sync::Arc::new(tokio::sync::Notify::new()),
            }
        }

        fn was_called(&self) -> bool {
            self.called.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    #[async_trait::async_trait]
    impl clawde_api::LlmProvider for GateMockProvider {
        fn id(&self) -> &clawde_core::ProviderId {
            static ID: std::sync::LazyLock<clawde_core::ProviderId> =
                std::sync::LazyLock::new(|| clawde_core::ProviderId::new("mock"));
            &ID
        }

        fn name(&self) -> &str {
            "mock"
        }

        async fn create_message(
            &self,
            _request: clawde_api::ProviderRequest,
        ) -> Result<clawde_api::ProviderResponse, clawde_api::ProviderError> {
            self.called
                .store(true, std::sync::atomic::Ordering::Relaxed);
            if self.blocking {
                self.started.notify_one();
                std::future::pending().await
            }
            Err(clawde_api::ProviderError::ServerError {
                provider: clawde_core::ProviderId::new("mock"),
                status: Some(500),
                message: "mock: compaction intentionally blocked".into(),
                is_retryable: false,
            })
        }

        async fn create_message_stream(
            &self,
            _request: clawde_api::ProviderRequest,
        ) -> Result<
            std::pin::Pin<
                Box<
                    dyn futures::Stream<
                            Item = Result<clawde_api::StreamEvent, clawde_api::ProviderError>,
                        > + Send,
                >,
            >,
            clawde_api::ProviderError,
        > {
            unimplemented!("mock does not support streaming")
        }

        async fn health_check(
            &self,
        ) -> Result<clawde_api::ProviderStatus, clawde_api::ProviderError> {
            Ok(clawde_api::ProviderStatus::Healthy)
        }

        fn capabilities(&self) -> clawde_api::ProviderCapabilities {
            clawde_api::ProviderCapabilities {
                streaming: false,
                tool_calling: false,
                thinking: false,
                image_input: false,
                pdf_input: false,
                audio_input: false,
                video_input: false,
                caching: false,
                structured_output: false,
                system_prompt_style: clawde_api::SystemPromptStyle::TopLevel,
            }
        }
    }

    /// When the circuit breaker is open (`state.disabled == true`), the gate must
    /// skip the provider call entirely — mirroring the `tool_ctx.config.auto_compact`
    /// guard in `run_query_loop`.
    #[tokio::test]
    async fn gate_skips_provider_when_state_disabled() {
        let provider = GateMockProvider::new();
        let messages: Vec<Message> = vec![];
        let mut state = AutoCompactState {
            disabled: true,
            ..Default::default()
        };

        // 95% of a 200k window = 190k — above the 75% threshold.
        let result = auto_compact_if_needed(
            &provider,
            &messages,
            190_000,
            "test-model",
            200_000,
            &mut state,
            AUTOCOMPACT_TRIGGER_FRACTION,
            None,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

        assert!(result.is_none(), "gate must return None when disabled");
        assert!(
            !provider.was_called(),
            "provider must NOT be called when gate is disabled"
        );
    }

    /// When auto-compact is enabled but the token count is below the 75% threshold,
    /// the gate must also skip the provider call.
    #[tokio::test]
    async fn gate_skips_provider_when_below_threshold() {
        let provider = GateMockProvider::new();
        let messages: Vec<Message> = vec![];
        let mut state = AutoCompactState::default();

        // 50% of a 200k window = 100k — below the 75% threshold.
        let result = auto_compact_if_needed(
            &provider,
            &messages,
            100_000,
            "test-model",
            200_000,
            &mut state,
            AUTOCOMPACT_TRIGGER_FRACTION,
            None,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

        assert!(
            result.is_none(),
            "gate must return None when below threshold"
        );
        assert!(
            !provider.was_called(),
            "provider must NOT be called below threshold"
        );
    }

    /// When auto-compact is enabled AND the threshold is met (first compaction,
    /// no debounce history), the provider IS invoked.
    #[tokio::test]
    async fn gate_invokes_provider_when_enabled_and_above_threshold() {
        let provider = GateMockProvider::new();
        // Use filler() to create large messages that exceed KEEP_RECENT_TOKENS
        // so compact_conversation doesn't short-circuit with "everything fits".
        let big = filler(20_000);
        let messages: Vec<Message> = vec![
            Message::user(big.clone()),
            Message::assistant(big.clone()),
            Message::user(big),
        ];
        let mut state = AutoCompactState {
            turns_since_last_compact: 10, // bypass turn-gap debounce
            ..Default::default()
        };

        // 95% — above threshold. First compaction has no debounce history.
        // (95% of 200k = 190k > 150k trigger at 75%.)
        let result = auto_compact_if_needed(
            &provider,
            &messages,
            190_000,
            "test-model",
            200_000,
            &mut state,
            AUTOCOMPACT_TRIGGER_FRACTION,
            None,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

        // The mock provider returns an error, so auto_compact_if_needed returns None.
        assert!(result.is_none(), "compaction yields None on provider error");
        assert!(
            provider.was_called(),
            "provider WAS called — gate allowed compaction to proceed"
        );
        assert_eq!(
            state.consecutive_failures, 1,
            "provider error increments failure count"
        );
    }

    /// Cancellation must interrupt the provider future itself, not only the
    /// preflight check before compaction starts.
    #[tokio::test]
    async fn in_flight_compaction_cancellation_preserves_control() {
        let provider = std::sync::Arc::new(GateMockProvider::blocking());
        let started = provider.started.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let task_cancel = cancel.clone();
        let big = filler(20_000);
        let messages = vec![
            Message::user(big.clone()),
            Message::assistant(big.clone()),
            Message::user(big),
        ];
        let task_provider = provider.clone();

        let task = tokio::spawn(async move {
            compact_conversation(
                task_provider.as_ref(),
                &messages,
                "test-model",
                None,
                &task_cancel,
            )
            .await
        });
        started.notified().await;
        cancel.cancel();

        let result = tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .expect("cancellation should interrupt the provider wait")
            .expect("compaction task should not panic")
            .expect_err("cancelled compaction must not succeed");
        assert!(matches!(result, ClaudeError::Cancelled));
    }

    #[tokio::test]
    async fn cancelled_auto_compact_does_not_open_circuit_breaker() {
        let provider = std::sync::Arc::new(GateMockProvider::blocking());
        let started = provider.started.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let task_cancel = cancel.clone();
        let big = filler(20_000);
        let messages = vec![
            Message::user(big.clone()),
            Message::assistant(big.clone()),
            Message::user(big),
        ];
        let task_provider = provider.clone();

        let task = tokio::spawn(async move {
            let mut state = AutoCompactState {
                turns_since_last_compact: 10,
                ..Default::default()
            };
            let result = auto_compact_if_needed(
                task_provider.as_ref(),
                &messages,
                190_000,
                "test-model",
                200_000,
                &mut state,
                AUTOCOMPACT_TRIGGER_FRACTION,
                None,
                &task_cancel,
            )
            .await;
            (
                result,
                state.consecutive_failures,
                state.turns_since_last_compact,
            )
        });
        started.notified().await;
        cancel.cancel();

        let (result, failures, turns_since) =
            tokio::time::timeout(std::time::Duration::from_secs(1), task)
                .await
                .expect("cancellation should interrupt auto-compact")
                .expect("auto-compact task should not panic");
        assert!(result.is_none());
        assert_eq!(failures, 0, "cancellation is not a provider failure");
        assert_eq!(turns_since, 10, "cancellation must not consume a turn");
    }

    // ---- Tool-result pruner -----------------------------------------------

    #[test]
    fn prune_text_under_threshold_is_noop() {
        let config = ToolResultPrunerConfig::default();
        let text = "x".repeat(config.max_chars);
        assert!(prune_text(&text, &config).is_none());
    }

    #[test]
    fn prune_text_over_threshold_keeps_head_and_tail() {
        let config = ToolResultPrunerConfig {
            max_chars: 100,
            head_chars: 20,
            tail_chars: 20,
        };
        // 200 chars: 'H' (head) x 50 + 'M' (middle) x 100 + 'T' (tail) x 50.
        // The pruner keeps first 20 and last 20 chars.
        let text = format!("{}{}{}", "H".repeat(50), "M".repeat(100), "T".repeat(50),);
        let pruned = prune_text(&text, &config).expect("should prune");
        assert!(pruned.starts_with(&"H".repeat(20))); // head
        assert!(pruned.ends_with(&"T".repeat(20))); // tail
        assert!(pruned.contains("pruned 160 characters"));
        assert!(!pruned.contains('M')); // middle fully removed
    }

    #[test]
    fn prune_text_with_small_text_and_large_head_tail_returns_none() {
        // If head + tail >= text length, pruning makes no sense.
        let config = ToolResultPrunerConfig {
            max_chars: 10,
            head_chars: 100,
            tail_chars: 100,
        };
        let text = "x".repeat(11); // just over threshold
        assert!(prune_text(&text, &config).is_none());
    }

    #[test]
    fn prune_oversized_tool_results_truncates_text_content() {
        use clawde_core::types::{ContentBlock, ToolResultContent};

        let config = ToolResultPrunerConfig {
            max_chars: 100,
            head_chars: 10,
            tail_chars: 10,
        };
        let big_text = "A".repeat(200);
        let small_text = "small".to_string();

        let messages = vec![Message::user_blocks(vec![
            ContentBlock::ToolResult {
                tool_use_id: "big".to_string(),
                content: ToolResultContent::Text(big_text),
                is_error: None,
            },
            ContentBlock::ToolResult {
                tool_use_id: "small".to_string(),
                content: ToolResultContent::Text(small_text),
                is_error: None,
            },
        ])];

        let mut msgs = messages;
        let outcome = prune_oversized_tool_results(&mut msgs, &config);
        assert!(outcome.pruned_any);
        assert_eq!(outcome.pruned_count, 1);
        assert!(outcome.chars_removed > 0);

        // Verify the big result was pruned and the small one is untouched.
        let blocks = match &msgs[0].content {
            clawde_core::types::MessageContent::Blocks(b) => b,
            _ => panic!("expected blocks"),
        };
        let big_result = match &blocks[0] {
            ContentBlock::ToolResult { content, .. } => match content {
                ToolResultContent::Text(t) => t,
                _ => panic!("expected text"),
            },
            _ => panic!("expected tool result"),
        };
        assert!(big_result.contains("pruned"));
        assert!(big_result.len() < 200);

        let small_result = match &blocks[1] {
            ContentBlock::ToolResult { content, .. } => match content {
                ToolResultContent::Text(t) => t,
                _ => panic!("expected text"),
            },
            _ => panic!("expected tool result"),
        };
        assert_eq!(small_result, "small");
    }

    #[test]
    fn prune_is_idempotent() {
        use clawde_core::types::{ContentBlock, ToolResultContent};

        let config = ToolResultPrunerConfig::default();
        let big_text = "B".repeat(config.max_chars + 1000);
        let mut msgs = vec![Message::user_blocks(vec![ContentBlock::ToolResult {
            tool_use_id: "t".to_string(),
            content: ToolResultContent::Text(big_text),
            is_error: None,
        }])];

        // First prune.
        let outcome1 = prune_oversized_tool_results(&mut msgs, &config);
        assert!(outcome1.pruned_any);

        // Second prune — already below threshold, no-op.
        let outcome2 = prune_oversized_tool_results(&mut msgs, &config);
        assert!(!outcome2.pruned_any);
        assert_eq!(outcome2.chars_removed, 0);
    }

    #[test]
    fn should_prune_fires_above_75_percent() {
        assert!(should_prune(150_000, 200_000)); // 75%
        assert!(!should_prune(149_999, 200_000)); // below 75%
        assert!(should_prune(200_000, 200_000)); // 100%
        assert!(!should_prune(0, 0)); // no context window
    }
}
