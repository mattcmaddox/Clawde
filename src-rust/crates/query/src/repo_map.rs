// Compact repository map injected into the request context.
//
// The map is deterministic, bounded by both entry count and character budget,
// and skips hidden or generated directories. It gives the model a cheap
// overview without replacing targeted Glob/Grep/Read calls.

use std::path::Path;

pub(crate) const DEFAULT_REPO_MAP_MAX_CHARS: usize = 4_000;
const MAX_REPO_MAP_ENTRIES: usize = 160;
const MAX_REPO_MAP_DEPTH: usize = 4;
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
];

/// Build a bounded repository map rooted at `working_dir`.
pub(crate) fn build_repository_map(working_dir: &Path, max_chars: usize) -> String {
    if max_chars == 0 || !working_dir.is_dir() {
        return String::new();
    }
    let mut entries = Vec::new();
    let mut truncated = false;
    collect_entries(working_dir, working_dir, 0, &mut entries, &mut truncated);
    if entries.is_empty() {
        return String::new();
    }
    entries.sort();
    entries.dedup();

    let mut out = format!("Repository map (bounded, max {MAX_REPO_MAP_ENTRIES} entries):");
    let note_reserve = 96usize;
    let mut shown = 0usize;
    for entry in &entries {
        let line = format!("\n{entry}");
        if out.chars().count() + line.chars().count() + note_reserve > max_chars {
            truncated = true;
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    if truncated || shown < entries.len() {
        let omitted = entries.len().saturating_sub(shown);
        let note = if omitted > 0 {
            format!("\n[map truncated: {omitted} more entries; use Glob or Grep for detail]")
        } else {
            "\n[map truncated; use Glob or Grep for detail]".to_string()
        };
        if out.chars().count() + note.chars().count() <= max_chars {
            out.push_str(&note);
        }
    }
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars).collect();
    }
    out
}

fn collect_entries(
    base: &Path,
    dir: &Path,
    depth: usize,
    entries: &mut Vec<String>,
    truncated: &mut bool,
) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = read_dir.flatten().collect();
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        if entries.len() >= MAX_REPO_MAP_ENTRIES {
            *truncated = true;
            return;
        }
        let name = child.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = child.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = child.path();
        let Ok(relative) = path.strip_prefix(base) else {
            continue;
        };
        let relative = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if file_type.is_dir() {
            if SKIPPED_DIRS.contains(&name) {
                continue;
            }
            entries.push(format!("{relative}/"));
            if depth < MAX_REPO_MAP_DEPTH {
                collect_entries(base, &path, depth + 1, entries, truncated);
            } else {
                *truncated = true;
            }
        } else if file_type.is_file() {
            entries.push(relative);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, relative: &str) {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, "x").unwrap();
    }

    #[test]
    fn map_is_deterministic_and_skips_hidden_and_generated_dirs() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "README.md");
        write(dir.path(), "src/main.rs");
        write(dir.path(), "src/lib.rs");
        write(dir.path(), ".git/config");
        write(dir.path(), "target/debug/out");
        write(dir.path(), "node_modules/pkg/index.js");
        write(dir.path(), ".hidden/secret");

        let first = build_repository_map(dir.path(), DEFAULT_REPO_MAP_MAX_CHARS);
        let second = build_repository_map(dir.path(), DEFAULT_REPO_MAP_MAX_CHARS);

        assert_eq!(first, second);
        assert!(first.contains("README.md"));
        assert!(first.contains("src/"));
        assert!(first.contains("src/main.rs"));
        assert!(!first.contains(".git"));
        assert!(!first.contains("target"));
        assert!(!first.contains("node_modules"));
        assert!(!first.contains(".hidden"));
    }

    #[test]
    fn map_respects_the_character_budget() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..80 {
            write(dir.path(), &format!("src/module_{index:02}/file.rs"));
        }
        let map = build_repository_map(dir.path(), 160);
        assert!(
            map.chars().count() <= 160,
            "got {} chars",
            map.chars().count()
        );
        assert!(map.contains("Repository map"));
    }

    #[test]
    fn empty_or_missing_workspace_returns_an_empty_map() {
        let dir = tempfile::tempdir().unwrap();
        assert!(build_repository_map(dir.path(), DEFAULT_REPO_MAP_MAX_CHARS).is_empty());
        assert!(
            build_repository_map(&dir.path().join("missing"), DEFAULT_REPO_MAP_MAX_CHARS)
                .is_empty()
        );
        assert!(build_repository_map(dir.path(), 0).is_empty());
    }
}
