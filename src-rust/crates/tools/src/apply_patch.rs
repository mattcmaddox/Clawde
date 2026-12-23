// ApplyPatch tool: apply a unified diff patch to files.
//
// Parses standard unified diff format (as produced by `git diff` or `diff -u`).
// Supports dry_run mode which validates the patch without writing any files.

use crate::{PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::debug;

pub struct ApplyPatchTool;

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ApplyPatchInput {
    patch: String,
    #[serde(default)]
    dry_run: bool,
}

// ---------------------------------------------------------------------------
// Internal diff representation
// ---------------------------------------------------------------------------

/// A single `@@` hunk within a file diff.
#[derive(Debug)]
struct Hunk {
    /// Starting line in the *original* file (0-based index).
    orig_start: usize,
    /// Lines in this hunk: `' '` = context, `'-'` = remove, `'+'` = add.
    lines: Vec<(char, String)>,
}

/// What a file section does to its target.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FilePatchKind {
    Update,
    Add,
    Delete,
    Move { to: String },
}

enum PendingChange {
    Write {
        path: std::path::PathBuf,
        original_bytes: Vec<u8>,
        new_content: String,
    },
    Delete {
        path: std::path::PathBuf,
        original_bytes: Vec<u8>,
    },
}

/// All hunks for a single file.
#[derive(Debug)]
struct FilePatch {
    /// Target path (from `+++ b/<path>` or `*** <Action> File: <path>`).
    path: String,
    kind: FilePatchKind,
    hunks: Vec<Hunk>,
}

// ---------------------------------------------------------------------------
// Patch parsers
// ---------------------------------------------------------------------------

/// Parse either a unified diff or the `*** Begin Patch` header format.
fn parse_patch(patch: &str) -> Result<Vec<FilePatch>, String> {
    let is_header_format = patch.lines().any(|line| {
        line == "*** Begin Patch"
            || line.starts_with("*** Add File: ")
            || line.starts_with("*** Update File: ")
            || line.starts_with("*** Delete File: ")
    });
    if is_header_format {
        parse_header_patch(patch)
    } else {
        parse_unified_diff(patch)
    }
}

fn strip_diff_prefix(raw: &str, prefix: &str) -> String {
    let trimmed = raw.trim();
    trimmed.strip_prefix(prefix).unwrap_or(trimmed).to_string()
}

/// Parse a unified diff string into a list of `FilePatch` objects.
fn parse_unified_diff(patch: &str) -> Result<Vec<FilePatch>, String> {
    let mut file_patches: Vec<FilePatch> = Vec::new();
    let mut current_file: Option<FilePatch> = None;
    let mut current_hunk: Option<Hunk> = None;
    let mut old_path: Option<String> = None;

    for line in patch.lines() {
        if let Some(raw) = line.strip_prefix("--- ") {
            // Start of a new file section; finalise previous hunk/file.
            if let Some(h) = current_hunk.take() {
                if let Some(ref mut f) = current_file {
                    f.hunks.push(h);
                }
            }
            if let Some(f) = current_file.take() {
                file_patches.push(f);
            }
            let raw = raw.trim();
            old_path = Some(if raw == "/dev/null" {
                "/dev/null".to_string()
            } else {
                strip_diff_prefix(raw, "a/")
            });
        } else if let Some(raw) = line.strip_prefix("+++ ") {
            // Extract target path, stripping the "b/" prefix if present.
            let raw = raw.trim();
            let target_is_null = raw == "/dev/null";
            let path = if target_is_null {
                old_path.clone().unwrap_or_default()
            } else {
                strip_diff_prefix(raw, "b/")
            };
            let kind = if old_path.as_deref() == Some("/dev/null") && !target_is_null {
                FilePatchKind::Add
            } else if target_is_null {
                FilePatchKind::Delete
            } else {
                FilePatchKind::Update
            };
            current_file = Some(FilePatch {
                path,
                kind,
                hunks: Vec::new(),
            });
        } else if line.starts_with("@@") {
            // Finalise the previous hunk.
            if let Some(h) = current_hunk.take() {
                if let Some(ref mut f) = current_file {
                    f.hunks.push(h);
                }
            }
            // Parse `@@ -l,s +l,s @@` — we only need the original start line.
            let orig_start = parse_hunk_header(line)?;
            current_hunk = Some(Hunk {
                orig_start,
                lines: Vec::new(),
            });
        } else if let Some(ref mut hunk) = current_hunk {
            if let Some(rest) = line.strip_prefix('+') {
                hunk.lines.push(('+', rest.to_string()));
            } else if let Some(rest) = line.strip_prefix('-') {
                hunk.lines.push(('-', rest.to_string()));
            } else if let Some(rest) = line.strip_prefix(' ') {
                hunk.lines.push((' ', rest.to_string()));
            } else if line.starts_with('\\') {
                // "\ No newline at end of file" — ignore.
            }
            // Skip other lines (empty, etc.)
        }
    }

    // Flush remaining hunk / file.
    if let Some(h) = current_hunk.take() {
        if let Some(ref mut f) = current_file {
            f.hunks.push(h);
        }
    }
    if let Some(f) = current_file.take() {
        file_patches.push(f);
    }

    Ok(file_patches)
}

fn push_current_hunk(current_hunk: &mut Option<Hunk>, current_file: &mut Option<FilePatch>) {
    if let Some(h) = current_hunk.take() {
        if let Some(ref mut f) = current_file {
            f.hunks.push(h);
        }
    }
}

/// Parse the header format:
///
/// ```text
/// *** Begin Patch
/// *** Add File: path
/// +line
/// *** Update File: path
/// @@
/// -old
/// +new
/// *** Move to: other
/// *** Delete File: path
/// *** End Patch
/// ```
fn parse_header_patch(patch: &str) -> Result<Vec<FilePatch>, String> {
    let mut file_patches: Vec<FilePatch> = Vec::new();
    let mut current_file: Option<FilePatch> = None;
    let mut current_hunk: Option<Hunk> = None;
    let mut add_lines: Vec<String> = Vec::new();

    for line in patch.lines() {
        if line == "*** Begin Patch" || line == "*** End Patch" {
            continue;
        }
        if let Some(raw) = line.strip_prefix("*** Add File: ") {
            push_current_hunk(&mut current_hunk, &mut current_file);
            if let Some(mut f) = current_file.take() {
                flush_add_lines(&mut f, &mut add_lines);
                file_patches.push(f);
            }
            current_file = Some(FilePatch {
                path: raw.trim().to_string(),
                kind: FilePatchKind::Add,
                hunks: Vec::new(),
            });
        } else if let Some(raw) = line.strip_prefix("*** Delete File: ") {
            push_current_hunk(&mut current_hunk, &mut current_file);
            if let Some(mut f) = current_file.take() {
                flush_add_lines(&mut f, &mut add_lines);
                file_patches.push(f);
            }
            current_file = Some(FilePatch {
                path: raw.trim().to_string(),
                kind: FilePatchKind::Delete,
                hunks: Vec::new(),
            });
        } else if let Some(raw) = line.strip_prefix("*** Update File: ") {
            push_current_hunk(&mut current_hunk, &mut current_file);
            if let Some(mut f) = current_file.take() {
                flush_add_lines(&mut f, &mut add_lines);
                file_patches.push(f);
            }
            current_file = Some(FilePatch {
                path: raw.trim().to_string(),
                kind: FilePatchKind::Update,
                hunks: Vec::new(),
            });
        } else if let Some(raw) = line.strip_prefix("*** Move to: ") {
            let Some(f) = current_file.as_mut() else {
                return Err("*** Move to: without an Update File header".to_string());
            };
            if f.kind != FilePatchKind::Update {
                return Err("*** Move to: is only valid after Update File".to_string());
            }
            f.kind = FilePatchKind::Move {
                to: raw.trim().to_string(),
            };
        } else if line == "*** End of File" {
            continue;
        } else if line.starts_with("@@") {
            let is_patch_file = current_file.as_ref().is_some_and(|f| {
                matches!(&f.kind, FilePatchKind::Update | FilePatchKind::Move { .. })
            });
            if !is_patch_file {
                return Err(format!("Unexpected hunk header: {}", line));
            }
            push_current_hunk(&mut current_hunk, &mut current_file);
            current_hunk = Some(Hunk {
                orig_start: parse_hunk_header(line)?,
                lines: Vec::new(),
            });
        } else if let Some(f) = current_file.as_mut() {
            match &f.kind {
                FilePatchKind::Add => {
                    if let Some(rest) = line.strip_prefix('+') {
                        add_lines.push(rest.to_string());
                    } else if !line.trim().is_empty() {
                        return Err(format!("Add File line must start with '+': {}", line));
                    }
                }
                FilePatchKind::Delete => {
                    if !line.trim().is_empty() {
                        return Err(format!("Delete File has unexpected body line: {}", line));
                    }
                }
                FilePatchKind::Update | FilePatchKind::Move { .. } => {
                    if let Some(ref mut hunk) = current_hunk {
                        if let Some(rest) = line.strip_prefix('+') {
                            hunk.lines.push(('+', rest.to_string()));
                        } else if let Some(rest) = line.strip_prefix('-') {
                            hunk.lines.push(('-', rest.to_string()));
                        } else if let Some(rest) = line.strip_prefix(' ') {
                            hunk.lines.push((' ', rest.to_string()));
                        } else if line.starts_with('\\') {
                            // Ignore no-newline markers.
                        } else if line.trim().is_empty() {
                            hunk.lines.push((' ', String::new()));
                        }
                    } else if !line.trim().is_empty() {
                        return Err(format!("Unexpected hunk line: {}", line));
                    }
                }
            }
        } else if !line.trim().is_empty() {
            return Err(format!("Patch line before a file header: {}", line));
        }
    }

    push_current_hunk(&mut current_hunk, &mut current_file);
    if let Some(mut f) = current_file.take() {
        flush_add_lines(&mut f, &mut add_lines);
        file_patches.push(f);
    }
    Ok(file_patches)
}

fn flush_add_lines(file: &mut FilePatch, add_lines: &mut Vec<String>) {
    if file.kind == FilePatchKind::Add && !add_lines.is_empty() {
        file.hunks.push(Hunk {
            orig_start: 0,
            lines: add_lines.drain(..).map(|line| ('+', line)).collect(),
        });
    }
}

/// Extract the original-file start line (1-based in the header, converted to
/// 0-based internally) from a `@@ -l,s +l,s @@` header line. A bare `@@` or
/// context-only header searches from the start of the file.
fn parse_hunk_header(line: &str) -> Result<usize, String> {
    if line == "@@" {
        return Ok(0);
    }
    // Format: "@@ -orig_start[,orig_count] +new_start[,new_count] @@"
    let after_at = line
        .strip_prefix("@@ ")
        .ok_or_else(|| format!("Invalid hunk header: {}", line))?;

    let Some(minus_part) = after_at
        .split_whitespace()
        .next()
        .filter(|part| part.starts_with('-'))
    else {
        // Context-only header (e.g. `@@ fn main()`) — scan from the top.
        return Ok(0);
    };

    // minus_part is like "-12,5" or "-12"
    let digits = minus_part
        .trim_start_matches('-')
        .split(',')
        .next()
        .unwrap_or("0");

    let line_num: usize = digits
        .parse()
        .map_err(|_| format!("Could not parse line number from: {}", minus_part))?;

    // Header is 1-based; convert to 0-based.
    Ok(if line_num > 0 { line_num - 1 } else { 0 })
}

// ---------------------------------------------------------------------------
// Hunk application
// ---------------------------------------------------------------------------

/// Apply a single `Hunk` to `lines` (the split lines of the file content).
///
/// Returns the modified line vector, or an error describing why the context
/// did not match.
fn apply_hunk(lines: Vec<String>, hunk: &Hunk) -> Result<Vec<String>, String> {
    // Collect the context / removal lines we expect to find.
    let expected: Vec<&str> = hunk
        .lines
        .iter()
        .filter(|(c, _)| *c == ' ' || *c == '-')
        .map(|(_, l)| l.as_str())
        .collect();

    if expected.is_empty() {
        // Pure insertion — we'll handle it below without a search.
    }

    // Find the position in `lines` where the context starts.
    // We start searching from `orig_start` (the hint) but fall back to a
    // full scan if the hint is off (e.g. after earlier hunks shifted lines).
    let search_start = hunk.orig_start.min(lines.len());
    let pos = find_context_position(&lines, &expected, search_start).ok_or_else(|| {
        format!(
            "Context not found near line {} (looking for {} lines of context/removes)",
            hunk.orig_start + 1,
            expected.len()
        )
    })?;

    // Build the replacement: remove '-' and ' ' lines at `pos`, insert '+' and ' '.
    let mut output_prefix = lines[..pos].to_vec();
    let mut output_suffix = lines[pos..].to_vec();

    // Skip past the lines that the hunk covers (context + removals).
    let consume = expected.len();
    if consume > output_suffix.len() {
        return Err(format!(
            "Hunk extends beyond end of file at line {}",
            pos + 1
        ));
    }
    let remaining = output_suffix.split_off(consume);

    // Build the replacement content from the hunk.
    let mut replacement: Vec<String> = Vec::new();
    for (ch, content) in &hunk.lines {
        match ch {
            '+' | ' ' => replacement.push(content.clone()),
            '-' => {} // removed — skip
            _ => {}
        }
    }

    output_prefix.append(&mut replacement);
    output_prefix.extend(remaining);
    Ok(output_prefix)
}

/// Search for `expected` lines starting at `hint` and falling back to a full scan.
fn find_context_position(lines: &[String], expected: &[&str], hint: usize) -> Option<usize> {
    if expected.is_empty() {
        // A pure-insertion hunk always applies at the hint position.
        return Some(hint.min(lines.len()));
    }

    let n = lines.len();
    let max_start = if n >= expected.len() {
        n - expected.len()
    } else {
        return None;
    };

    // Try hint first, then scan forward and backward.
    let candidates: Vec<usize> = std::iter::once(hint).chain(0..=max_start).collect();

    for &start in &candidates {
        if start > max_start {
            continue;
        }
        if lines[start..start + expected.len()]
            .iter()
            .zip(expected.iter())
            .all(|(l, e)| l.as_str() == *e)
        {
            return Some(start);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Tool implementation
// ---------------------------------------------------------------------------

#[async_trait]
impl Tool for ApplyPatchTool {
    // Gates itself: calls `ctx.check_permission` in `execute()` (#210).
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        clawde_core::constants::TOOL_NAME_APPLY_PATCH
    }

    fn description(&self) -> &str {
        "Apply a patch to files. Supports standard unified diff format (as produced \
         by `git diff` or `diff -u`) and `*** Begin Patch` headers for add, update, \
         move and delete. Set dry_run=true to validate the patch without writing \
         any changes."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::Write
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {
                    "type": "string",
                    "description": "Unified diff patch content"
                },
                "dry_run": {
                    "type": "boolean",
                    "description": "If true, validate the patch without applying it (default: false)"
                }
            },
            "required": ["patch"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        let params: ApplyPatchInput = match serde_json::from_value(input) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        if params.patch.trim().is_empty() {
            return ToolResult::error("patch must not be empty".to_string());
        }

        // Parse the unified diff or header-format patch.
        let file_patches = match parse_patch(&params.patch) {
            Ok(fp) => fp,
            Err(e) => return ToolResult::error(format!("Failed to parse patch: {}", e)),
        };

        if file_patches.is_empty() {
            return ToolResult::error(
                "No file diffs found in patch (expected --- / +++ or *** File headers)".to_string(),
            );
        }

        // Workspace roots are enforced here because patch targets are parsed
        // from the diff body, not top-level path arguments the dispatcher can
        // inspect.
        for fp in &file_patches {
            let path = ctx.resolve_path(&fp.path);
            if !ctx.path_is_within_workspace(&path) {
                return ToolResult::error_with_code(
                    crate::ToolErrorCode::PermissionDenied,
                    format!(
                        "Tool '{}' was blocked: path '{}' is outside the workspace roots. \
                         Use a path under the working directory or a configured allowed root.",
                        self.name(),
                        fp.path
                    ),
                );
            }
            if let FilePatchKind::Move { to } = &fp.kind {
                let destination = ctx.resolve_path(to);
                if !ctx.path_is_within_workspace(&destination) {
                    return ToolResult::error_with_code(
                        crate::ToolErrorCode::PermissionDenied,
                        format!(
                            "Tool '{}' was blocked: path '{}' is outside the workspace roots. \
                             Use a path under the working directory or a configured allowed root.",
                            self.name(),
                            to
                        ),
                    );
                }
            }
        }

        // Permission check: pass a protected target when one is patched so the
        // guard triggers; otherwise pass a workspace target so routine edits
        // follow the Default lane.
        if !params.dry_run {
            let mut fallback_path: Option<std::path::PathBuf> = None;
            let mut protected_path: Option<std::path::PathBuf> = None;
            for fp in &file_patches {
                let mut inspect = |target: &str| {
                    let resolved = ctx.resolve_path(target);
                    if clawde_core::action_risk::is_protected_path_resolved(
                        resolved.to_string_lossy().as_ref(),
                        Some(&ctx.working_dir),
                    ) {
                        protected_path.get_or_insert(resolved);
                    } else if fallback_path.is_none() {
                        fallback_path = Some(resolved);
                    }
                };
                inspect(&fp.path);
                if let FilePatchKind::Move { to } = &fp.kind {
                    inspect(to);
                }
            }
            let permission_path = protected_path.or(fallback_path);
            if let Some(path) = permission_path {
                if let Err(e) = ctx.check_permission_for_tool_path(
                    self,
                    &format!("ApplyPatch to {} file(s)", file_patches.len()),
                    path,
                    false,
                ) {
                    return ToolResult::error(e.to_string());
                }
            }
        }

        // ----------------------------------------------------------------
        // Process each file in the patch
        // ----------------------------------------------------------------

        let mut total_added: i64 = 0;
        let mut total_removed: i64 = 0;
        let mut file_summaries: Vec<Value> = Vec::new();
        let mut changes: Vec<PendingChange> = Vec::new();

        for fp in &file_patches {
            let path = ctx.resolve_path(&fp.path);
            debug!(path = %path.display(), "ApplyPatch processing file");

            let is_add = matches!(fp.kind, FilePatchKind::Add);
            let is_delete = matches!(fp.kind, FilePatchKind::Delete);
            let move_destination = match &fp.kind {
                FilePatchKind::Move { to } => Some(ctx.resolve_path(to)),
                _ => None,
            };

            if is_add && path.exists() {
                return ToolResult::error(format!(
                    "Add File target already exists: {}",
                    path.display()
                ));
            }
            if !is_add && !path.exists() {
                return ToolResult::error(format!("File not found: {}", path.display()));
            }
            if let Some(destination) = &move_destination {
                if destination != &path && destination.exists() {
                    return ToolResult::error(format!(
                        "Move destination already exists: {}",
                        destination.display()
                    ));
                }
            }

            let original_content = if is_add {
                String::new()
            } else {
                match tokio::fs::read_to_string(&path).await {
                    Ok(c) => c,
                    Err(e) => {
                        return ToolResult::error(format!("Cannot read {}: {}", path.display(), e))
                    }
                }
            };

            let mut file_added: i64 = 0;
            let mut file_removed: i64 = 0;
            let action = match &fp.kind {
                FilePatchKind::Update => "update",
                FilePatchKind::Add => "add",
                FilePatchKind::Delete => "delete",
                FilePatchKind::Move { .. } => "move",
            };

            if is_delete {
                file_removed = original_content.lines().count() as i64;
                if !fp.hunks.is_empty() {
                    return ToolResult::error(format!(
                        "Delete File {} must not include hunks",
                        fp.path
                    ));
                }
            } else {
                // Detect the file's dominant line ending BEFORE editing so we can
                // rejoin with it instead of collapsing everything to LF (#225).
                // `str::lines()` strips both `\n` and `\r\n`, so a CRLF file would
                // otherwise be silently rewritten to LF throughout.
                let eol = crate::line_endings::LineEnding::detect(&original_content);
                let mut lines: Vec<String> =
                    original_content.lines().map(|l| l.to_string()).collect();

                // Apply hunks in order.
                for (hunk_idx, hunk) in fp.hunks.iter().enumerate() {
                    let added = hunk.lines.iter().filter(|(c, _)| *c == '+').count() as i64;
                    let removed = hunk.lines.iter().filter(|(c, _)| *c == '-').count() as i64;

                    lines = match apply_hunk(lines, hunk) {
                        Ok(l) => l,
                        Err(e) => {
                            return ToolResult::error(format!(
                                "Failed to apply hunk {} in {}: {}",
                                hunk_idx + 1,
                                fp.path,
                                e
                            ));
                        }
                    };

                    file_added += added;
                    file_removed += removed;
                }

                let new_content = if lines.is_empty() {
                    String::new()
                } else {
                    // Re-join with the file's original line ending; preserve a
                    // trailing newline if the original had one.
                    let mut s = lines.join(eol.as_str());
                    if original_content.ends_with('\n') || original_content.is_empty() {
                        s.push_str(eol.as_str());
                    }
                    s
                };

                if let Some(destination) = &move_destination {
                    let destination_original = if destination == &path {
                        original_content.clone()
                    } else if destination.exists() {
                        match tokio::fs::read_to_string(destination).await {
                            Ok(c) => c,
                            Err(e) => {
                                return ToolResult::error(format!(
                                    "Cannot read {}: {}",
                                    destination.display(),
                                    e
                                ))
                            }
                        }
                    } else {
                        String::new()
                    };
                    changes.push(PendingChange::Write {
                        path: destination.clone(),
                        original_bytes: destination_original.into_bytes(),
                        new_content: new_content.clone(),
                    });
                    if destination != &path {
                        changes.push(PendingChange::Delete {
                            path: path.clone(),
                            original_bytes: original_content.clone().into_bytes(),
                        });
                    }
                } else {
                    changes.push(PendingChange::Write {
                        path: path.clone(),
                        original_bytes: original_content.clone().into_bytes(),
                        new_content,
                    });
                }
            }

            if is_delete {
                changes.push(PendingChange::Delete {
                    path: path.clone(),
                    original_bytes: original_content.into_bytes(),
                });
            }

            total_added += file_added;
            total_removed += file_removed;

            let mut summary = json!({
                "path": fp.path,
                "action": action,
                "hunks": fp.hunks.len(),
                "lines_added": file_added,
                "lines_removed": file_removed,
            });
            if let FilePatchKind::Move { to } = &fp.kind {
                summary["moved_to"] = json!(to);
            }
            file_summaries.push(summary);
        }

        // ----------------------------------------------------------------
        // Dry-run: return summary without writing
        // ----------------------------------------------------------------

        if params.dry_run {
            return ToolResult::success(format!(
                "Dry run: patch would modify {} file(s) (+{} -{} lines).",
                file_patches.len(),
                total_added,
                total_removed,
            ))
            .with_metadata(json!({
                "dry_run": true,
                "files": file_summaries,
                "total_lines_added": total_added,
                "total_lines_removed": total_removed,
            }));
        }

        // ----------------------------------------------------------------
        // Apply all validated file changes
        // ----------------------------------------------------------------

        for change in &changes {
            match change {
                PendingChange::Write {
                    path,
                    original_bytes,
                    new_content,
                } => {
                    if let Some(parent) = path.parent() {
                        if !parent.exists() {
                            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                                return ToolResult::error(format!(
                                    "Failed to create directory {}: {}",
                                    parent.display(),
                                    e
                                ));
                            }
                        }
                    }
                    if let Err(e) = crate::write_atomic(path, new_content.as_bytes()).await {
                        return ToolResult::error(format!(
                            "Failed to write {}: {}",
                            path.display(),
                            e
                        ));
                    }
                    ctx.record_file_change(
                        path.clone(),
                        original_bytes,
                        new_content.as_bytes(),
                        self.name(),
                    );
                }
                PendingChange::Delete {
                    path,
                    original_bytes,
                } => {
                    if let Err(e) = tokio::fs::remove_file(path).await {
                        return ToolResult::error(format!(
                            "Failed to delete {}: {}",
                            path.display(),
                            e
                        ));
                    }
                    ctx.record_file_change(path.clone(), original_bytes, b"", self.name());
                }
            }
        }

        // Refresh any already-running language server for modified files.
        for change in &changes {
            if let PendingChange::Write { path, .. } = change {
                crate::lsp_tool::touch_lsp_file(path).await;
            }
        }

        ToolResult::success(format!(
            "Applied patch to {} file(s) (+{} -{} lines).",
            file_patches.len(),
            total_added,
            total_removed,
        ))
        .with_metadata(json!({
            "dry_run": false,
            "files": file_summaries,
            "total_lines_added": total_added,
            "total_lines_removed": total_removed,
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_hunk_header() {
        assert_eq!(parse_hunk_header("@@ -12,5 +12,6 @@").unwrap(), 11);
        assert_eq!(parse_hunk_header("@@ -1,3 +1,4 @@ fn foo()").unwrap(), 0);
        assert_eq!(parse_hunk_header("@@ -0,0 +1 @@").unwrap(), 0);
    }

    #[test]
    fn test_apply_hunk_simple() {
        let lines: Vec<String> = vec!["a".into(), "b".into(), "c".into()];
        let hunk = Hunk {
            orig_start: 1,
            lines: vec![(' ', "b".into()), ('-', "c".into()), ('+', "C".into())],
        };
        let result = apply_hunk(lines, &hunk).unwrap();
        assert_eq!(result, vec!["a", "b", "C"]);
    }

    #[test]
    fn test_apply_hunk_context_mismatch() {
        let lines: Vec<String> = vec!["x".into(), "y".into()];
        let hunk = Hunk {
            orig_start: 0,
            lines: vec![('-', "z".into())],
        };
        assert!(apply_hunk(lines, &hunk).is_err());
    }

    #[test]
    fn test_parse_unified_diff_basic() {
        let patch = "\
--- a/foo.txt
+++ b/foo.txt
@@ -1,2 +1,2 @@
 hello
-world
+rust
";
        let fps = parse_unified_diff(patch).unwrap();
        assert_eq!(fps.len(), 1);
        assert_eq!(fps[0].path, "foo.txt");
        assert_eq!(fps[0].hunks.len(), 1);
        let hunk = &fps[0].hunks[0];
        assert_eq!(hunk.orig_start, 0);
        assert_eq!(hunk.lines.len(), 3);
    }

    #[test]
    fn test_parse_unified_diff_two_files() {
        let patch = "\
--- a/a.rs
+++ b/a.rs
@@ -1 +1 @@
-old
+new
--- a/b.rs
+++ b/b.rs
@@ -1 +1 @@
-foo
+bar
";
        let fps = parse_unified_diff(patch).unwrap();
        assert_eq!(fps.len(), 2);
        assert_eq!(fps[0].path, "a.rs");
        assert_eq!(fps[1].path, "b.rs");
    }

    /// #225: applying a patch to a CRLF file must keep CRLF, not collapse the
    /// whole file to LF (str::lines() strips the `\r`).
    #[tokio::test]
    async fn apply_patch_crlf_file_preserves_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        let original = "one\r\ntwo\r\nthree\r\n";
        std::fs::write(&path, original).unwrap();

        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        // Patch content itself uses LF (as a real unified diff would); the
        // target file's CRLF endings must survive the round-trip.
        let patch = "--- a/file.txt\n+++ b/file.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n";
        let res = ApplyPatchTool
            .execute(json!({ "patch": patch }), &ctx)
            .await;
        assert!(!res.is_error, "apply patch failed: {}", res.content);

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "one\r\nTWO\r\nthree\r\n");
        assert_eq!(after.matches('\n').count(), after.matches("\r\n").count());
    }

    /// #226: ApplyPatch writes through `write_atomic`. A successful patch must
    /// leave the file with the right content and NO `.clawde-tmp-*` scratch
    /// file lingering in the directory.
    #[tokio::test]
    async fn apply_patch_writes_atomically_no_tmp_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foo.txt");
        std::fs::write(&path, "hello\nworld\n").unwrap();

        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        let patch = "--- a/foo.txt\n+++ b/foo.txt\n@@ -1,2 +1,2 @@\n hello\n-world\n+rust\n";
        let res = ApplyPatchTool
            .execute(json!({ "patch": patch }), &ctx)
            .await;
        assert!(!res.is_error, "apply patch failed: {}", res.content);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\nrust\n");
        let tmp_left = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".clawde-tmp-"));
        assert!(!tmp_left, "atomic write must not leave a temp file behind");
    }

    #[tokio::test]
    async fn apply_patch_header_add_creates_nested_file_after_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        let patch =
            "*** Begin Patch\n*** Add File: nested/new.txt\n+hello\n+world\n*** End Patch\n";

        let dry = ApplyPatchTool
            .execute(json!({ "patch": patch, "dry_run": true }), &ctx)
            .await;
        assert!(!dry.is_error, "dry run failed: {}", dry.content);
        assert!(!dir.path().join("nested/new.txt").exists());

        let res = ApplyPatchTool
            .execute(json!({ "patch": patch }), &ctx)
            .await;
        assert!(!res.is_error, "add failed: {}", res.content);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("nested/new.txt")).unwrap(),
            "hello\nworld\n"
        );
    }

    #[tokio::test]
    async fn apply_patch_header_delete_removes_file_after_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.txt");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        let patch = "*** Begin Patch\n*** Delete File: old.txt\n*** End Patch\n";

        let dry = ApplyPatchTool
            .execute(json!({ "patch": patch, "dry_run": true }), &ctx)
            .await;
        assert!(!dry.is_error, "dry run failed: {}", dry.content);
        assert!(path.exists());

        let res = ApplyPatchTool
            .execute(json!({ "patch": patch }), &ctx)
            .await;
        assert!(!res.is_error, "delete failed: {}", res.content);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn apply_patch_header_move_updates_content_at_destination() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("old.txt");
        let new_path = dir.path().join("moved/new.txt");
        std::fs::write(&old_path, "one\ntwo\n").unwrap();
        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        let patch = "*** Begin Patch\n*** Update File: old.txt\n*** Move to: moved/new.txt\n@@\n one\n-two\n+TWO\n*** End Patch\n";

        let res = ApplyPatchTool
            .execute(json!({ "patch": patch }), &ctx)
            .await;
        assert!(!res.is_error, "move failed: {}", res.content);
        assert!(!old_path.exists());
        assert_eq!(std::fs::read_to_string(&new_path).unwrap(), "one\nTWO\n");
    }

    #[tokio::test]
    async fn apply_patch_unified_diff_add_and_delete_use_dev_null() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("added.txt");
        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        let add = "--- /dev/null\n+++ b/added.txt\n@@ -0,0 +1,2 @@\n+a\n+b\n";
        let res = ApplyPatchTool.execute(json!({ "patch": add }), &ctx).await;
        assert!(!res.is_error, "unified add failed: {}", res.content);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nb\n");

        let delete = "--- a/added.txt\n+++ /dev/null\n";
        let res = ApplyPatchTool
            .execute(json!({ "patch": delete }), &ctx)
            .await;
        assert!(!res.is_error, "unified delete failed: {}", res.content);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn apply_patch_rejects_paths_outside_workspace_roots() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("escape.txt");
        let ctx = crate::test_support::allow_all_context(dir.path().to_path_buf());
        let patch = format!(
            "*** Begin Patch\n*** Add File: {}\n+escaped\n*** End Patch\n",
            target.display()
        );
        let res = ApplyPatchTool
            .execute(json!({ "patch": patch }), &ctx)
            .await;
        assert!(res.is_error);
        assert_eq!(res.error_code, Some(crate::ToolErrorCode::PermissionDenied));
        assert!(
            res.content.contains("outside the workspace roots"),
            "{}",
            res.content
        );
        assert!(!target.exists());
    }
}
