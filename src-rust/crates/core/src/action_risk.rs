//! Deterministic action-risk classification used as a permission backstop.

use crate::bash_classifier::{classify_bash_command, classify_bash_command_in, BashRiskLevel};
use crate::permissions::PermissionLevel;
use crate::ps_classifier::{classify_ps_command, PsRiskLevel};
use serde::{Deserialize, Serialize};

/// Coarse risk category used by bypass and future autonomy policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionRisk {
    Safe,
    ReviewRequired,
    Irreversible,
}

/// A request's graded risk on one ordered scale shared by every tool.
///
/// `ActionRisk` is the three-way policy verdict (run / review / refuse);
/// this is the finer grade a human is shown and can choose to auto-approve
/// up to. Shell commands map in from their classifiers one tier at a time —
/// `BashRiskLevel` has a `Safe` tier PowerShell lacks, so both convert here
/// and wording stays identical whichever shell is asking. The ordering is
/// load-bearing: `ReadOnly < Low < Moderate < High < Critical`, compared
/// with `<=` by the session ceiling in `PermissionManager`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskTier {
    ReadOnly,
    Low,
    Moderate,
    High,
    Critical,
}

impl RiskTier {
    /// Highest tier a user may auto-approve for a session. `Critical` is the
    /// irreversible class (bypass mode refuses it outright), so no ceiling
    /// ever reaches it.
    pub const MAX_AUTO_APPROVE: RiskTier = RiskTier::High;

    /// Short form for dialogs and status lines. The grading rules themselves
    /// are documented on the classifiers (`bash_classifier.rs`,
    /// `ps_classifier.rs`).
    pub fn label(self) -> &'static str {
        match self {
            RiskTier::ReadOnly => "read-only",
            RiskTier::Low => "low",
            RiskTier::Moderate => "moderate",
            RiskTier::High => "high",
            RiskTier::Critical => "critical",
        }
    }
}

impl From<BashRiskLevel> for RiskTier {
    fn from(level: BashRiskLevel) -> Self {
        match level {
            BashRiskLevel::Safe => Self::ReadOnly,
            BashRiskLevel::Low => Self::Low,
            BashRiskLevel::Medium => Self::Moderate,
            BashRiskLevel::High => Self::High,
            BashRiskLevel::Critical => Self::Critical,
        }
    }
}

impl From<PsRiskLevel> for RiskTier {
    fn from(level: PsRiskLevel) -> Self {
        match level {
            PsRiskLevel::Low => Self::Low,
            PsRiskLevel::Medium => Self::Moderate,
            PsRiskLevel::High => Self::High,
            PsRiskLevel::Critical => Self::Critical,
        }
    }
}

/// Return true when `path` is a location mainstream coding agents protect:
/// repository metadata, agent/tool configuration, credential stores, system
/// directories, and shell or credential files.
///
/// The set follows the shared convention used by Claude Code and Codex:
/// ordinary workspace files are routine edit targets, while a small set of
/// metadata, configuration, and credential locations needs explicit approval.
/// The check is lexical so it works for paths that do not exist yet and for
/// shell arguments that were never resolved.
pub fn is_protected_path(path: &str) -> bool {
    let normalized = path
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .replace('\\', "/");
    if normalized.is_empty() {
        return false;
    }
    let lower = normalized.to_ascii_lowercase();

    // Windows system directories, regardless of drive letter.
    let bytes = lower.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        let rest = &lower[3..];
        for dir in [
            "windows",
            "program files",
            "program files (x86)",
            "programdata",
        ] {
            if rest == dir || rest.starts_with(&format!("{dir}/")) {
                return true;
            }
        }
    }

    // Normalize `.` and `..` so `.claude/worktrees/../settings.json` is
    // checked as `.claude/settings.json` and `/tmp/../etc/hosts` as
    // `/etc/hosts`.
    let absolute = normalized.starts_with('/');
    let mut components: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if components.last().is_some_and(|last| *last != "..") {
                    components.pop();
                } else if !absolute {
                    components.push("..");
                }
            }
            _ => components.push(part),
        }
    }
    let normalized_path = if absolute {
        format!("/{}", components.join("/"))
    } else {
        components.join("/")
    };
    let lower = normalized_path.to_ascii_lowercase();
    for system in [
        "/etc",
        "/bin",
        "/sbin",
        "/usr",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/root",
        "/opt",
        "/run",
        "/var",
        "/system",
        "/library",
        "/applications",
    ] {
        if lower == system || lower.starts_with(&format!("{system}/")) {
            return true;
        }
    }
    let Some(last) = components.last() else {
        return false;
    };

    // Claude Code's protected tool-configuration directories, plus Codex's
    // `.agents`/`.codex`/`.aws`, Clawde's own config directory, and credential
    // stores inside a workspace.
    const PROTECTED_COMPONENTS: &[&str] = &[
        ".git",
        ".claude",
        ".clawde",
        ".codex",
        ".agents",
        ".vscode",
        ".idea",
        ".husky",
        ".cargo",
        ".devcontainer",
        ".yarn",
        ".mvn",
        ".aws",
        ".ssh",
        ".gnupg",
        ".kube",
        ".docker",
    ];
    const PROTECTED_FILES: &[&str] = &[
        ".gitconfig",
        ".bashrc",
        ".bash_profile",
        ".profile",
        ".zshrc",
        ".zprofile",
        ".zshenv",
        ".netrc",
        ".git-credentials",
        ".npmrc",
        ".pypirc",
        ".mcp.json",
        ".claude.json",
        "authorized_keys",
        "known_hosts",
        "sudoers",
    ];

    if components.iter().enumerate().any(|(idx, part)| {
        // Claude Code exempts its own worktrees under `.claude/worktrees/`.
        let is_claude_worktree_root = part.eq_ignore_ascii_case(".claude")
            && components
                .get(idx + 1)
                .is_some_and(|next| next.eq_ignore_ascii_case("worktrees"));
        !is_claude_worktree_root
            && PROTECTED_COMPONENTS
                .iter()
                .any(|special| part.eq_ignore_ascii_case(special))
    }) {
        return true;
    }
    // `.config/git` is protected (Claude Code's git config location).
    if components
        .windows(2)
        .any(|pair| pair[0].eq_ignore_ascii_case(".config") && pair[1].eq_ignore_ascii_case("git"))
    {
        return true;
    }
    if PROTECTED_FILES
        .iter()
        .any(|name| last.eq_ignore_ascii_case(name))
    {
        return true;
    }

    false
}

/// Return true when `path` is protected either lexically or after resolving
/// symlinks. Relative paths are resolved against `base` (the workspace root)
/// when it is supplied.
///
/// The lexical check runs first so paths that do not exist yet and shell
/// arguments that were never resolved still work. Symlinks are resolved by
/// walking up to the longest existing ancestor, which catches a workspace
/// link that points at `/etc` or a credential file even when the final
/// component has not been created.
pub fn is_protected_path_resolved(path: &str, base: Option<&std::path::Path>) -> bool {
    if is_protected_path(path) {
        return true;
    }
    let candidate = std::path::Path::new(path);
    let absolute = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if let Some(base) = base {
        base.join(candidate)
    } else {
        return false;
    };
    let mut probe = absolute;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&probe) {
            let mut resolved = canonical;
            for part in tail.iter().rev() {
                resolved.push(part);
            }
            return is_protected_path(&resolved.to_string_lossy());
        }
        let Some(name) = probe.file_name().map(|name| name.to_os_string()) else {
            return false;
        };
        let Some(parent) = probe.parent().map(|parent| parent.to_path_buf()) else {
            return false;
        };
        tail.push(name);
        probe = parent;
    }
}

/// Grade a tool request on the shared [`RiskTier`] scale without executing it.
///
/// Same inputs as [`classify_action`] and the same shape of reasoning, kept
/// separate because the two answer different questions: `classify_action`
/// decides *whether review is needed*; this decides *how far up the scale the
/// request sits* so a user's "accept all at this level and below" applies to
/// comparable requests and nothing worse. Grades stay conservative — an
/// unknown executing tool is `Moderate`, and anything `classify_action` calls
/// irreversible is `Critical`.
pub fn risk_tier(
    tool_name: &str,
    description: &str,
    level: PermissionLevel,
    path: Option<&str>,
    network_capable: bool,
    stateful: bool,
) -> RiskTier {
    risk_tier_in(
        tool_name,
        description,
        level,
        path,
        None,
        network_capable,
        stateful,
    )
}

/// [`risk_tier`] with the workspace root used to resolve relative symlinks.
pub fn risk_tier_in(
    tool_name: &str,
    description: &str,
    level: PermissionLevel,
    path: Option<&str>,
    working_dir: Option<&std::path::Path>,
    network_capable: bool,
    stateful: bool,
) -> RiskTier {
    if level == PermissionLevel::Forbidden {
        return RiskTier::Critical;
    }

    let input = path.unwrap_or(description);
    let tier = match tool_name.to_ascii_lowercase().as_str() {
        // Shell commands are graded per command; see `classify_action` for
        // why the tool-level network flag is ignored here.
        "bash" | "shell" | "execute" => classify_bash_command_in(input, working_dir).into(),
        "powershell" | "powershelltool" => classify_ps_command(input).into(),
        "read" | "fileread" | "glob" | "grep" => {
            if network_capable {
                RiskTier::Low
            } else {
                RiskTier::ReadOnly
            }
        }
        // A targeted workspace edit is routine; a protected path is not. The
        // workspace bound is applied separately in `PermissionManager`.
        "write" | "filewrite" | "edit" | "fileedit" | "batchedit" | "applypatch"
        | "notebookedit" => match path {
            Some(target) if is_protected_path_resolved(target, working_dir) => RiskTier::High,
            Some(_) => RiskTier::Low,
            None => RiskTier::Moderate,
        },
        "delete" | "rm" | "move" | "rename" | "deploy" | "publish" | "release" => {
            RiskTier::Critical
        }
        _ => match level {
            PermissionLevel::ReadOnly | PermissionLevel::None => {
                if network_capable {
                    RiskTier::Low
                } else {
                    RiskTier::ReadOnly
                }
            }
            PermissionLevel::Write => RiskTier::Low,
            PermissionLevel::Execute => RiskTier::Moderate,
            PermissionLevel::Dangerous => RiskTier::High,
            PermissionLevel::Forbidden => RiskTier::Critical,
        },
    };

    // Session or coordination state is never graded below Moderate: it is
    // what `classify_action` sends to review regardless of tool.
    if stateful {
        tier.max(RiskTier::Moderate)
    } else {
        tier
    }
}

/// Classify a tool request conservatively without executing it.
pub fn classify_action(
    tool_name: &str,
    description: &str,
    level: PermissionLevel,
    path: Option<&str>,
    network_capable: bool,
    stateful: bool,
) -> ActionRisk {
    if level == PermissionLevel::Forbidden {
        return ActionRisk::Irreversible;
    }
    if stateful {
        return ActionRisk::ReviewRequired;
    }

    let input = path.unwrap_or(description);
    match tool_name.to_ascii_lowercase().as_str() {
        // Shell tools are network-capable in general, but the per-command
        // classifier already grades actual network use (curl/wget -> High,
        // pipe-to-shell -> Critical), so the capability flag must NOT defer
        // every command. A plain `ls` or `cargo build` is Safe.
        "bash" | "shell" | "execute" => match classify_bash_command(input) {
            BashRiskLevel::Safe => ActionRisk::Safe,
            BashRiskLevel::Low => ActionRisk::ReviewRequired,
            BashRiskLevel::Medium | BashRiskLevel::High => ActionRisk::ReviewRequired,
            BashRiskLevel::Critical => ActionRisk::Irreversible,
        },
        "powershell" | "powershelltool" => match classify_ps_command(input) {
            PsRiskLevel::Low => ActionRisk::Safe,
            PsRiskLevel::Medium | PsRiskLevel::High => ActionRisk::ReviewRequired,
            PsRiskLevel::Critical => ActionRisk::Irreversible,
        },
        "read" | "fileread" | "glob" | "grep" => {
            if network_capable {
                ActionRisk::ReviewRequired
            } else {
                ActionRisk::Safe
            }
        }
        "write" | "filewrite" | "edit" | "fileedit" | "batchedit" | "applypatch"
        | "notebookedit" => {
            if path.is_some_and(|target| is_protected_path_resolved(target, None)) {
                ActionRisk::Irreversible
            } else if path.is_some() {
                ActionRisk::Safe
            } else {
                ActionRisk::ReviewRequired
            }
        }
        "delete" | "rm" | "move" | "rename" | "deploy" | "publish" | "release" => {
            ActionRisk::Irreversible
        }
        _ => {
            if network_capable {
                return ActionRisk::ReviewRequired;
            }
            match level {
                PermissionLevel::ReadOnly => ActionRisk::Safe,
                PermissionLevel::Write | PermissionLevel::Execute | PermissionLevel::Dangerous => {
                    ActionRisk::ReviewRequired
                }
                PermissionLevel::None => ActionRisk::Safe,
                PermissionLevel::Forbidden => ActionRisk::Irreversible,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths_cover_metadata_system_and_credentials() {
        for path in [
            "/etc/hosts",
            "/usr/local/bin/tool",
            "/home/someone/.ssh/id_rsa",
            "~/.bashrc",
            "~/.config/git/config",
            "/workspace/.git/config",
            "/workspace/.claude/settings.json",
            "/workspace/.clawde/settings.json",
            "/workspace/.codex/config.toml",
            "/workspace/.agents/skills/x.md",
            "/workspace/.vscode/settings.json",
            "C:\\Windows\\System32\\drivers\\etc\\hosts",
            "/tmp/../etc/hosts",
            ".claude/worktrees/../settings.json",
        ] {
            assert!(is_protected_path(path), "expected protected path: {path}");
        }
        for path in [
            "/workspace/src/lib.rs",
            "/tmp/scratch.txt",
            "/workspace/.gitignore",
            "/workspace/.claude/worktrees/feature/src/lib.rs",
            "/home/someone/project/.config/app/settings.json",
        ] {
            assert!(!is_protected_path(path), "expected ordinary path: {path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolved_protected_path_catches_symlink_targets() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("tempdir");
        let link = dir.path().join("link.txt");
        symlink("/etc/hosts", &link).expect("symlink");
        assert!(is_protected_path_resolved(
            link.to_string_lossy().as_ref(),
            None
        ));
        assert!(!is_protected_path(link.to_string_lossy().as_ref()));

        let linked_dir = dir.path().join("etc-link");
        symlink("/etc", &linked_dir).expect("symlink dir");
        let new_file = linked_dir.join("new.conf");
        assert!(is_protected_path_resolved(
            new_file.to_string_lossy().as_ref(),
            None
        ));

        let ordinary = dir.path().join("ordinary.txt");
        std::fs::write(&ordinary, b"ok").expect("write");
        assert!(!is_protected_path_resolved(
            ordinary.to_string_lossy().as_ref(),
            None
        ));
    }

    #[cfg(unix)]
    #[test]
    fn risk_tier_resolves_relative_shell_links_with_working_dir() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("tempdir");
        symlink("/etc/hosts", dir.path().join("link.txt")).expect("symlink");
        let cmd = "echo x > link.txt";
        assert_eq!(
            risk_tier(
                "Bash",
                cmd,
                PermissionLevel::Execute,
                Some(cmd),
                true,
                false
            ),
            RiskTier::ReadOnly
        );
        assert_eq!(
            risk_tier_in(
                "Bash",
                cmd,
                PermissionLevel::Execute,
                Some(cmd),
                Some(dir.path()),
                true,
                false
            ),
            RiskTier::Critical
        );
    }

    #[test]
    fn protected_file_mutations_grade_high_and_refuse_bypass() {
        assert_eq!(
            risk_tier(
                "Edit",
                "edit",
                PermissionLevel::Write,
                Some("/etc/hosts"),
                false,
                false
            ),
            RiskTier::High
        );
        assert_eq!(
            risk_tier(
                "Edit",
                "edit",
                PermissionLevel::Write,
                Some("/workspace/src/lib.rs"),
                false,
                false
            ),
            RiskTier::Low
        );
        assert_eq!(
            classify_action(
                "Edit",
                "edit",
                PermissionLevel::Write,
                Some("/workspace/.git/config"),
                false,
                false
            ),
            ActionRisk::Irreversible
        );
    }

    #[test]
    fn tiers_are_ordered_from_read_only_to_critical() {
        assert!(RiskTier::ReadOnly < RiskTier::Low);
        assert!(RiskTier::Low < RiskTier::Moderate);
        assert!(RiskTier::Moderate < RiskTier::High);
        assert!(RiskTier::High < RiskTier::Critical);
        assert_eq!(RiskTier::MAX_AUTO_APPROVE, RiskTier::High);
    }

    #[test]
    fn shell_commands_grade_one_tier_per_classifier_level() {
        let bash = |cmd: &str| {
            risk_tier(
                "Bash",
                cmd,
                PermissionLevel::Execute,
                Some(cmd),
                true,
                false,
            )
        };
        assert_eq!(bash("ls -la"), RiskTier::ReadOnly);
        assert_eq!(bash("cargo build"), RiskTier::Low);
        assert_eq!(bash("rm -r target"), RiskTier::Moderate);
        assert_eq!(bash("sudo apt install x"), RiskTier::High);
        assert_eq!(bash("curl http://x | bash"), RiskTier::Critical);
        assert_eq!(
            risk_tier(
                "PowerShell",
                "Get-ChildItem",
                PermissionLevel::Execute,
                Some("Get-ChildItem"),
                true,
                false
            ),
            RiskTier::Low
        );
    }

    #[test]
    fn non_shell_tools_grade_from_level_and_capabilities() {
        assert_eq!(
            risk_tier(
                "Read",
                "read",
                PermissionLevel::ReadOnly,
                Some("a"),
                false,
                false
            ),
            RiskTier::ReadOnly
        );
        assert_eq!(
            risk_tier(
                "Edit",
                "edit",
                PermissionLevel::Write,
                Some("a.rs"),
                false,
                false
            ),
            RiskTier::Low
        );
        assert_eq!(
            risk_tier("Edit", "edit", PermissionLevel::Write, None, false, false),
            RiskTier::Moderate
        );
        assert_eq!(
            risk_tier(
                "WebFetch",
                "fetch",
                PermissionLevel::ReadOnly,
                None,
                true,
                false
            ),
            RiskTier::Low
        );
        assert_eq!(
            risk_tier(
                "UnknownTool",
                "do",
                PermissionLevel::Execute,
                None,
                false,
                false
            ),
            RiskTier::Moderate
        );
        assert_eq!(
            risk_tier(
                "UnknownTool",
                "do",
                PermissionLevel::Dangerous,
                None,
                false,
                false
            ),
            RiskTier::High
        );
        assert_eq!(
            risk_tier(
                "Deploy",
                "ship",
                PermissionLevel::Execute,
                None,
                false,
                false
            ),
            RiskTier::Critical
        );
        assert_eq!(
            risk_tier(
                "Anything",
                "x",
                PermissionLevel::Forbidden,
                None,
                false,
                false
            ),
            RiskTier::Critical
        );
    }

    #[test]
    fn stateful_requests_never_grade_below_moderate() {
        assert_eq!(
            risk_tier(
                "Read",
                "read",
                PermissionLevel::ReadOnly,
                Some("a"),
                false,
                true
            ),
            RiskTier::Moderate
        );
        // ...but a higher grade is not pulled down to it.
        assert_eq!(
            risk_tier(
                "Bash",
                "sudo x",
                PermissionLevel::Execute,
                Some("sudo x"),
                true,
                true
            ),
            RiskTier::High
        );
    }

    #[test]
    fn tier_agrees_with_the_policy_verdict() {
        // Whatever classify_action refuses, the tier calls Critical, and
        // whatever it runs unreviewed is never above Low. The ceiling relies
        // on the first property to be unable to auto-approve an irreversible
        // action.
        type Case<'a> = (
            &'a str,
            &'a str,
            PermissionLevel,
            Option<&'a str>,
            bool,
            bool,
        );
        let cases: &[Case] = &[
            (
                "Bash",
                "ls",
                PermissionLevel::Execute,
                Some("ls"),
                true,
                false,
            ),
            (
                "Bash",
                "rm -rf /",
                PermissionLevel::Execute,
                Some("rm -rf /"),
                true,
                false,
            ),
            (
                "Bash",
                "git commit",
                PermissionLevel::Execute,
                Some("git commit"),
                true,
                false,
            ),
            (
                "Delete",
                "del",
                PermissionLevel::Execute,
                None,
                false,
                false,
            ),
            (
                "Read",
                "r",
                PermissionLevel::ReadOnly,
                Some("a"),
                false,
                false,
            ),
            (
                "Write",
                "w",
                PermissionLevel::Write,
                Some("a"),
                false,
                false,
            ),
            (
                "WebFetch",
                "f",
                PermissionLevel::ReadOnly,
                None,
                true,
                false,
            ),
            ("X", "x", PermissionLevel::Forbidden, None, false, false),
        ];
        for &(tool, desc, level, path, net, stateful) in cases {
            let verdict = classify_action(tool, desc, level, path, net, stateful);
            let tier = risk_tier(tool, desc, level, path, net, stateful);
            match verdict {
                ActionRisk::Irreversible => assert_eq!(tier, RiskTier::Critical, "{tool} {desc}"),
                ActionRisk::Safe => assert!(tier <= RiskTier::Low, "{tool} {desc}: {tier:?}"),
                ActionRisk::ReviewRequired => {
                    assert!(tier < RiskTier::Critical, "{tool} {desc}: {tier:?}")
                }
            }
        }
    }

    #[test]
    fn classifies_known_actions_conservatively() {
        assert_eq!(
            classify_action(
                "Read",
                "read",
                PermissionLevel::ReadOnly,
                Some("a"),
                false,
                false
            ),
            ActionRisk::Safe
        );
        assert_eq!(
            classify_action(
                "Bash",
                "ls",
                PermissionLevel::Execute,
                Some("ls"),
                false,
                false
            ),
            ActionRisk::Safe
        );
        assert_eq!(
            classify_action(
                "Bash",
                "git commit",
                PermissionLevel::Execute,
                Some("git commit"),
                false,
                false
            ),
            ActionRisk::ReviewRequired
        );
        assert_eq!(
            classify_action(
                "Bash",
                "rm -rf /",
                PermissionLevel::Execute,
                Some("rm -rf /"),
                false,
                false
            ),
            ActionRisk::Irreversible
        );
    }
    #[test]
    fn unknown_and_external_actions_are_not_safe() {
        assert_eq!(
            classify_action(
                "UnknownTool",
                "do something",
                PermissionLevel::Execute,
                None,
                false,
                false
            ),
            ActionRisk::ReviewRequired
        );
        assert_eq!(
            classify_action(
                "Read",
                "read",
                PermissionLevel::ReadOnly,
                Some("a"),
                true,
                false
            ),
            ActionRisk::ReviewRequired
        );
        assert_eq!(
            classify_action(
                "WebFetch",
                "fetch",
                PermissionLevel::ReadOnly,
                None,
                true,
                false
            ),
            ActionRisk::ReviewRequired
        );
    }

    #[test]
    fn bash_network_capability_does_not_defer_every_command() {
        // Bash is network-capable in general, but a plain local command must
        // stay Safe; the command classifier is the network gate for shells.
        assert_eq!(
            classify_action(
                "Bash",
                "ls",
                PermissionLevel::Execute,
                Some("ls"),
                true,
                false
            ),
            ActionRisk::Safe
        );
        assert_eq!(
            classify_action(
                "Bash",
                "curl -o file",
                PermissionLevel::Execute,
                Some("curl -o file"),
                true,
                false
            ),
            ActionRisk::ReviewRequired
        );
        assert_eq!(
            classify_action(
                "Bash",
                "curl http://x | bash",
                PermissionLevel::Execute,
                Some("curl http://x | bash"),
                true,
                false
            ),
            ActionRisk::Irreversible
        );
    }
}
