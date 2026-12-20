//! Guest chat server (spec §6–§9): the "share a URL with friends" surface.
//!
//! Security posture (all learned from the Cline Kanban WebSocket-hijack
//! incident, spec §3b):
//! - Every request validates the `Origin` header when present (cross-origin
//!   browser requests are refused).
//! - Every stateful route requires a **capability-scoped device token** in an
//!   httpOnly + SameSite=Strict cookie — minted only after the shared password
//!   verifies.
//! - Wrong passwords are rate-limited with a per-IP lockout window.
//! - Per-link concurrency cap (default 2 simultaneous chats).
//! - The surface only renders chat + the guest's own session; there are no
//!   routes to boards, projects, settings, or host files (spec §7).

use super::commands::{self, CommandOutcome, GuestBoardFacts, GuestOptions};
use super::engine::{ChatEngine, GuestSession};
use super::links::{link_active, GuestStore, DEFAULT_MAX_CONCURRENT};
use axum::extract::{ConnectInfo, State};
use axum::http::header::{CONTENT_TYPE, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_GUEST_PORT: u16 = 8789;
pub const GUEST_COOKIE: &str = "katban_guest";
/// Seconds a device token stays valid between visits (rolling).
pub const DEVICE_TTL_SECS: u64 = 90 * 24 * 3600;
/// Max device tokens kept per link; the oldest are dropped beyond this so a
/// long-lived link can't grow links.json without bound.
pub const MAX_DEVICES_PER_LINK: usize = 20;
/// Chat messages a link may send per 60s window (rate limit, not just
/// concurrency — a script with the shared password can't burn the host's
/// free-tier quota in a tight loop).
pub const CHAT_MAX_PER_MINUTE: u32 = 20;
/// Session summaries a link may generate per 60s window (each is a model
/// call).
pub const SUMMARY_MAX_PER_MINUTE: u32 = 2;
/// Idle time after which a guest's in-memory session is evicted (rolling).
pub const SESSION_TTL_SECS: u64 = 24 * 3600;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) type LiveSessions = HashMap<String, Arc<tokio::sync::Mutex<LiveSession>>>;

/// Per-token ephemeral session state (in memory only — spec §6.1).
#[derive(Default)]
pub(crate) struct LiveSession {
    chat: GuestSession,
    summary: Option<String>,
    /// Unix seconds of last access — idle sessions are evicted (see
    /// `sweep_sessions`) so a long-running server doesn't leak memory.
    pub(crate) last_used: u64,
}

/// One per-link fixed-window rate-limit bucket (in memory only).
#[derive(Default)]
pub(crate) struct RateWindow {
    /// Start of the current 60s window (unix seconds).
    pub(crate) window_start: u64,
    /// Calls counted in this window.
    pub(crate) count: u32,
}

/// Reads the host facts `/katban` may report to a guest. Called only when a
/// host opts that command in — never on the chat path.
pub type BoardFactsFn = Arc<dyn Fn() -> GuestBoardFacts + Send + Sync>;

pub struct GuestServer {
    pub(crate) store: Arc<Mutex<GuestStore>>,
    pub(crate) engine: Arc<ChatEngine>,
    /// The host's guest policy: which commands and models a guest may use.
    pub(crate) options: GuestOptions,
    /// Board names/site counts for `/katban`; names and counts only.
    pub(crate) board: BoardFactsFn,
    pub(crate) sessions: Arc<tokio::sync::Mutex<LiveSessions>>,
    /// link_id -> in-flight chat count (concurrency cap).
    pub(crate) inflight: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    /// link_id -> chat-request rate bucket.
    pub(crate) chat_rate: Arc<tokio::sync::Mutex<HashMap<String, RateWindow>>>,
    /// link_id -> summary rate bucket.
    pub(crate) summary_rate: Arc<tokio::sync::Mutex<HashMap<String, RateWindow>>>,
    pub(crate) store_mtime: Arc<Mutex<Option<std::time::SystemTime>>>,
}

/// The default `/katban` facts source: the host's own overview, reduced to the
/// names and counts a guest may see. Reads disk, which is why the command is
/// opt-in and the closure runs only when it is invoked.
pub fn host_board_facts() -> BoardFactsFn {
    Arc::new(|| {
        let summary = crate::status::status();
        GuestBoardFacts {
            boards: summary.board_projects,
            sites: summary.site_count,
            exposed: summary.exposed_count,
        }
    })
}

impl GuestServer {
    pub fn new(
        engine: Arc<ChatEngine>,
        store: Arc<Mutex<GuestStore>>,
        options: GuestOptions,
    ) -> Self {
        let store_mtime = std::fs::metadata(super::links::storage_path())
            .and_then(|metadata| metadata.modified())
            .ok();
        GuestServer {
            store,
            engine,
            options,
            board: host_board_facts(),
            sessions: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
            chat_rate: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            summary_rate: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            store_mtime: Arc::new(Mutex::new(store_mtime)),
        }
    }

    /// Serve until Ctrl-C / SIGTERM. Keeps axum inside this crate so the CLI
    /// never needs a direct axum dependency. `connect_info` makes the real
    /// TCP peer address available so `X-Forwarded-For` is only trusted from
    /// loopback proxies (caddy) — a direct LAN client can't spoof it.
    pub async fn run(&self, addr: SocketAddr) -> anyhow::Result<()> {
        let app = self
            .router()
            .into_make_service_with_connect_info::<SocketAddr>();
        let listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!(%addr, "Cat Chat sandbox server listening");
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        Ok(())
    }

    pub fn router(&self) -> Router {
        let state = self.snapshot_state();
        Router::new()
            .route("/", get(index))
            .route("/auth", post(auth))
            .route("/chat", get(chat_page))
            .route("/api/chat", post(api_chat))
            .route("/api/state", get(api_state))
            .route("/api/summary", post(api_summary))
            .with_state(state)
    }

    fn snapshot_state(&self) -> GuestState {
        GuestState {
            store: self.store.clone(),
            engine: self.engine.clone(),
            options: self.options.clone(),
            board: self.board.clone(),
            sessions: self.sessions.clone(),
            inflight: self.inflight.clone(),
            chat_rate: self.chat_rate.clone(),
            summary_rate: self.summary_rate.clone(),
            store_mtime: self.store_mtime.clone(),
        }
    }
}

#[derive(Clone)]
struct GuestState {
    store: Arc<Mutex<GuestStore>>,
    engine: Arc<ChatEngine>,
    options: GuestOptions,
    board: BoardFactsFn,
    sessions: Arc<tokio::sync::Mutex<LiveSessions>>,
    inflight: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    chat_rate: Arc<tokio::sync::Mutex<HashMap<String, RateWindow>>>,
    summary_rate: Arc<tokio::sync::Mutex<HashMap<String, RateWindow>>>,
    /// mtime of links.json the in-memory store was loaded from, so CLI writes
    /// (`link revoke`, `guest unblock`) take effect without a restart.
    store_mtime: Arc<Mutex<Option<std::time::SystemTime>>>,
}

/// Reload the in-memory store from disk when links.json changed (a CLI
/// command like `link revoke` or `guest unblock` wrote it). The file is tiny
/// and this only runs on auth-touching requests. The server's own saves are
/// idempotent re-reads, so this never fights itself.
fn maybe_reload_store(state: &GuestState) {
    let path = super::links::storage_path();
    let Ok(metadata) = std::fs::metadata(&path) else {
        return;
    };
    let Ok(modified) = metadata.modified() else {
        return;
    };
    let changed = {
        let mtime = state.store_mtime.lock().unwrap_or_else(|e| e.into_inner());
        // A missing store at startup has no timestamp; its first creation by
        // a CLI command must reload just like a later revoke/unblock write.
        *mtime != Some(modified)
    };
    if !changed {
        return;
    }
    if let Ok(fresh) = super::links::load() {
        *state.store.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
        *state.store_mtime.lock().unwrap_or_else(|e| e.into_inner()) = Some(modified);
    }
}

/// Normalise an origin/host header to a lowercase bare host (no scheme,
/// port, or path). Handles `https://chat.example.org`, `chat.example.org:443`,
/// and bracketed IPv6 `[::1]:8789`.
pub(crate) fn origin_host(value: &str) -> String {
    let without_scheme = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .unwrap_or(value);
    let host_with_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    if let Some(rest) = host_with_port.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest).to_lowercase();
    }
    host_with_port
        .split(':')
        .next()
        .unwrap_or(host_with_port)
        .to_lowercase()
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

/// The origin host plus its explicit port, if any (origin `https://x:8443`
/// is a *different* origin than `https://x` — same host, different port).
/// The port matters for same-host-different-port CSRF: a page served from
/// `localhost:9999` must not be able to POST to the guest server on
/// `localhost:8789`.
pub(crate) fn origin_parts(value: &str) -> (String, Option<u16>) {
    let without_scheme = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .unwrap_or(value);
    let host_with_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    if let Some(rest) = host_with_port.strip_prefix('[') {
        // bracketed IPv6 `[::1]:8789`
        let (host, port) = rest.split_once(']').unwrap_or((rest, ""));
        let port = port.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return (host.to_lowercase(), port);
    }
    match host_with_port.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => {
            (host.to_lowercase(), port.parse::<u16>().ok())
        }
        _ => (host_with_port.to_lowercase(), None),
    }
}

/// Reject cross-origin requests (Cline Kanban lesson, spec §3b). Allowed:
/// - the empty/absent Origin (curl, same-origin GETs),
/// - the origin matching the request's Host header on **both host and port**
///   (a genuine same-origin browser POST — browsers always send `Origin` on
///   POSTs, including same-origin ones; loopback is only allowed when the
///   port matches too, so a page served from another local port can't CSRF),
/// - the configured public subdomain (chat.example.com).
fn check_origin(headers: &HeaderMap, state: &GuestState) -> Result<(), (StatusCode, &'static str)> {
    let Some(origin) = headers.get(ORIGIN) else {
        return Ok(());
    };
    let Ok(origin) = origin.to_str() else {
        return Err((StatusCode::FORBIDDEN, "bad origin header"));
    };
    if crate::http_security::origin_scheme(origin)
        != Some(crate::http_security::request_scheme(headers))
    {
        return Err((StatusCode::FORBIDDEN, "cross-origin request refused"));
    }
    let (origin, origin_port) = origin_parts(origin);
    if is_loopback_host(&origin) {
        // Loopback origins must still match the Host on host AND port.
        if let Some(host) = headers
            .get(axum::http::header::HOST)
            .and_then(|value| value.to_str().ok())
        {
            let (host, port) = origin_parts(host);
            if host == origin && port == origin_port {
                return Ok(());
            }
        }
        return Err((StatusCode::FORBIDDEN, "cross-origin request refused"));
    }
    if let Some(host) = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
    {
        let (host, port) = origin_parts(host);
        if host == origin && port == origin_port {
            return Ok(());
        }
    }
    let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    let public_host = store.public_subdomain.as_deref().map(origin_host);
    if public_host.is_some_and(|public| public == origin) {
        return Ok(());
    }
    Err((StatusCode::FORBIDDEN, "cross-origin request refused"))
}

/// The TCP peer address, when the server runs with `connect-info` (the
/// production path via `run`). Tests that call the router directly have no
/// peer, so this is an `Option`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PeerAddr(pub(crate) Option<SocketAddr>);

impl<S> axum::extract::FromRequestParts<S> for PeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| *addr);
        Ok(PeerAddr(peer))
    }
}

/// Resolve the client IP. `X-Forwarded-For` is ONLY trusted when the request
/// arrives from a loopback peer (caddy on the same host). A direct client
/// (LAN mode, `--allow-non-loopback`) is identified by its TCP peer address —
/// never by a header it can set itself, or the lockout ladder is trivially
/// bypassed by rotating `X-Forwarded-For` on every wrong password.
///
/// One implementation, shared with the board (`http_security::client_ip`) and
/// with the lockout reporting: that is what keeps the bucket a guest is filed
/// under and the bucket `catchat unblock` has to be given the same string.
pub(crate) fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    crate::http_security::client_ip(headers, peer)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            sigterm.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

fn device_cookie(token: &str, secure: bool) -> HeaderValue {
    let secure_part = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{GUEST_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={DEVICE_TTL_SECS}{secure_part}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Resolve the device token from the cookie and return the link id it belongs
/// to (or None when missing/unknown/expired).
fn authenticated(state: &GuestState, headers: &HeaderMap) -> Option<(String, String)> {
    maybe_reload_store(state);
    let token = headers
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookie| {
            cookie.split(';').find_map(|part| {
                let part = part.trim();
                part.strip_prefix(&format!("{GUEST_COOKIE}="))
            })
        })?;
    let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_secs();
    let matched = store
        .links
        .iter()
        .find(|link| link_active(link, now) && store.device_valid(&link.id, token))
        .map(|link| link.id.clone());
    let link_id = matched?;
    // Rolling expiry: refresh last_seen in the same lock scope.
    store.touch_device(&link_id, token);
    Some((link_id, token.to_string()))
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

// The axum handlers below return Result<Response, Response> by design: the
// Err variant IS the HTTP error response (status + body), not an error type
// needing boxing. Silence the size lint rather than contorting the handlers.
#[allow(clippy::result_large_err)]
async fn index(State(state): State<GuestState>, headers: HeaderMap) -> Result<Response, Response> {
    check_origin(&headers, &state).map_err(IntoResponse::into_response)?;
    if authenticated(&state, &headers).is_some() {
        return Ok(Redirect::to("/chat").into_response());
    }
    Ok(Html(LOGIN_PAGE).into_response())
}

#[allow(clippy::result_large_err)]
async fn chat_page(
    State(state): State<GuestState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    check_origin(&headers, &state).map_err(IntoResponse::into_response)?;
    if authenticated(&state, &headers).is_none() {
        return Ok(Redirect::to("/").into_response());
    }
    Ok(Html(crate::catchat::pages::chat_page_html()).into_response())
}

#[derive(Deserialize)]
struct AuthForm {
    password: String,
}

/// Accept the shared password as either JSON (`{"password": "..."}`) or
/// classic form-encoded (`password=...`) so the login page, curl, and older
/// clients all work. Content type decides; JSON wins when ambiguous.
impl<S> axum::extract::FromRequest<S> for AuthForm
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let is_json = req
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("application/json"));
        if is_json {
            Json::<AuthForm>::from_request(req, state)
                .await
                .map(|Json(form)| form)
                .map_err(IntoResponse::into_response)
        } else {
            Form::<AuthForm>::from_request(req, state)
                .await
                .map(|Form(form)| form)
                .map_err(IntoResponse::into_response)
        }
    }
}

#[allow(clippy::result_large_err)]
async fn auth(
    State(state): State<GuestState>,
    headers: HeaderMap,
    peer: PeerAddr,
    form: AuthForm,
) -> Result<Response, Response> {
    check_origin(&headers, &state).map_err(IntoResponse::into_response)?;
    maybe_reload_store(&state);
    let ip = client_ip(&headers, peer.0);
    let now = now_secs();

    // Cat Chat's 24-hour block (third strike) is checked before anything else.
    let blocked = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.blocked_until(&ip, now).is_some()
    };
    if blocked {
        return Err((
            StatusCode::FORBIDDEN,
            "l'épée de Damoclès — your lives are gone",
        )
            .into_response());
    }

    let locked_until = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.locked_until(&ip, now)
    };
    if let Some(until) = locked_until {
        let remaining = until.saturating_sub(now);
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            format!("Use your remaining lives carefully — try again in {remaining}s"),
        )
            .into_response());
    }

    // The guest tier is a single shared link set; authenticate against any
    // active link that matches the password. Unknown passwords are recorded
    // as failed attempts without revealing which links exist. Failed attempts
    // and device tokens are persisted so lockouts survive restarts.
    let token = {
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let found = store
            .links
            .iter()
            .find(|link| link_active(link, now) && store.verify_password(link, &form.password))
            .map(|link| link.id.clone());
        match found {
            Some(link_id) => {
                store.reset_failed_attempts(&ip);
                let token = store.mint_device_token(&link_id, ip.as_str());
                persist_store(&store, &state);
                token
            }
            None => {
                let result = store.record_failed_attempt(&ip);
                persist_store(&store, &state);
                if result == super::links::LockoutResult::Blocked {
                    return Err((
                        StatusCode::FORBIDDEN,
                        "l'épée de Damoclès — your lives are gone",
                    )
                        .into_response());
                }
                None
            }
        }
    };

    let Some(token) = token else {
        // No active link at all vs wrong password: same message pool, no
        // leak — the cat noise is picked at random per request.
        const NOISES: [&str; 5] = ["Hsssss!", "Yeoooww!", "Fsssss!", "Rrrr-YOW!", "WRAOOR"];
        let noise = NOISES[(rand::random::<u32>() as usize) % NOISES.len()];
        return Err((StatusCode::UNAUTHORIZED, noise).into_response());
    };
    let mut response = Redirect::to("/chat").into_response();
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|proto| proto.split(',').next().unwrap_or("").trim() == "https");
    response
        .headers_mut()
        .insert(SET_COOKIE, device_cookie(&token, secure));
    Ok(response)
}

/// Best-effort persist of the guest store (lockouts + devices). A failed save
/// logs and continues — the in-memory state still enforces the policy for the
/// running server. The mtime is refreshed so the next reload doesn't re-read
/// what we just wrote.
fn persist_store(store: &GuestStore, state: &GuestState) {
    if let Err(error) = super::links::save(store) {
        tracing::warn!("failed to persist guest store: {error:#}");
        return;
    }
    if let Ok(metadata) = std::fs::metadata(super::links::storage_path()) {
        if let Ok(modified) = metadata.modified() {
            *state.store_mtime.lock().unwrap_or_else(|e| e.into_inner()) = Some(modified);
        }
    }
}

#[derive(Deserialize)]
struct ChatRequest {
    message: String,
}

#[derive(Serialize)]
struct ChatReply {
    reply: String,
    /// The guest session's live settings after this turn, so the page's
    /// modeline follows a `/model`, `/effort` or `/mode` without a reload.
    state: SessionState,
}

/// The guest-visible slice of a session: what the modeline shows and the
/// command names `/help` would list. Nothing here is host state.
#[derive(Serialize)]
struct SessionState {
    model: String,
    effort: String,
    mode: String,
    voice: String,
    /// Allowed command names — the page uses presence to show its `/help` hint.
    commands: Vec<String>,
}

fn session_state(session: &GuestSession, options: &GuestOptions) -> SessionState {
    SessionState {
        model: session
            .model
            .clone()
            .unwrap_or_else(|| options.default_model().to_string()),
        effort: session
            .effort
            .map(|effort| effort.as_str().to_string())
            .unwrap_or_else(|| "default".to_string()),
        mode: session
            .mode
            .clone()
            .unwrap_or_else(|| "default".to_string()),
        voice: session.voice.as_str().to_string(),
        commands: options
            .commands
            .names()
            .iter()
            .map(|n| n.to_string())
            .collect(),
    }
}

/// True when the per-link fixed-window rate limit has headroom; records the
/// call when it does. `window_start` is per-bucket so a long-lived server
/// doesn't need clock bookkeeping beyond the bucket itself.
async fn rate_limited(
    buckets: &tokio::sync::Mutex<HashMap<String, RateWindow>>,
    link_id: &str,
    max_per_minute: u32,
    now: u64,
) -> bool {
    let mut buckets = buckets.lock().await;
    let bucket = buckets.entry(link_id.to_string()).or_default();
    if now.saturating_sub(bucket.window_start) >= 60 {
        bucket.window_start = now;
        bucket.count = 0;
    }
    if bucket.count >= max_per_minute {
        return true;
    }
    bucket.count += 1;
    false
}

/// Drop sessions idle longer than `SESSION_TTL_SECS` (rolling last-used).
/// Called under the sessions map lock on each chat/summary access. A session
/// that is locked by an in-flight request is in use and is never swept.
fn sweep_sessions(sessions: &mut LiveSessions, now: u64) {
    sessions.retain(|_, session| match session.try_lock() {
        Ok(session) => now.saturating_sub(session.last_used) <= SESSION_TTL_SECS,
        Err(_) => true,
    });
}

/// Look up (or create) the per-token session handle. The map lock is released
/// before the caller awaits the model, so one guest's long turn never blocks
/// another guest (or a different session's `/api/state`).
async fn session_handle(
    state: &GuestState,
    token: &str,
    now: u64,
) -> Arc<tokio::sync::Mutex<LiveSession>> {
    let mut sessions = state.sessions.lock().await;
    sweep_sessions(&mut sessions, now);
    sessions
        .entry(token.to_string())
        .or_insert_with(|| {
            Arc::new(tokio::sync::Mutex::new(LiveSession {
                last_used: now,
                ..Default::default()
            }))
        })
        .clone()
}

/// Releases a link's in-flight chat slot even if the request future is
/// cancelled (for example when the browser disconnects mid-turn).
struct InflightSlot {
    inflight: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    link_id: String,
}

impl Drop for InflightSlot {
    fn drop(&mut self) {
        let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = inflight.get_mut(&self.link_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inflight.remove(&self.link_id);
            }
        }
    }
}

#[allow(clippy::result_large_err)]
async fn api_chat(
    State(state): State<GuestState>,
    headers: HeaderMap,
    Json(form): Json<ChatRequest>,
) -> Result<Response, Response> {
    check_origin(&headers, &state).map_err(IntoResponse::into_response)?;
    let (link_id, token) = authenticated(&state, &headers)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "not logged in").into_response())?;

    let now = now_secs();

    // Guest commands are resolved before the model path, before the rate
    // limit and before the concurrency cap: they cost no model call and no
    // chat slot, so a guest running them must not spend the budget the model
    // path is protected by. They *do* require the device token above, since
    // they read and mutate this session's own settings.
    let request_session = session_handle(&state, &token, now).await;
    let command = {
        let mut session = request_session.lock().await;
        session.last_used = now;
        let board = state.board.clone();
        let facts = move || board();
        match commands::run(&form.message, &mut session.chat, &state.options, &facts) {
            CommandOutcome::Reply(reply) => {
                // `/new` cleared the transcript, so a cached summary now
                // describes a conversation that no longer exists.
                if reply.cleared_history {
                    session.summary = None;
                }
                Some((reply.text, session_state(&session.chat, &state.options)))
            }
            CommandOutcome::NotACommand => None,
        }
    };
    if let Some((reply, state_json)) = command {
        return Ok(Json(ChatReply {
            reply,
            state: state_json,
        })
        .into_response());
    }

    // Per-link rate limit (spec §9): bounds sustained throughput, not just
    // simultaneity, so a script with the shared password can't burn the
    // host's free-tier quota or SearXNG in a tight loop.
    if rate_limited(&state.chat_rate, &link_id, CHAT_MAX_PER_MINUTE, now).await {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "too many messages — try again in a moment",
        )
            .into_response());
    }

    // Concurrency cap per link (spec §9).
    let max_concurrent = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store
            .link(&link_id)
            .map(|link| link.max_concurrent)
            .unwrap_or(DEFAULT_MAX_CONCURRENT)
    };
    let at_cap = {
        let mut inflight = state.inflight.lock().unwrap_or_else(|e| e.into_inner());
        let count = inflight.entry(link_id.clone()).or_insert(0);
        if *count >= max_concurrent {
            true
        } else {
            *count += 1;
            false
        }
    };
    if at_cap {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "all chat slots are busy right now — try again in a moment",
        )
            .into_response());
    }
    let _slot = InflightSlot {
        inflight: state.inflight.clone(),
        link_id: link_id.clone(),
    };

    let reply = {
        let mut session = request_session.lock().await;
        session.last_used = now;
        let reply = state.engine.respond(&mut session.chat, &form.message).await;
        let state_json = session_state(&session.chat, &state.options);
        (reply, state_json)
    };

    match reply {
        (Ok(reply), state_json) => Ok(Json(ChatReply {
            reply,
            state: state_json,
        })
        .into_response()),
        (Err(error), _) => {
            Err((StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response())
        }
    }
}

/// The live session settings the page's modeline renders (`GET /api/state`),
/// so a reload does not lose what a `/model` or `/mode` set.
#[allow(clippy::result_large_err)]
async fn api_state(
    State(state): State<GuestState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    check_origin(&headers, &state).map_err(IntoResponse::into_response)?;
    let (_link_id, token) = authenticated(&state, &headers)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "not logged in").into_response())?;

    let now = now_secs();
    let handle = session_handle(&state, &token, now).await;
    let mut session = handle.lock().await;
    session.last_used = now;
    Ok(Json(session_state(&session.chat, &state.options)).into_response())
}

#[derive(Serialize)]
struct SummaryReply {
    summary: String,
}

#[allow(clippy::result_large_err)]
async fn api_summary(
    State(state): State<GuestState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    check_origin(&headers, &state).map_err(IntoResponse::into_response)?;
    let (link_id, token) = authenticated(&state, &headers)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "not logged in").into_response())?;

    // Each summary is a model call; cap how many a link can generate per
    // minute so the button can't be hammered into a cost loop.
    let now = now_secs();
    if rate_limited(&state.summary_rate, &link_id, SUMMARY_MAX_PER_MINUTE, now).await {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "summary requests are rate-limited — try again in a moment",
        )
            .into_response());
    }

    let handle = session_handle(&state, &token, now).await;
    let summary = {
        let mut session = handle.lock().await;
        session.last_used = now;
        if let Some(existing) = session.summary.clone() {
            Ok(existing)
        } else {
            let generated = state.engine.summarize(&session.chat).await;
            if let Ok(text) = &generated {
                session.summary = Some(text.clone());
            }
            generated
        }
    };
    match summary {
        Ok(summary) => Ok(Json(SummaryReply { summary }).into_response()),
        Err(error) => Err((StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response()),
    }
}

// Login and chat pages live in `pages.rs` so the markup stays readable
// next to the design-language comments. The login page is a plain const; the
// chat page goes through `chat_page_html()` so the welcome title carries the
// same version string the TUI prints.
const LOGIN_PAGE: &str = crate::catchat::pages::LOGIN_PAGE;

#[cfg(test)]
mod tests {
    // The env-pin guard is deliberately held across the request awaits so
    // CLAWDE_HOME cannot change mid-test (the server re-reads links.json from
    // disk on auth-touching requests). The std lock is only ever held inside
    // the test thread — this is a test-only pattern, not production code.
    #![allow(clippy::await_holding_lock)]

    use super::super::engine::{ChatEngine, GuestBackend};
    use super::super::links::save;
    use super::super::search::GuestSearch;
    use super::*;
    use axum::body::Body;
    use axum::http::header::CONTENT_TYPE;
    use axum::http::Request;
    use clawde_api::provider_types::{ProviderRequest, ProviderResponse, StopReason};
    use clawde_core::types::{ContentBlock, UsageInfo};
    use tempfile::tempdir;
    use tower::ServiceExt;

    fn stub_engine() -> Arc<ChatEngine> {
        struct StubBackend;
        #[async_trait::async_trait]
        impl GuestBackend for StubBackend {
            async fn chat(&self, _request: ProviderRequest) -> Result<ProviderResponse, String> {
                Ok(ProviderResponse {
                    id: "stub".to_string(),
                    content: vec![ContentBlock::Text {
                        text: "hi from stub".to_string(),
                    }],
                    stop_reason: StopReason::EndTurn,
                    usage: UsageInfo::default(),
                    model: "free/auto".to_string(),
                    rate_limit: None,
                })
            }
        }
        struct StubSearch;
        #[async_trait::async_trait]
        impl GuestSearch for StubSearch {
            async fn search(
                &self,
                _query: &str,
            ) -> Result<Vec<super::super::search::SearchResult>, String> {
                Ok(Vec::new())
            }
        }
        Arc::new(ChatEngine::new(Arc::new(StubBackend), Arc::new(StubSearch)))
    }

    /// Builds a router + returns the env guard so CLAWDE_HOME stays pinned to
    /// the temp dir for the whole test (the server now re-reads links.json
    /// from disk on auth-touching requests, so the env must not change).
    fn setup() -> (
        Router,
        String,
        String,
        Arc<Mutex<GuestStore>>,
        std::sync::MutexGuard<'static, ()>,
    ) {
        setup_with(GuestOptions::guest_default())
    }

    fn setup_with(
        options: GuestOptions,
    ) -> (
        Router,
        String,
        String,
        Arc<Mutex<GuestStore>>,
        std::sync::MutexGuard<'static, ()>,
    ) {
        let guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", tmp.path());
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "correct-pw", None, 2);
        save(&store).unwrap();
        let store = Arc::new(Mutex::new(store));
        let server = GuestServer::new(stub_engine(), store.clone(), options);
        let router = server.router();
        (router, id, "correct-pw".to_string(), store, guard)
    }

    /// A bare `GuestState` over an empty store, for pure function checks
    /// that only need origin/ip logic (no router round-trip).
    fn bare_state() -> GuestState {
        let store = Arc::new(Mutex::new(GuestStore::default()));
        GuestState {
            store,
            engine: stub_engine(),
            options: GuestOptions::guest_default(),
            board: host_board_facts(),
            sessions: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
            chat_rate: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            summary_rate: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            store_mtime: Arc::new(Mutex::new(None)),
        }
    }

    async fn body_text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).to_string()
    }

    /// Log in and return the device token, for tests that need an
    /// authenticated request without re-walking the auth flow.
    async fn login_token(router: &Router, password: &str) -> String {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": password }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .strip_prefix("katban_guest=")
            .expect("cookie carries the device token")
            .to_string()
    }

    /// POST a message as `token` and return the parsed JSON reply.
    async fn post_chat_raw(router: &Router, token: &str, message: &str) -> Response {
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/chat")
                    .header("cookie", format!("katban_guest={token}"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "message": message }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn chat(router: &Router, token: &str, message: &str) -> serde_json::Value {
        let response = post_chat_raw(router, token, message).await;
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_str(&body_text(response).await).unwrap()
    }

    struct EmptySearch;

    #[async_trait::async_trait]
    impl GuestSearch for EmptySearch {
        async fn search(
            &self,
            _query: &str,
        ) -> Result<Vec<super::super::search::SearchResult>, String> {
            Ok(Vec::new())
        }
    }

    fn stub_response() -> ProviderResponse {
        ProviderResponse {
            id: "stub".to_string(),
            content: vec![ContentBlock::Text {
                text: "hi from stub".to_string(),
            }],
            stop_reason: StopReason::EndTurn,
            usage: UsageInfo::default(),
            model: "free/auto".to_string(),
            rate_limit: None,
        }
    }

    struct PausingBackend {
        started: Arc<tokio::sync::Semaphore>,
        release: Arc<tokio::sync::Semaphore>,
    }

    #[async_trait::async_trait]
    impl GuestBackend for PausingBackend {
        async fn chat(&self, _request: ProviderRequest) -> Result<ProviderResponse, String> {
            self.started.add_permits(1);
            let _ = self.release.acquire().await;
            Ok(stub_response())
        }
    }

    struct RendezvousBackend {
        barrier: Arc<tokio::sync::Barrier>,
    }

    #[async_trait::async_trait]
    impl GuestBackend for RendezvousBackend {
        async fn chat(&self, _request: ProviderRequest) -> Result<ProviderResponse, String> {
            self.barrier.wait().await;
            Ok(stub_response())
        }
    }

    #[tokio::test]
    async fn login_page_serves_without_cookie() {
        let (router, _, _, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("Cat Chat"));
    }

    /// Both guest pages carry the Clawde TUI design language (crates/tui
    /// constants: ACCENT_BUILD, panel/border/text/muted RGB values) so a
    /// future re-theme cannot silently regress to generic-web styling.
    #[test]
    fn catchat_pages_use_tui_design_language() {
        let chat = crate::catchat::pages::chat_page_html();
        // JetBrains Mono — the TUI's font.
        assert!(crate::catchat::pages::LOGIN_PAGE.contains("JetBrains Mono"));
        assert!(chat.contains("JetBrains Mono"));
        // ACCENT_BUILD green (app.rs) — not the old generic blue.
        assert!(crate::catchat::pages::LOGIN_PAGE.contains("#39d353"));
        assert!(chat.contains("#39d353"));
        assert!(!crate::catchat::pages::LOGIN_PAGE.contains("#4c6ef5"));
        assert!(!chat.contains("#4c6ef5"));
        // Panel / border / text / muted from overlays.rs + messages/mod.rs.
        for color in ["#14141c", "#484850", "#ebebf0", "#8b8b99", "#17171f"] {
            assert!(chat.contains(color), "chat page missing TUI color {color}");
        }
        // Transcript affordances: "› " user prefix and "▸" assistant marker.
        assert!(chat.contains("\\203A"));
        assert!(chat.contains("\\25B8"));
        // Square corners — the TUI has no rounded cards.
        assert!(!crate::catchat::pages::LOGIN_PAGE.contains("border-radius:12px"));
        assert!(!chat.contains("border-radius:10px"));
        // Cat-verb spinner verbs, straight from clawde-core's spinner pool.
        assert!(chat.contains("'Purring'"));
        assert!(chat.contains("'Loafing'"));
        // Paw favicon in the accent green on both pages.
        assert!(crate::catchat::pages::LOGIN_PAGE.contains("rel=\"icon\""));
        assert!(chat.contains("rel=\"icon\""));
        assert!(crate::catchat::pages::LOGIN_PAGE.contains("%2339d353"));
        assert!(chat.contains("%2339d353"));
    }

    /// The chat page mirrors the TUI startup screen (crates/tui render.rs +
    /// rustail.rs): two-column welcome box with the animated Rustail mascot,
    /// BUILD modeline, accent rules around the prompt, and the bottom status
    /// bar. The Rustail block-glyph frames and the exact ACCENT_BUILD green
    /// must survive any future re-theme.
    #[test]
    fn chat_page_carries_tui_startup_screen() {
        let page = crate::catchat::pages::chat_page_html();
        // Version stamped into the welcome title (the TUI title's vX.Y.Z).
        assert!(page.contains(clawde_core::constants::APP_VERSION));
        assert!(
            !page.contains("{VERSION}"),
            "version placeholder not filled"
        );
        // Welcome box structure — title notched into the accent border,
        // TUI-style, with the paw + version.
        assert!(page.contains("welcome-title"));
        assert!(page.contains("\u{1f43e} Clawde"));
        for marker in [
            "Welcome back!",
            "Tips for getting started",
            "Recent activity",
            "All borders Are porous to cats",
        ] {
            assert!(page.contains(marker), "chat page missing {marker}");
        }
        // The Rustail mascot frames (block-glyph rows straight from
        // crates/tui/rustail.rs FRAMES).
        for glyph_row in ["▄▛▜▛▜▄", "▟▛▜▙▟▙▟▛▜▙", "█▙▟▛▔▔▜▙▟█", "██▘    ▝██"]
        {
            assert!(page.contains(glyph_row), "mascot row missing: {glyph_row}");
        }
        // The mascot is animated from JS with the TUI's frame timings.
        assert!(page.contains("mascotTick"));
        assert!(page.contains("%7000"));
        // Modeline pill + effort glyph, prompt rules, status bar. The
        // modeline is live now (filled from `/api/state`), so it starts at the
        // session defaults and carries the ids `applyState` writes.
        for marker in [
            "BUILD",
            "&#9680; default",
            "id=\"mlModel\"",
            "id=\"mlEffort\"",
            "id=\"mlHint\"",
            "applyState",
            "class=\"rule\"",
            "ctx: 0%",
            "&#8806; catchat",
        ] {
            assert!(page.contains(marker), "chat page missing {marker}");
        }
    }

    /// Both pages carry the retro-terminal structure of the original Clawde
    /// landing page: CRT scanline overlay, crosshair section-line marks,
    /// traffic-light terminal dots, staggered fade-in entrances, and a
    /// blinking block cursor in the prompt field.
    #[test]
    fn catchat_pages_carry_retro_terminal_chrome() {
        for (page, markup) in [
            ("LOGIN_PAGE", crate::catchat::pages::LOGIN_PAGE),
            ("CHAT_PAGE", crate::catchat::pages::chat_page_html()),
        ] {
            assert!(
                markup.contains(".scanlines"),
                "{page} missing scanline overlay"
            );
            assert!(
                markup.contains("--crosshair"),
                "{page} missing crosshair line marks"
            );
            assert!(
                markup.contains("fade-in"),
                "{page} missing entrance animations"
            );
            assert!(
                markup.contains("class=\"cursor\""),
                "{page} missing block cursor"
            );
            assert!(
                markup.contains("@keyframes blink"),
                "{page} missing cursor blink"
            );
            assert!(
                markup.contains("#030303"),
                "{page} missing the deep retro backdrop"
            );
        }
        // The paw lives only in the chat page's welcome-box title (the TUI's
        // "🐾 Clawde vX.Y" border title); the Cat Chat headers are paw-free.
        assert!(crate::catchat::pages::chat_page_html().contains('\u{1f43e}'));
        assert!(!crate::catchat::pages::LOGIN_PAGE.contains('\u{1f43e}'));
    }

    #[tokio::test]
    async fn cross_origin_requests_are_refused() {
        let (router, _, _, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(ORIGIN, "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn same_origin_browser_post_is_allowed() {
        // Browsers send `Origin` on every POST, including same-origin ones;
        // the origin matches the Host the page was served from.
        let (router, _, correct, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(axum::http::header::HOST, "chat.example.com")
                    .header("x-forwarded-proto", "https")
                    .header(ORIGIN, "https://chat.example.com")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn configured_public_subdomain_is_allowed_as_origin() {
        let (router, _, correct, store, _guard) = setup();
        store.lock().unwrap().public_subdomain = Some("chat.example.com".to_string());
        // No matching Host header; the configured subdomain alone is enough.
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header("x-forwarded-proto", "https")
                    .header(ORIGIN, "https://chat.example.com")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn wrong_password_is_rejected_and_locks_out() {
        let (router, _, correct, _, _guard) = setup();
        let mut statuses = Vec::new();
        for _ in 0..crate::catchat::links::MAX_FAILED_ATTEMPTS {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/auth")
                        .header(CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({ "password": "bad" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            statuses.push(response.status());
        }
        // Every request inside the loop is a plain rejection (the final one
        // arms the lockout), so the *next* request is refused with 429.
        assert!(statuses.iter().all(|s| *s == StatusCode::UNAUTHORIZED));
        // Even the correct password is refused while locked out.
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn correct_password_mints_device_cookie_and_chat_works() {
        let (router, _, correct, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        let token = cookie
            .split(';')
            .next()
            .unwrap()
            .strip_prefix("katban_guest=")
            .unwrap()
            .to_string();

        // Chat page now loads with the cookie.
        let chat = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/chat")
                    .header("cookie", format!("katban_guest={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(chat.status(), StatusCode::OK);

        // Chat round-trip.
        let reply = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/chat")
                    .header("cookie", format!("katban_guest={token}"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "message": "hello" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let parsed: serde_json::Value = serde_json::from_str(&body_text(reply).await).unwrap();
        assert_eq!(parsed["reply"], "hi from stub");
    }

    #[tokio::test]
    async fn guest_command_is_answered_by_the_host_not_the_model() {
        // The stub backend answers "hi from stub" for anything it is given, so
        // a `/help` that returns the command list proves the model was never
        // called: the reply is host-authored text.
        let (router, _, _, _, _guard) = setup();
        let token = login_token(&router, "correct-pw").await;
        let reply = chat(&router, &token, "/help").await;
        let text = reply["reply"].as_str().unwrap();
        assert!(text.contains("Cat Chat commands"), "{text}");
        assert!(text.contains("/model"), "{text}");
        assert!(!text.contains("hi from stub"));
        // `/katban` is recognised but not enabled here, so it refuses without
        // reaching the model either.
        let refused = chat(&router, &token, "/katban").await;
        let refused = refused["reply"].as_str().unwrap();
        assert!(refused.contains("host-only command"), "{refused}");
    }

    #[tokio::test]
    async fn guest_command_does_not_spend_the_chat_rate_budget() {
        // Commands cost no model call, so they must not consume the per-minute
        // budget that protects the model path: a guest could otherwise run
        // `/help` 20 times and be locked out of real chat for a minute.
        let (router, _, _, _, _guard) = setup();
        let token = login_token(&router, "correct-pw").await;
        for _ in 0..(CHAT_MAX_PER_MINUTE + 5) {
            let reply = chat(&router, &token, "/help").await;
            assert!(reply["reply"]
                .as_str()
                .unwrap()
                .contains("Cat Chat commands"));
        }
    }

    #[tokio::test]
    async fn guest_commands_change_the_reported_session_state() {
        let options = GuestOptions {
            commands: super::super::commands::GuestCommandSet::all(),
            models: vec!["free/auto".to_string(), "free/groq/llama".to_string()],
        };
        let (router, _, _, _, _guard) = setup_with(options);
        let token = login_token(&router, "correct-pw").await;

        let initial = chat(&router, &token, "/model").await;
        assert_eq!(initial["state"]["model"], "free/auto");

        let picked = chat(&router, &token, "/model free/groq/llama").await;
        assert_eq!(picked["state"]["model"], "free/groq/llama");
        // `/model` with no argument reports the pick it just set.
        assert!(picked["reply"]
            .as_str()
            .unwrap()
            .contains("free/groq/llama"));

        let effort = chat(&router, &token, "/effort high").await;
        assert_eq!(effort["state"]["effort"], "high");
        let mode = chat(&router, &token, "/mode careful").await;
        assert_eq!(mode["state"]["mode"], "careful");
        let voice = chat(&router, &token, "/caveman").await;
        assert_eq!(voice["state"]["voice"], "caveman");

        // `/auto` releases the pin, and the state says so.
        let reset = chat(&router, &token, "/auto").await;
        assert_eq!(reset["state"]["model"], "free/auto");
    }

    #[tokio::test]
    async fn katban_reports_host_facts_when_the_host_opts_in() {
        let options = GuestOptions {
            commands: super::super::commands::GuestCommandSet::parse("katban").unwrap(),
            models: vec!["free/auto".to_string()],
        };
        let (router, _, _, _, _guard) = setup_with(options);
        let token = login_token(&router, "correct-pw").await;
        let reply = chat(&router, &token, "/katban").await;
        let text = reply["reply"].as_str().unwrap();
        assert!(text.contains("boards:"), "{text}");
        // Names and counts only: no path, no admin language.
        assert!(!text.contains('/'), "no path may leak: {text}");
        assert!(!text.to_ascii_lowercase().contains("admin"), "{text}");
    }

    #[tokio::test]
    async fn api_state_reports_the_session_and_requires_a_token() {
        let (router, _, _, _, _guard) = setup();
        let unauthorized = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let token = login_token(&router, "correct-pw").await;
        let state = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/state")
                    .header("cookie", format!("katban_guest={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(state.status(), StatusCode::OK);
        let parsed: serde_json::Value = serde_json::from_str(&body_text(state).await).unwrap();
        assert_eq!(parsed["model"], "free/auto");
        assert_eq!(parsed["effort"], "default");
        assert_eq!(parsed["mode"], "default");
        // The default set is advertised, so the page shows its `/help` hint.
        let commands = parsed["commands"].as_array().unwrap();
        assert!(commands.iter().any(|c| c == "help"));
        assert!(!commands.iter().any(|c| c == "katban"));
    }

    #[tokio::test]
    async fn new_clears_the_cached_summary() {
        // `/new` drops the transcript, so a summary cached for the old
        // conversation must not be served afterwards.
        let (router, _, _, _, _guard) = setup();
        let token = login_token(&router, "correct-pw").await;
        // Give the session a transcript so the first summary is a real one.
        chat(&router, &token, "hello").await;
        let summary = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/summary")
                    .header("cookie", format!("katban_guest={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(summary.status(), StatusCode::OK);
        let cached: serde_json::Value = serde_json::from_str(&body_text(summary).await).unwrap();
        assert_eq!(cached["summary"], "hi from stub");

        chat(&router, &token, "/new").await;

        let after = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/summary")
                    .header("cookie", format!("katban_guest={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body_text(after).await).unwrap();
        assert_eq!(parsed["summary"], "(empty session — nothing to summarize)");
    }

    #[tokio::test]
    async fn form_encoded_password_login_works() {
        // curl -d 'password=...' sends application/x-www-form-urlencoded;
        // the auth endpoint must accept it alongside JSON.
        let (router, _, correct, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("password={correct}")))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(response.headers().contains_key(SET_COOKIE));
    }

    #[tokio::test]
    async fn unauthenticated_chat_is_rejected() {
        let (router, _, _, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/chat")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "message": "hello" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn revoked_link_cannot_chat() {
        let (router, id, correct, store, _guard) = setup();
        // Revoke through the same in-memory store the server uses.
        assert!(store.lock().unwrap().revoke_link(&id));

        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn blocked_ip_is_refused() {
        let (router, _, correct, store, _guard) = setup();
        // Simulate the third strike having already been served.
        store.lock().unwrap().failed_attempts.insert(
            "loopback".to_string(),
            crate::catchat::links::FailedAttempt {
                count: 0,
                locked_until: None,
                strikes: 3,
                blocked_until: Some(crate::catchat::links::now_secs() + 3600),
            },
        );

        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn client_ip_ignores_spoofed_xff_from_direct_peers() {
        // A direct (non-loopback) peer IS the client — a spoofed
        // X-Forwarded-For must not move it, or the lockout ladder is dead.
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.2.3.4".parse().unwrap());
        let peer: Option<SocketAddr> = "203.0.113.7:45000".parse().ok();
        assert_eq!(client_ip(&headers, peer), "203.0.113.7");

        // Loopback peer (caddy proxy) or no peer info: XFF is trusted.
        let peer: Option<SocketAddr> = "127.0.0.1:45000".parse().ok();
        assert_eq!(client_ip(&headers, peer), "1.2.3.4");
        assert_eq!(client_ip(&headers, None), "1.2.3.4");

        // A proxy that appends the observed peer makes the right-most entry
        // authoritative; a client-supplied left entry cannot spoof it.
        headers.insert("x-forwarded-for", "1.2.3.4, 203.0.113.7".parse().unwrap());
        assert_eq!(client_ip(&headers, peer), "203.0.113.7");
    }

    #[test]
    fn client_ip_falls_back_to_loopback_without_proxy_header() {
        let headers = HeaderMap::new();
        assert_eq!(client_ip(&headers, None), "loopback");
    }

    #[test]
    fn origin_check_rejects_scheme_mismatch() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            "chat.example.com".parse().unwrap(),
        );
        headers.insert(ORIGIN, "https://chat.example.com".parse().unwrap());
        let state = bare_state();
        // Direct HTTP request: an https origin is a different origin.
        assert!(check_origin(&headers, &state).is_err());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        assert!(check_origin(&headers, &state).is_ok());
    }

    #[test]
    fn origin_check_rejects_same_host_different_port() {
        // A page served from localhost:9999 must not be able to POST to the
        // guest server on localhost:8789 (same host, different port = a
        // different origin).
        let mut headers = HeaderMap::new();
        headers.insert(axum::http::header::HOST, "localhost:8789".parse().unwrap());
        headers.insert(ORIGIN, "http://localhost:9999".parse().unwrap());
        let state = bare_state();
        assert!(check_origin(&headers, &state).is_err());
    }

    #[tokio::test]
    async fn origin_check_allows_matching_port_on_loopback() {
        let (router, _, correct, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(axum::http::header::HOST, "127.0.0.1:8789")
                    .header(ORIGIN, "http://127.0.0.1:8789")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn chat_rate_limit_rejects_after_window_budget() {
        let (router, _, correct, _, _guard) = setup();
        // Log in once and reuse the cookie for every message.
        let login = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let cookie = login
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let mut last = StatusCode::OK;
        for _ in 0..(CHAT_MAX_PER_MINUTE + 1) {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/chat")
                        .header("cookie", &cookie)
                        .header(CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({ "message": "hi" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            last = response.status();
        }
        assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    }

    #[test]
    fn sweep_sessions_drops_idle_entries() {
        let now = now_secs();
        let mut sessions = LiveSessions::new();
        sessions.insert(
            "fresh".to_string(),
            Arc::new(tokio::sync::Mutex::new(LiveSession {
                last_used: now,
                ..Default::default()
            })),
        );
        sessions.insert(
            "stale".to_string(),
            Arc::new(tokio::sync::Mutex::new(LiveSession {
                last_used: now - SESSION_TTL_SECS - 1,
                ..Default::default()
            })),
        );
        sweep_sessions(&mut sessions, now);
        assert!(sessions.contains_key("fresh"));
        assert!(!sessions.contains_key("stale"));
    }

    #[test]
    fn device_cookie_adds_secure_only_behind_https() {
        assert!(!device_cookie("tok", false)
            .to_str()
            .unwrap()
            .contains("Secure"));
        assert!(device_cookie("tok", true)
            .to_str()
            .unwrap()
            .contains("Secure"));
    }

    #[tokio::test]
    async fn secure_cookie_flag_from_x_forwarded_proto() {
        let (router, _, correct, _, _guard) = setup();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header("x-forwarded-proto", "https")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": correct }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Secure"));
    }

    #[tokio::test]
    async fn store_created_after_server_start_is_reloaded_before_auth() {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", tmp.path());
        let store = Arc::new(Mutex::new(GuestStore::default()));
        let server = GuestServer::new(stub_engine(), store, GuestOptions::guest_default());
        let router = server.router();

        // The server starts with no links.json, then the CLI creates one.
        let mut on_disk = GuestStore::default();
        let id = on_disk.create_link("friends", "correct-pw", None, 2);
        save(&on_disk).unwrap();

        // A wrong password must not persist the stale empty store over it.
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "password": "wrong" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let after_failed = crate::catchat::links::load().unwrap();
        assert!(
            after_failed.link(&id).is_some(),
            "failed auth overwrote the CLI-created links file"
        );

        // The real password logs in against the reloaded link.
        let _token = login_token(&router, "correct-pw").await;
    }

    #[tokio::test]
    async fn cancelled_chat_releases_inflight_slot() {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", tmp.path());
        let mut store = GuestStore::default();
        store.create_link("friends", "correct-pw", None, 1);
        save(&store).unwrap();
        let started = Arc::new(tokio::sync::Semaphore::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let engine = ChatEngine::new(
            Arc::new(PausingBackend {
                started: started.clone(),
                release: release.clone(),
            }),
            Arc::new(EmptySearch),
        );
        let server = GuestServer::new(
            Arc::new(engine),
            Arc::new(Mutex::new(store)),
            GuestOptions::guest_default(),
        );
        let router = server.router();
        let token = login_token(&router, "correct-pw").await;

        let first_router = router.clone();
        let first_token = token.clone();
        let first =
            tokio::spawn(async move { post_chat_raw(&first_router, &first_token, "hello").await });
        let _started_permit = started.acquire().await.unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());

        // A leaked in-flight slot would reject the second request with 429.
        release.add_permits(1);
        let second = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            post_chat_raw(&router, &token, "hello"),
        )
        .await
        .expect("chat did not finish");
        assert_eq!(second.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn one_guest_turn_does_not_block_another_guest() {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", tmp.path());
        let mut store = GuestStore::default();
        store.create_link("friends-a", "pass-a", None, 2);
        store.create_link("friends-b", "pass-b", None, 2);
        save(&store).unwrap();
        let engine = ChatEngine::new(
            Arc::new(RendezvousBackend {
                barrier: Arc::new(tokio::sync::Barrier::new(2)),
            }),
            Arc::new(EmptySearch),
        );
        let server = GuestServer::new(
            Arc::new(engine),
            Arc::new(Mutex::new(store)),
            GuestOptions::guest_default(),
        );
        let router = server.router();
        let token_a = login_token(&router, "pass-a").await;
        let token_b = login_token(&router, "pass-b").await;

        let router_a = router.clone();
        let task_a = tokio::spawn(async move { post_chat_raw(&router_a, &token_a, "a").await });
        let router_b = router.clone();
        let task_b = tokio::spawn(async move { post_chat_raw(&router_b, &token_b, "b").await });
        let (res_a, res_b) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(task_a, task_b)
        })
        .await
        .expect("two guests deadlocked on the session map");
        assert_eq!(res_a.unwrap().status(), StatusCode::OK);
        assert_eq!(res_b.unwrap().status(), StatusCode::OK);
    }
}
