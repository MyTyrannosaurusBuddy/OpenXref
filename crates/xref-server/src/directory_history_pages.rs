//! Loopback-opt-in paged directory-history HTTP adapter (#96) over the
//! `xref-index` in-process `DirectoryHistorySession` (#95).
//!
//! The adapter owns only HTTP transport/session plumbing: strict query
//! validation, opaque page-position tokens, process-local session storage,
//! per-session serialization, finite capacity and idle/max-lifetime cleanup.
//! Git traversal, ordering, budgets and partial/failure semantics remain in
//! `xref_index::history` and are surfaced without flattening or renaming.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::{
    extract::{RawQuery, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use xref_index::history::{
    open_directory_history_session_for_snapshot, DirectoryHistoryPage, DirectoryHistorySession,
    DirectoryHistorySessionOptions, DEFAULT_DIRECTORY_HISTORY_PAGE_SIZE,
    DEFAULT_MAX_COMMITS_SCANNED, DEFAULT_MAX_OUTPUT_BYTES, MAX_DIRECTORY_HISTORY_PAGE_SIZE,
};

use super::{
    authorized_history_root, check_snapshot, directory_history_api_error, hex_decode, hex_encode,
    history_entry_json, percent_decode_query_component, run, source_revision_manifest, ApiError,
    ApiQuery, Shared,
};

pub const DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_ACTIVE_SESSIONS: usize = 32;
pub const DEFAULT_DIRECTORY_HISTORY_PAGES_IDLE_TIMEOUT_MS: u64 = 300_000;
pub const DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_LIFETIME_MS: u64 = 1_800_000;

pub const DIRECTORY_HISTORY_PAGES_ENDPOINT: &str = "/api/v1/directory/history/pages";

/// Server-only configuration for `GET /api/v1/directory/history/pages`. It is
/// never supplied by HTTP clients: query parameters can neither enlarge
/// budgets nor change page size range, capacity or TTLs. Tests can inject a
/// deterministic clock and short TTL/capacity limits through the programmatic
/// router builder; `serve()` uses defaults and enables the route only through
/// the explicit `--directory-history-pages` flag on a loopback bind address.
#[derive(Clone)]
pub struct DirectoryHistoryPagesOptions {
    pub max_active_sessions: usize,
    pub idle_timeout_ms: u64,
    pub max_lifetime_ms: u64,
    pub page_size_default: usize,
    pub page_size_max: usize,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
    /// Injectable monotonic millisecond clock for deterministic tests.
    /// `None` uses a per-store monotonic origin.
    pub now_ms: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

impl Default for DirectoryHistoryPagesOptions {
    fn default() -> Self {
        Self {
            max_active_sessions: DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_ACTIVE_SESSIONS,
            idle_timeout_ms: DEFAULT_DIRECTORY_HISTORY_PAGES_IDLE_TIMEOUT_MS,
            max_lifetime_ms: DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_LIFETIME_MS,
            page_size_default: DEFAULT_DIRECTORY_HISTORY_PAGE_SIZE,
            page_size_max: MAX_DIRECTORY_HISTORY_PAGE_SIZE,
            max_commits_scanned: DEFAULT_MAX_COMMITS_SCANNED,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            now_ms: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectoryHistoryPageLimits {
    pub(crate) max_active_sessions: usize,
    pub(crate) idle_timeout_ms: u64,
    pub(crate) max_lifetime_ms: u64,
    pub(crate) page_size_default: usize,
    pub(crate) page_size_max: usize,
    pub(crate) max_commits_scanned: usize,
    pub(crate) max_output_bytes: usize,
}

impl Default for DirectoryHistoryPageLimits {
    fn default() -> Self {
        Self {
            max_active_sessions: DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_ACTIVE_SESSIONS,
            idle_timeout_ms: DEFAULT_DIRECTORY_HISTORY_PAGES_IDLE_TIMEOUT_MS,
            max_lifetime_ms: DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_LIFETIME_MS,
            page_size_default: DEFAULT_DIRECTORY_HISTORY_PAGE_SIZE,
            page_size_max: MAX_DIRECTORY_HISTORY_PAGE_SIZE,
            max_commits_scanned: DEFAULT_MAX_COMMITS_SCANNED,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl DirectoryHistoryPagesOptions {
    pub(crate) fn effective(
        self,
    ) -> (
        DirectoryHistoryPageLimits,
        Arc<dyn Fn() -> u64 + Send + Sync>,
    ) {
        let page_size_max = self.page_size_max.clamp(1, MAX_DIRECTORY_HISTORY_PAGE_SIZE);
        let page_size_default = self.page_size_default.clamp(1, page_size_max);
        let limits = DirectoryHistoryPageLimits {
            max_active_sessions: self.max_active_sessions.max(1),
            idle_timeout_ms: self.idle_timeout_ms.max(1),
            max_lifetime_ms: self.max_lifetime_ms.max(1),
            page_size_default,
            page_size_max,
            // Server options may make the library defaults stricter for
            // tests/deployments, but cannot exceed the fixed #95 defaults.
            max_commits_scanned: self
                .max_commits_scanned
                .clamp(1, DEFAULT_MAX_COMMITS_SCANNED),
            max_output_bytes: self.max_output_bytes.clamp(1, DEFAULT_MAX_OUTPUT_BYTES),
        };
        let clock = self.now_ms.unwrap_or_else(|| {
            let origin = Instant::now();
            Arc::new(move || origin.elapsed().as_millis().min(u128::from(u64::MAX)) as u64)
        });
        (limits, clock)
    }
}

pub(crate) struct DirectoryHistoryPageStore {
    secret: [u8; 32],
    limits: DirectoryHistoryPageLimits,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    inner: Mutex<DirectoryHistoryPageStoreInner>,
}

#[derive(Default)]
struct DirectoryHistoryPageStoreInner {
    sessions: HashMap<String, Arc<DirectoryPageSession>>,
    pending_initial: usize,
}

struct DirectoryPageSession {
    sid: String,
    snapshot_id: String,
    path: String,
    page_size: usize,
    created_ms: u64,
    state: Mutex<DirectoryPageSessionState>,
}

struct DirectoryPageSessionState {
    history: Option<DirectoryHistorySession>,
    /// Sequence number of the only token allowed to consume the next page.
    /// Initial page is position 0; its response token is sequence 1.
    next_seq: u64,
    last_used_ms: u64,
    terminal: bool,
}

pub(crate) struct DirectoryInitialReservation {
    store: Arc<DirectoryHistoryPageStore>,
    active: bool,
}

impl Drop for DirectoryInitialReservation {
    fn drop(&mut self) {
        if self.active {
            let mut inner = self.store.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.pending_initial = inner.pending_initial.saturating_sub(1);
        }
    }
}

impl DirectoryHistoryPageStore {
    pub(crate) fn new(options: DirectoryHistoryPagesOptions) -> Arc<Self> {
        let (limits, clock) = options.effective();
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret)
            .expect("OS randomness is required for directory history page tokens");
        Arc::new(Self {
            secret,
            limits,
            clock,
            inner: Mutex::new(DirectoryHistoryPageStoreInner::default()),
        })
    }

    pub(crate) fn limits(&self) -> DirectoryHistoryPageLimits {
        self.limits
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn expired(&self, created_ms: u64, last_used_ms: u64, now: u64) -> bool {
        now.saturating_sub(created_ms) >= self.limits.max_lifetime_ms
            || now.saturating_sub(last_used_ms) >= self.limits.idle_timeout_ms
    }

    fn purge_expired_locked(&self, inner: &mut DirectoryHistoryPageStoreInner, now: u64) {
        let sids: Vec<String> = inner.sessions.keys().cloned().collect();
        for sid in sids {
            let Some(session) = inner.sessions.get(&sid).cloned() else {
                continue;
            };
            // Never block on an in-flight per-session Git operation. Its
            // expiry is checked again after that session lock is acquired.
            let remove = if let Ok(state) = session.state.try_lock() {
                let expired =
                    state.terminal || self.expired(session.created_ms, state.last_used_ms, now);
                drop(state);
                expired
            } else {
                false
            };
            if remove {
                inner.sessions.remove(&sid);
            }
        }
    }

    pub(crate) fn reserve_initial(
        self: &Arc<Self>,
    ) -> Result<DirectoryInitialReservation, ApiError> {
        let now = self.now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.purge_expired_locked(&mut inner, now);
        if inner.sessions.len() + inner.pending_initial >= self.limits.max_active_sessions {
            return Err(ApiError::directory_history_pages_capacity_reached(format!(
                "active directory history page sessions reached server capacity {}; retry after existing sessions finish or expire",
                self.limits.max_active_sessions
            )));
        }
        inner.pending_initial += 1;
        Ok(DirectoryInitialReservation {
            store: Arc::clone(self),
            active: true,
        })
    }

    fn insert_initial_session(
        &self,
        reservation: &mut DirectoryInitialReservation,
        sid: String,
        session: Arc<DirectoryPageSession>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.sessions.insert(sid, session);
        inner.pending_initial = inner.pending_initial.saturating_sub(1);
        reservation.active = false;
    }

    fn lookup_session(&self, sid: &str) -> Result<Option<Arc<DirectoryPageSession>>, ApiError> {
        let now = self.now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.purge_expired_locked(&mut inner, now);
        Ok(inner.sessions.get(sid).cloned())
    }

    fn remove_session(&self, sid: &str, session: &Arc<DirectoryPageSession>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(current) = inner.sessions.get(sid) {
            if Arc::ptr_eq(current, session) {
                inner.sessions.remove(sid);
            }
        }
    }

    fn generate_sid(&self) -> Result<String, ApiError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..8 {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|error| {
                ApiError::internal(format!("OS randomness unavailable: {error}"))
            })?;
            let sid = hex_encode(&bytes);
            if !inner.sessions.contains_key(&sid) {
                return Ok(sid);
            }
        }
        Err(ApiError::internal(
            "failed to allocate a unique directory history page session id".to_string(),
        ))
    }

    fn token_mac(&self, sid: &str, seq: u64, snapshot_id: &str, path: &str) -> String {
        let mut hasher = blake3::Hasher::new_keyed(&self.secret);
        hasher.update(b"xref-directory-history-page-token-v1\0");
        hasher.update(sid.as_bytes());
        hasher.update(b"\0");
        hasher.update(seq.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(snapshot_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(path.as_bytes());
        hasher.finalize().to_hex().to_string()
    }

    fn make_token(&self, sid: &str, seq: u64, snapshot_id: &str, path: &str) -> String {
        let mac = self.token_mac(sid, seq, snapshot_id, path);
        format!("dhp1:{sid}:{seq}:{mac}")
    }
}

pub(crate) struct ParsedPageToken {
    pub(crate) sid: String,
    pub(crate) seq: u64,
    pub(crate) mac: String,
}

fn is_lower_hex(value: &str, expected_bytes: usize) -> bool {
    value.len() == expected_bytes * 2
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn parse_page_token(raw: &str) -> Result<ParsedPageToken, ApiError> {
    let invalid = || ApiError::invalid_page_token("invalid page_token".to_string());
    let mut parts = raw.split(':');
    let prefix = parts.next().ok_or_else(invalid)?;
    if prefix == "fhp1" {
        return Err(ApiError::directory_history_page_mismatch(
            "page_token belongs to /api/v1/file/history/pages and cannot be used for directory history pages"
                .to_string(),
        ));
    }
    let sid = parts.next().ok_or_else(invalid)?;
    let seq_raw = parts.next().ok_or_else(invalid)?;
    let mac = parts.next().ok_or_else(invalid)?;
    if parts.next().is_some() || prefix != "dhp1" {
        return Err(invalid());
    }
    if !is_lower_hex(sid, 16)
        || hex_decode(sid).is_none()
        || !is_lower_hex(mac, 32)
        || hex_decode(mac).is_none()
    {
        return Err(invalid());
    }
    if seq_raw.is_empty() || !seq_raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let seq: u64 = seq_raw.parse().map_err(|_| invalid())?;
    if seq.to_string() != seq_raw {
        return Err(invalid());
    }
    Ok(ParsedPageToken {
        sid: sid.to_string(),
        seq,
        mac: mac.to_string(),
    })
}

#[derive(Deserialize)]
pub(crate) struct V1DirectoryHistoryPages {
    pub(crate) snapshot_id: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) page_size: Option<String>,
    pub(crate) page_token: Option<String>,
}

pub(crate) fn validate_directory_history_pages_query(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode_query_component(raw_key).ok_or_else(|| {
            ApiError::bad_request(
                "invalid query parameters: malformed percent-encoding in query parameter name"
                    .to_string(),
            )
        })?;
        if !matches!(
            key.as_str(),
            "snapshot_id" | "path" | "page_size" | "page_token"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/directory/history/pages; only snapshot_id, path and page_size are accepted on the first request, and only page_token on continuation requests (server session budgets, roots and revisions are fixed)"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/directory/history/pages"
            )));
        }
        // Validate every value's percent escapes and UTF-8 strictly while
        // leaving the generic extractor's single decoding untouched.
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
        keys.push(key);
    }
    if keys.iter().any(|key| key == "page_token") && keys.len() != 1 {
        return Err(ApiError::bad_request(
            "continuation requests for /api/v1/directory/history/pages accept only page_token; snapshot_id, path and page_size must not be combined with page_token"
                .to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn parse_initial_page_size(
    raw: Option<&str>,
    limits: &DirectoryHistoryPageLimits,
) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(limits.page_size_default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid page_size {raw:?}: expected an integer between 1 and {}",
            limits.page_size_max
        )));
    }
    let page_size: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid page_size {raw:?}: expected an integer between 1 and {}",
            limits.page_size_max
        ))
    })?;
    if !(1..=limits.page_size_max).contains(&page_size) {
        return Err(ApiError::bad_request(format!(
            "page_size {page_size} must be between 1 and {}; server session budgets are fixed",
            limits.page_size_max
        )));
    }
    Ok(page_size)
}

pub(crate) fn directory_history_page_json(
    page: &DirectoryHistoryPage,
    snapshot_id: &str,
    next_page_token: Option<String>,
) -> Value {
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": page.recorded_commit,
        "path": page.path,
        "page_size": page.page_size,
        "max_commits_scanned": page.max_commits_scanned,
        "max_output_bytes": page.max_output_bytes,
        "entries": page.entries.iter().map(history_entry_json).collect::<Vec<_>>(),
        "commits_scanned": page.commits_scanned,
        "output_bytes": page.output_bytes,
        "has_next": page.has_next,
        "range_exhausted": page.range_exhausted,
        "complete": page.complete,
        "truncated": page.truncated,
        "shallow": page.shallow,
        "renames_followed": page.renames_followed,
        "rename_boundary_note": page.rename_boundary_note,
        "incomplete_reasons": page
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
        "next_page_token": next_page_token,
    })
}

/// `HEAD /api/v1/directory/history/pages` is explicitly rejected with `405`
/// and `Allow: GET`. It must never fall through to the stateful GET handler:
/// axum's automatic HEAD-to-GET fallback would execute the handler, consume a
/// page/token, and strip the response body. This handler extracts no state and
/// touches no store/session/Git: zero side effects by construction.
pub(crate) async fn directory_history_pages_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

pub(crate) async fn v1_directory_history_pages(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1DirectoryHistoryPages>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_directory_history_pages_query(raw.as_deref())?;
    let store = st.directory_history_pages.clone().ok_or_else(|| {
        ApiError::directory_history_pages_unavailable(
            "GET /api/v1/directory/history/pages is not enabled on this server; start xref serve with --directory-history-pages on a loopback bind address to enable the loopback-only paged directory history endpoint"
                .to_string(),
        )
    })?;
    if p.page_token.is_some() {
        return continue_directory_history_page(&st, &store, p).await;
    }
    open_directory_history_page(&st, &store, p).await
}

async fn open_directory_history_page(
    st: &Shared,
    store: &Arc<DirectoryHistoryPageStore>,
    p: V1DirectoryHistoryPages,
) -> Result<Json<Value>, ApiError> {
    // Keep the supplied non-blank pin byte-literal for exact snapshot
    // identity: trimming must never turn a wrong whitespace-wrapped pin into
    // a match, open a session or consume capacity.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.trim().is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/directory/history/pages and must be non-empty"
                .to_string(),
        ));
    }
    let path = p.path.as_deref().unwrap_or("");
    if path.is_empty() {
        return Err(ApiError::bad_request(
            "path is required for /api/v1/directory/history/pages and must be non-empty"
                .to_string(),
        ));
    }
    let page_size = parse_initial_page_size(p.page_size.as_deref(), &store.limits)?;
    if st.pool.snapshot_id() != snapshot_id {
        return Err(ApiError::conflict(format!(
            "snapshot {snapshot_id} is not the loaded snapshot {}",
            st.pool.snapshot_id()
        )));
    }
    let mut reservation = store.reserve_initial()?;
    let store_for_run = Arc::clone(store);
    let configured_root = st.history_repo_root.clone();
    let snapshot_id = snapshot_id.to_string();
    let path = path.to_string();
    run(st, move |searcher| {
        check_snapshot(searcher, Some(&snapshot_id))?;
        let repo_root =
            authorized_history_root(searcher, configured_root, "paged directory history")?;
        let manifest = source_revision_manifest(searcher);
        let options = DirectoryHistorySessionOptions {
            max_commits_scanned: store_for_run.limits.max_commits_scanned,
            max_output_bytes: store_for_run.limits.max_output_bytes,
        };
        let mut history =
            open_directory_history_session_for_snapshot(&repo_root, &manifest, &path, options)
                .map_err(directory_history_api_error)?;
        let page = history
            .next_page(page_size)
            .map_err(directory_history_api_error)?;
        let loaded_snapshot = searcher.snapshot_id().to_string();
        if page.has_next {
            let now = store_for_run.now();
            let sid = store_for_run.generate_sid()?;
            let next_token = store_for_run.make_token(&sid, 1, &loaded_snapshot, &page.path);
            let session = Arc::new(DirectoryPageSession {
                sid: sid.clone(),
                snapshot_id: loaded_snapshot.clone(),
                path: page.path.clone(),
                page_size,
                created_ms: now,
                state: Mutex::new(DirectoryPageSessionState {
                    history: Some(history),
                    next_seq: 1,
                    last_used_ms: now,
                    terminal: false,
                }),
            });
            store_for_run.insert_initial_session(&mut reservation, sid, session);
            Ok(Json(directory_history_page_json(
                &page,
                &loaded_snapshot,
                Some(next_token),
            )))
        } else {
            Ok(Json(directory_history_page_json(
                &page,
                &loaded_snapshot,
                None,
            )))
        }
    })
    .await
}

async fn continue_directory_history_page(
    st: &Shared,
    store: &Arc<DirectoryHistoryPageStore>,
    p: V1DirectoryHistoryPages,
) -> Result<Json<Value>, ApiError> {
    let raw_token = p.page_token.as_deref().unwrap_or("");
    let parsed = parse_page_token(raw_token)?;
    let Some(session) = store.lookup_session(&parsed.sid)? else {
        return Err(ApiError::directory_history_page_unavailable(
            "page_token is unavailable or expired; start a new first-page request to create a fresh directory history session"
                .to_string(),
        ));
    };
    let store_for_run = Arc::clone(store);
    let session_for_run = Arc::clone(&session);
    run(st, move |searcher| {
        if session_for_run.snapshot_id != searcher.snapshot_id() {
            return Err(ApiError::directory_history_page_mismatch(format!(
                "page_token is bound to snapshot {} but the loaded snapshot is {}; it cannot be used across snapshot pins",
                session_for_run.snapshot_id,
                searcher.snapshot_id()
            )));
        }
        let expected_mac = store_for_run.token_mac(
            &session_for_run.sid,
            parsed.seq,
            &session_for_run.snapshot_id,
            &session_for_run.path,
        );
        if expected_mac != parsed.mac {
            return Err(ApiError::directory_history_page_mismatch(
                "page_token binding does not match its directory session snapshot/path/type or the token was altered"
                    .to_string(),
            ));
        }
        let mut state = session_for_run.state.lock().map_err(|_| {
            ApiError::internal("directory history page session lock is poisoned".to_string())
        })?;
        if state.terminal {
            return Err(ApiError::directory_history_page_unavailable(
                "directory page session is no longer active".to_string(),
            ));
        }
        // Evaluate idle/max-lifetime after acquiring the per-session lock.
        let now = store_for_run.now();
        if store_for_run.expired(session_for_run.created_ms, state.last_used_ms, now) {
            state.history = None;
            state.terminal = true;
            let sid = session_for_run.sid.clone();
            let session_arc = Arc::clone(&session_for_run);
            drop(state);
            store_for_run.remove_session(&sid, &session_arc);
            return Err(ApiError::directory_history_page_unavailable(
                "directory page session expired; start a new first-page request".to_string(),
            ));
        }
        if parsed.seq != state.next_seq {
            if parsed.seq < state.next_seq {
                return Err(ApiError::directory_history_page_conflict(
                    "page_token has already been consumed or superseded; use next_page_token from the successful response"
                        .to_string(),
                ));
            }
            return Err(ApiError::directory_history_page_mismatch(
                "page_token position is not the next page of this directory session".to_string(),
            ));
        }
        let page_result = match state.history.as_mut() {
            Some(history) => history.next_page(session_for_run.page_size),
            None => {
                return Err(ApiError::directory_history_page_unavailable(
                    "directory page session is no longer active".to_string(),
                ))
            }
        };
        let page = match page_result {
            Ok(page) => page,
            Err(error) => {
                let api_error = directory_history_api_error(error);
                state.history = None;
                state.terminal = true;
                state.last_used_ms = now;
                let sid = session_for_run.sid.clone();
                let session_arc = Arc::clone(&session_for_run);
                drop(state);
                store_for_run.remove_session(&sid, &session_arc);
                return Err(api_error);
            }
        };
        let loaded_snapshot = searcher.snapshot_id().to_string();
        if page.has_next {
            // Refresh idle time only after the page work completes, so Git
            // processing time is not charged as client idle time on the next
            // immediate continuation request.
            state.last_used_ms = store_for_run.now();
            state.next_seq = state.next_seq.saturating_add(1);
            let next_seq = state.next_seq;
            let next_token = store_for_run.make_token(
                &session_for_run.sid,
                next_seq,
                &session_for_run.snapshot_id,
                &session_for_run.path,
            );
            drop(state);
            Ok(Json(directory_history_page_json(
                &page,
                &loaded_snapshot,
                Some(next_token),
            )))
        } else {
            state.last_used_ms = now;
            state.history = None;
            state.terminal = true;
            let sid = session_for_run.sid.clone();
            let session_arc = Arc::clone(&session_for_run);
            drop(state);
            store_for_run.remove_session(&sid, &session_arc);
            Ok(Json(directory_history_page_json(
                &page,
                &loaded_snapshot,
                None,
            )))
        }
    })
    .await
}
