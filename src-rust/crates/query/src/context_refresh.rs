// Auto-context-refresh for files modified externally.
//
// When a file is modified outside the agent (e.g., git pull, another process),
// we detect the change and refresh the context to avoid stale information.
// Based on Aider's file watcher pattern. The debounced `notify` watcher is the
// fast path; the mtime tracker stays as the polling fallback when the watcher
// is unavailable or behind the working directory root.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use clawde_core::watcher::{FileChangeEvent, FileWatcher, WatcherConfig};
use tokio::sync::broadcast;
use tracing::debug;

/// Tracks file modification times for change detection.
/// Based on Aider's FileWatcher pattern.
#[derive(Debug, Default)]
pub struct FileModificationTracker {
    /// Map of file path to last known modification time.
    modifications: HashMap<PathBuf, SystemTime>,
}

impl FileModificationTracker {
    /// Create a new tracker.
    pub fn new() -> Self {
        Self {
            modifications: HashMap::new(),
        }
    }

    /// Record the current modification time of a file.
    pub fn record_file(&mut self, path: &Path) {
        if let Ok(metadata) = std::fs::metadata(path) {
            if let Ok(modified) = metadata.modified() {
                self.modifications.insert(path.to_path_buf(), modified);
            }
        }
    }

    /// Check if a file has been modified since it was last recorded.
    pub fn is_modified(&self, path: &Path) -> bool {
        if let Ok(metadata) = std::fs::metadata(path) {
            if let Ok(current_modified) = metadata.modified() {
                if let Some(last_known) = self.modifications.get(path) {
                    return current_modified > *last_known;
                }
            }
        }
        false
    }

    /// Update the recorded modification time for a file after refreshing.
    pub fn update_file(&mut self, path: &Path) {
        self.record_file(path);
    }
}

/// Watcher-backed tracker with mtime polling fallback.
pub struct ContextRefreshTracker {
    root: PathBuf,
    tracker: FileModificationTracker,
    watcher: Option<FileWatcher>,
    events: Option<broadcast::Receiver<Vec<FileChangeEvent>>>,
    watcher_attempted: bool,
}

impl ContextRefreshTracker {
    /// Create a tracker rooted at the session working directory. The watcher
    /// starts lazily on the first tracked file, so runs that read no files pay
    /// no filesystem-watch cost.
    pub fn new(watch_root: &Path) -> Self {
        let root = match std::fs::canonicalize(watch_root) {
            Ok(path) => path,
            Err(_) => watch_root.to_path_buf(),
        };
        Self {
            root,
            tracker: FileModificationTracker::new(),
            watcher: None,
            events: None,
            watcher_attempted: false,
        }
    }

    /// Record a file read into context.
    pub fn record_file(&mut self, path: &Path) {
        self.tracker.record_file(path);
        if !self.watcher_attempted {
            self.watcher_attempted = true;
            match FileWatcher::start(&self.root, WatcherConfig::default()) {
                Ok(watcher) => {
                    self.events = Some(watcher.subscribe());
                    self.watcher = Some(watcher);
                }
                Err(error) => {
                    debug!(
                        root = %self.root.display(),
                        error = %error,
                        "file watcher unavailable; using mtime polling for context refresh"
                    );
                }
            }
        }
    }

    /// Update the recorded modification time after refreshing a file.
    pub fn update_file(&mut self, path: &Path) {
        self.tracker.update_file(path);
    }

    /// Return tracked context files changed since their last update. Watcher
    /// batches are drained first; mtime polling stays active as a fallback for
    /// missed events and for files outside the watched root.
    pub fn modified_context_files(&mut self, context_files: &[PathBuf]) -> Vec<PathBuf> {
        let mut modified = Vec::new();
        let mut force_poll = false;
        if let Some(events) = self.events.as_mut() {
            loop {
                match events.try_recv() {
                    Ok(batch) => {
                        for event in batch {
                            if let Some(path) = context_files
                                .iter()
                                .find(|tracked| same_file(&self.root, tracked, &event.path))
                            {
                                if !modified.contains(path) {
                                    modified.push(path.clone());
                                }
                            }
                        }
                    }
                    Err(broadcast::error::TryRecvError::Empty) => break,
                    Err(broadcast::error::TryRecvError::Lagged(_)) => {
                        force_poll = true;
                        break;
                    }
                    Err(broadcast::error::TryRecvError::Closed) => {
                        self.events = None;
                        break;
                    }
                }
            }
        }
        if force_poll {
            for path in context_files {
                if !modified.contains(path) {
                    modified.push(path.clone());
                }
            }
        }
        for path in check_for_external_modifications(&self.tracker, context_files) {
            if !modified.contains(&path) {
                modified.push(path);
            }
        }
        modified
    }
}

fn same_file(root: &Path, tracked: &Path, observed: &Path) -> bool {
    if tracked == observed {
        return true;
    }
    let tracked_absolute = if tracked.is_absolute() {
        tracked.to_path_buf()
    } else {
        root.join(tracked)
    };
    if tracked_absolute == observed {
        return true;
    }
    matches!(
        (std::fs::canonicalize(tracked), std::fs::canonicalize(observed)),
        (Ok(left), Ok(right)) if left == right
    )
}

/// Check if any files in the context have been modified externally.
pub fn check_for_external_modifications(
    tracker: &FileModificationTracker,
    context_files: &[PathBuf],
) -> Vec<PathBuf> {
    context_files
        .iter()
        .filter(|path| tracker.is_modified(path))
        .cloned()
        .collect()
}

/// Refresh a file in context by re-reading it.
pub async fn refresh_file_in_context(path: &Path) -> anyhow::Result<String> {
    let content = tokio::fs::read_to_string(path).await?;
    debug!(path = %path.display(), "Refreshed file in context");
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_file_modification_tracker() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("test.txt");

        // Create a file
        let mut file = File::create(&test_file).unwrap();
        writeln!(file, "initial content").unwrap();

        let mut tracker = FileModificationTracker::new();
        tracker.record_file(&test_file);

        // File should not be modified yet
        assert!(!tracker.is_modified(&test_file));

        // Modify the file
        std::thread::sleep(std::time::Duration::from_millis(10));
        let mut file = File::create(&test_file).unwrap();
        writeln!(file, "modified content").unwrap();

        // File should now be detected as modified
        assert!(tracker.is_modified(&test_file));
    }

    #[tokio::test]
    async fn context_refresh_tracker_detects_modified_file() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("watched.txt");
        std::fs::write(&test_file, "initial").unwrap();
        let mut tracker = ContextRefreshTracker::new(temp_dir.path());
        tracker.record_file(&test_file);

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&test_file, "changed").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;

        let context = vec![test_file.clone()];
        let modified = tracker.modified_context_files(&context);
        assert_eq!(modified, context);

        tracker.update_file(&test_file);
        assert!(tracker.modified_context_files(&context).is_empty());
    }
}
