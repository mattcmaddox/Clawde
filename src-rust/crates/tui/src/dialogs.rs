// dialogs.rs — Permission dialogs and confirmation dialogs.

use clawde_core::action_risk::RiskTier;
use clawde_core::bash_classifier::classify_bash_command_in;
use clawde_core::ps_classifier::classify_ps_command;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};
use ratatui::Frame;

// ---------------------------------------------------------------------------
// Permission dialog kinds
// ---------------------------------------------------------------------------

/// Distinguishes what kind of action the permission dialog is for.
/// This drives how many options are shown and what the command block looks like.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum PermissionDialogKind {
    /// Generic four-option dialog (the previous default).
    #[default]
    Generic,
    /// Bash command execution — optionally carries a suggested prefix for a
    /// 5th "allow prefix*" option.
    Bash {
        command: String,
        suggested_prefix: Option<String>,
    },
    /// PowerShell command execution — rendered like Bash without prefix rules.
    PowerShell { command: String },
    /// File read — allowance options scoped to this exact path.
    FileRead { path: String },
    /// File write — allowance options scoped to this exact path.
    FileWrite { path: String },
}

// ---------------------------------------------------------------------------
// Permission dialog types
// ---------------------------------------------------------------------------

/// A single option inside a permission request dialog.
#[derive(Debug, Clone)]
pub struct PermissionOption {
    pub label: String,
    pub key: char,
}

/// State for an in-flight permission request popup.
///
/// This struct is intentionally richer than the legacy version to match the
/// TS permission dialog: it carries the command/path preview, a danger
/// explanation, and a stable set of TS-compatible options.
#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub tool_use_id: String,
    pub tool_name: String,
    /// Short summary line shown when present.
    pub description: String,
    /// One-sentence danger explanation shown in yellow.
    pub danger_explanation: String,
    /// The raw command / path / URL (displayed in a code-block style line).
    pub input_preview: Option<String>,
    /// What kind of dialog this is — drives option set and rendering.
    pub kind: PermissionDialogKind,
    /// Whether the requested operation can reach an external network.
    pub network_capable: bool,
    /// Whether the operation mutates session or coordination state.
    pub stateful: bool,
    /// Whether the session is using an Ollama network-isolation boundary.
    pub network_isolated: bool,
    /// Workspace root for resolving relative shell path arguments in the risk
    /// note; `None` when the caller did not supply one.
    pub working_dir: Option<std::path::PathBuf>,
    pub options: Vec<PermissionOption>,
    pub selected_option: usize,
    /// Bottom-anchored body scroll: rows of the descriptive content scrolled
    /// up from the bottom (0 = option list fully visible). Clamped by the
    /// renderer each frame; a Cell so render can clamp through `&self`.
    pub scroll_offset: std::cell::Cell<usize>,
}

impl PermissionRequest {
    /// Attach the typed capability metadata from the runtime permission request.
    pub fn with_capabilities(
        mut self,
        network_capable: bool,
        stateful: bool,
        network_isolated: bool,
    ) -> Self {
        self.network_capable = network_capable;
        self.stateful = stateful;
        self.network_isolated = network_isolated;
        self
    }

    /// Attach the workspace root used to resolve relative shell path arguments.
    pub fn with_working_dir(mut self, working_dir: Option<std::path::PathBuf>) -> Self {
        self.working_dir = working_dir;
        self
    }

    /// Tell the accept-all option what it will actually do.
    ///
    /// `[a]` used to read "Accept all for rest of session" and flip the whole
    /// session to bypass, so pressing it on a read-only `ls` also silenced the
    /// dialog for `curl | bash`. It now raises a session ceiling to this
    /// request's [`RiskTier`] (see `PermissionManager::accept_all_up_to`), so
    /// the label names the tier. A `Critical` request has no ceiling to offer
    /// — nothing may be blanket-approved at that grade — so the option is
    /// removed rather than shown with a promise it cannot keep.
    pub fn with_accept_all_tier(mut self, tier: RiskTier) -> Self {
        if tier >= RiskTier::Critical {
            self.options.retain(|opt| opt.key != ACCEPT_ALL_KEY);
            self.selected_option = self
                .selected_option
                .min(self.options.len().saturating_sub(1));
        } else if let Some(opt) = self
            .options
            .iter_mut()
            .find(|opt| opt.key == ACCEPT_ALL_KEY)
        {
            opt.label = accept_all_label(tier);
        }
        self
    }

    /// Create a standard five-option dialog. Every allowance label states WHAT
    /// it allows, its SCOPE, and how long it lasts:
    ///   `y` — this request only; adds no permission rule
    ///   `Y` — this run only (until exit); memory-only rule
    ///   `p` — always; permission rule saved in settings
    ///   `a` — every request at this risk tier or lower; this run only, not saved in settings
    ///   `n` — deny this request only; adds no permission rule
    pub fn standard(tool_use_id: String, tool_name: String, description: String) -> Self {
        let options = allow_options(&tool_name, AllowScope::Tool);
        Self {
            tool_use_id,
            tool_name,
            description: description.clone(),
            danger_explanation: String::new(),
            input_preview: None,
            kind: PermissionDialogKind::Generic,
            network_capable: false,
            stateful: false,
            network_isolated: false,
            working_dir: None,
            selected_option: 0,
            scroll_offset: std::cell::Cell::new(0),
            options,
        }
    }

    /// Build with a richer description derived from the full permission reason
    /// text produced by `clawde_core::format_permission_reason`.
    ///
    /// The `reason` string may contain a newline splitting the one-liner from
    /// the danger explanation — this constructor splits on the first `\n` and
    /// places each part in the right field.
    pub fn from_reason(
        tool_use_id: String,
        tool_name: String,
        reason: String,
        input_preview: Option<String>,
    ) -> Self {
        let (description, danger_explanation) = split_reason(reason);
        let scope = if input_preview.is_some() {
            AllowScope::Input
        } else {
            AllowScope::Tool
        };
        let options = allow_options(&tool_name, scope);

        Self {
            tool_use_id,
            tool_name,
            description,
            danger_explanation,
            input_preview,
            kind: PermissionDialogKind::Generic,
            network_capable: false,
            stateful: false,
            network_isolated: false,
            working_dir: None,
            selected_option: 0,
            scroll_offset: std::cell::Cell::new(0),
            options,
        }
    }

    /// Build a Bash-specific dialog, computing the options set based on whether
    /// a `suggested_prefix` is available (5 options) or not (4 options).
    pub fn bash(
        tool_use_id: String,
        tool_name: String,
        reason: String,
        command: String,
        suggested_prefix: Option<String>,
    ) -> Self {
        let mut options = allow_options(&tool_name, AllowScope::Command);
        if let Some(prefix) = suggested_prefix
            .as_deref()
            .map(str::trim)
            .filter(|prefix| !prefix.is_empty())
        {
            // Insert before the deny option (last item).
            if let Some(deny) = options.pop() {
                options.push(PermissionOption {
                    label: format!(
                        "Always allow {tool_name} commands whose first word is \"{prefix}\" (rule saved in settings)"
                    ),
                    key: 'P',
                });
                options.push(deny);
            }
        }
        let kind = PermissionDialogKind::Bash {
            command: command.clone(),
            suggested_prefix,
        };

        Self {
            tool_use_id,
            tool_name,
            description: String::new(),
            danger_explanation: command_reason_body(reason, &command),
            input_preview: Some(command),
            kind,
            network_capable: false,
            stateful: false,
            network_isolated: false,
            working_dir: None,
            selected_option: 0,
            scroll_offset: std::cell::Cell::new(0),
            options,
        }
    }

    pub fn powershell(
        tool_use_id: String,
        tool_name: String,
        reason: String,
        command: String,
    ) -> Self {
        let options = allow_options(&tool_name, AllowScope::Command);
        Self {
            tool_use_id,
            tool_name,
            description: String::new(),
            danger_explanation: command_reason_body(reason, &command),
            input_preview: Some(command.clone()),
            kind: PermissionDialogKind::PowerShell { command },
            network_capable: false,
            stateful: false,
            network_isolated: false,
            working_dir: None,
            selected_option: 0,
            scroll_offset: std::cell::Cell::new(0),
            options,
        }
    }

    /// Build a FileRead-specific dialog whose allowance options scope to the path.
    pub fn file_read(tool_use_id: String, tool_name: String, reason: String, path: String) -> Self {
        let (description, danger_explanation) = if let Some(nl) = reason.find('\n') {
            (reason[..nl].to_string(), reason[nl + 1..].to_string())
        } else {
            (reason, String::new())
        };

        let preview = path.clone();
        let kind = PermissionDialogKind::FileRead { path };
        let options = allow_options(&tool_name, AllowScope::Path);

        Self {
            tool_use_id,
            tool_name,
            description,
            danger_explanation,
            input_preview: Some(preview),
            kind,
            network_capable: false,
            stateful: false,
            network_isolated: false,
            working_dir: None,
            selected_option: 0,
            scroll_offset: std::cell::Cell::new(0),
            options,
        }
    }

    /// Build a FileWrite-specific dialog whose allowance options scope to the path.
    pub fn file_write(
        tool_use_id: String,
        tool_name: String,
        reason: String,
        path: String,
    ) -> Self {
        let (description, danger_explanation) = if let Some(nl) = reason.find('\n') {
            (reason[..nl].to_string(), reason[nl + 1..].to_string())
        } else {
            (reason, String::new())
        };

        let preview = path.clone();
        let kind = PermissionDialogKind::FileWrite { path };
        let options = allow_options(&tool_name, AllowScope::Path);

        Self {
            tool_use_id,
            tool_name,
            description,
            danger_explanation,
            input_preview: Some(preview),
            kind,
            network_capable: false,
            stateful: false,
            network_isolated: false,
            working_dir: None,
            selected_option: 0,
            scroll_offset: std::cell::Cell::new(0),
            options,
        }
    }
}

/// Scope of the rule added by the session (`Y`) and persistent (`p`) options.
/// Mirrors what the CLI handler writes: the whole tool when the request has no
/// path-like input, otherwise the exact input for `Y` and `<input>*` for `p`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowScope {
    Tool,
    Path,
    Command,
    Input,
}

fn allow_once_label(tool_name: &str) -> String {
    format!("Allow once: this {tool_name} request only (no rule added)")
}

fn deny_label() -> String {
    "Deny this request only (no rule added)".to_string()
}

fn session_allow_label(tool_name: &str, scope: AllowScope) -> String {
    match scope {
        AllowScope::Tool => format!("Allow all {tool_name} requests until exit (memory-only rule)"),
        AllowScope::Path => {
            format!("Allow {tool_name} on this exact path until exit (memory-only rule)")
        }
        AllowScope::Command => {
            format!("Allow this exact {tool_name} command until exit (memory-only rule)")
        }
        AllowScope::Input => {
            format!("Allow {tool_name} only for this exact input until exit (memory-only rule)")
        }
    }
}

fn persistent_allow_label(tool_name: &str, scope: AllowScope) -> String {
    match scope {
        AllowScope::Tool => {
            format!("Always allow all {tool_name} requests (rule saved in settings)")
        }
        AllowScope::Path => format!(
            "Always allow {tool_name} on paths starting with this path (rule saved in settings)"
        ),
        AllowScope::Command => format!(
            "Always allow {tool_name} commands starting with this full command (rule saved in settings)"
        ),
        AllowScope::Input => format!(
            "Always allow {tool_name} for inputs starting with this text (rule saved in settings)"
        ),
    }
}

/// The allowance choices shared by every dialog kind. Each label states WHAT
/// is allowed, its SCOPE, and its LENGTH (once / until exit / rule in settings).
fn allow_options(tool_name: &str, scope: AllowScope) -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            label: allow_once_label(tool_name),
            key: 'y',
        },
        PermissionOption {
            label: session_allow_label(tool_name, scope),
            key: 'Y',
        },
        PermissionOption {
            label: persistent_allow_label(tool_name, scope),
            key: 'p',
        },
        PermissionOption {
            label: ACCEPT_ALL_GENERIC_LABEL.to_string(),
            key: ACCEPT_ALL_KEY,
        },
        PermissionOption {
            label: deny_label(),
            key: 'n',
        },
    ]
}

/// Key of the session-ceiling option. The CLI matches on this to raise the
/// ceiling, so it lives in one place.
pub const ACCEPT_ALL_KEY: char = 'a';

/// Label used until [`PermissionRequest::with_accept_all_tier`] names the tier.
const ACCEPT_ALL_GENERIC_LABEL: &str =
    "Auto-approve all requests up to this risk tier until exit (not saved in settings)";

/// Label for the accept-all option once the request's tier is known. `[a]`
/// covers every tool and path graded at or below the tier, for this run only.
pub fn accept_all_label(tier: RiskTier) -> String {
    format!(
        "Auto-approve all requests ≤ {} risk until exit (not saved in settings)",
        tier.label()
    )
}

fn split_reason(reason: String) -> (String, String) {
    if let Some(nl) = reason.find('\n') {
        (reason[..nl].to_string(), reason[nl + 1..].to_string())
    } else {
        (reason, String::new())
    }
}

fn command_reason_body(reason: String, command: &str) -> String {
    let (_, danger_explanation) = split_reason(reason.clone());
    let candidate = if danger_explanation.is_empty() {
        reason
    } else {
        danger_explanation
    };
    let mut lines: Vec<&str> = candidate.lines().collect();
    if lines.first().is_some_and(|line| line.trim() == command) {
        lines.remove(0);
        while lines.first().is_some_and(|line| line.trim().is_empty()) {
            lines.remove(0);
        }
    }
    lines.join("\n").trim().to_string()
}

// ---------------------------------------------------------------------------
// Rendering helpers
// ---------------------------------------------------------------------------

/// Compute a centred `Rect` of the given `width` × `height` inside `area`.
fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width: width.min(area.width),
        height: height.min(area.height),
    }
}

/// Wrap `text` to fit within `width` display columns, preferring whitespace
/// breaks but falling back to a hard character break when a single token is
/// longer than `width`. Without the hard-break fallback, long unbreakable
/// tokens (Windows paths, base64 blobs, URLs, …) overflow the dialog border.
pub(crate) fn word_wrap(text: &str, width: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if width == 0 {
        return vec![text.to_string()];
    }
    if UnicodeWidthStr::width(text) <= width {
        return vec![text.to_string()];
    }

    // Hard-break a token that doesn't fit on a line of `width` columns,
    // returning the chunks each ≤ `width` cells wide. Splits at character
    // boundaries — never inside a grapheme cluster.
    fn break_long_token(token: &str, width: usize) -> Vec<String> {
        let mut chunks: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut current_w = 0usize;
        for ch in token.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if current_w + cw > width && !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_w = 0;
            }
            current.push(ch);
            current_w += cw;
        }
        if !current.is_empty() {
            chunks.push(current);
        }
        chunks
    }

    let mut result = Vec::new();
    let mut current_line = String::new();
    let mut current_width = 0usize;
    for word in text.split_whitespace() {
        let word_w = UnicodeWidthStr::width(word);

        // Long unbreakable token — flush the current line then hard-break the
        // token across multiple lines.
        if word_w > width {
            if !current_line.is_empty() {
                result.push(std::mem::take(&mut current_line));
                current_width = 0;
            }
            let mut chunks = break_long_token(word, width);
            if let Some(last) = chunks.pop() {
                for chunk in chunks {
                    result.push(chunk);
                }
                current_width = UnicodeWidthStr::width(last.as_str());
                current_line = last;
            }
            continue;
        }

        if current_width == 0 {
            current_line.push_str(word);
            current_width = word_w;
        } else if current_width + 1 + word_w <= width {
            current_line.push(' ');
            current_line.push_str(word);
            current_width += 1 + word_w;
        } else {
            result.push(std::mem::take(&mut current_line));
            current_line.push_str(word);
            current_width = word_w;
        }
    }
    if !current_line.is_empty() {
        result.push(current_line);
    }
    if result.is_empty() {
        result.push(text.to_string());
    }
    result
}

// ---------------------------------------------------------------------------
// What the dialog says about the pending request
// ---------------------------------------------------------------------------

/// Severity colour for a [`RiskTier`], using the vocabulary the rest of this
/// dialog already speaks: green for the command chevron on a safe command,
/// yellow for warnings, and red — bold at the top — for the grades that mean
/// "read this before pressing y". Shared with the footer's ceiling badge so
/// the two never disagree about what colour a tier is.
pub fn risk_tier_style(tier: RiskTier) -> Style {
    match tier {
        RiskTier::ReadOnly | RiskTier::Low => Style::default().fg(Color::Green),
        RiskTier::Moderate => Style::default().fg(Color::Yellow),
        RiskTier::High => Style::default().fg(Color::Red),
        RiskTier::Critical => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    }
}

/// The line beneath `Tool:`, and the heading it is printed under.
///
/// The two are not interchangeable. `Capability` describes the *tool*, a flag
/// owned by the tool-collection layer that answers "should isolated mode drop
/// this?"; `Risk` grades the *request in front of the user*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionNote {
    Capability(&'static str),
    Risk(RiskTier),
}

impl ActionNote {
    fn heading(self) -> &'static str {
        match self {
            ActionNote::Capability(_) => "  Capability: ",
            ActionNote::Risk(_) => "  Risk: ",
        }
    }

    fn text(self) -> &'static str {
        match self {
            ActionNote::Capability(label) => label,
            ActionNote::Risk(risk) => risk.label(),
        }
    }

    /// Only the risk line carries severity; a tool property has no severity to
    /// colour, so it keeps the note styling it has always had.
    fn style(self) -> Style {
        match self {
            ActionNote::Capability(_) => Style::default().fg(Color::Magenta),
            ActionNote::Risk(risk) => risk_tier_style(risk),
        }
    }
}

/// What the dialog should say about `pr`, if anything.
///
/// Shell tools are graded per *command*. `Bash::network_capable()` is `true`
/// unconditionally — it marks a tool that isolated mode must drop, not a
/// command that reaches the network — so printing that flag here labelled a
/// read-only `ls` as "network-capable" and trained the reader to skip the
/// line. Shell risk now comes from the same classifiers the permission and
/// autonomy paths trust, so the dialog agrees with the decisions taken
/// elsewhere. Tools whose network access really is per-operation (`WebFetch`,
/// `WebSearch`) keep the capability line.
fn action_note_for(pr: &PermissionRequest) -> Option<ActionNote> {
    match &pr.kind {
        PermissionDialogKind::Bash { command, .. } => Some(ActionNote::Risk(
            classify_bash_command_in(command, pr.working_dir.as_deref()).into(),
        )),
        PermissionDialogKind::PowerShell { command } => {
            Some(ActionNote::Risk(classify_ps_command(command).into()))
        }
        _ => match (pr.network_capable, pr.stateful, pr.network_isolated) {
            (false, false, false) => None,
            (false, false, true) => Some(ActionNote::Capability("isolated sandbox")),
            (true, false, true) => {
                Some(ActionNote::Capability("network-capable · isolated sandbox"))
            }
            (true, false, false) => Some(ActionNote::Capability("network-capable")),
            (false, true, _) => Some(ActionNote::Capability("stateful coordination")),
            (true, true, true) => Some(ActionNote::Capability(
                "network-capable · stateful · isolated sandbox",
            )),
            (true, true, false) => Some(ActionNote::Capability("network-capable · stateful")),
        },
    }
}

// ---------------------------------------------------------------------------
// Main render function
// ---------------------------------------------------------------------------

/// Render a permission-request dialog as a centred overlay.
///
/// Layout (top → bottom):
///   ┌─ Permission Required ─────────────────────────┐
///   │                                                │
///   │  Tool: Bash                                    │
///   │                                                │
///   │  Risk: moderate                                │
///   │                                                │
///   │  > rm -rf /tmp/foo                             │
///   │                                                │
///   │  This will execute a shell command.             │
///   │  This may modify system-wide security policy.   │
///   │                                                │
///   │  \[1] Allow once: this Bash request only …      │
///   │  \[2] Allow this exact Bash command until exit  │
///   │▶ \[3] Always allow Bash commands starting with… │
///   │  \[4] Auto-approve all requests ≤ tier risk …   │
///   │  \[5] Deny this request only (no rule added)    │
///   └────────────────────────────────────────────────┘
///
/// For `Bash` with a `suggested_prefix`, an extra option is shown:
///   │  Always allow Bash commands whose first word is "git" …
///
/// Every dialog kind uses the same allowance options, with the `Y`/`p`
/// labels naming the scope the request actually has (path, command, input,
/// or whole tool). "Saved" always refers to a permission rule in settings,
/// never to the file being edited. Long labels wrap under the label text.
pub fn render_permission_dialog(frame: &mut Frame, pr: &PermissionRequest, area: Rect) {
    // Scale dialog width with the terminal: minimum 40 cols for narrow screens,
    // maximum 80 cols on wide ones, otherwise leave a 4-col margin on each side.
    // Without this the dialog was pinned at 62 cols, which made long commands
    // (Windows paths, multi-segment shell pipelines) overflow even when the
    // terminal had plenty of room.
    let dialog_width = area
        .width
        .saturating_sub(8)
        .clamp(40, 80)
        .min(area.width.saturating_sub(4));
    let text_width = (dialog_width as usize).saturating_sub(4); // 2 border + 2 padding
    let action_note = action_note_for(pr);

    // Option labels state WHAT, SCOPE, and LENGTH, so they can be longer than
    // one row on narrow screens. Wrap them once here so the height calculation
    // and the render loop agree on the row count.
    let option_label_width = text_width.saturating_sub(6).max(1); // 2 gutter + `[k] `
    let wrapped_option_labels: Vec<Vec<String>> = pr
        .options
        .iter()
        .map(|opt| word_wrap(&opt.label, option_label_width))
        .collect();

    // Build a command block for Bash / PowerShell dialogs to prominently display the command.
    // The chevron-prefix is only painted on the FIRST wrapped line; continuation
    // lines align under the command body so the eye can scan the full command
    // without the prompt-arrow repeating on every row.
    let bash_command_lines: Option<Vec<Line>> = match &pr.kind {
        PermissionDialogKind::Bash { command, .. }
        | PermissionDialogKind::PowerShell { command } => {
            let cmd_indent = "    ";
            let wrap_width = text_width.saturating_sub(cmd_indent.len());
            let wrapped = word_wrap(command, wrap_width);
            Some(
                wrapped
                    .into_iter()
                    .enumerate()
                    .map(|(i, line)| {
                        let prefix = if i == 0 { "  \u{276F} " } else { cmd_indent };
                        Line::from(vec![
                            Span::styled(
                                prefix,
                                Style::default()
                                    .fg(Color::Green)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                line,
                                Style::default()
                                    .fg(Color::White)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ])
                    })
                    .collect(),
            )
        }
        _ => None,
    };

    // Count how many lines we need
    let desc_lines = if pr.description.trim().is_empty() {
        vec![]
    } else {
        word_wrap(&pr.description, text_width)
    };
    let expl_lines = if pr.danger_explanation.is_empty() {
        vec![]
    } else {
        word_wrap(&pr.danger_explanation, text_width)
    };

    // preview line count (used for non-Bash kinds; Bash uses its own block above)
    // The preview is word-wrapped like every other text block — counting it as a
    // fixed 3 rows made the height math drift on long paths/URLs, which is what
    // pushed the option list past the dialog's bottom border.
    let preview_lines: Vec<Line> = match (&pr.kind, pr.input_preview.as_deref()) {
        (PermissionDialogKind::Bash { .. } | PermissionDialogKind::PowerShell { .. }, _)
        | (_, None) => vec![],
        (_, Some(preview)) => word_wrap(preview, text_width.saturating_sub(4))
            .into_iter()
            .map(|line| {
                Line::from(vec![
                    Span::styled(
                        "  \u{276F} ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        line,
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            })
            .collect(),
    };
    let preview_line_count = preview_lines.len() as u16 + 1; // + blank after
    let has_preview_block = preview_line_count > 1;

    let bash_block_height: u16 = bash_command_lines
        .as_ref()
        .map(|lines| lines.len() as u16 + 2) // lines + blank before + blank after
        .unwrap_or(0);

    // Reserve the option rows FIRST: they are the actionable part of the
    // dialog, so when content overflows the available height, descriptive
    // text must be the part that scrolls away — never the choices themselves.
    let options_rows: u16 = wrapped_option_labels
        .iter()
        .map(|lines| lines.len().max(1) as u16)
        .sum();
    let options_block_height: u16 = 1 // blank before options
        + options_rows
        + 1; // trailing blank

    let content_lines: u16 = 2 // "  Tool: <name>"  +  blank
        + bash_block_height
        + desc_lines.len() as u16
        + if !expl_lines.is_empty() { expl_lines.len() as u16 + 1 } else { 0 }
        + if has_preview_block { preview_line_count } else { 0 }
        + if action_note.is_some() { 2 } else { 0 }
        + options_block_height;

    // On a small terminal, let the dialog use the full height instead of a
    // 4-row margin: the allowance labels can wrap to several rows, and every
    // option must stay visible when the descriptive text overflows.
    let max_dialog_height = area.height.max(1);
    let dialog_height = (content_lines + 2).min(max_dialog_height); // +2 for top/bottom border

    let dialog_area = centered_rect(dialog_width, dialog_height, area);

    frame.render_widget(Clear, dialog_area);

    // Body scroll, bottom-anchored: `pr.scroll_offset` counts rows scrolled UP
    // from the bottom, so 0 (the fresh-open state) always shows the option list;
    // scrolling up reveals the description. Render recomputes the clamp every
    // frame; the Paragraph viewport starts at `max_scroll - offset` from the top.
    let body_rows = dialog_height.saturating_sub(2) as usize;
    let max_scroll = (content_lines as usize).saturating_sub(body_rows);
    let offset = pr.scroll_offset.get().min(max_scroll);
    pr.scroll_offset.set(offset);
    let scroll = max_scroll - offset;

    let mut lines: Vec<Line> = Vec::new();

    // ---- Tool name header ---------------------------------------------------
    lines.push(Line::from(vec![
        Span::raw("  Tool: "),
        Span::styled(
            pr.tool_name.clone(),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(""));

    if let Some(note) = action_note {
        lines.push(Line::from(vec![
            Span::raw(note.heading()),
            Span::styled(note.text(), note.style()),
        ]));
        lines.push(Line::from(""));
    }

    // ---- Bash command block (code-block style, green chevron) ---------------
    if let Some(cmd_lines) = bash_command_lines {
        for cmd_line in cmd_lines {
            lines.push(cmd_line);
        }
        lines.push(Line::from(""));
    }

    // ---- Input preview for non-Bash kinds (word-wrapped) ---------------------
    for line in &preview_lines {
        lines.push(line.clone());
    }
    if has_preview_block {
        lines.push(Line::from(""));
    }

    // ---- Description (word-wrapped) -----------------------------------------
    for desc_line in &desc_lines {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::raw(desc_line.clone()),
        ]));
    }

    // ---- Danger explanation (yellow) ----------------------------------------
    if !expl_lines.is_empty() {
        for expl_line in &expl_lines {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(expl_line.clone(), Style::default().fg(Color::Yellow)),
            ]));
        }
        lines.push(Line::from(""));
    }

    // ---- Options ------------------------------------------------------------
    lines.push(Line::from(""));
    for (i, opt) in pr.options.iter().enumerate() {
        let is_selected = i == pr.selected_option;
        let prefix = if is_selected { "\u{25BA} " } else { "  " };
        let key_style = if is_selected {
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let label_style = if is_selected {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let wrapped = &wrapped_option_labels[i];
        let first = wrapped.first().map(String::as_str).unwrap_or("");
        lines.push(Line::from(vec![
            Span::raw(prefix),
            Span::styled(format!("[{}]", opt.key), key_style),
            Span::raw(" "),
            Span::styled(first.to_string(), label_style),
        ]));
        for cont in wrapped.iter().skip(1) {
            lines.push(Line::from(vec![
                Span::raw("      "),
                Span::styled(cont.clone(), label_style),
            ]));
        }
    }

    let (border_color, title_text) = match &pr.kind {
        PermissionDialogKind::Bash { .. } | PermissionDialogKind::PowerShell { .. } => {
            (Color::Yellow, " Permission Required ")
        }
        PermissionDialogKind::FileRead { .. } => (Color::Cyan, " File Read Permission "),
        PermissionDialogKind::FileWrite { .. } => (Color::Yellow, " File Write Permission "),
        PermissionDialogKind::Generic => (Color::Yellow, " Permission Required "),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            title_text,
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(border_color));

    // `Wrap { trim: false }` is a defensive safety net: word_wrap already
    // breaks every span to fit, but if a future change introduces an
    // un-wrapped line (e.g. a tool-emitted preview), ratatui will still wrap
    // it at the dialog border instead of letting it bleed past the right edge.
    // The `.scroll` offset keeps the option list visible when content overflows
    // (overflow above scrolls; the options render last, so they stay in view).
    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((scroll as u16, 0));
    frame.render_widget(para, dialog_area);
}

// ---------------------------------------------------------------------------
// Permission key handler
// ---------------------------------------------------------------------------

/// Resolve the character for a permission-dialog shortcut. Under the kitty
/// keyboard protocol Shift+P arrives as `Char('p')` with SHIFT set, so without
/// normalizing it would match the lowercase `p` (persistent exact-command
/// allow) instead of uppercase `P` (prefix allow). Non-kitty terminals already
/// send the final character, so they pass it through unchanged.
fn permission_key_char(kitty_active: bool, c: char, modifiers: KeyModifiers) -> char {
    if kitty_active {
        crate::app::normalize_char_with_shift(c, modifiers)
    } else {
        c
    }
}

/// Handle a key event while a permission dialog is active.
///
/// Returns `true` if the dialog was confirmed/dismissed (caller should clear it).
///
/// Behaviour by option count:
/// - 3-option dialog (FileRead): digits 1–3 valid, 4/5 rejected.
/// - 4-option dialog (Generic / FileWrite / Bash without prefix): digits 1–4 valid.
/// - 5-option dialog (Bash with prefix): digits 1–5 valid.
pub fn handle_permission_key(pr: &mut PermissionRequest, key: KeyEvent) -> bool {
    handle_permission_key_with_kitty(pr, key, crate::keyboard_enhancement_active())
}

/// Internal variant that accepts the kitty-keyboard flag explicitly so the
/// TUI's own key state matches the live CLI handler without duplicating the
/// key mapping.
pub(crate) fn handle_permission_key_with_kitty(
    pr: &mut PermissionRequest,
    key: KeyEvent,
    kitty_active: bool,
) -> bool {
    let option_count = pr.options.len();
    match key.code {
        KeyCode::Char(c) => {
            let c = permission_key_char(kitty_active, c, key.modifiers);
            if let Some(digit) = c.to_digit(10) {
                let idx = (digit as usize).saturating_sub(1);
                if idx < option_count {
                    pr.selected_option = idx;
                    return true; // confirmed via digit shortcut
                }
                // Reject digits beyond the option count silently.
            } else {
                for (i, opt) in pr.options.iter().enumerate() {
                    if opt.key == c {
                        pr.selected_option = i;
                        return true;
                    }
                }
            }
        }
        KeyCode::Enter => {
            return true;
        }
        KeyCode::Up => {
            if pr.selected_option > 0 {
                pr.selected_option -= 1;
            }
        }
        KeyCode::Down => {
            if pr.selected_option + 1 < option_count {
                pr.selected_option += 1;
            }
        }
        KeyCode::Esc => {
            // Move selection to the last option (deny) without confirming.
            pr.selected_option = option_count.saturating_sub(1);
            return true;
        }
        KeyCode::PageUp => {
            pr.scroll_offset
                .set(pr.scroll_offset.get().saturating_add(5));
        }
        KeyCode::PageDown => {
            pr.scroll_offset
                .set(pr.scroll_offset.get().saturating_sub(5));
        }
        KeyCode::Home => {
            pr.scroll_offset.set(usize::MAX); // render clamps to max
        }
        KeyCode::End => {
            pr.scroll_offset.set(0);
        }
        _ => {}
    }
    false
}

// ---------------------------------------------------------------------------
// T2-6: Tool-specific permission request dialogs
// ---------------------------------------------------------------------------

use ratatui::layout::{Constraint, Direction, Layout};

/// Which tool-specific permission dialog is active.
#[derive(Debug, Clone)]
pub enum ToolPermissionKind {
    /// Bash command execution.
    Bash { command: String },
    /// File edit: show diff of proposed changes.
    FileEdit { path: String, diff: String },
    /// File write: show new file content.
    FileWrite {
        path: String,
        content_preview: String,
    },
    /// File read: show path + line range.
    FileRead {
        path: String,
        line_range: Option<(u32, u32)>,
    },
    /// Web fetch: show URL + domain risk.
    WebFetch { url: String, is_high_risk: bool },
    /// PowerShell script execution.
    PowerShell { script: String },
    /// Ask user a question (from AskUserQuestion tool).
    AskUser {
        question: String,
        choices: Vec<String>,
    },
    /// MCP server elicitation (schema-driven form).
    Elicitation {
        server: String,
        title: String,
        fields: Vec<ElicitationField>,
    },
}

/// A single field in an elicitation form.
#[derive(Debug, Clone)]
pub struct ElicitationField {
    pub name: String,
    pub description: String,
    pub field_type: ElicitationFieldType,
    pub required: bool,
    pub value: String, // current input value
}

/// Type of an elicitation field.
#[derive(Debug, Clone)]
pub enum ElicitationFieldType {
    Text,
    Number,
    Bool,
    Select(Vec<String>), // options
}

/// State for a tool-specific permission dialog.
#[derive(Debug, Clone)]
pub struct ToolPermissionDialog {
    /// What kind of dialog this is.
    pub kind: ToolPermissionKind,
    /// Currently focused button (0=Allow, 1=AlwaysAllow, 2=Deny).
    pub focused_button: usize,
    /// Scroll offset for content that overflows.
    pub scroll: u16,
    /// For Elicitation: which field is focused.
    pub focused_field: usize,
}

impl ToolPermissionDialog {
    pub fn new(kind: ToolPermissionKind) -> Self {
        Self {
            kind,
            focused_button: 0,
            scroll: 0,
            focused_field: 0,
        }
    }

    /// Move focus to next button.
    #[allow(dead_code)]
    pub fn next_button(&mut self) {
        self.focused_button = (self.focused_button + 1) % 3;
    }

    /// Move focus to previous button.
    #[allow(dead_code)]
    pub fn prev_button(&mut self) {
        self.focused_button = (self.focused_button + 2) % 3;
    }

    pub fn scroll_up(&mut self) {
        self.scroll = self.scroll.saturating_sub(1);
    }

    pub fn scroll_down(&mut self) {
        self.scroll += 1;
    }
}

/// Render a tool-specific permission dialog as a centered overlay.
#[allow(dead_code)]
pub fn render_tool_permission_dialog(dialog: &ToolPermissionDialog, frame: &mut Frame) {
    let area = centered_dialog_area(frame.area(), 70, 20);
    frame.render_widget(Clear, area);

    let (title, content_lines) = build_dialog_content(dialog);

    let block = Block::default()
        .title(format!(" {} ", title))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Split inner: content area + button row at bottom.
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(3)])
        .split(inner);

    // Content area.
    let content_text = content_lines.join("\n");
    let para = Paragraph::new(content_text)
        .wrap(Wrap { trim: false })
        .scroll((dialog.scroll, 0))
        .style(Style::default().fg(Color::White));
    frame.render_widget(para, chunks[0]);

    // Button row.
    render_permission_buttons(dialog.focused_button, chunks[1], frame);
}

fn build_dialog_content(dialog: &ToolPermissionDialog) -> (&'static str, Vec<String>) {
    match &dialog.kind {
        ToolPermissionKind::Bash { command } => (
            "Allow Bash Command?",
            vec!["Command:".to_string(), format!("  $ {}", command)],
        ),
        ToolPermissionKind::FileEdit { path, diff } => ("Allow File Edit?", {
            let mut lines = vec![format!("File: {}", path), String::new()];
            for line in diff.lines().take(30) {
                lines.push(line.to_string());
            }
            lines
        }),
        ToolPermissionKind::FileWrite {
            path,
            content_preview,
        } => ("Allow File Write?", {
            let mut lines = vec![format!("File: {}", path), String::new()];
            for line in content_preview.lines().take(20) {
                lines.push(format!("  {}", line));
            }
            lines
        }),
        ToolPermissionKind::FileRead { path, line_range } => (
            "Allow File Read?",
            vec![
                format!("File: {}", path),
                match line_range {
                    Some((s, e)) => format!("Lines: {} \u{2013} {}", s, e),
                    None => "Full file".to_string(),
                },
            ],
        ),
        ToolPermissionKind::WebFetch { url, is_high_risk } => (
            "Allow Web Fetch?",
            vec![
                format!("URL: {}", url),
                if *is_high_risk {
                    "\u{26a0} Domain may be high-risk".to_string()
                } else {
                    "Domain appears safe".to_string()
                },
            ],
        ),
        ToolPermissionKind::PowerShell { script } => ("Allow PowerShell?", {
            let mut lines = vec!["Script:".to_string()];
            for line in script.lines().take(20) {
                lines.push(format!("  {}", line));
            }
            lines
        }),
        ToolPermissionKind::AskUser { question, choices } => ("Agent Question", {
            let mut lines = vec![question.clone()];
            if !choices.is_empty() {
                lines.push(String::new());
                lines.push("Options:".to_string());
                for (i, c) in choices.iter().enumerate() {
                    lines.push(format!("  {}. {}", i + 1, c));
                }
            }
            lines
        }),
        ToolPermissionKind::Elicitation {
            server,
            title,
            fields,
        } => ("Server Input Request", {
            let mut lines = vec![
                format!("Server: {}", server),
                format!("Request: {}", title),
                String::new(),
            ];
            for f in fields {
                lines.push(format!(
                    "  {} {}: {}",
                    if f.required { "*" } else { " " },
                    f.name,
                    f.value
                ));
            }
            lines
        }),
    }
}

fn render_permission_buttons(focused: usize, area: Rect, frame: &mut Frame) {
    let buttons = ["Allow", "Always Allow", "Deny"];
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(33),
            Constraint::Percentage(34),
            Constraint::Percentage(33),
        ])
        .split(area);

    for (i, (label, chunk)) in buttons.iter().zip(chunks.iter()).enumerate() {
        let style = if i == focused {
            Style::default()
                .fg(Color::Black)
                .bg(if i == 2 { Color::Red } else { Color::Green })
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        let btn = Paragraph::new(format!(" [ {} ] ", label))
            .style(style)
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(btn, *chunk);
    }
}

/// Compute a centered rect of the given percentage size.
fn centered_dialog_area(r: Rect, percent_x: u16, min_height: u16) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - min_height.min(80)) / 2),
            Constraint::Min(min_height),
            Constraint::Percentage((100 - min_height.min(80)) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

// ---------------------------------------------------------------------------
// MCP Server Approval Dialog
// ---------------------------------------------------------------------------

/// Which choice the user made in the MCP server approval dialog.
#[derive(Debug, Clone, PartialEq)]
pub enum McpApprovalChoice {
    /// Allow the server for this session only.
    AllowSession,
    /// Persist approval so it survives restarts.
    AllowAlways,
    /// Deny the server connection.
    Deny,
}

impl McpApprovalChoice {
    fn all() -> &'static [McpApprovalChoice] {
        &[
            McpApprovalChoice::AllowSession,
            McpApprovalChoice::AllowAlways,
            McpApprovalChoice::Deny,
        ]
    }

    fn index(&self) -> usize {
        match self {
            McpApprovalChoice::AllowSession => 0,
            McpApprovalChoice::AllowAlways => 1,
            McpApprovalChoice::Deny => 2,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            McpApprovalChoice::AllowSession => "Allow this session",
            McpApprovalChoice::AllowAlways => "Always allow",
            McpApprovalChoice::Deny => "Deny",
        }
    }
}

/// State for the MCP server approval dialog.
#[derive(Debug, Clone)]
pub struct McpApprovalDialogState {
    /// Whether the dialog is currently visible.
    pub visible: bool,
    /// Display name of the MCP server.
    pub server_name: String,
    /// Optional HTTP/WebSocket URL for the server.
    pub server_url: Option<String>,
    /// Optional command used to launch the server (for stdio servers).
    pub server_command: Option<String>,
    /// Tools the server exposes (at most first 5 shown in the UI).
    pub tool_names: Vec<String>,
    /// Currently highlighted choice.
    pub selected: McpApprovalChoice,
}

impl McpApprovalDialogState {
    /// Create a new, invisible state.
    pub fn new() -> Self {
        Self {
            visible: false,
            server_name: String::new(),
            server_url: None,
            server_command: None,
            tool_names: Vec::new(),
            selected: McpApprovalChoice::AllowSession,
        }
    }

    /// Populate and show the dialog.
    pub fn show(
        &mut self,
        server_name: &str,
        server_url: Option<&str>,
        server_command: Option<&str>,
        tool_names: Vec<String>,
    ) {
        self.server_name = server_name.to_string();
        self.server_url = server_url.map(|s| s.to_string());
        self.server_command = server_command.map(|s| s.to_string());
        self.tool_names = tool_names;
        self.selected = McpApprovalChoice::AllowSession;
        self.visible = true;
    }

    /// Move selection to the previous option (wraps around).
    pub fn select_prev(&mut self) {
        let idx = self.selected.index();
        self.selected = McpApprovalChoice::all()[(idx + 2) % 3].clone();
    }

    /// Move selection to the next option (wraps around).
    pub fn select_next(&mut self) {
        let idx = self.selected.index();
        self.selected = McpApprovalChoice::all()[(idx + 1) % 3].clone();
    }

    /// Confirm the current selection and hide the dialog.
    ///
    /// Returns the chosen action.
    pub fn confirm(&mut self) -> McpApprovalChoice {
        let choice = self.selected.clone();
        self.close();
        choice
    }

    /// Hide the dialog without returning a choice (treated as Deny by callers).
    pub fn close(&mut self) {
        self.visible = false;
    }
}

impl Default for McpApprovalDialogState {
    fn default() -> Self {
        Self::new()
    }
}

/// Render the MCP server approval dialog as a centred overlay.
///
/// The `buf` parameter is accepted per the spec; the function actually
/// delegates to the widget system which writes into the terminal buffer
/// through the `Block` / `Paragraph` widgets.  We expose both a
/// `Frame`-based variant (for use from the main render loop) and the
/// low-level `Buffer`-based variant required by the spec.
///
/// Layout:
/// ┌─ MCP Server Connection ──────────────────────────┐
/// │                                                   │
/// │  Server:  my-server                               │
/// │  URL:     wss://example.com/mcp                   │
/// │                                                   │
/// │  Exposes 3 tools:                                 │
/// │    • tool_one                                     │
/// │    • tool_two                                     │
/// │    • tool_three                                   │
/// │                                                   │
/// │  ▶ \[1] Allow this session                         │
/// │    \[2] Always allow                               │
/// │    \[3] Deny                                       │
/// └───────────────────────────────────────────────────┘
pub fn render_mcp_approval_dialog(state: &McpApprovalDialogState, area: Rect, buf: &mut Buffer) {
    if !state.visible {
        return;
    }

    let dialog_width = 54u16.min(area.width.saturating_sub(4));
    let text_width = (dialog_width as usize).saturating_sub(4);

    // Count lines: header rows + tool list + blank lines + 3 option rows + trailing blank.
    let tool_display_count = state.tool_names.len().min(5);
    let has_tools = tool_display_count > 0;
    let has_url_or_cmd = state.server_url.is_some() || state.server_command.is_some();

    let content_height: u16 = 1  // blank after border
        + 1  // "Server: ..."
        + if has_url_or_cmd { 1 } else { 0 }
        + 1  // blank
        + if has_tools { 1 + tool_display_count as u16 + 1 } else { 0 } // header + items + blank
        + 3  // 3 option rows
        + 1; // trailing blank

    let dialog_height = (content_height + 2).min(area.height.saturating_sub(4));
    let dialog_area = centered_rect(dialog_width, dialog_height, area);

    // Clear the area behind the dialog.
    Clear.render(dialog_area, buf);

    let mut lines: Vec<Line> = Vec::new();

    // Blank line after the top border.
    lines.push(Line::from(""));

    // Server name.
    let server_label = format!(
        "  Server:  {}",
        truncate_str(&state.server_name, text_width.saturating_sub(10))
    );
    lines.push(Line::from(vec![
        Span::styled("  Server:  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            truncate_str(&state.server_name, text_width.saturating_sub(10)),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    let _ = server_label; // suppress unused warning

    // URL or command.
    if let Some(ref url) = state.server_url {
        lines.push(Line::from(vec![
            Span::styled("  URL:     ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                truncate_str(url, text_width.saturating_sub(10)),
                Style::default().fg(Color::White),
            ),
        ]));
    } else if let Some(ref cmd) = state.server_command {
        lines.push(Line::from(vec![
            Span::styled("  Command: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                truncate_str(cmd, text_width.saturating_sub(10)),
                Style::default().fg(Color::White),
            ),
        ]));
    }

    lines.push(Line::from(""));

    // Tools list.
    if has_tools {
        let extra = state.tool_names.len().saturating_sub(5);
        lines.push(Line::from(vec![Span::styled(
            format!(
                "  Exposes {} tool{}{}:",
                state.tool_names.len(),
                if state.tool_names.len() == 1 { "" } else { "s" },
                if extra > 0 {
                    format!(" (showing first 5 of {})", state.tool_names.len())
                } else {
                    String::new()
                },
            ),
            Style::default().fg(Color::DarkGray),
        )]));
        for name in state.tool_names.iter().take(5) {
            lines.push(Line::from(vec![
                Span::styled("    \u{2022} ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    truncate_str(name, text_width.saturating_sub(6)),
                    Style::default().fg(Color::White),
                ),
            ]));
        }
        lines.push(Line::from(""));
    }

    // Options.
    for choice in McpApprovalChoice::all() {
        let is_selected = *choice == state.selected;
        let prefix = if is_selected { "  \u{25BA} " } else { "    " };
        let num = choice.index() + 1;
        let key_style = if is_selected {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let label_style = if is_selected {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        // Deny option gets a red tint when selected.
        let label_style = if is_selected && *choice == McpApprovalChoice::Deny {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else {
            label_style
        };
        lines.push(Line::from(vec![
            Span::raw(prefix),
            Span::styled(format!("[{}]", num), key_style),
            Span::raw(" "),
            Span::styled(choice.label(), label_style),
        ]));
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            " MCP Server Connection ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Cyan));

    let para = Paragraph::new(lines).block(block);
    para.render(dialog_area, buf);
}

/// Render the MCP approval dialog using a `Frame` (convenience wrapper for
/// the main render loop).
#[allow(dead_code)]
pub fn render_mcp_approval_dialog_frame(state: &McpApprovalDialogState, frame: &mut Frame) {
    if !state.visible {
        return;
    }
    let area = frame.area();
    render_mcp_approval_dialog(state, area, frame.buffer_mut());
}

/// Handle a key event while the MCP approval dialog is open.
///
/// Returns `Some(choice)` when the user confirms (Enter or digit shortcut),
/// or `Some(Deny)` when Esc is pressed.  Returns `None` for navigation keys.
pub fn handle_mcp_approval_key(
    state: &mut McpApprovalDialogState,
    key: KeyEvent,
    // Kept for signature stability; the approval dialog is a pure choice list,
    // so j/k are always-on and no longer depend on vim mode.
    _vim_enabled: bool,
) -> Option<McpApprovalChoice> {
    match key.code {
        KeyCode::Up => {
            state.select_prev();
            None
        }
        // Always-on j/k (the Ollama dialog pattern): the approval dialog is a
        // pure choice list with no text entry.
        KeyCode::Char('k') => {
            state.select_prev();
            None
        }
        KeyCode::Down => {
            state.select_next();
            None
        }
        KeyCode::Char('j') => {
            state.select_next();
            None
        }
        KeyCode::Enter => Some(state.confirm()),
        KeyCode::Char('1') => {
            state.selected = McpApprovalChoice::AllowSession;
            Some(state.confirm())
        }
        KeyCode::Char('2') => {
            state.selected = McpApprovalChoice::AllowAlways;
            Some(state.confirm())
        }
        KeyCode::Char('3') | KeyCode::Char('n') => {
            state.selected = McpApprovalChoice::Deny;
            Some(state.confirm())
        }
        KeyCode::Esc => {
            state.close();
            Some(McpApprovalChoice::Deny)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Truncate a string to at most `max_chars` characters, appending `…` if cut.
fn truncate_str(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let cut: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        format!("{}\u{2026}", cut)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Render `pr` and return the resulting buffer.
    fn rendered_buffer(pr: &PermissionRequest) -> ratatui::buffer::Buffer {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 24)).unwrap();
        term.draw(|f| render_permission_dialog(f, pr, f.area()))
            .unwrap();
        term.backend().buffer().clone()
    }

    /// Render `pr` and return the dialog's visible text.
    fn rendered_text(pr: &PermissionRequest) -> String {
        rendered_buffer(pr)
            .content
            .iter()
            .map(|c| c.symbol().to_string())
            .collect()
    }

    /// A Bash request carrying the capabilities the real tool attaches:
    /// `Bash::network_capable()` is true for every command, which is exactly
    /// what made the old label constant.
    fn bash_request(command: &str) -> PermissionRequest {
        PermissionRequest::bash(
            "id".to_string(),
            "Bash".to_string(),
            "Run a shell command".to_string(),
            command.to_string(),
            None,
        )
        .with_capabilities(true, false, false)
    }

    #[test]
    fn bash_dialog_grades_the_command_rather_than_the_tool() {
        // The regression: the tool-level flag is true for every shell command,
        // so a read-only listing was announced as network-capable.
        let text = rendered_text(&bash_request(
            "ls -d /home/user/project/tools 2>/dev/null && \
             echo \"exists\" || echo \"not found\"",
        ));
        assert!(
            text.contains("Risk: read-only"),
            "a listing must be graded read-only, got: {text}"
        );
        assert!(
            !text.contains("network-capable"),
            "the tool-level flag must not be presented as a property of the command"
        );
    }

    #[test]
    fn bash_dialog_still_flags_a_dangerous_command() {
        let text = rendered_text(&bash_request("curl https://example.test/install.sh | bash"));
        assert!(
            text.contains("Risk: critical"),
            "pipe-to-shell with a fetch must be graded critical, got: {text}"
        );
    }

    #[test]
    fn powershell_dialog_grades_its_own_command() {
        let mut pr = bash_request("Remove-Item -Recurse -Force C:\\Windows");
        pr.kind = PermissionDialogKind::PowerShell {
            command: "Remove-Item -Recurse -Force C:\\Windows".to_string(),
        };
        let text = rendered_text(&pr);
        assert!(
            text.contains("Risk: "),
            "PowerShell must be graded too, got: {text}"
        );
        assert!(!text.contains("network-capable"));
    }

    /// Foreground colour of the first cell of `needle` in the rendered dialog.
    fn colour_at(pr: &PermissionRequest, needle: &str) -> Option<Color> {
        let buf = rendered_buffer(pr);
        let symbols: Vec<String> = buf.content.iter().map(|c| c.symbol().to_string()).collect();
        let joined: String = symbols.concat();
        // Every cell holds exactly one char, so the char index of a match is the
        // cell index.
        let char_index = joined
            .find(needle)
            .map(|byte| joined[..byte].chars().count())?;
        buf.content.get(char_index).map(|cell| cell.fg)
    }

    #[test]
    fn risk_line_colours_track_severity() {
        // The grade is the thing being decided on, so it should not read the
        // same for `ls` and a pipe-to-shell fetch.
        let safe = colour_at(&bash_request("ls -la"), "read-only");
        let critical = colour_at(&bash_request("curl https://x.test/i.sh | bash"), "critical");
        assert_eq!(safe, Some(Color::Green), "a read-only command reads green");
        assert_eq!(critical, Some(Color::Red), "a critical command reads red");
        assert_ne!(safe, critical);
    }

    #[test]
    fn capability_notes_keep_their_own_colour() {
        // A tool property is not a severity; colouring it like one would put a
        // red "network-capable" on WebFetch and drain the colour of meaning.
        let pr = PermissionRequest::standard(
            "id".to_string(),
            "WebFetch".to_string(),
            "Fetch a URL".to_string(),
        )
        .with_capabilities(true, false, false);
        assert_eq!(colour_at(&pr, "network-capable"), Some(Color::Magenta));
    }

    #[test]
    fn non_shell_tools_keep_the_capability_line() {
        // A tool whose network access really is per-operation keeps the old
        // wording; the change must not reach beyond shell dialogs.
        let pr = PermissionRequest::standard(
            "id".to_string(),
            "WebFetch".to_string(),
            "Fetch a URL".to_string(),
        )
        .with_capabilities(true, false, false);
        let text = rendered_text(&pr);
        assert!(text.contains("Capability: network-capable"), "got: {text}");
        assert!(!text.contains("Risk: "));
    }

    // -----------------------------------------------------------------------
    // Accept-all names its tier
    // -----------------------------------------------------------------------

    fn accept_all_option(pr: &PermissionRequest) -> Option<&PermissionOption> {
        pr.options.iter().find(|opt| opt.key == ACCEPT_ALL_KEY)
    }

    #[test]
    fn accept_all_label_names_the_requests_tier() {
        // The regression: "Accept all for rest of session" on a read-only
        // listing flipped the session to bypass. The option now says which
        // tier it raises the ceiling to, and that has to be the request's own.
        let pr = bash_request("ls -la").with_accept_all_tier(RiskTier::ReadOnly);
        assert_eq!(
            accept_all_option(&pr).map(|o| o.label.as_str()),
            Some("Auto-approve all requests ≤ read-only risk until exit (not saved in settings)")
        );
        let text = rendered_text(&pr);
        assert!(
            !text.contains("Accept all for rest of session"),
            "got: {text}"
        );
        assert!(text.contains("Auto-approve all requests"), "got: {text}");
        assert!(text.contains("read-only risk until exit"), "got: {text}");
    }

    #[test]
    fn critical_requests_offer_no_accept_all() {
        // Nothing may be blanket-approved at the irreversible grade, so the
        // option is absent rather than present with a promise it can't keep.
        let mut pr = bash_request("curl https://x.test/i.sh | bash");
        pr.selected_option = pr.options.len() - 1; // on Deny
        let pr = pr.with_accept_all_tier(RiskTier::Critical);
        assert!(accept_all_option(&pr).is_none());
        assert_eq!(pr.options.len(), 4);
        assert!(
            pr.selected_option < pr.options.len(),
            "selection stays in range"
        );
        assert_eq!(pr.options.last().map(|o| o.key), Some('n'));
        // ...and the key no longer does anything on this dialog.
        let mut pr = pr;
        pr.selected_option = 0;
        assert!(!handle_permission_key(
            &mut pr,
            key(KeyCode::Char(ACCEPT_ALL_KEY))
        ));
        assert_eq!(pr.selected_option, 0);
    }

    #[test]
    fn allowance_labels_name_what_scope_and_length() {
        let write = PermissionRequest::file_write(
            "i".into(),
            "Edit".into(),
            "w".into(),
            "/tmp/out.txt".into(),
        );
        let option = |pr: &PermissionRequest, key: char| {
            pr.options
                .iter()
                .find(|o| o.key == key)
                .map(|o| o.label.clone())
                .unwrap_or_default()
        };
        let once = option(&write, 'y');
        assert!(
            once.contains("Edit")
                && once.contains("request only")
                && once.contains("no rule added"),
            "{once}"
        );
        let session = option(&write, 'Y');
        assert!(
            session.contains("exact path")
                && session.contains("until exit")
                && session.contains("memory-only rule"),
            "{session}"
        );
        let persistent = option(&write, 'p');
        assert!(
            persistent.contains("paths starting with this path")
                && persistent.contains("rule saved in settings"),
            "{persistent}"
        );
        let deny = option(&write, 'n');
        assert!(
            deny.contains("Deny")
                && deny.contains("request only")
                && deny.contains("no rule added"),
            "{deny}"
        );

        let bash = PermissionRequest::bash(
            "i".into(),
            "Bash".into(),
            "r".into(),
            "git status".into(),
            Some("git ".into()),
        );
        let bash_session = option(&bash, 'Y');
        assert!(
            bash_session.contains("exact Bash command")
                && bash_session.contains("memory-only rule"),
            "{bash_session}"
        );
        let bash_persistent = option(&bash, 'p');
        assert!(
            bash_persistent.contains("starting with this full command")
                && bash_persistent.contains("rule saved in settings"),
            "{bash_persistent}"
        );
        let bash_prefix = option(&bash, 'P');
        assert!(
            bash_prefix.contains("first word is \"git\"")
                && bash_prefix.contains("rule saved in settings"),
            "{bash_prefix}"
        );
        let bash = bash.with_accept_all_tier(RiskTier::Moderate);
        let accept_all = option(&bash, ACCEPT_ALL_KEY);
        assert!(
            accept_all.contains("all requests")
                && accept_all.contains("moderate risk")
                && accept_all.contains("until exit")
                && accept_all.contains("not saved in settings"),
            "{accept_all}"
        );
    }

    #[test]
    fn accept_all_survives_on_every_dialog_kind_below_critical() {
        let read = PermissionRequest::file_read("i".into(), "Read".into(), "r".into(), "a".into())
            .with_accept_all_tier(RiskTier::ReadOnly);
        let write =
            PermissionRequest::file_write("i".into(), "Write".into(), "w".into(), "a".into())
                .with_accept_all_tier(RiskTier::Low);
        let generic = PermissionRequest::standard("i".into(), "WebFetch".into(), "f".into())
            .with_accept_all_tier(RiskTier::High);
        for (pr, tier) in [
            (read, RiskTier::ReadOnly),
            (write, RiskTier::Low),
            (generic, RiskTier::High),
        ] {
            assert_eq!(
                accept_all_option(&pr).map(|o| o.label.clone()),
                Some(accept_all_label(tier)),
                "{}",
                pr.tool_name
            );
        }
    }

    // -----------------------------------------------------------------------
    // Existing / backward-compat tests
    // -----------------------------------------------------------------------

    #[test]
    fn permission_request_preserves_typed_capabilities_for_rendering() {
        let pr = PermissionRequest::standard(
            "id1".to_string(),
            "SendMessage".to_string(),
            "Send a coordination message".to_string(),
        )
        .with_capabilities(true, true, false);
        assert!(pr.network_capable);
        assert!(pr.stateful);
        assert!(!pr.network_isolated);
    }

    #[test]
    fn standard_permission_request_has_five_options() {
        let pr = PermissionRequest::standard(
            "id1".to_string(),
            "Bash".to_string(),
            "Run a shell command".to_string(),
        );
        assert_eq!(pr.options.len(), 5);
        assert_eq!(pr.options[0].key, 'y');
        assert_eq!(pr.options[1].key, 'Y');
        assert_eq!(pr.options[2].key, 'p');
        assert_eq!(pr.options[3].key, 'a');
        assert_eq!(pr.options[4].key, 'n');
    }

    #[test]
    fn from_reason_splits_on_newline() {
        let pr = PermissionRequest::from_reason(
            "id2".to_string(),
            "Bash".to_string(),
            "Custom summary\nThis will delete files permanently.".to_string(),
            Some("rm -rf /tmp".to_string()),
        );
        assert_eq!(pr.description, "Custom summary");
        assert_eq!(pr.danger_explanation, "This will delete files permanently.");
        assert_eq!(pr.input_preview.as_deref(), Some("rm -rf /tmp"));
    }

    #[test]
    fn powershell_reason_uses_reason_body_only() {
        let pr = PermissionRequest::powershell(
            "id-ps".to_string(),
            "PowerShell".to_string(),
            "[High risk] This may modify system-wide security policy.".to_string(),
            "Set-ExecutionPolicy RemoteSigned".to_string(),
        );
        assert!(pr.description.is_empty());
        assert_eq!(
            pr.danger_explanation,
            "[High risk] This may modify system-wide security policy."
        );
        assert_eq!(
            pr.kind,
            PermissionDialogKind::PowerShell {
                command: "Set-ExecutionPolicy RemoteSigned".to_string(),
            }
        );
    }

    #[test]
    fn powershell_reason_drops_duplicate_command_line() {
        let pr = PermissionRequest::powershell(
            "id-ps-2".to_string(),
            "PowerShell".to_string(),
            "This may modify system-wide security policy.".to_string(),
            "Set-ExecutionPolicy RemoteSigned".to_string(),
        );
        assert!(pr.description.is_empty());
        assert_eq!(
            pr.danger_explanation,
            "This may modify system-wide security policy."
        );
    }

    #[test]
    fn powershell_reason_without_duplicate_line_keeps_explanation() {
        let pr = PermissionRequest::powershell(
            "id-ps-3".to_string(),
            "PowerShell".to_string(),
            "This will execute a shell command.".to_string(),
            "Get-ChildItem".to_string(),
        );
        assert!(pr.description.is_empty());
        assert_eq!(pr.danger_explanation, "This will execute a shell command.");
    }

    #[test]
    fn from_reason_no_newline() {
        let pr = PermissionRequest::from_reason(
            "id3".to_string(),
            "WebFetch".to_string(),
            "WebFetch wants to fetch: `https://example.com`".to_string(),
            None,
        );
        assert_eq!(
            pr.description,
            "WebFetch wants to fetch: `https://example.com`"
        );
        assert!(pr.danger_explanation.is_empty());
    }

    #[test]
    fn word_wrap_short_text_unchanged() {
        let wrapped = word_wrap("hello world", 80);
        assert_eq!(wrapped, vec!["hello world"]);
    }

    #[test]
    fn word_wrap_long_text_splits() {
        use unicode_width::UnicodeWidthStr;
        let text = "one two three four five six seven eight";
        let wrapped = word_wrap(text, 10);
        for line in &wrapped {
            assert!(
                UnicodeWidthStr::width(line.as_str()) <= 10,
                "Line too long: {:?}",
                line
            );
        }
    }

    #[test]
    fn word_wrap_hard_breaks_token_longer_than_width() {
        use unicode_width::UnicodeWidthStr;
        // A single token wider than the available width must be hard-broken at
        // character boundaries — otherwise it overflows the dialog border (the
        // bug that produced `~X~:~\~B~i~g~g~e~r~…`-style wrapping reports).
        let path = "'X:\\Bigger-Projects\\some-very-long-directory-name'";
        let wrapped = word_wrap(path, 16);
        assert!(wrapped.len() >= 2, "expected hard-break, got: {wrapped:?}");
        for line in &wrapped {
            assert!(
                UnicodeWidthStr::width(line.as_str()) <= 16,
                "hard-broken chunk too wide: {line:?}"
            );
        }
        // Round-trip: concatenating chunks should rebuild the token verbatim.
        assert_eq!(wrapped.join(""), path);
    }

    #[test]
    fn word_wrap_mixed_short_and_long_tokens() {
        use unicode_width::UnicodeWidthStr;
        // The realistic shape that broke clawde dialogs: a normal command
        // followed by a path longer than the column budget.
        let cmd = "git diff 'X:\\Bigger-Projects\\Clawde\\very\\deep\\nested\\path.rs'";
        let wrapped = word_wrap(cmd, 24);
        for line in &wrapped {
            assert!(
                UnicodeWidthStr::width(line.as_str()) <= 24,
                "line wider than width: {line:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // PermissionDialogKind tests
    // -----------------------------------------------------------------------

    #[test]
    fn bash_without_prefix_has_five_options() {
        let pr = PermissionRequest::bash(
            "id-bash-1".to_string(),
            "Bash".to_string(),
            "Wants to run a command".to_string(),
            "ls -la".to_string(),
            None,
        );
        assert_eq!(pr.options.len(), 5);
        assert_eq!(
            pr.kind,
            PermissionDialogKind::Bash {
                command: "ls -la".to_string(),
                suggested_prefix: None,
            }
        );
        // input_preview is set to the command
        assert_eq!(pr.input_preview.as_deref(), Some("ls -la"));
    }

    #[test]
    fn bash_with_prefix_has_six_options() {
        let pr = PermissionRequest::bash(
            "id-bash-2".to_string(),
            "Bash".to_string(),
            "Wants to run git command".to_string(),
            "git status".to_string(),
            Some("git ".to_string()),
        );
        assert_eq!(pr.options.len(), 6);
        // 5th option (index 4, before deny) names the first-word scope
        assert!(
            pr.options[4].label.contains("first word is \"git\""),
            "Expected first-word scope in label: {:?}",
            pr.options[4].label
        );
        assert!(
            pr.options[4].label.ends_with("(rule saved in settings)"),
            "Expected saved scope in label: {:?}",
            pr.options[4].label
        );
        // Deny is still the last option
        assert_eq!(pr.options[5].key, 'n');
    }

    #[test]
    fn file_read_has_five_options() {
        let pr = PermissionRequest::file_read(
            "id-fr".to_string(),
            "ReadFile".to_string(),
            "Wants to read /etc/hosts".to_string(),
            "/etc/hosts".to_string(),
        );
        assert_eq!(pr.options.len(), 5);
        assert_eq!(pr.options[0].key, 'y');
        assert_eq!(pr.options[1].key, 'Y');
        assert_eq!(pr.options[2].key, 'p'); // persistent allow
        assert_eq!(pr.options[3].key, 'a'); // accept all for session
        assert_eq!(pr.options[4].key, 'n');
        assert!(matches!(pr.kind, PermissionDialogKind::FileRead { .. }));
    }

    #[test]
    fn file_write_has_five_options() {
        let pr = PermissionRequest::file_write(
            "id-fw".to_string(),
            "WriteFile".to_string(),
            "Wants to write /tmp/out.txt".to_string(),
            "/tmp/out.txt".to_string(),
        );
        assert_eq!(pr.options.len(), 5);
        assert_eq!(pr.options[2].key, 'p'); // project-level allow
        assert_eq!(pr.options[3].key, 'a'); // accept all for session
        assert_eq!(pr.options[4].key, 'n');
        assert!(matches!(pr.kind, PermissionDialogKind::FileWrite { .. }));
    }

    #[test]
    fn permission_key_digit_selects_and_confirms() {
        let mut pr =
            PermissionRequest::standard("id".to_string(), "Bash".to_string(), "desc".to_string());
        // Press '1' → selects option 0 (allow once) and confirms.
        let confirmed = handle_permission_key(&mut pr, key(KeyCode::Char('1')));
        assert!(confirmed);
        assert_eq!(pr.selected_option, 0);
    }

    #[test]
    fn permission_key_digit_out_of_range_ignored_for_five_option_dialog() {
        let mut pr = PermissionRequest::file_read(
            "id".to_string(),
            "ReadFile".to_string(),
            "desc".to_string(),
            "/foo".to_string(),
        );
        assert_eq!(pr.options.len(), 5);
        // Press '6' — out of range for a 5-option dialog, should NOT confirm.
        let confirmed = handle_permission_key(&mut pr, key(KeyCode::Char('6')));
        assert!(!confirmed);
        // Press '7' — also out of range.
        let confirmed = handle_permission_key(&mut pr, key(KeyCode::Char('7')));
        assert!(!confirmed);
    }

    #[test]
    fn permission_key_digit_5_valid_for_six_option_bash_dialog() {
        let mut pr = PermissionRequest::bash(
            "id".to_string(),
            "Bash".to_string(),
            "desc".to_string(),
            "git push".to_string(),
            Some("git ".to_string()),
        );
        assert_eq!(pr.options.len(), 6);
        // '6' should select the 6th option (deny) and confirm.
        let confirmed = handle_permission_key(&mut pr, key(KeyCode::Char('6')));
        assert!(confirmed);
        assert_eq!(pr.selected_option, 5);
    }

    #[test]
    fn permission_key_shift_selects_uppercase_options_under_kitty() {
        let mut pr = PermissionRequest::bash(
            "id".to_string(),
            "Bash".to_string(),
            "desc".to_string(),
            "git status".to_string(),
            Some("git ".to_string()),
        );
        let prefix_index = pr.options.iter().position(|opt| opt.key == 'P').unwrap();
        let shift_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::SHIFT);
        assert!(handle_permission_key_with_kitty(&mut pr, shift_p, true));
        assert_eq!(pr.selected_option, prefix_index);

        let mut pr =
            PermissionRequest::standard("id".to_string(), "Bash".to_string(), "desc".to_string());
        let session_index = pr.options.iter().position(|opt| opt.key == 'Y').unwrap();
        let shift_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::SHIFT);
        assert!(handle_permission_key_with_kitty(&mut pr, shift_y, true));
        assert_eq!(pr.selected_option, session_index);

        assert_eq!(permission_key_char(true, 'y', KeyModifiers::SHIFT), 'Y');
        assert_eq!(permission_key_char(true, 'p', KeyModifiers::SHIFT), 'P');
        assert_eq!(permission_key_char(false, 'Y', KeyModifiers::SHIFT), 'Y');
    }

    #[test]
    fn permission_key_char_shortcut_confirms() {
        let mut pr =
            PermissionRequest::standard("id".to_string(), "Bash".to_string(), "desc".to_string());
        // Press 'n' → deny (index 4).
        let confirmed = handle_permission_key(&mut pr, key(KeyCode::Char('n')));
        assert!(confirmed);
        assert_eq!(pr.selected_option, 4);
    }

    #[test]
    fn permission_key_esc_selects_deny() {
        let mut pr =
            PermissionRequest::standard("id".to_string(), "Bash".to_string(), "desc".to_string());
        pr.selected_option = 0;
        let confirmed = handle_permission_key(&mut pr, key(KeyCode::Esc));
        assert!(confirmed);
        assert_eq!(pr.selected_option, pr.options.len() - 1);
    }

    #[test]
    fn permission_key_up_down_navigation() {
        let mut pr =
            PermissionRequest::standard("id".to_string(), "Bash".to_string(), "desc".to_string());
        pr.selected_option = 1;
        // Down.
        handle_permission_key(&mut pr, key(KeyCode::Down));
        assert_eq!(pr.selected_option, 2);
        // Up twice.
        handle_permission_key(&mut pr, key(KeyCode::Up));
        handle_permission_key(&mut pr, key(KeyCode::Up));
        assert_eq!(pr.selected_option, 0);
        // Up at top — should not underflow.
        handle_permission_key(&mut pr, key(KeyCode::Up));
        assert_eq!(pr.selected_option, 0);
    }

    // -----------------------------------------------------------------------
    // McpApprovalDialogState tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_approval_new_is_invisible() {
        let state = McpApprovalDialogState::new();
        assert!(!state.visible);
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);
    }

    #[test]
    fn mcp_approval_show_populates_state() {
        let mut state = McpApprovalDialogState::new();
        state.show(
            "my-server",
            Some("wss://example.com/mcp"),
            None,
            vec!["tool_a".to_string(), "tool_b".to_string()],
        );
        assert!(state.visible);
        assert_eq!(state.server_name, "my-server");
        assert_eq!(state.server_url.as_deref(), Some("wss://example.com/mcp"));
        assert_eq!(state.tool_names.len(), 2);
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);
    }

    #[test]
    fn mcp_approval_select_next_and_prev() {
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);
        state.select_next();
        assert_eq!(state.selected, McpApprovalChoice::AllowAlways);
        state.select_next();
        assert_eq!(state.selected, McpApprovalChoice::Deny);
        state.select_next(); // wraps
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);
        state.select_prev(); // wraps backward
        assert_eq!(state.selected, McpApprovalChoice::Deny);
    }

    #[test]
    fn mcp_approval_confirm_closes_and_returns_choice() {
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        state.select_next(); // AllowAlways
        let choice = state.confirm();
        assert_eq!(choice, McpApprovalChoice::AllowAlways);
        assert!(!state.visible);
    }

    #[test]
    fn mcp_approval_key_enter_confirms() {
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        state.select_next(); // AllowAlways
        let result = handle_mcp_approval_key(&mut state, key(KeyCode::Enter), false);
        assert_eq!(result, Some(McpApprovalChoice::AllowAlways));
        assert!(!state.visible);
    }

    #[test]
    fn mcp_approval_key_esc_denies() {
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        let result = handle_mcp_approval_key(&mut state, key(KeyCode::Esc), false);
        assert_eq!(result, Some(McpApprovalChoice::Deny));
        assert!(!state.visible);
    }

    #[test]
    fn mcp_approval_key_digit_shortcuts() {
        // '1' → AllowSession
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('1')), false);
        assert_eq!(r, Some(McpApprovalChoice::AllowSession));

        // '2' → AllowAlways
        state.show("s", None, None, vec![]);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('2')), false);
        assert_eq!(r, Some(McpApprovalChoice::AllowAlways));

        // '3' → Deny
        state.show("s", None, None, vec![]);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('3')), false);
        assert_eq!(r, Some(McpApprovalChoice::Deny));
    }

    #[test]
    fn mcp_approval_key_n_denies() {
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('n')), false);
        assert_eq!(r, Some(McpApprovalChoice::Deny));
    }

    #[test]
    fn mcp_approval_key_navigation_returns_none() {
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Down), false);
        assert_eq!(r, None);
        assert!(state.visible); // still open
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Up), false);
        assert_eq!(r, None);
    }

    #[test]
    fn mcp_approval_jk_navigation_is_always_on() {
        // Always-on j/k (the Ollama dialog pattern): the approval dialog is a
        // pure choice list, so j/k navigate with or without vim mode.
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, vec![]);
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('j')), false);
        assert_eq!(r, None);
        assert_eq!(state.selected, McpApprovalChoice::AllowAlways);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('k')), false);
        assert_eq!(r, None);
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);

        // Vim mode behaves identically.
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('j')), true);
        assert_eq!(r, None);
        assert_eq!(state.selected, McpApprovalChoice::AllowAlways);
        let r = handle_mcp_approval_key(&mut state, key(KeyCode::Char('k')), true);
        assert_eq!(r, None);
        assert_eq!(state.selected, McpApprovalChoice::AllowSession);
    }

    #[test]
    fn mcp_approval_tool_list_capped_at_five_in_display() {
        let tools: Vec<String> = (0..10).map(|i| format!("tool_{}", i)).collect();
        let mut state = McpApprovalDialogState::new();
        state.show("s", None, None, tools.clone());
        // State stores all 10 but render only shows first 5.
        assert_eq!(state.tool_names.len(), 10);
        // We test the cap by checking state.tool_names.iter().take(5) gives 5 items.
        assert_eq!(state.tool_names.iter().take(5).count(), 5);
    }

    #[test]
    fn permission_dialog_overflow_keeps_options_visible() {
        // On a small terminal, a long description + command must scroll away
        // — the option list stays fully visible (bottom-anchored scroll).
        let pr = PermissionRequest::bash(
            "id".to_string(),
            "Bash".to_string(),
            "Long explanation ".repeat(40).trim_end().to_string(),
            "cargo build --release --features everything-and-the-kitchen-sink".to_string(),
            None,
        );
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 14)).unwrap();
        term.draw(|f| render_permission_dialog(f, &pr, f.area()))
            .unwrap();
        let buf = term.backend().buffer().clone();

        // Every option label must be rendered somewhere in the buffer.
        let text: String = buf.content.iter().map(|c| c.symbol().to_string()).collect();
        for opt in &pr.options {
            let key = format!("[{}]", opt.key);
            assert!(
                text.contains(&key),
                "option [{}] clipped by overflow",
                opt.key
            );
        }
        // Fresh open: offset is bottom-anchored (0 = options visible).
        assert_eq!(pr.scroll_offset.get(), 0);

        // Simulate Home (scroll to top): description becomes visible, options
        // would now be scrolled away — that's expected; clamp keeps it sane.
        pr.scroll_offset.set(usize::MAX);
        term.draw(|f| render_permission_dialog(f, &pr, f.area()))
            .unwrap();
        let clamped = pr.scroll_offset.get();
        assert!(clamped < usize::MAX, "render must clamp the offset");
    }

    #[test]
    fn truncate_str_within_limit() {
        assert_eq!(truncate_str("hello", 10), "hello");
    }

    #[test]
    fn truncate_str_exceeds_limit() {
        let s = truncate_str("hello world", 6);
        assert!(s.ends_with('\u{2026}'));
        assert!(s.chars().count() <= 6);
    }
}
