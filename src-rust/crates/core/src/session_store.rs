// session_store.rs — one store API for sessions and their project transcripts.
//
// A session has two on-disk pieces:
//
// * Project transcript: `~/.clawde/projects/<base64(project_root)>/<id>.jsonl`.
//   Canonical for messages, the active branch, titles, synopsis, last prompt,
//   and state events.
// * Session record: `~/.clawde/sessions/<id>.json`. Metadata only after the
//   one-time migration: model, effort, working directory, tags, cost, tokens,
//   and fork links.
//
// `~/.clawde/sessions.db` is a derived index for `/search` only. It never
// drives lists or resume. Every public session operation goes through this
// module so the two files can never disagree.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use tracing::warn;

use crate::config::Settings;
use crate::history::ConversationSession;
use crate::session_storage::{self, SessionSummary, TranscriptEntry};
use crate::sqlite_storage::SqliteSessionStore;
use crate::types::{Message, MessageContent, Role};

// ---------------------------------------------------------------------------
// Paths and ID safety
// ---------------------------------------------------------------------------

/// Reject session IDs that could be used for path traversal or are empty.
fn validate_id(id: &str) -> crate::Result<()> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(crate::ClaudeError::Other(
            "session_id contains illegal characters".into(),
        ));
    }
    Ok(())
}

/// Directory for metadata-only session records: `~/.clawde/sessions/`.
fn sessions_dir() -> PathBuf {
    Settings::config_dir().join("sessions")
}

/// Full path to a session's metadata record.
fn record_path(id: &str) -> crate::Result<PathBuf> {
    validate_id(id)?;
    Ok(sessions_dir().join(format!("{id}.json")))
}

/// Search index path: `~/.clawde/sessions.db`.
fn search_db_path() -> PathBuf {
    Settings::config_dir().join("sessions.db")
}

/// Project root for a saved working directory, or `None` when it is empty.
fn project_root_for_working_dir(working_dir: &str) -> Option<PathBuf> {
    let trimmed = working_dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(crate::git_utils::project_root(Path::new(trimmed)))
}

/// Resolve a session transcript by working directory.
fn transcript_path_in_working_dir(working_dir: &Path, id: &str) -> crate::Result<PathBuf> {
    validate_id(id)?;
    let root = crate::git_utils::project_root(working_dir);
    session_storage::transcript_path(&root, id)
}

/// Scan every project bucket for `<id>.jsonl`.
async fn find_transcript_path(id: &str) -> crate::Result<Option<PathBuf>> {
    validate_id(id)?;
    let projects = session_storage::projects_dir();
    let mut entries = match tokio::fs::read_dir(&projects).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let candidate = dir.join(format!("{id}.jsonl"));
        if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Record and transcript helpers
// ---------------------------------------------------------------------------

async fn read_record(id: &str) -> anyhow::Result<Option<ConversationSession>> {
    let path = record_path(id)?;
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => {
            let record = serde_json::from_str(&content)
                .map_err(|e| anyhow::anyhow!("invalid session record {}: {e}", path.display()))?;
            Ok(Some(record))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn write_record(record: &ConversationSession) -> anyhow::Result<()> {
    let path = record_path(&record.id)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
        crate::accounts::set_user_only_dir_perms(parent);
    }
    let content = serde_json::to_string_pretty(record)?;
    tokio::fs::write(&path, content).await?;
    crate::accounts::set_user_only_perms(&path);
    Ok(())
}

/// Locate the transcript for a session: first through the record's working
/// directory, then by scanning every project bucket (transcript-only sessions).
async fn locate_transcript(
    id: &str,
    record: Option<&ConversationSession>,
) -> crate::Result<Option<PathBuf>> {
    if let Some(record) = record {
        if let Some(root) = record
            .working_dir
            .as_deref()
            .and_then(project_root_for_working_dir)
        {
            if let Ok(path) = session_storage::transcript_path(&root, id) {
                if tokio::fs::try_exists(&path).await.unwrap_or(false) {
                    return Ok(Some(path));
                }
            }
        }
    }
    find_transcript_path(id).await
}

fn latest_custom_title(entries: &[TranscriptEntry]) -> Option<String> {
    entries.iter().rev().find_map(|entry| match entry {
        TranscriptEntry::CustomTitle(entry) if !entry.custom_title.trim().is_empty() => {
            Some(entry.custom_title.clone())
        }
        _ => None,
    })
}

fn latest_ai_title(entries: &[TranscriptEntry]) -> Option<String> {
    entries.iter().rev().find_map(|entry| match entry {
        TranscriptEntry::AiTitle(entry) if !entry.ai_title.trim().is_empty() => {
            Some(entry.ai_title.clone())
        }
        _ => None,
    })
}

fn latest_cwd(entries: &[TranscriptEntry]) -> Option<String> {
    entries.iter().rev().find_map(|entry| match entry {
        TranscriptEntry::User(msg)
        | TranscriptEntry::Assistant(msg)
        | TranscriptEntry::Attachment(msg)
        | TranscriptEntry::System(msg)
            if !msg.cwd.trim().is_empty() =>
        {
            Some(msg.cwd.clone())
        }
        _ => None,
    })
}

async fn file_modified(path: &Path) -> Option<DateTime<Utc>> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    let modified = meta.modified().ok()?;
    Some(DateTime::<Utc>::from(modified))
}

/// How many messages of the current conversation are already mirrored in the
/// transcript, plus the UUID a newly appended message should chain from.
///
/// A state-cut marker resets the mirrored conversation length (rewind,
/// `/clear`); messages appended after it count from the cut. A leaf marker
/// narrows the active branch. Without markers, every participant counts.
fn mirrored_message_state(entries: &[TranscriptEntry]) -> (usize, Option<String>) {
    let last_cut = entries
        .iter()
        .rposition(|entry| matches!(entry, TranscriptEntry::StateCut(_)));
    let last_leaf = entries
        .iter()
        .rposition(|entry| matches!(entry, TranscriptEntry::Leaf(_)));

    if let Some(leaf_pos) = last_leaf {
        if last_cut.is_none_or(|cut_pos| leaf_pos > cut_pos) {
            let branch_count = session_storage::active_branch_entries(entries).len();
            let after_leaf: Vec<&TranscriptEntry> = entries[leaf_pos + 1..]
                .iter()
                .filter(|entry| entry.is_chain_participant())
                .collect();
            let last_uuid = after_leaf
                .last()
                .and_then(|entry| entry.uuid())
                .map(str::to_string);
            let leaf_leaf = match &entries[leaf_pos] {
                TranscriptEntry::Leaf(leaf) => leaf.leaf_uuid.clone(),
                _ => None,
            };
            return (branch_count + after_leaf.len(), last_uuid.or(leaf_leaf));
        }
    }

    if let Some(cut_pos) = last_cut {
        let cut_count = match &entries[cut_pos] {
            TranscriptEntry::StateCut(cut) => cut.active_message_count as usize,
            _ => 0,
        };
        let after_cut: Vec<&TranscriptEntry> = entries[cut_pos + 1..]
            .iter()
            .filter(|entry| entry.is_chain_participant())
            .collect();
        let last_uuid = after_cut
            .last()
            .and_then(|entry| entry.uuid())
            .map(str::to_string);
        return (cut_count + after_cut.len(), last_uuid);
    }

    let participants: Vec<&TranscriptEntry> = entries
        .iter()
        .filter(|entry| entry.is_chain_participant())
        .collect();
    let last_uuid = participants
        .last()
        .and_then(|entry| entry.uuid())
        .map(str::to_string);
    (participants.len(), last_uuid)
}

/// Append any session messages not yet mirrored to the transcript. Each entry
/// is written through `write_transcript_entry`, which flushes before returning.
async fn sync_transcript_entries(path: &Path, session: &ConversationSession) -> crate::Result<()> {
    let exists = tokio::fs::try_exists(path).await.unwrap_or(false);
    let entries = if exists {
        session_storage::load_transcript(path).await?
    } else {
        Vec::new()
    };
    let (baseline, mut parent_uuid) = mirrored_message_state(&entries);
    if session.messages.len() <= baseline {
        return Ok(());
    }
    let cwd = session.working_dir.clone().unwrap_or_default();
    for msg in session.messages.iter().skip(baseline) {
        let uuid = msg
            .uuid
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let entry = match msg.role {
            Role::User => session_storage::make_user_entry(
                msg.clone(),
                &uuid,
                parent_uuid.as_deref(),
                &session.id,
                &cwd,
            ),
            Role::Assistant => session_storage::make_assistant_entry(
                msg.clone(),
                &uuid,
                parent_uuid.as_deref(),
                &session.id,
                &cwd,
            ),
        };
        session_storage::write_transcript_entry(path, &entry).await?;
        parent_uuid = Some(uuid);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Derived SQLite index (`/search` only)
// ---------------------------------------------------------------------------

fn message_index_content(msg: &Message) -> String {
    match &msg.content {
        MessageContent::Text(text) => text.clone(),
        MessageContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                crate::types::ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

async fn update_search_index(session: &ConversationSession, title: Option<&str>) {
    let store = match SqliteSessionStore::open(&search_db_path()) {
        Ok(store) => store,
        Err(e) => {
            warn!("Failed to open SQLite session index: {}", e);
            return;
        }
    };
    if let Err(e) = store.save_session(&session.id, title, &session.model) {
        warn!(
            "Failed to save session {} to SQLite index: {}",
            session.id, e
        );
    }
    for (idx, msg) in session.messages.iter().enumerate() {
        let content = message_index_content(msg);
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        let generated_id = format!("{}-msg-{}", session.id, idx);
        let msg_id = msg.uuid.as_deref().unwrap_or(generated_id.as_str());
        if let Err(e) = store.save_message(
            &session.id,
            msg_id,
            role,
            &content,
            msg.cost.as_ref().map(|cost| cost.cost_usd),
            msg.turn_meta
                .as_ref()
                .and_then(|meta| meta.upstream_id.as_deref()),
            msg.turn_meta
                .as_ref()
                .and_then(|meta| meta.started_at.as_deref()),
            msg.turn_meta
                .as_ref()
                .and_then(|meta| meta.completed_at.as_deref()),
        ) {
            warn!(
                "Failed to save message {} for session {} to SQLite index: {}",
                msg_id, session.id, e
            );
        }
    }
}

async fn update_search_metadata(id: &str, title: Option<&str>, model: &str) {
    match SqliteSessionStore::open(&search_db_path()) {
        Ok(store) => {
            if let Err(e) = store.save_session(id, title, model) {
                warn!(
                    "Failed to update session {} metadata in SQLite index: {}",
                    id, e
                );
            }
        }
        Err(e) => warn!("Failed to open SQLite session index: {}", e),
    }
}

/// Rebuild the derived search index from the stores when it is missing.
pub async fn ensure_search_index() {
    if tokio::fs::try_exists(&search_db_path())
        .await
        .unwrap_or(false)
    {
        return;
    }
    let sessions = list_all_sessions().await;
    for session in sessions {
        update_search_index(&session, session.title.as_deref()).await;
    }
}

// ---------------------------------------------------------------------------
// Transcript metadata and state-event writes
// ---------------------------------------------------------------------------

/// Append a state-cut marker (rewind/clear boundary) to the live project
/// transcript.
pub async fn append_state_cut(
    working_dir: &Path,
    session_id: &str,
    active_message_count: u32,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    let entry = session_storage::make_state_cut_entry(active_message_count);
    session_storage::write_transcript_entry(&path, &entry).await
}

/// Append a persisted task-state event to the live project transcript.
pub async fn append_state_event(
    working_dir: &Path,
    session_id: &str,
    event: session_storage::StateEvent,
    msg_index: Option<u32>,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    let entry = session_storage::make_state_event_entry_at(session_id, event, msg_index);
    session_storage::write_transcript_entry(&path, &entry).await
}

/// Append a persisted task-state snapshot to the live project transcript.
pub async fn append_state_snapshot(
    working_dir: &Path,
    session_id: &str,
    snapshot: session_storage::StateSnapshot,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    let entry = session_storage::make_state_snapshot_entry(session_id, snapshot);
    session_storage::write_transcript_entry(&path, &entry).await
}

/// Append a run-lifecycle or provider-attempt event to the live project
/// transcript. Journal metadata never enters conversation history.
pub async fn append_run_event(
    working_dir: &Path,
    session_id: &str,
    run_id: &str,
    event: session_storage::RunEvent,
    msg_index: Option<u32>,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    let entry = session_storage::make_run_event_entry(session_id, run_id, event, msg_index);
    session_storage::write_transcript_entry(&path, &entry).await
}

/// Append a checkpoint around a mutating tool call to the live transcript.
#[allow(clippy::too_many_arguments)]
pub async fn append_run_checkpoint(
    working_dir: &Path,
    session_id: &str,
    run_id: &str,
    tool_use_id: &str,
    tool_name: &str,
    status: session_storage::RunCheckpointStatus,
    file_paths: Vec<String>,
    summary: &str,
    msg_index: Option<u32>,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    let entry = session_storage::make_run_checkpoint_entry(
        session_id,
        run_id,
        tool_use_id,
        tool_name,
        status,
        file_paths,
        summary,
        msg_index,
    );
    session_storage::write_transcript_entry(&path, &entry).await
}

/// Load the folded durable run journal for a session.
pub async fn load_run_journal(
    working_dir: &Path,
    session_id: &str,
) -> crate::Result<session_storage::RunJournalState> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    session_storage::load_run_journal_from_file(&path).await
}

/// Record the latest user prompt for tail-read previews.
pub async fn record_last_prompt(
    working_dir: &Path,
    session_id: &str,
    last_prompt: &str,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    session_storage::write_last_prompt(&path, session_id, last_prompt).await
}

/// Append the generated synopsis metadata entry.
pub async fn record_synopsis(
    working_dir: &Path,
    session_id: &str,
    about: &str,
    left_off: &str,
) -> crate::Result<()> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    session_storage::write_synopsis(&path, session_id, about, left_off).await
}

/// Point the active branch before `target_message_uuid`. Returns `Ok(false)`
/// when the transcript is missing or the target is not found.
pub async fn branch_before(
    working_dir: &Path,
    session_id: &str,
    target_message_uuid: &str,
) -> crate::Result<bool> {
    let path = transcript_path_in_working_dir(working_dir, session_id)?;
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Ok(false);
    }
    session_storage::branch_before(&path, target_message_uuid).await
}

// ---------------------------------------------------------------------------
// Public operations
// ---------------------------------------------------------------------------

/// Save a session: mirror its messages into the project transcript, then write
/// a metadata-only record (messages stay in the record only when the session
/// has no working directory, which is the legacy fallback).
pub async fn save_session(session: &ConversationSession) -> anyhow::Result<()> {
    validate_id(&session.id)?;
    if let Some(root) = session
        .working_dir
        .as_deref()
        .and_then(project_root_for_working_dir)
    {
        let path = session_storage::transcript_path(&root, &session.id)?;
        sync_transcript_entries(&path, session).await?;
    }
    let metadata_only = session
        .working_dir
        .as_deref()
        .and_then(project_root_for_working_dir)
        .is_some();
    let record = save_record_only(session, metadata_only).await?;
    update_search_index(session, record.title.as_deref()).await;
    Ok(())
}

/// Write the metadata record. The returned record is the effective one stored
/// on disk (it may keep an existing display-title cache when the input has
/// no title yet). Messages are cleared only when `metadata_only` is true —
/// callers must have written and flushed the transcript first.
async fn save_record_only(
    session: &ConversationSession,
    metadata_only: bool,
) -> anyhow::Result<ConversationSession> {
    validate_id(&session.id)?;
    let mut record = session.clone();
    if record.title.is_none() {
        if let Ok(Some(existing)) = read_record(&record.id).await {
            if existing.title.is_some() {
                record.title = existing.title;
            }
        }
    }
    if let Some(root) = record
        .working_dir
        .as_deref()
        .and_then(project_root_for_working_dir)
    {
        record.project_root = Some(root.display().to_string());
    }
    if metadata_only {
        record.messages.clear();
    }
    write_record(&record).await?;
    Ok(record)
}

/// Load a session by ID. Transcript messages come from the active branch and
/// metadata from the record. Transcript-only sessions load with defaults and
/// record-only legacy sessions keep their messages until migration.
pub async fn load_session(id: &str) -> anyhow::Result<ConversationSession> {
    validate_id(id)?;
    let record = read_record(id).await?;
    let transcript = locate_transcript(id, record.as_ref()).await?;

    if let Some(path) = transcript {
        let entries = session_storage::load_transcript(&path).await?;
        let messages = session_storage::active_branch_messages(&entries);
        let custom_title = latest_custom_title(&entries);
        let ai_title = latest_ai_title(&entries);
        let transcript_cwd = latest_cwd(&entries);
        let mut session = match record {
            Some(record) => record,
            None => {
                let updated_at = file_modified(&path).await.unwrap_or_else(Utc::now);
                ConversationSession {
                    id: id.to_string(),
                    created_at: updated_at,
                    updated_at,
                    messages: Vec::new(),
                    model: String::new(),
                    effort: None,
                    title: None,
                    working_dir: None,
                    project_root: None,
                    tags: Vec::new(),
                    branch_from: None,
                    branch_at_message: None,
                    remote_session_url: None,
                    total_cost: 0.0,
                    total_tokens: 0,
                    checkpoints: Vec::new(),
                    parent_session_id: None,
                    fork_point_message_index: None,
                }
            }
        };
        session.messages = messages;
        session.title = custom_title.or(session.title).or(ai_title);
        if session
            .working_dir
            .as_deref()
            .is_none_or(|working_dir| working_dir.trim().is_empty())
        {
            session.working_dir = transcript_cwd;
        }
        Ok(session)
    } else if let Some(record) = record {
        // Legacy record-only session: messages stay available until migration.
        Ok(record)
    } else {
        anyhow::bail!("session '{id}' not found")
    }
}

/// List every session across all projects, newest first.
pub async fn list_all_sessions() -> Vec<ConversationSession> {
    let mut ids: HashSet<String> = HashSet::new();

    if let Ok(mut entries) = tokio::fs::read_dir(sessions_dir()).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                ids.insert(stem.to_string());
            }
        }
    }

    if let Ok(mut projects) = tokio::fs::read_dir(session_storage::projects_dir()).await {
        while let Ok(Some(project)) = projects.next_entry().await {
            let dir = project.path();
            if !dir.is_dir() {
                continue;
            }
            if let Ok(mut files) = tokio::fs::read_dir(&dir).await {
                while let Ok(Some(file)) = files.next_entry().await {
                    let path = file.path();
                    if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                        continue;
                    }
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        ids.insert(stem.to_string());
                    }
                }
            }
        }
    }

    let mut sessions = Vec::with_capacity(ids.len());
    for id in ids {
        if validate_id(&id).is_err() {
            continue;
        }
        if let Ok(session) = load_session(&id).await {
            sessions.push(session);
        }
    }
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    sessions
}

/// A project transcript summary together with the project bucket it belongs
/// to. Used by the all-projects scope in commands and the session browser.
#[derive(Debug, Clone)]
pub struct ScopedSessionSummary {
    pub summary: SessionSummary,
    pub project_root: PathBuf,
}

/// Decode a project transcript bucket name back to its project root.
fn project_root_from_bucket_name(name: &str) -> Option<PathBuf> {
    let bytes = URL_SAFE_NO_PAD.decode(name).ok()?;
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// List session summaries for the selected scope, newest first. Project scope
/// reads only that project's bucket; all-projects scope scans every bucket and
/// sorts the merged result by transcript modification time.
pub async fn list_sessions_in_scope(
    project_root: &Path,
    all_projects: bool,
) -> Vec<ScopedSessionSummary> {
    if !all_projects {
        return list_project_sessions(project_root)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|summary| ScopedSessionSummary {
                summary,
                project_root: project_root.to_path_buf(),
            })
            .collect();
    }

    let mut projects = match tokio::fs::read_dir(session_storage::projects_dir()).await {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut sessions: Vec<ScopedSessionSummary> = Vec::new();
    while let Ok(Some(entry)) = projects.next_entry().await {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(bucket) = dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(root) = project_root_from_bucket_name(bucket) else {
            continue;
        };
        for summary in list_project_sessions(&root).await.unwrap_or_default() {
            if seen.insert(summary.session_id.clone()) {
                sessions.push(ScopedSessionSummary {
                    summary,
                    project_root: root.clone(),
                });
            }
        }
    }
    sessions.sort_by_key(|entry| std::cmp::Reverse(entry.summary.mtime));
    sessions
}

/// Pick the newest session in the selected scope. Uses the metadata record's
/// `updated_at` when present (falling back to transcript mtime), so a session
/// whose record was touched without rewriting its transcript still orders
/// correctly.
pub async fn latest_session_in_scope(
    project_root: &Path,
    all_projects: bool,
) -> Option<ScopedSessionSummary> {
    let entries = list_sessions_in_scope(project_root, all_projects).await;
    let mut best: Option<(DateTime<Utc>, ScopedSessionSummary)> = None;
    for entry in entries {
        let updated_at = match read_record(&entry.summary.session_id).await {
            Ok(Some(record)) => record.updated_at,
            _ => DateTime::<Utc>::from(entry.summary.mtime),
        };
        if best
            .as_ref()
            .is_none_or(|(best_time, _)| updated_at > *best_time)
        {
            best = Some((updated_at, entry));
        }
    }
    best.map(|(_, entry)| entry)
}

/// List one project's transcripts with the shared display title merged from
/// the session record when the transcript has no custom title yet.
pub async fn list_project_sessions(project_root: &Path) -> crate::Result<Vec<SessionSummary>> {
    let mut summaries = session_storage::list_sessions(project_root).await?;
    for summary in &mut summaries {
        if summary.title.is_none() {
            if let Ok(Some(record)) = read_record(&summary.session_id).await {
                if let Some(title) = record.title.filter(|title| !title.is_empty()) {
                    summary.title = Some(title);
                }
            }
        }
    }
    Ok(summaries)
}

/// Rename a session: append a `custom-title` entry to the transcript and
/// update the record and search index.
pub async fn rename_session(id: &str, new_title: &str) -> anyhow::Result<()> {
    validate_id(id)?;
    let record = read_record(id).await?;
    let transcript = locate_transcript(id, record.as_ref()).await?;
    if record.is_none() && transcript.is_none() {
        anyhow::bail!("session '{id}' not found");
    }
    let mut session = match record {
        Some(record) => record,
        None => load_session(id).await?,
    };
    if let Some(path) = transcript.as_deref() {
        if !session.messages.is_empty() {
            sync_transcript_entries(path, &session).await?;
        }
        session_storage::write_custom_title(path, id, new_title).await?;
    }
    session.title = Some(new_title.to_string());
    session.updated_at = Utc::now();
    let metadata_only = transcript.is_some()
        && session
            .working_dir
            .as_deref()
            .and_then(project_root_for_working_dir)
            .is_some();
    let saved = save_record_only(&session, metadata_only).await?;
    update_search_metadata(id, saved.title.as_deref(), &saved.model).await;
    Ok(())
}

/// Record a generated (AI) title: append `ai-title` to the transcript and, when
/// no user custom title exists, refresh the record's display-title cache so
/// global and project lists agree.
pub async fn record_generated_title(
    path: &Path,
    session_id: &str,
    title: &str,
) -> anyhow::Result<()> {
    validate_id(session_id)?;
    session_storage::write_ai_title(path, session_id, title).await?;
    let mut record = match read_record(session_id).await? {
        Some(record) => record,
        None => match load_session(session_id).await {
            Ok(session) => session,
            Err(_) => return Ok(()),
        },
    };
    let custom = session_storage::load_transcript(path)
        .await
        .ok()
        .and_then(|entries| latest_custom_title(&entries));
    if custom.is_none() {
        record.title = Some(title.to_string());
        record.updated_at = Utc::now();
        let transcript_backed = record
            .working_dir
            .as_deref()
            .and_then(project_root_for_working_dir)
            .is_some();
        if transcript_backed && !record.messages.is_empty() {
            sync_transcript_entries(path, &record).await?;
        }
        let saved = save_record_only(&record, transcript_backed).await?;
        update_search_metadata(session_id, saved.title.as_deref(), &saved.model).await;
    }
    Ok(())
}

/// Move a session's transcript to the project bucket for `new_working_dir`
/// and point its metadata record at the new directory. The old project no
/// longer lists the session. A missing transcript is fine (a lazy session
/// that was never saved); its record is still updated when present.
pub async fn move_session(id: &str, new_working_dir: &Path) -> anyhow::Result<()> {
    validate_id(id)?;
    let record = read_record(id).await?;
    let new_root = crate::git_utils::project_root(new_working_dir);
    let new_transcript = session_storage::transcript_path(&new_root, id)?;

    if let Some(old_transcript) = locate_transcript(id, record.as_ref()).await? {
        if old_transcript != new_transcript {
            if let Some(parent) = new_transcript.parent() {
                tokio::fs::create_dir_all(parent).await?;
                crate::accounts::set_user_only_dir_perms(parent);
            }
            if tokio::fs::rename(&old_transcript, &new_transcript)
                .await
                .is_err()
            {
                let bytes = tokio::fs::read(&old_transcript).await?;
                tokio::fs::write(&new_transcript, bytes).await?;
                crate::accounts::set_user_only_perms(&new_transcript);
            }
            if let Some(old_bucket) = old_transcript.parent() {
                let empty = match tokio::fs::read_dir(old_bucket).await {
                    Ok(mut entries) => entries.next_entry().await.ok().flatten().is_none(),
                    Err(_) => false,
                };
                if empty {
                    let _ = tokio::fs::remove_dir(old_bucket).await;
                }
            }
        }
    }

    let Some(mut record) = record else {
        return Ok(());
    };
    let has_transcript = tokio::fs::try_exists(&new_transcript)
        .await
        .unwrap_or(false);
    if !has_transcript && !record.messages.is_empty() {
        sync_transcript_entries(&new_transcript, &record).await?;
    }
    record.working_dir = Some(new_working_dir.display().to_string());
    record.project_root = Some(new_root.display().to_string());
    record.updated_at = Utc::now();
    let metadata_only = tokio::fs::try_exists(&new_transcript)
        .await
        .unwrap_or(false);
    save_record_only(&record, metadata_only).await?;
    Ok(())
}

/// Delete a session: record, every project transcript with this ID, and its
/// derived SQLite rows.
pub async fn delete_session(id: &str) -> anyhow::Result<()> {
    validate_id(id)?;
    let record = record_path(id)?;
    if tokio::fs::try_exists(&record).await.unwrap_or(false) {
        tokio::fs::remove_file(&record).await?;
    }

    let projects = session_storage::projects_dir();
    if let Ok(mut entries) = tokio::fs::read_dir(&projects).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if !entry.path().is_dir() {
                continue;
            }
            let transcript = entry.path().join(format!("{id}.jsonl"));
            if tokio::fs::try_exists(&transcript).await.unwrap_or(false) {
                let _ = tokio::fs::remove_file(&transcript).await;
            }
        }
    }

    let db_path = search_db_path();
    if tokio::fs::try_exists(&db_path).await.unwrap_or(false) {
        match SqliteSessionStore::open(&db_path) {
            Ok(store) => {
                if let Err(e) = store.delete_session(id) {
                    warn!("Failed to delete session {} from SQLite index: {}", id, e);
                }
            }
            Err(e) => warn!("Failed to open SQLite session index: {}", e),
        }
    }
    Ok(())
}

/// Point an existing session record at `model`. Returns `Ok(false)` when the
/// record does not exist (a transcript-only session has no record yet).
pub async fn update_session_model(id: &str, model: &str) -> anyhow::Result<bool> {
    validate_id(id)?;
    let Some(mut record) = read_record(id).await? else {
        return Ok(false);
    };
    if record.model == model {
        return Ok(true);
    }
    record.model = model.to_string();
    record.updated_at = Utc::now();
    // Model updates never migrate or drop legacy record messages.
    let saved = save_record_only(&record, false).await?;
    update_search_metadata(id, saved.title.as_deref(), &saved.model).await;
    Ok(true)
}

/// Move cwd-keyed transcript buckets from older layouts into the git-root
/// bucket. Kept as the single public entry for the startup layout migration.
pub fn migrate_cwd_transcript_buckets(config_dir: &Path) -> usize {
    session_storage::migrate_cwd_transcript_buckets(config_dir)
}

/// One-time migration: move legacy record-only messages into their project
/// transcripts, then rewrite the record as metadata-only. A record with a
/// missing or invalid `working_dir` is left untouched and logged.
pub async fn migrate_legacy_sessions() -> usize {
    let mut migrated = 0usize;
    let mut entries = match tokio::fs::read_dir(sessions_dir()).await {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(_) => continue,
        };
        let session: ConversationSession = match serde_json::from_str(&content) {
            Ok(session) => session,
            Err(e) => {
                warn!(path = %path.display(), error = %e, "Skipping unreadable session record");
                continue;
            }
        };
        if session.messages.is_empty() {
            continue;
        }
        if validate_id(&session.id).is_err() {
            warn!(path = %path.display(), "Skipping legacy session record with invalid id");
            continue;
        }
        let Some(working_dir) = session
            .working_dir
            .as_deref()
            .map(str::trim)
            .filter(|working_dir| !working_dir.is_empty())
        else {
            warn!(
                session_id = %session.id,
                "Keeping legacy session record: working_dir is missing"
            );
            continue;
        };
        let working_dir_path = Path::new(working_dir);
        if !working_dir_path.is_dir() {
            warn!(
                session_id = %session.id,
                working_dir,
                "Keeping legacy session record: working_dir is not a directory"
            );
            continue;
        }
        let root = crate::git_utils::project_root(working_dir_path);
        let transcript_path = match session_storage::transcript_path(&root, &session.id) {
            Ok(path) => path,
            Err(_) => continue,
        };
        if let Err(e) = sync_transcript_entries(&transcript_path, &session).await {
            warn!(
                session_id = %session.id,
                error = %e,
                "Legacy session migration failed; record left untouched"
            );
            continue;
        }
        let mut trimmed = session.clone();
        trimmed.messages.clear();
        match write_record(&trimmed).await {
            Ok(()) => migrated += 1,
            Err(e) => warn!(
                session_id = %session.id,
                error = %e,
                "Could not rewrite migrated session record"
            ),
        }
    }
    migrated
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::ConversationSession;
    use crate::types::Message;
    use tempfile::tempdir;

    struct SavedHome(Option<std::ffi::OsString>);

    impl SavedHome {
        fn capture() -> Self {
            Self(std::env::var_os("CLAWDE_HOME"))
        }
    }

    impl Drop for SavedHome {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("CLAWDE_HOME", value),
                None => std::env::remove_var("CLAWDE_HOME"),
            }
        }
    }

    /// Run an async test body with a scratch home and the shared env lock held
    /// on the sync test thread (never across an await point in a Send future).
    fn run_with_home<F, Fut, T>(body: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = T>,
    {
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let scratch = tempdir().expect("scratch home");
        let saved_home = SavedHome::capture();
        std::env::set_var("CLAWDE_HOME", scratch.path());
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let result = runtime.block_on(body());
        drop(saved_home);
        drop(scratch);
        result
    }

    fn make_session(project: &Path, model: &str) -> ConversationSession {
        let mut session = ConversationSession::new(model.to_string());
        session.working_dir = Some(project.display().to_string());
        session
    }

    fn chain_count(entries: &[TranscriptEntry]) -> usize {
        entries
            .iter()
            .filter(|entry| entry.is_chain_participant())
            .count()
    }

    #[test]
    fn invalid_session_ids_are_rejected() {
        run_with_home(|| async {
            for bad in ["", "../evil", "a/b", "a\\b", ".."] {
                assert!(validate_id(bad).is_err(), "validate_id accepts {bad:?}");
                assert!(load_session(bad).await.is_err(), "load accepts {bad:?}");
                assert!(
                    rename_session(bad, "x").await.is_err(),
                    "rename accepts {bad:?}"
                );
                assert!(delete_session(bad).await.is_err(), "delete accepts {bad:?}");
                let mut session = ConversationSession::new("test-model".to_string());
                session.id = bad.to_string();
                assert!(
                    save_session(&session).await.is_err(),
                    "save accepts {bad:?}"
                );
            }
        });
    }

    #[test]
    fn transcript_only_session_loads_and_saves_a_record() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let id = "transcript-only-session";
            let cwd = project.path().display().to_string();
            let path = session_storage::transcript_path(&root, id).expect("transcript path");
            let user = Message::user("hello from transcript");
            let assistant = Message::assistant("reply from transcript");
            let user_entry = session_storage::make_user_entry(user, "u1", None, id, &cwd);
            let assistant_entry =
                session_storage::make_assistant_entry(assistant, "a1", Some("u1"), id, &cwd);
            session_storage::write_transcript_entry(&path, &user_entry)
                .await
                .expect("write user entry");
            session_storage::write_transcript_entry(&path, &assistant_entry)
                .await
                .expect("write assistant entry");

            let loaded = load_session(id)
                .await
                .expect("load transcript-only session");
            assert_eq!(loaded.messages.len(), 2);
            assert_eq!(loaded.model, "");
            assert_eq!(loaded.working_dir.as_deref(), Some(cwd.as_str()));

            save_session(&loaded)
                .await
                .expect("save transcript-only session");
            let record_file = record_path(id).expect("record path");
            let record: ConversationSession = serde_json::from_str(
                &tokio::fs::read_to_string(&record_file)
                    .await
                    .expect("read record"),
            )
            .expect("parse record");
            assert!(
                record.messages.is_empty(),
                "a new record holds metadata only"
            );
            let lines = tokio::fs::read_to_string(&path)
                .await
                .expect("read transcript")
                .lines()
                .count();
            assert_eq!(lines, 2, "saving must not duplicate transcript messages");
            let reloaded = load_session(id).await.expect("reload session");
            assert_eq!(reloaded.messages.len(), 2);
        });
    }

    #[test]
    fn legacy_record_only_session_is_migrated_once_and_keeps_all_messages() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let id = "legacy-record-session";
            let mut session = ConversationSession::new("legacy-model".to_string());
            session.id = id.to_string();
            session.title = Some("Legacy".to_string());
            session.working_dir = Some(project.path().display().to_string());
            session.messages = vec![
                Message::user("old user"),
                Message::assistant("old assistant"),
            ];
            write_record(&session).await.expect("write legacy record");

            assert_eq!(migrate_legacy_sessions().await, 1);
            let path = session_storage::transcript_path(&root, id).expect("transcript path");
            let entries = session_storage::load_transcript(&path)
                .await
                .expect("load transcript");
            assert_eq!(chain_count(&entries), 2);
            let record_file = record_path(id).expect("record path");
            let record: ConversationSession = serde_json::from_str(
                &tokio::fs::read_to_string(&record_file)
                    .await
                    .expect("read record"),
            )
            .expect("parse record");
            assert!(record.messages.is_empty());

            let loaded = load_session(id).await.expect("load migrated session");
            assert_eq!(loaded.messages.len(), 2);
            assert_eq!(loaded.title.as_deref(), Some("Legacy"));

            assert_eq!(migrate_legacy_sessions().await, 0);
            let entries = session_storage::load_transcript(&path)
                .await
                .expect("load transcript");
            assert_eq!(chain_count(&entries), 2);

            save_session(&loaded).await.expect("save migrated session");
            let entries = session_storage::load_transcript(&path)
                .await
                .expect("load transcript");
            assert_eq!(chain_count(&entries), 2, "second save must not duplicate");
        });
    }

    #[test]
    fn legacy_record_with_missing_working_dir_is_left_untouched() {
        run_with_home(|| async {
            let id = "legacy-no-working-dir";
            let mut session = ConversationSession::new("legacy-model".to_string());
            session.id = id.to_string();
            session.messages = vec![Message::user("keep me")];
            write_record(&session).await.expect("write record");

            assert_eq!(migrate_legacy_sessions().await, 0);
            let record_file = record_path(id).expect("record path");
            let record: ConversationSession = serde_json::from_str(
                &tokio::fs::read_to_string(&record_file)
                    .await
                    .expect("read record"),
            )
            .expect("parse record");
            assert_eq!(record.messages.len(), 1);
            let loaded = load_session(id).await.expect("load legacy record");
            assert_eq!(loaded.messages.len(), 1);
        });
    }

    #[test]
    fn metadata_and_messages_do_not_duplicate_after_save() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let mut session = make_session(project.path(), "test-model");
            session.messages = vec![Message::user("one"), Message::assistant("two")];
            save_session(&session).await.expect("save first");
            save_session(&session).await.expect("save second");

            let id = session.id.clone();
            let loaded = load_session(&id).await.expect("load session");
            assert_eq!(loaded.messages.len(), 2);

            session.messages.push(Message::user("three"));
            save_session(&session).await.expect("save third");
            let loaded = load_session(&id).await.expect("reload session");
            assert_eq!(loaded.messages.len(), 3);

            let path = session_storage::transcript_path(&root, &id).expect("transcript path");
            let entries = session_storage::load_transcript(&path)
                .await
                .expect("load transcript");
            assert_eq!(chain_count(&entries), 3);
            let record_file = record_path(&id).expect("record path");
            let record: ConversationSession = serde_json::from_str(
                &tokio::fs::read_to_string(&record_file)
                    .await
                    .expect("read record"),
            )
            .expect("parse record");
            assert!(record.messages.is_empty());
        });
    }

    #[test]
    fn rename_survives_reload_from_both_lists() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let mut session = make_session(project.path(), "test-model");
            session.messages = vec![Message::user("hello")];
            save_session(&session).await.expect("save session");

            rename_session(&session.id, "New custom title")
                .await
                .expect("rename session");

            let loaded = load_session(&session.id).await.expect("load session");
            assert_eq!(loaded.title.as_deref(), Some("New custom title"));

            let global = crate::history::list_sessions().await;
            let global_entry = global
                .iter()
                .find(|entry| entry.id == session.id)
                .expect("global list entry");
            assert_eq!(global_entry.title.as_deref(), Some("New custom title"));

            let project_list = list_project_sessions(&root).await.expect("project list");
            let project_entry = project_list
                .iter()
                .find(|entry| entry.session_id == session.id)
                .expect("project list entry");
            assert_eq!(project_entry.title.as_deref(), Some("New custom title"));

            let path = session_storage::transcript_path(&root, &session.id).expect("path");
            let entries = session_storage::load_transcript(&path)
                .await
                .expect("load transcript");
            assert!(entries.iter().any(|entry| matches!(
                entry,
                TranscriptEntry::CustomTitle(title) if title.custom_title == "New custom title"
            )));
        });
    }

    #[test]
    fn generated_title_appears_in_session_list() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let mut session = make_session(project.path(), "test-model");
            session.messages = vec![Message::user("hello"), Message::assistant("world")];
            save_session(&session).await.expect("save session");
            let path = session_storage::transcript_path(&root, &session.id).expect("path");
            record_generated_title(&path, &session.id, "Generated title")
                .await
                .expect("record generated title");

            let loaded = load_session(&session.id).await.expect("load session");
            assert_eq!(loaded.title.as_deref(), Some("Generated title"));

            let global = crate::history::list_sessions().await;
            let global_entry = global
                .iter()
                .find(|entry| entry.id == session.id)
                .expect("global list entry");
            assert_eq!(global_entry.title.as_deref(), Some("Generated title"));

            let project_list = list_project_sessions(&root).await.expect("project list");
            let project_entry = project_list
                .iter()
                .find(|entry| entry.session_id == session.id)
                .expect("project list entry");
            assert_eq!(project_entry.title.as_deref(), Some("Generated title"));
        });
    }

    #[test]
    fn fork_appears_in_project_list_before_a_new_turn() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let mut source = make_session(project.path(), "test-model");
            source.messages = vec![Message::user("hello"), Message::assistant("world")];
            save_session(&source).await.expect("save source");

            let mut forked = ConversationSession::new(source.model.clone());
            forked.working_dir = source.working_dir.clone();
            forked.messages = source.messages.clone();
            forked.parent_session_id = Some(source.id.clone());
            forked.fork_point_message_index = Some(source.messages.len());
            forked.title = Some("Fork of test".to_string());
            save_session(&forked).await.expect("save fork");

            let list = list_project_sessions(&root).await.expect("project list");
            let entry = list
                .iter()
                .find(|entry| entry.session_id == forked.id)
                .expect("fork must appear in the project list immediately");
            assert!(entry.message_count >= 2);
            let loaded = load_session(&forked.id).await.expect("load fork");
            assert_eq!(loaded.messages.len(), 2);
            assert_eq!(
                loaded.parent_session_id.as_deref(),
                Some(source.id.as_str())
            );
        });
    }

    #[test]
    fn delete_removes_record_transcript_and_sqlite_rows() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let mut session = make_session(project.path(), "test-model");
            session.title = Some("Delete me".to_string());
            session.messages = vec![Message::user("unique-delete-term")];
            save_session(&session).await.expect("save session");
            let id = session.id.clone();
            let path = session_storage::transcript_path(&root, &id).expect("path");
            assert!(path.exists());
            let db_path = search_db_path();
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            assert_eq!(
                store
                    .search_sessions("unique-delete-term")
                    .expect("search")
                    .len(),
                1
            );

            delete_session(&id).await.expect("delete session");
            assert!(!record_path(&id).expect("record path").exists());
            assert!(!path.exists());
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            assert!(store
                .search_sessions("unique-delete-term")
                .expect("search")
                .is_empty());
        });
    }

    #[test]
    fn search_index_rebuilds_when_missing() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let mut session = make_session(project.path(), "test-model");
            session.title = Some("Rebuild me".to_string());
            session.messages = vec![Message::user("rebuild-marker-content")];
            save_session(&session).await.expect("save session");
            let db_path = search_db_path();
            assert!(db_path.exists());
            tokio::fs::remove_file(&db_path)
                .await
                .expect("remove search index");

            ensure_search_index().await;
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            let results = store
                .search_sessions("rebuild-marker-content")
                .expect("search");
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].title.as_deref(), Some("Rebuild me"));
        });
    }

    #[test]
    fn search_index_tracks_store_save_rename_delete() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let mut session = make_session(project.path(), "test-model");
            session.title = Some("OAuth migration".to_string());
            session.messages = vec![Message::assistant("The callback was updated")];
            save_session(&session).await.expect("save session");
            let db_path = search_db_path();
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            assert_eq!(
                store
                    .search_sessions("callback")
                    .expect("search content")
                    .len(),
                1,
                "saved message is searchable"
            );
            assert_eq!(
                store.search_sessions("OAuth").expect("search title").len(),
                1,
                "saved title is searchable"
            );

            rename_session(&session.id, "Billing refactor")
                .await
                .expect("rename session");
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            let renamed = store.search_sessions("Billing").expect("search new title");
            assert_eq!(renamed.len(), 1);
            assert_eq!(renamed[0].title.as_deref(), Some("Billing refactor"));
            assert!(
                store
                    .search_sessions("OAuth")
                    .expect("search old title")
                    .is_empty(),
                "rename replaces the old title in the search index"
            );
            let by_content = store
                .search_sessions("callback")
                .expect("search content after rename");
            assert_eq!(by_content.len(), 1);
            assert_eq!(by_content[0].title.as_deref(), Some("Billing refactor"));

            delete_session(&session.id).await.expect("delete session");
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            assert!(store
                .search_sessions("Billing")
                .expect("search deleted title")
                .is_empty());
            assert!(store
                .search_sessions("callback")
                .expect("search deleted content")
                .is_empty());
        });
    }

    #[test]
    fn lists_and_resume_ignore_sqlite_only_sessions() {
        run_with_home(|| async {
            let project = tempdir().expect("project");
            let root = crate::git_utils::project_root(project.path());
            let db_path = search_db_path();
            let store = SqliteSessionStore::open(&db_path).expect("open search index");
            store
                .save_session("sqlite-only", Some("Only in SQLite"), "model-x")
                .expect("insert sqlite-only row");

            assert!(
                list_all_sessions()
                    .await
                    .iter()
                    .all(|session| session.id != "sqlite-only"),
                "global list reads the canonical stores, never SQLite"
            );
            assert!(list_project_sessions(&root)
                .await
                .expect("project list")
                .is_empty());
            assert!(list_sessions_in_scope(&root, true).await.is_empty());
            assert!(latest_session_in_scope(&root, true).await.is_none());
            assert!(
                load_session("sqlite-only").await.is_err(),
                "resume must not load a SQLite-only row"
            );
        });
    }

    #[test]
    fn move_session_rehomes_transcript_and_record_without_duplicates() {
        run_with_home(|| async {
            let project_a = tempdir().expect("project a");
            let project_b = tempdir().expect("project b");
            let root_a = crate::git_utils::project_root(project_a.path());
            let root_b = crate::git_utils::project_root(project_b.path());
            let mut session = make_session(project_a.path(), "test-model");
            session.title = Some("Move me".to_string());
            session.messages = vec![Message::user("hello"), Message::assistant("world")];
            save_session(&session).await.expect("save session");

            let id = session.id.clone();
            let old_path = session_storage::transcript_path(&root_a, &id).expect("old path");
            let old_bucket = old_path.parent().expect("old bucket").to_path_buf();
            assert!(old_path.exists());

            move_session(&id, project_b.path())
                .await
                .expect("move session");

            let new_path = session_storage::transcript_path(&root_b, &id).expect("new path");
            assert!(new_path.exists(), "transcript must exist in new bucket");
            assert!(!old_path.exists(), "old transcript must be gone");
            assert!(
                !old_bucket.exists(),
                "empty old project bucket must be removed"
            );
            let list_a = list_project_sessions(&root_a)
                .await
                .expect("list old project");
            assert!(list_a.iter().all(|entry| entry.session_id != id));
            let list_b = list_project_sessions(&root_b)
                .await
                .expect("list new project");
            assert_eq!(list_b.len(), 1);
            assert_eq!(list_b[0].session_id, id);

            let record_file = record_path(&id).expect("record path");
            let record: ConversationSession = serde_json::from_str(
                &tokio::fs::read_to_string(&record_file)
                    .await
                    .expect("read record"),
            )
            .expect("parse record");
            assert_eq!(
                record.working_dir.as_deref(),
                Some(project_b.path().display().to_string().as_str())
            );
            assert_eq!(
                record.project_root.as_deref(),
                Some(root_b.display().to_string().as_str())
            );
            assert!(record.messages.is_empty());

            let mut loaded = load_session(&id).await.expect("load moved session");
            assert_eq!(loaded.messages.len(), 2);
            assert_eq!(
                loaded.working_dir.as_deref(),
                Some(project_b.path().display().to_string().as_str())
            );
            loaded.messages.push(Message::user("after move"));
            save_session(&loaded).await.expect("save after move");
            let entries = session_storage::load_transcript(&new_path)
                .await
                .expect("load moved transcript");
            assert_eq!(chain_count(&entries), 3);
            assert!(
                !session_storage::transcript_path(&root_a, &id)
                    .expect("old path")
                    .exists(),
                "saving after the move must not recreate the old transcript"
            );
        });
    }
}
