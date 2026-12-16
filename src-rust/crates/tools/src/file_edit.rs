// FileEdit tool: deterministic file edits with exact-first matching and
// fallback fuzzy strategies for whitespace and indentation drift.
//
// Mirrors the TypeScript Edit tool behaviour. The matching rules are written
// for Clawde: exact match runs first, a fuzzy strategy that finds more than one
// candidate fails with the candidate lines instead of guessing, and the write
// still preserves the file's line endings and runs the formatter hook.

use crate::line_endings::LineEnding;
use crate::{PermissionLevel, Tool, ToolContext, ToolErrorCode, ToolResult};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::debug;

pub struct FileEditTool;

#[derive(Debug, Deserialize)]
struct FileEditInput {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

/// The matching rule that produced an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplaceStrategy {
    Exact,
    LineTrimmed,
    BlockAnchor,
    WhitespaceNormalized,
    IndentationFlexible,
    EscapeNormalized,
    TrimmedBoundary,
    ContextAware,
    MultiOccurrence,
}

impl ReplaceStrategy {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::LineTrimmed => "line-trimmed",
            Self::BlockAnchor => "block-anchor",
            Self::WhitespaceNormalized => "whitespace-normalized",
            Self::IndentationFlexible => "indentation-flexible",
            Self::EscapeNormalized => "escape-normalized",
            Self::TrimmedBoundary => "trimmed-boundary",
            Self::ContextAware => "context-aware",
            Self::MultiOccurrence => "multi-occurrence",
        }
    }
}

#[derive(Debug)]
pub(crate) struct ReplacementOutcome {
    pub(crate) content: String,
    pub(crate) strategy: ReplaceStrategy,
    pub(crate) replacements: usize,
}

#[derive(Debug)]
pub(crate) enum ReplaceError {
    NotFound,
    Ambiguous {
        strategy: ReplaceStrategy,
        count: usize,
        sites: String,
    },
    InvalidMatch,
}

#[derive(Debug, Clone)]
struct CandidateMatch {
    start: usize,
    end: usize,
    replacement: String,
}

struct LineSpec<'a> {
    lines: Vec<&'a str>,
    ends_with_newline: bool,
}

fn old_line_spec(old: &str) -> LineSpec<'_> {
    match old.strip_suffix('\n') {
        Some(body) => LineSpec {
            lines: body.split('\n').collect(),
            ends_with_newline: true,
        },
        None => LineSpec {
            lines: old.split('\n').collect(),
            ends_with_newline: false,
        },
    }
}

/// Byte ranges of each line in `s`, excluding the trailing `\n`.
fn content_line_ranges(s: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (idx, byte) in s.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push((start, idx));
            start = idx + 1;
        }
    }
    if start < s.len() {
        ranges.push((start, s.len()));
    }
    ranges
}

fn span_for_window(
    window: &[(usize, usize)],
    ends_with_newline: bool,
    normalized: &str,
) -> Option<(usize, usize)> {
    let first = window.first()?;
    let last = window.last()?;
    let start = first.0;
    let mut end = last.1;
    if ends_with_newline && normalized.as_bytes().get(end) == Some(&b'\n') {
        end += 1;
    }
    Some((start, end))
}

fn leading_indent(line: &str) -> &str {
    let len = line
        .find(|c: char| c != ' ' && c != '\t')
        .unwrap_or(line.len());
    &line[..len]
}

/// Shift `new` from `old_indent` to `candidate_indent` on lines that carry
/// `old_indent`. When `old_indent` is empty, every non-empty line gains the
/// candidate indentation so a whole-line replacement keeps the target's indent.
fn reindent(new: &str, old_indent: &str, candidate_indent: &str) -> String {
    if old_indent == candidate_indent || new.is_empty() {
        return new.to_string();
    }
    let mut out = String::with_capacity(new.len() + candidate_indent.len());
    for part in new.split_inclusive('\n') {
        let (line, newline) = match part.strip_suffix('\n') {
            Some(line) => (line, "\n"),
            None => (part, ""),
        };
        if line.is_empty() {
            out.push_str(newline);
            continue;
        }
        if !old_indent.is_empty() && line.starts_with(old_indent) {
            out.push_str(candidate_indent);
            out.push_str(&line[old_indent.len()..]);
        } else if old_indent.is_empty() {
            out.push_str(candidate_indent);
            out.push_str(line);
        } else {
            out.push_str(line);
        }
        out.push_str(newline);
    }
    out
}

fn collapse_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn edit_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let max_len = a_chars.len().max(b_chars.len());
    if max_len == 0 {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut cur = vec![0usize; b_chars.len() + 1];
    for (i, ac) in a_chars.iter().enumerate() {
        cur[0] = i + 1;
        for (j, bc) in b_chars.iter().enumerate() {
            let cost = if ac == bc { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let distance = prev[b_chars.len()];
    1.0 - (distance as f64 / max_len as f64)
}

fn find_exact_matches(haystack: &str, needle: &str, replacement: &str) -> Vec<CandidateMatch> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut from = 0usize;
    while from < haystack.len() {
        let Some(rel) = haystack[from..].find(needle) else {
            break;
        };
        let start = from + rel;
        let end = start + needle.len();
        out.push(CandidateMatch {
            start,
            end,
            replacement: replacement.to_string(),
        });
        from = end;
    }
    out
}

fn find_indentation_flexible(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let spec = old_line_spec(old);
    let count = spec.lines.len();
    let ranges = content_line_ranges(normalized);
    if count == 0 || count > ranges.len() {
        return Vec::new();
    }
    let stripped: Vec<&str> = spec
        .lines
        .iter()
        .map(|line| line.trim_start_matches([' ', '\t']))
        .collect();
    let old_indent = leading_indent(spec.lines[0]);
    let mut out = Vec::new();
    for window in ranges.windows(count) {
        let matches = window
            .iter()
            .zip(stripped.iter())
            .all(|(&(start, end), expected)| {
                normalized[start..end].trim_start_matches([' ', '\t']) == *expected
            });
        if !matches {
            continue;
        }
        let candidate_indent = leading_indent(&normalized[window[0].0..window[0].1]);
        let Some((start, end)) = span_for_window(window, spec.ends_with_newline, normalized) else {
            continue;
        };
        out.push(CandidateMatch {
            start,
            end,
            replacement: reindent(new, old_indent, candidate_indent),
        });
    }
    out
}

fn find_line_trimmed(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let spec = old_line_spec(old);
    let count = spec.lines.len();
    let ranges = content_line_ranges(normalized);
    if count == 0 || count > ranges.len() {
        return Vec::new();
    }
    let needle: Vec<&str> = spec.lines.iter().map(|line| line.trim()).collect();
    let mut out = Vec::new();
    for window in ranges.windows(count) {
        let matches = window
            .iter()
            .zip(needle.iter())
            .all(|(&(start, end), expected)| normalized[start..end].trim() == *expected);
        if !matches {
            continue;
        }
        let Some((start, end)) = span_for_window(window, spec.ends_with_newline, normalized) else {
            continue;
        };
        out.push(CandidateMatch {
            start,
            end,
            replacement: new.to_string(),
        });
    }
    out
}

fn find_block_anchor(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let spec = old_line_spec(old);
    let count = spec.lines.len();
    if count < 2 {
        return Vec::new();
    }
    let ranges = content_line_ranges(normalized);
    if count > ranges.len() {
        return Vec::new();
    }
    let anchored: Vec<&str> = spec.lines.iter().map(|line| line.trim()).collect();
    let mut out = Vec::new();
    for window in ranges.windows(count) {
        let first = normalized[window[0].0..window[0].1].trim();
        let last = normalized[window[count - 1].0..window[count - 1].1].trim();
        if first != anchored[0] || last != anchored[count - 1] {
            continue;
        }
        if count > 2 {
            let middle = &anchored[1..count - 1];
            let mut matched = 0usize;
            for (j, expected) in middle.iter().enumerate() {
                let candidate = collapse_line(&normalized[window[j + 1].0..window[j + 1].1]);
                if candidate == *expected || edit_similarity(&candidate, expected) >= 0.8 {
                    matched += 1;
                }
            }
            if matched * 2 < middle.len() {
                continue;
            }
        }
        let Some((start, end)) = span_for_window(window, spec.ends_with_newline, normalized) else {
            continue;
        };
        out.push(CandidateMatch {
            start,
            end,
            replacement: new.to_string(),
        });
    }
    out
}

struct Collapsed {
    text: String,
    /// Original byte range for each char of `text`, in order.
    orig_spans: Vec<(usize, usize)>,
}

fn collapse_whitespace(input: &str) -> Collapsed {
    let mut text = String::with_capacity(input.len());
    let mut orig_spans = Vec::new();
    let mut chars = input.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch.is_whitespace() {
            let mut end = index + ch.len_utf8();
            while let Some(&(next_index, next_ch)) = chars.peek() {
                if next_ch.is_whitespace() {
                    chars.next();
                    end = next_index + next_ch.len_utf8();
                } else {
                    break;
                }
            }
            text.push(' ');
            orig_spans.push((index, end));
        } else {
            text.push(ch);
            orig_spans.push((index, index + ch.len_utf8()));
        }
    }
    Collapsed { text, orig_spans }
}

fn find_whitespace_normalized(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let needle = collapse_whitespace(old);
    if needle.text.is_empty() {
        return Vec::new();
    }
    let haystack = collapse_whitespace(normalized);
    let mut out = Vec::new();
    let mut from = 0usize;
    while from < haystack.text.len() {
        let Some(rel) = haystack.text[from..].find(&needle.text) else {
            break;
        };
        let start_byte = from + rel;
        let end_byte = start_byte + needle.text.len();
        let start_unit = haystack.text[..start_byte].chars().count();
        let end_unit = haystack.text[..end_byte].chars().count();
        if end_unit > start_unit && end_unit <= haystack.orig_spans.len() {
            let start = haystack.orig_spans[start_unit].0;
            let end = haystack.orig_spans[end_unit - 1].1;
            out.push(CandidateMatch {
                start,
                end,
                replacement: new.to_string(),
            });
        }
        from = end_byte;
    }
    out
}

fn unescape_common(input: &str) -> Option<String> {
    if !input.contains('\\') {
        return None;
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    Some(out)
}

fn find_escape_normalized(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let Some(unescaped_old) = unescape_common(old) else {
        return Vec::new();
    };
    let unescaped_old = unescaped_old.replace("\r\n", "\n");
    if unescaped_old.is_empty() || unescaped_old == old {
        return Vec::new();
    }
    let replacement = unescape_common(new).unwrap_or_else(|| new.to_string());
    find_exact_matches(normalized, &unescaped_old, &replacement)
}

fn find_trimmed_boundary(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let needle = old.trim();
    if needle.is_empty() || needle == old {
        return Vec::new();
    }
    let replacement = new.trim().to_string();
    let mut out = Vec::new();
    let mut from = 0usize;
    while from < normalized.len() {
        let Some(rel) = normalized[from..].find(needle) else {
            break;
        };
        let start = from + rel;
        let end = start + needle.len();
        let before_ok = normalized[..start]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let after_ok = normalized[end..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        if before_ok && after_ok {
            out.push(CandidateMatch {
                start,
                end,
                replacement: replacement.clone(),
            });
        }
        from = end;
    }
    out
}

fn find_context_aware(normalized: &str, old: &str, new: &str) -> Vec<CandidateMatch> {
    let spec = old_line_spec(old);
    let count = spec.lines.len();
    let ranges = content_line_ranges(normalized);
    if count == 0 || count > ranges.len() {
        return Vec::new();
    }
    let expected: Vec<String> = spec.lines.iter().map(|line| collapse_line(line)).collect();
    if expected.iter().all(|line| line.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for window in ranges.windows(count) {
        let mut score = 0.0f64;
        let mut ok = true;
        for (j, wanted) in expected.iter().enumerate() {
            let candidate = collapse_line(&normalized[window[j].0..window[j].1]);
            if wanted.is_empty() {
                if !candidate.is_empty() {
                    ok = false;
                    break;
                }
                score += 1.0;
                continue;
            }
            let similarity = edit_similarity(wanted, &candidate);
            if similarity < 0.85 {
                ok = false;
                break;
            }
            score += similarity;
        }
        if !ok || score / (count as f64) < 0.9 {
            continue;
        }
        let Some((start, end)) = span_for_window(window, spec.ends_with_newline, normalized) else {
            continue;
        };
        out.push(CandidateMatch {
            start,
            end,
            replacement: new.to_string(),
        });
    }
    out
}

/// Exact-first composite replacement over the LF-normalized edit strings.
///
/// `original` is the raw file content (any line endings); unmatched regions
/// keep their original bytes. Strategies run in this order: exact,
/// indentation-flexible, line-trimmed, block-anchor, trimmed-boundary,
/// whitespace-normalized, escape-normalized, context-aware. The first strategy that
/// finds a match wins. More than one candidate without `replace_all` is an
/// ambiguity error with the candidate lines; `replace_all` replaces every
/// candidate and reports `multi-occurrence`.
pub(crate) struct CompositeReplacer;

impl CompositeReplacer {
    pub(crate) fn replace(
        &self,
        original: &str,
        old_norm: &str,
        new_norm: &str,
        replace_all: bool,
    ) -> Result<ReplacementOutcome, ReplaceError> {
        if old_norm.is_empty() {
            return Err(ReplaceError::NotFound);
        }
        let eol = LineEnding::detect(original);
        let normalized = original.replace("\r\n", "\n");
        let exact_count = normalized.matches(old_norm).count();
        if exact_count == 1 || (exact_count > 1 && replace_all) {
            let (content, replacements) = crate::line_endings::replace_preserving_eol(
                original,
                old_norm,
                new_norm,
                eol,
                replace_all,
            );
            return Ok(ReplacementOutcome {
                content,
                strategy: ReplaceStrategy::Exact,
                replacements,
            });
        }
        if exact_count > 1 {
            return Err(ReplaceError::Ambiguous {
                strategy: ReplaceStrategy::Exact,
                count: exact_count,
                sites: crate::match_sites_clause(&normalized, old_norm),
            });
        }

        let finders: [(ReplaceStrategy, fn(&str, &str, &str) -> Vec<CandidateMatch>); 7] = [
            (
                ReplaceStrategy::IndentationFlexible,
                find_indentation_flexible,
            ),
            (ReplaceStrategy::LineTrimmed, find_line_trimmed),
            (ReplaceStrategy::BlockAnchor, find_block_anchor),
            (ReplaceStrategy::TrimmedBoundary, find_trimmed_boundary),
            (
                ReplaceStrategy::WhitespaceNormalized,
                find_whitespace_normalized,
            ),
            (ReplaceStrategy::EscapeNormalized, find_escape_normalized),
            (ReplaceStrategy::ContextAware, find_context_aware),
        ];
        for (strategy, finder) in finders {
            let matches = finder(&normalized, old_norm, new_norm);
            if matches.is_empty() {
                continue;
            }
            if matches.len() == 1 {
                return Self::finish(original, &matches, strategy);
            }
            if replace_all {
                return Self::finish(original, &matches, ReplaceStrategy::MultiOccurrence);
            }
            return Err(ReplaceError::Ambiguous {
                strategy,
                count: matches.len(),
                sites: describe_match_offsets(&normalized, &matches),
            });
        }
        Err(ReplaceError::NotFound)
    }

    fn finish(
        original: &str,
        matches: &[CandidateMatch],
        strategy: ReplaceStrategy,
    ) -> Result<ReplacementOutcome, ReplaceError> {
        let eol = LineEnding::detect(original);
        let spans: Vec<(usize, usize, String)> = matches
            .iter()
            .map(|m| (m.start, m.end, m.replacement.clone()))
            .collect();
        let content = crate::line_endings::replace_spans_preserving_eol(original, &spans, eol)
            .ok_or(ReplaceError::InvalidMatch)?;
        Ok(ReplacementOutcome {
            content,
            strategy,
            replacements: matches.len(),
        })
    }
}

fn describe_match_offsets(normalized: &str, matches: &[CandidateMatch]) -> String {
    if matches.is_empty() {
        return String::new();
    }
    let lines: Vec<usize> = matches
        .iter()
        .map(|m| {
            normalized[..m.start.min(normalized.len())]
                .matches('\n')
                .count()
                + 1
        })
        .collect();
    let shown: Vec<String> = lines
        .iter()
        .take(crate::MATCH_SITES_LISTED)
        .map(|line| line.to_string())
        .collect();
    let mut rendered = format!("line {}", shown.join(", "));
    if lines.len() > crate::MATCH_SITES_LISTED {
        rendered.push_str(&format!(
            ", … (+{} more)",
            lines.len() - crate::MATCH_SITES_LISTED
        ));
    }
    format!(" ({rendered})")
}

#[async_trait]
impl Tool for FileEditTool {
    // Gates itself: calls `ctx.check_permission_for_path` in `execute()` (#210).
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        clawde_core::constants::TOOL_NAME_FILE_EDIT
    }

    fn description(&self) -> &str {
        "Performs exact or near-exact string replacements in files. The edit will \
         FAIL if `old_string` is not unique in the file (unless `replace_all` is \
         true). Exact matches run first; whitespace, indentation and small-context \
         drift are matched by fallback strategies, and ambiguity reports the matching \
         lines. You MUST read the file first before editing. Preserve the exact \
         indentation as it appears in the file."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::Write
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "The absolute path to the file to modify"
                },
                "old_string": {
                    "type": "string",
                    "description": "The text to replace (must be unique in the file unless replace_all is true)"
                },
                "new_string": {
                    "type": "string",
                    "description": "The text to replace it with (must be different from old_string)"
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace all occurrences of old_string (default false)"
                }
            },
            "required": ["file_path", "old_string", "new_string"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        let params: FileEditInput = match serde_json::from_value(input) {
            Ok(p) => p,
            Err(e) => {
                return ToolResult::error_with_code(
                    ToolErrorCode::InvalidInput,
                    format!("Invalid input: {}", e),
                )
            }
        };

        // Validate old != new
        if params.old_string == params.new_string {
            return ToolResult::error_with_code(
                ToolErrorCode::InvalidInput,
                "old_string and new_string must be different".to_string(),
            );
        }

        if params.old_string.is_empty() {
            return ToolResult::error_with_code(
                ToolErrorCode::InvalidInput,
                "old_string must not be empty".to_string(),
            );
        }

        let path = ctx.resolve_path(&params.file_path);
        debug!(path = %path.display(), "Editing file");

        // Permission check
        if let Err(e) = ctx.check_permission_for_tool_path(
            self,
            &format!("Edit {}", path.display()),
            path.clone(),
            false,
        ) {
            return ToolResult::error_with_code(ToolErrorCode::PermissionDenied, e.to_string());
        }

        // Read current content
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => {
                return ToolResult::error_with_code(
                    ToolErrorCode::InvalidInput,
                    format!("Failed to read file {}: {}", path.display(), e),
                );
            }
        };

        // Matching uses an LF-normalized view so CRLF/LF differences never
        // affect the match, but only the lines the edit actually changes are
        // rewritten (#225).
        let old_string = params.old_string.replace("\r\n", "\n");
        let new_string = params.new_string.replace("\r\n", "\n");

        let outcome =
            match CompositeReplacer.replace(&content, &old_string, &new_string, params.replace_all)
            {
                Ok(outcome) => outcome,
                Err(ReplaceError::NotFound) => {
                    return ToolResult::error_with_code(
                        ToolErrorCode::InvalidInput,
                        format!(
                            "old_string not found in {}. Make sure the string matches exactly, \
                         including whitespace and indentation.",
                            path.display()
                        ),
                    )
                }
                Err(ReplaceError::Ambiguous {
                    strategy,
                    count,
                    sites,
                }) => {
                    return ToolResult::error_with_code(
                        ToolErrorCode::InvalidInput,
                        format!(
                        "old_string appears {} times in {}{sites} (matched by {}). Either provide \
                         a larger string with more surrounding context to make it unique, or set \
                         replace_all to true to replace every occurrence.",
                        count,
                        path.display(),
                        strategy.name()
                    ),
                    )
                }
                Err(ReplaceError::InvalidMatch) => {
                    return ToolResult::error_with_code(
                        ToolErrorCode::InvalidInput,
                        format!(
                            "Failed to apply edit to {}: matched spans could not be mapped back \
                         to the file.",
                            path.display()
                        ),
                    )
                }
            };
        let new_content = outcome.content;

        // Write back
        if let Err(e) = crate::write_atomic(&path, new_content.as_bytes()).await {
            return ToolResult::error(format!("Failed to write file {}: {}", path.display(), e));
        }

        ctx.record_file_change(
            path.clone(),
            content.as_bytes(),
            new_content.as_bytes(),
            self.name(),
        );

        // Run any configured formatter for this file type.
        crate::try_format_file(&path.to_string_lossy(), ctx).await;
        // Refresh any already-running language server with the new contents.
        crate::lsp_tool::touch_lsp_file(&path).await;

        let replacements = outcome.replacements;
        let mut msg = format!(
            "Successfully edited {} ({} replacement{}).",
            path.display(),
            replacements,
            if replacements != 1 { "s" } else { "" }
        );
        if outcome.strategy != ReplaceStrategy::Exact {
            msg.push_str(&format!(
                " Matched with strategy '{}'.",
                outcome.strategy.name()
            ));
        }

        ToolResult::success(msg).with_metadata(json!({
            "file_path": path.display().to_string(),
            "replacements": replacements,
            "strategy": outcome.strategy.name(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::allow_all_context;

    #[test]
    fn composite_exact_runs_first_and_reports_exact() {
        let out = CompositeReplacer
            .replace("let x = 1;\n", "x = 1", "x = 2", false)
            .unwrap();
        assert_eq!(out.content, "let x = 2;\n");
        assert_eq!(out.strategy, ReplaceStrategy::Exact);
        assert_eq!(out.replacements, 1);
    }

    #[test]
    fn composite_indentation_flexible_reindents_replacement() {
        let original = "    let x = 1;\n";
        let out = CompositeReplacer
            .replace(original, "\tlet x = 1;\n", "\tlet x = 2;\n", false)
            .unwrap();
        assert_eq!(out.content, "    let x = 2;\n");
        assert_eq!(out.strategy, ReplaceStrategy::IndentationFlexible);
    }

    #[test]
    fn composite_line_trimmed_matches_drifting_trailing_whitespace() {
        let original = "fn main() {\n    println!(\"hi\");  \n}\n";
        let old = "fn main() {\n    println!(\"hi\");\n}";
        let new = "fn main() {\n    println!(\"bye\");\n}";
        let out = CompositeReplacer
            .replace(original, old, new, false)
            .unwrap();
        assert_eq!(out.content, "fn main() {\n    println!(\"bye\");\n}\n");
        assert_eq!(out.strategy, ReplaceStrategy::LineTrimmed);
    }

    #[test]
    fn composite_block_anchor_tolerates_drifting_middle_line() {
        let original = "alpha\nlet value = compute( 1 );\ndelta\n";
        let old = "alpha\nlet value = compute(1);\ndelta";
        let new = "alpha\nlet value = compute(2);\ndelta";
        let out = CompositeReplacer
            .replace(original, old, new, false)
            .unwrap();
        assert_eq!(out.content, "alpha\nlet value = compute(2);\ndelta\n");
        assert_eq!(out.strategy, ReplaceStrategy::BlockAnchor);
    }

    #[test]
    fn composite_whitespace_normalized_collapses_runs() {
        let original = "let   x =\t1;\n";
        let out = CompositeReplacer
            .replace(original, "let x = 1;", "let y = 2;", false)
            .unwrap();
        assert_eq!(out.content, "let y = 2;\n");
        assert_eq!(out.strategy, ReplaceStrategy::WhitespaceNormalized);
    }

    #[test]
    fn composite_escape_normalized_unescapes_needle() {
        let original = "line1\nline2\n";
        let out = CompositeReplacer
            .replace(original, "line1\\nline2", "line1\\nchanged", false)
            .unwrap();
        assert_eq!(out.content, "line1\nchanged\n");
        assert_eq!(out.strategy, ReplaceStrategy::EscapeNormalized);
    }

    #[test]
    fn composite_trimmed_boundary_keeps_surrounding_whitespace() {
        let original = "    let x = 1;\n";
        let out = CompositeReplacer
            .replace(original, "\n  let x = 1;\n  ", "  let x = 2;\n", false)
            .unwrap();
        assert_eq!(out.content, "    let x = 2;\n");
        assert_eq!(out.strategy, ReplaceStrategy::TrimmedBoundary);
    }

    #[test]
    fn composite_context_aware_tolerates_small_typo() {
        let original = "let result = calculate_value(input);\n";
        let old = "let result = calculate_valu_(input);";
        let new = "let result = calculate_value(other);";
        let out = CompositeReplacer
            .replace(original, old, new, false)
            .unwrap();
        assert_eq!(out.content, "let result = calculate_value(other);\n");
        assert_eq!(out.strategy, ReplaceStrategy::ContextAware);
    }

    #[test]
    fn composite_ambiguity_reports_strategy_and_lines() {
        let original = "  foo\n    foo\n";
        let err = CompositeReplacer.replace(original, "\tfoo", "\tbar", false);
        match err {
            Err(ReplaceError::Ambiguous {
                strategy,
                count,
                sites,
            }) => {
                assert_eq!(strategy, ReplaceStrategy::IndentationFlexible);
                assert_eq!(count, 2);
                assert!(sites.contains("line 1, 2"), "sites: {sites}");
            }
            other => panic!("expected ambiguity, got: {other:?}"),
        }
    }

    #[test]
    fn composite_replace_all_fuzzy_reports_multi_occurrence() {
        let original = "    foo\n  foo\n";
        let out = CompositeReplacer
            .replace(original, "\tfoo", "\tbar", true)
            .unwrap();
        assert_eq!(out.content, "    bar\n  bar\n");
        assert_eq!(out.strategy, ReplaceStrategy::MultiOccurrence);
        assert_eq!(out.replacements, 2);
    }

    /// #225: editing a CRLF file must keep CRLF; only the edited line changes.
    #[tokio::test]
    async fn edit_crlf_file_preserves_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crlf.txt");
        let original = "line one\r\nline two\r\nline three\r\n";
        std::fs::write(&path, original).unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "line two",
                    "new_string": "LINE TWO",
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "edit failed: {}", res.content);

        let after = std::fs::read_to_string(&path).unwrap();
        // Only the target changed; every other line kept its CRLF.
        assert_eq!(after, "line one\r\nLINE TWO\r\nline three\r\n");
        // No line ending was flipped to a bare LF.
        assert_eq!(after.matches('\n').count(), after.matches("\r\n").count());
    }

    /// #225: an LF file must stay LF (no stray CR introduced).
    #[tokio::test]
    async fn edit_lf_file_stays_lf() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lf.txt");
        let original = "line one\nline two\nline three\n";
        std::fs::write(&path, original).unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "line two",
                    "new_string": "LINE TWO",
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "edit failed: {}", res.content);

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "line one\nLINE TWO\nline three\n");
        assert!(!after.contains('\r'), "LF file gained a CR: {:?}", after);
    }

    #[tokio::test]
    async fn edit_basic_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edit.txt");
        std::fs::write(&path, "before\nhello world\nafter\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "hello world",
                    "new_string": "goodbye moon",
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "edit failed: {}", res.content);

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "before\ngoodbye moon\nafter\n");
        assert_eq!(
            res.metadata.as_ref().and_then(|m| m.get("strategy")),
            Some(&json!("exact"))
        );
    }

    #[tokio::test]
    async fn edit_fuzzy_strategy_preserves_crlf_and_reports_strategy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fuzzy_crlf.txt");
        std::fs::write(&path, "  foo\r\nbar\r\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "    foo",
                    "new_string": "    baz",
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "edit failed: {}", res.content);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "  baz\r\nbar\r\n");
        assert_eq!(
            res.metadata.as_ref().and_then(|m| m.get("strategy")),
            Some(&json!("indentation-flexible"))
        );
        assert!(res.content.contains("indentation-flexible"));
    }

    #[tokio::test]
    async fn edit_fuzzy_ambiguity_names_the_matching_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fuzzy_dup.txt");
        std::fs::write(&path, "  foo\n    foo\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "\tfoo",
                    "new_string": "\tbar",
                }),
                &ctx,
            )
            .await;
        assert!(
            res.is_error,
            "ambiguous fuzzy edit must fail: {}",
            res.content
        );
        assert_eq!(res.error_code, Some(ToolErrorCode::InvalidInput));
        assert!(
            res.content.contains("line 1, 2"),
            "ambiguity error should name the matching lines, got: {}",
            res.content
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "  foo\n    foo\n");
    }

    #[tokio::test]
    async fn edit_replace_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replace_all.txt");
        std::fs::write(&path, "foo\nbar\nfoo\nbar\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "foo",
                    "new_string": "baz",
                    "replace_all": true,
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "edit failed: {}", res.content);

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "baz\nbar\nbaz\nbar\n");
    }

    #[tokio::test]
    async fn edit_fails_when_old_string_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notfound.txt");
        std::fs::write(&path, "existing content\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "this does not exist",
                    "new_string": "replacement",
                }),
                &ctx,
            )
            .await;
        assert!(res.is_error, "expected error for missing old_string");
        assert_eq!(res.error_code, Some(ToolErrorCode::InvalidInput));
        assert!(res.content.contains("not found"));
    }

    #[tokio::test]
    async fn edit_fails_on_duplicate_without_replace_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("duplicate.txt");
        std::fs::write(&path, "repeat\nrepeat\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "repeat",
                    "new_string": "unique",
                }),
                &ctx,
            )
            .await;
        assert!(res.is_error, "expected error for duplicate old_string");
        assert_eq!(res.error_code, Some(ToolErrorCode::InvalidInput));
        assert!(res.content.contains("appears"));
        // The report must locate the matches — that is what lets the model fix
        // the ambiguity in one step instead of re-reading and guessing.
        assert!(
            res.content.contains("line 1, 2"),
            "ambiguity error should name the matching lines, got: {}",
            res.content
        );
    }

    #[tokio::test]
    async fn edit_fails_when_old_equals_new() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.txt");
        std::fs::write(&path, "content\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "same",
                    "new_string": "same",
                }),
                &ctx,
            )
            .await;
        assert!(res.is_error, "expected error for identical strings");
        assert_eq!(res.error_code, Some(ToolErrorCode::InvalidInput));
    }

    #[tokio::test]
    async fn edit_fails_on_empty_old_string() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty_old.txt");
        std::fs::write(&path, "content\n").unwrap();

        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(
                json!({
                    "file_path": path.to_string_lossy(),
                    "old_string": "",
                    "new_string": "new",
                }),
                &ctx,
            )
            .await;
        assert!(res.is_error, "expected error for empty old_string");
        assert_eq!(res.error_code, Some(ToolErrorCode::InvalidInput));
    }

    #[tokio::test]
    async fn edit_invalid_input_missing_fields() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = FileEditTool
            .execute(json!({"file_path": "some/path"}), &ctx)
            .await;
        assert!(res.is_error, "expected error for missing fields");
        assert_eq!(res.error_code, Some(ToolErrorCode::InvalidInput));
        assert!(res.content.contains("Invalid input"));
    }
}
