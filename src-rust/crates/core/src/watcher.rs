//! Debounced filesystem watcher for project files.
//!
//! Wraps `notify`, drops ignored paths, merges events per path inside a
//! debounce window, and broadcasts each batch to subscribers. Callers that get
//! an error from [`FileWatcher::start`] keep their polling fallback.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use glob::Pattern;
use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use thiserror::Error;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// Default debounce window for batching filesystem events.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(150);

/// Upper bound on how long continuous events may delay a batch.
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(2);

/// Paths ignored unless the caller supplies its own ignore list.
pub const DEFAULT_IGNORE_GLOBS: &[&str] = &[
    "**/.git",
    "**/.hg",
    "**/.svn",
    "**/node_modules",
    "**/target",
    "**/.DS_Store",
];

/// Error returned when a watcher cannot start.
#[derive(Debug, Error)]
pub enum WatcherError {
    #[error("file watcher I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("file watcher error: {0}")]
    Notify(#[from] notify::Error),

    #[error("invalid ignore glob `{pattern}`: {message}")]
    InvalidGlob { pattern: String, message: String },
}

/// Kind of change reported for one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileChangeKind {
    Created,
    Modified,
    Removed,
}

/// One changed path in a debounced batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChangeEvent {
    pub path: PathBuf,
    pub kind: FileChangeKind,
}

/// Settings for [`FileWatcher::start`].
#[derive(Debug, Clone)]
pub struct WatcherConfig {
    pub debounce: Duration,
    /// Glob patterns matched against the path relative to the watch root, its
    /// ancestor prefixes, and its file name. A pattern that starts with `**/`
    /// also matches at the root.
    pub ignore_globs: Vec<String>,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE,
            ignore_globs: DEFAULT_IGNORE_GLOBS
                .iter()
                .map(|pattern| (*pattern).to_string())
                .collect(),
        }
    }
}

struct IgnorePattern {
    pattern: Pattern,
    without_recursive_prefix: Option<Pattern>,
}

struct IgnoreMatcher {
    patterns: Vec<IgnorePattern>,
}

impl IgnoreMatcher {
    fn new(globs: &[String]) -> Result<Self, WatcherError> {
        let mut patterns = Vec::new();
        for glob in globs {
            let trimmed = glob.trim();
            if trimmed.is_empty() {
                continue;
            }
            let pattern = Pattern::new(trimmed).map_err(|error| WatcherError::InvalidGlob {
                pattern: trimmed.to_string(),
                message: error.msg.to_string(),
            })?;
            let without_recursive_prefix = trimmed.strip_prefix("**/").and_then(|tail| {
                if tail.is_empty() {
                    None
                } else {
                    Pattern::new(tail).ok()
                }
            });
            patterns.push(IgnorePattern {
                pattern,
                without_recursive_prefix,
            });
        }
        Ok(Self { patterns })
    }

    fn matches_path(&self, candidate: &str) -> bool {
        self.patterns.iter().any(|ignore| {
            ignore.pattern.matches(candidate)
                || ignore
                    .without_recursive_prefix
                    .as_ref()
                    .is_some_and(|pattern| pattern.matches(candidate))
        })
    }

    fn is_ignored(&self, root: &Path, path: &Path) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        let relative = path.strip_prefix(root).unwrap_or(path);
        let relative_text = normalize_path(relative);
        if relative_text.is_empty() {
            return false;
        }
        if self.matches_path(&relative_text) {
            return true;
        }
        if let Some(name) = relative.file_name().and_then(|name| name.to_str()) {
            if self.matches_path(name) {
                return true;
            }
        }
        for ancestor in relative.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                continue;
            }
            if self.matches_path(&normalize_path(ancestor)) {
                return true;
            }
        }
        false
    }
}

fn normalize_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.contains('\\') {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

enum WatchMessage {
    Event(Event),
    Stop,
}

/// Running watch over one root tree.
pub struct FileWatcher {
    root: PathBuf,
    tx: broadcast::Sender<Vec<FileChangeEvent>>,
    stop_tx: mpsc::Sender<WatchMessage>,
    watcher: Option<RecommendedWatcher>,
    thread: Option<JoinHandle<()>>,
}

impl FileWatcher {
    /// Start watching `root` recursively.
    pub fn start(root: impl AsRef<Path>, config: WatcherConfig) -> Result<Self, WatcherError> {
        let root = std::fs::canonicalize(root.as_ref())?;
        let matcher = IgnoreMatcher::new(&config.ignore_globs)?;
        let (raw_tx, raw_rx) = mpsc::channel::<WatchMessage>();
        let (tx, _) = broadcast::channel(64);
        let callback_tx = raw_tx.clone();
        let mut watcher =
            notify::recommended_watcher(move |result: notify::Result<Event>| match result {
                Ok(event) => {
                    if callback_tx.send(WatchMessage::Event(event)).is_err() {
                        debug!("file watcher debounce thread stopped; event dropped");
                    }
                }
                Err(error) => warn!(error = %error, "file watcher reported an error"),
            })?;
        watcher.watch(&root, RecursiveMode::Recursive)?;
        let thread_tx = tx.clone();
        let thread_root = root.clone();
        let debounce = config.debounce;
        let thread = std::thread::Builder::new()
            .name("clawde-file-watcher".to_string())
            .spawn(move || {
                debounce_loop(raw_rx, thread_tx, thread_root, matcher, debounce);
            })?;
        Ok(Self {
            root,
            tx,
            stop_tx: raw_tx,
            watcher: Some(watcher),
            thread: Some(thread),
        })
    }

    /// Subscribe to debounced batches of changes.
    pub fn subscribe(&self) -> broadcast::Receiver<Vec<FileChangeEvent>> {
        self.tx.subscribe()
    }

    /// Canonical watch root.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for FileWatcher {
    fn drop(&mut self) {
        drop(self.watcher.take());
        let _ = self.stop_tx.send(WatchMessage::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn debounce_loop(
    rx: mpsc::Receiver<WatchMessage>,
    tx: broadcast::Sender<Vec<FileChangeEvent>>,
    root: PathBuf,
    matcher: IgnoreMatcher,
    debounce: Duration,
) {
    let max_wait = MAX_DEBOUNCE_WAIT.max(debounce);
    let mut pending: BTreeMap<PathBuf, FileChangeKind> = BTreeMap::new();
    let mut deadline: Option<Instant> = None;
    let mut first_event: Option<Instant> = None;

    loop {
        if let Some(current_deadline) = deadline {
            let wait = current_deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(WatchMessage::Event(event)) => {
                    let now = Instant::now();
                    if apply_event(event, &root, &matcher, &mut pending) {
                        if first_event.is_none() {
                            first_event = Some(now);
                        }
                        deadline = Some(next_deadline(now, debounce, max_wait, first_event));
                    }
                }
                Ok(WatchMessage::Stop) => break,
                Err(RecvTimeoutError::Timeout) => {
                    flush_pending(&tx, &mut pending);
                    deadline = None;
                    first_event = None;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(WatchMessage::Event(event)) => {
                    let now = Instant::now();
                    if apply_event(event, &root, &matcher, &mut pending) {
                        first_event = Some(now);
                        deadline = Some(next_deadline(now, debounce, max_wait, first_event));
                    }
                }
                Ok(WatchMessage::Stop) | Err(_) => break,
            }
        }
    }
}

fn next_deadline(
    now: Instant,
    debounce: Duration,
    max_wait: Duration,
    first_event: Option<Instant>,
) -> Instant {
    let quiet = now + debounce;
    match first_event {
        Some(start) => quiet.min(start + max_wait),
        None => quiet,
    }
}

fn apply_event(
    event: Event,
    root: &Path,
    matcher: &IgnoreMatcher,
    pending: &mut BTreeMap<PathBuf, FileChangeKind>,
) -> bool {
    let mut changed = false;
    for change in map_event(event) {
        if matcher.is_ignored(root, &change.path) {
            continue;
        }
        pending
            .entry(change.path)
            .and_modify(|previous| *previous = merge_kind(*previous, change.kind))
            .or_insert(change.kind);
        changed = true;
    }
    changed
}

fn flush_pending(
    tx: &broadcast::Sender<Vec<FileChangeEvent>>,
    pending: &mut BTreeMap<PathBuf, FileChangeKind>,
) {
    if pending.is_empty() {
        return;
    }
    let batch = std::mem::take(pending)
        .into_iter()
        .map(|(path, kind)| FileChangeEvent { path, kind })
        .collect::<Vec<_>>();
    let _ = tx.send(batch);
}

fn merge_kind(previous: FileChangeKind, next: FileChangeKind) -> FileChangeKind {
    if next == FileChangeKind::Removed {
        FileChangeKind::Removed
    } else if next == FileChangeKind::Created
        || (previous == FileChangeKind::Created && next == FileChangeKind::Modified)
    {
        FileChangeKind::Created
    } else {
        FileChangeKind::Modified
    }
}

fn map_event(event: Event) -> Vec<FileChangeEvent> {
    let map_all = |kind: FileChangeKind| {
        event
            .paths
            .iter()
            .cloned()
            .map(|path| FileChangeEvent { path, kind })
            .collect::<Vec<_>>()
    };
    match event.kind {
        EventKind::Access(_) | EventKind::Other => Vec::new(),
        EventKind::Create(_) => map_all(FileChangeKind::Created),
        EventKind::Remove(_) => map_all(FileChangeKind::Removed),
        EventKind::Modify(ModifyKind::Name(mode)) => match mode {
            RenameMode::Both => {
                let mut changes = Vec::new();
                if let Some((from, rest)) = event.paths.split_first() {
                    changes.push(FileChangeEvent {
                        path: from.clone(),
                        kind: FileChangeKind::Removed,
                    });
                    changes.extend(rest.iter().cloned().map(|path| FileChangeEvent {
                        path,
                        kind: FileChangeKind::Created,
                    }));
                }
                changes
            }
            RenameMode::From => map_all(FileChangeKind::Removed),
            RenameMode::To => map_all(FileChangeKind::Created),
            RenameMode::Any | RenameMode::Other => map_all(FileChangeKind::Modified),
        },
        EventKind::Modify(_) | EventKind::Any => map_all(FileChangeKind::Modified),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn raw_event(kind: EventKind, paths: &[&str]) -> Event {
        Event {
            kind,
            paths: paths.iter().map(PathBuf::from).collect(),
            attrs: Default::default(),
        }
    }

    #[test]
    fn ignore_matcher_filters_directory_and_file_globs() {
        let root = Path::new("/repo");
        let config = WatcherConfig {
            ignore_globs: vec![
                "**/.git".to_string(),
                "**/node_modules".to_string(),
                "*.log".to_string(),
            ],
            ..Default::default()
        };
        let matcher = IgnoreMatcher::new(&config.ignore_globs).unwrap();
        assert!(matcher.is_ignored(root, Path::new("/repo/.git/config")));
        assert!(matcher.is_ignored(root, Path::new("/repo/node_modules/pkg/index.js")));
        assert!(matcher.is_ignored(root, Path::new("/repo/logs/app.log")));
        assert!(!matcher.is_ignored(root, Path::new("/repo/src/main.rs")));
    }

    #[test]
    fn invalid_ignore_glob_is_an_error() {
        let result = IgnoreMatcher::new(&["[".to_string()]);
        assert!(matches!(result, Err(WatcherError::InvalidGlob { .. })));
    }

    #[test]
    fn map_event_maps_rename_and_skips_access() {
        let rename = map_event(raw_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["old.rs", "new.rs"],
        ));
        assert_eq!(
            rename,
            vec![
                FileChangeEvent {
                    path: PathBuf::from("old.rs"),
                    kind: FileChangeKind::Removed,
                },
                FileChangeEvent {
                    path: PathBuf::from("new.rs"),
                    kind: FileChangeKind::Created,
                },
            ]
        );
        let access = map_event(raw_event(
            EventKind::Access(notify::event::AccessKind::Read),
            &["read.rs"],
        ));
        assert!(access.is_empty());
    }

    #[test]
    fn merge_kind_keeps_recreated_file_as_created() {
        assert_eq!(
            merge_kind(FileChangeKind::Removed, FileChangeKind::Created),
            FileChangeKind::Created
        );
        assert_eq!(
            merge_kind(FileChangeKind::Created, FileChangeKind::Modified),
            FileChangeKind::Created
        );
        assert_eq!(
            merge_kind(FileChangeKind::Created, FileChangeKind::Removed),
            FileChangeKind::Removed
        );
    }

    #[tokio::test]
    async fn watcher_broadcasts_batch_and_skips_ignored_paths() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().to_path_buf();
        let config = WatcherConfig {
            debounce: Duration::from_millis(50),
            ignore_globs: vec!["**/ignored".to_string(), "*.log".to_string()],
        };
        let watcher = FileWatcher::start(&root, config).unwrap();
        assert_eq!(watcher.root(), root.canonicalize().unwrap());
        let mut rx = watcher.subscribe();

        std::fs::write(root.join("ignored.log"), "ignored").unwrap();
        std::fs::create_dir(root.join("ignored")).unwrap();
        std::fs::write(root.join("ignored").join("nested.txt"), "ignored").unwrap();
        std::fs::write(root.join("tracked.txt"), "one").unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut tracked_seen = false;
        let mut ignored_seen = false;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(batch)) => {
                    for change in batch {
                        if change.path.ends_with("tracked.txt")
                            && matches!(
                                change.kind,
                                FileChangeKind::Created | FileChangeKind::Modified
                            )
                        {
                            tracked_seen = true;
                        }
                        if change.path.ends_with("ignored.log")
                            || change.path.starts_with(root.join("ignored"))
                        {
                            ignored_seen = true;
                        }
                    }
                    if tracked_seen {
                        break;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
                Err(_) => break,
            }
        }
        assert!(tracked_seen, "tracked file change was not broadcast");
        assert!(!ignored_seen, "ignored path reached the broadcast");
    }
}
