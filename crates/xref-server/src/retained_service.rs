//! Service-internal opt-in fixed-generation request selection and real
//! single-file Git history session ownership foundation (#188 / #34).
//!
//! This module is intentionally not wired to the default `AppState`,
//! `serve()`, HTTP routes, admin endpoints, watchers, CURRENT publication,
//! GC/delete, or the existing HTTP page-token protocol. It provides a small
//! reusable service-layer harness around the #185 `RetainedPoolRegistry`,
//! existing service-side file/xref query functions, and the existing #83/#84
//! `FileHistorySession` read logic. A prepared request captures one concrete
//! resident `Arc<SearcherPool>` (default selection or explicit pinned
//! resident generation) and keeps that ownership through admission waiting,
//! checkout/execution, serialization and the returned response lifetime.
//! Explicit pinned request selection never cold-loads or reads CURRENT;
//! operator-only `initialize_default`/`pin_generation`/`switch_default`
//! methods perform the existing bounded registry loads.
//!
//! History sessions hold `Arc<SearcherPool>` (and its required #57 reader
//! lease) until explicit cancel, terminal page, error, expiry cleanup or
//! store drop, but never hold a `PooledSearcher` checkout between pages. The
//! existing `FileHistoryPagesOptions` capacity/TTL/budget rules are reused
//! verbatim; session ids are internal service handles, not HTTP `fhp1`
//! tokens and not a cross-generation token protocol.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::Semaphore;

use xref_index::history::{
    open_file_history_session_for_snapshot, FileHistoryPage, FileHistorySession,
    FileHistorySessionOptions, HistoryError,
};
use xref_index::pool_registry::{
    PoolRegistryError, PoolRegistryStatus, RetainedPoolRegistry, RetainedPoolRegistryOptions,
};
use xref_index::search::{PooledSearcher, Searcher, SearcherPool};
use xref_index::DefaultSwitchReport;

use super::file_history_pages::{FileHistoryPageLimits, FileHistoryPagesOptions};
use super::{
    AdmissionMetrics, AdmissionStats, AdmittedLease, ExecutionGuard, ExecutionOutcome, PermitGuard,
    WaitGuard, MAX_WORKERS,
};

pub const DEFAULT_RETAINED_SERVICE_WORKERS: usize = 2;
pub const DEFAULT_RETAINED_SERVICE_MAX_QUEUED_REQUESTS: usize = 64;
pub const DEFAULT_RETAINED_SERVICE_QUEUE_TIMEOUT_MS: u64 = 10_000;

/// Process-wide monotonic service-owner identity. Owner ids are never reused
/// while the process lives, so a `PreparedRequest` or history session handle
/// from another `RetainedService` instance (even with the same roots) can
/// never be confused with this instance's admission/registry/session ledger.
static NEXT_SERVICE_OWNER: AtomicU64 = AtomicU64::new(1);

fn allocate_service_owner() -> u64 {
    NEXT_SERVICE_OWNER
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .unwrap_or_else(|_| panic!("retained service owner identity exhausted"))
}

/// Explicit selector for one service-internal request or history session
/// creation. `Default` atomically captures the registry's current default
/// pool Arc; `Pinned` captures only a named resident pool (never cold-loads,
/// never falls back to the default/current generation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestGenerationSelector {
    Default,
    Pinned(String),
}

#[derive(Debug, Error)]
pub enum RetainedServiceError {
    #[error("invalid retained service options: {reason}")]
    InvalidOptions { reason: String },
    #[error(transparent)]
    Registry(#[from] PoolRegistryError),
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("prepared request belongs to a different retained service instance")]
    ForeignPreparedRequest,
    #[error("history session {session_id:?} belongs to a different retained service instance")]
    ForeignHistorySession {
        session_id: RetainedHistorySessionId,
    },
    #[error(
        "explicit generation pin '{generation}' is not resident; request selection never cold-loads or reads CURRENT"
    )]
    PinNotResident { generation: String },
    #[error(
        "service pool generation mismatch: expected '{expected}' but selected pool reports '{actual}'"
    )]
    GenerationSnapshotMismatch { expected: String, actual: String },
    #[error("request queue saturated: waiting={waiting}, max_queued={max_queued}")]
    QueueSaturated { waiting: usize, max_queued: usize },
    #[error("request queue exceeded {timeout_ms} ms")]
    QueueTimeout { timeout_ms: u64 },
    #[error("request admission queue is closed")]
    QueueClosed,
    #[error("no idle SQLite connection available for generation '{generation}'")]
    NoIdleConnection { generation: String },
    #[error("request worker failed: {message}")]
    WorkerFailed { message: String },
    #[error("request execution panicked")]
    ExecutionPanicked,
    #[error("request response serialization failed: {message}")]
    Serialization { message: String },
    #[error("service query failed ({status} {code}): {message}")]
    Query {
        status: u16,
        code: String,
        message: String,
    },
    #[error("history session capacity reached (max_active_sessions={max_active_sessions})")]
    HistoryCapacityReached { max_active_sessions: usize },
    #[error("history page size {page_size} must be between 1 and {max}")]
    InvalidHistoryPageSize { page_size: usize, max: usize },
    #[error("history session {session_id:?} is unavailable, terminal, cancelled or expired")]
    HistorySessionUnavailable {
        session_id: RetainedHistorySessionId,
    },
    #[error(
        "history session {session_id:?} has an in-flight continuation delivery; retry after it is consumed or cancelled"
    )]
    HistorySessionBusy {
        session_id: RetainedHistorySessionId,
    },
    #[error("history session {session_id:?} expired")]
    HistorySessionExpired {
        session_id: RetainedHistorySessionId,
    },
    #[error("history session state lock is poisoned")]
    HistorySessionPoisoned,
    #[error(
        "history session identity mismatch for {session_id:?}: expected commit '{expected_commit}' path '{expected_path}', got commit '{actual_commit}' path '{actual_path}'"
    )]
    HistoryIdentityMismatch {
        session_id: Option<RetainedHistorySessionId>,
        expected_commit: String,
        expected_path: String,
        actual_commit: String,
        actual_path: String,
    },
}

impl RetainedServiceError {
    fn from_api(error: super::ApiError) -> Self {
        Self::Query {
            status: error.status.as_u16(),
            code: error.code.to_string(),
            message: error.message,
        }
    }
}

#[derive(Clone)]
pub struct RetainedServiceOptions {
    pub registry: RetainedPoolRegistryOptions,
    /// Requested admitted worker bound; clamped to `1..=MAX_WORKERS` and to
    /// the registry hard total connection capacity at construction.
    pub workers: usize,
    /// Explicit finite bound for requests waiting for an admitted worker.
    pub max_queued_requests: usize,
    pub queue_timeout: Duration,
    /// Reused #83/#84 page-size, scan/output budget, session capacity and TTL
    /// rules (including optional deterministic test clock).
    pub history: FileHistoryPagesOptions,
}

impl Default for RetainedServiceOptions {
    fn default() -> Self {
        Self {
            registry: RetainedPoolRegistryOptions::default(),
            workers: DEFAULT_RETAINED_SERVICE_WORKERS,
            max_queued_requests: DEFAULT_RETAINED_SERVICE_MAX_QUEUED_REQUESTS,
            queue_timeout: Duration::from_millis(DEFAULT_RETAINED_SERVICE_QUEUE_TIMEOUT_MS),
            history: FileHistoryPagesOptions::default(),
        }
    }
}

/// One atomically selected fixed-generation pool ownership handle. Cloning
/// keeps the same `Arc<SearcherPool>` (and its required #57 reader lease)
/// alive; it never exposes a selector that could be re-resolved later.
#[derive(Clone)]
pub struct PreparedRequest {
    service_owner: u64,
    generation: String,
    snapshot_id: String,
    pool: Arc<SearcherPool>,
}

impl std::fmt::Debug for PreparedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRequest")
            .field("generation", &self.generation)
            .field("snapshot_id", &self.snapshot_id)
            .field("available_connections", &self.available_connections())
            .finish()
    }
}

impl PreparedRequest {
    pub fn generation(&self) -> &str {
        &self.generation
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }

    pub fn workers(&self) -> usize {
        self.pool.workers()
    }

    pub fn available_connections(&self) -> usize {
        self.pool.available_connections()
    }

    pub fn has_reader_lease(&self) -> bool {
        self.pool.has_reader_lease()
    }

    pub fn same_backing_pool(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pool, &other.pool)
    }

    /// Take one real SQLite checkout from this fixed generation pool. The
    /// returned lease holds both the checkout and the selected pool Arc until
    /// dropped; a held single-worker checkout makes other callers fail with
    /// typed `NoIdleConnection` instead of preempting or bypassing capacity.
    pub fn acquire_checkout(&self) -> Result<PoolCheckoutLease, RetainedServiceError> {
        let searcher =
            self.pool
                .acquire()
                .ok_or_else(|| RetainedServiceError::NoIdleConnection {
                    generation: self.generation.clone(),
                })?;
        Ok(PoolCheckoutLease {
            searcher: Some(searcher),
            prepared: Some(self.clone()),
        })
    }
}

/// Held real `PooledSearcher` checkout plus its fixed-generation ownership.
pub struct PoolCheckoutLease {
    searcher: Option<PooledSearcher>,
    prepared: Option<PreparedRequest>,
}

impl PoolCheckoutLease {
    pub fn generation(&self) -> &str {
        self.prepared
            .as_ref()
            .expect("active checkout lease has prepared ownership")
            .generation()
    }

    pub fn snapshot_id(&self) -> &str {
        self.prepared
            .as_ref()
            .expect("active checkout lease has prepared ownership")
            .snapshot_id()
    }

    pub fn searcher(&self) -> &Searcher {
        self.searcher
            .as_ref()
            .expect("active checkout lease has a pooled searcher")
    }

    pub fn available_connections(&self) -> usize {
        self.prepared
            .as_ref()
            .expect("active checkout lease has prepared ownership")
            .available_connections()
    }
}

impl Drop for PoolCheckoutLease {
    fn drop(&mut self) {
        // Return the SQLite connection to the pool before dropping the
        // request-side pool ownership Arc.
        drop(self.searcher.take());
        drop(self.prepared.take());
    }
}

/// Successful service operation response. `ownership` keeps the selected
/// generation's `Arc<SearcherPool>` alive until this response is dropped,
/// covering queueing, execution, JSON serialization and response handoff.
pub struct RetainedResponse<T> {
    pub value: T,
    /// Compact JSON bytes serialized while ownership was held, for JSON
    /// service operations; history typed responses may leave this `None`.
    pub body: Option<Vec<u8>>,
    pub generation: String,
    pub snapshot_id: String,
    ownership: PreparedRequest,
}

impl<T: std::fmt::Debug> std::fmt::Debug for RetainedResponse<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedResponse")
            .field("value", &self.value)
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .field("generation", &self.generation)
            .field("snapshot_id", &self.snapshot_id)
            .finish()
    }
}

impl<T> RetainedResponse<T> {
    pub fn generation(&self) -> &str {
        &self.generation
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }

    pub fn available_connections(&self) -> usize {
        self.ownership.available_connections()
    }

    pub fn has_reader_lease(&self) -> bool {
        self.ownership.has_reader_lease()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RetainedHistorySessionId {
    service_owner: u64,
    serial: u64,
}

impl RetainedHistorySessionId {
    /// Local per-service serial (handles from different service instances are
    /// never interchangeable even when their local serials coincide).
    pub fn get(self) -> u64 {
        self.serial
    }
}

/// One real `FileHistoryPage` returned by the existing #83 library session.
/// `session_id` is `Some` only while the service-side session remains active
/// for another page; it is an internal handle, not an HTTP `fhp1` token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedHistoryPage {
    pub session_id: Option<RetainedHistorySessionId>,
    pub page: FileHistoryPage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedHistorySessionStats {
    pub active_sessions: usize,
    pub pending_initial: usize,
    pub max_active_sessions: usize,
    pub idle_timeout_ms: u64,
    pub max_lifetime_ms: u64,
    pub page_size_default: usize,
    pub page_size_max: usize,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedServiceStatus {
    pub registry: PoolRegistryStatus,
    pub max_concurrent_requests: usize,
    pub max_queued_requests: usize,
    pub waiting_queued_requests: usize,
    pub queue_saturated_rejections_total: u64,
    pub queue_timeout_ms: u64,
    pub history: RetainedHistorySessionStats,
}

struct RetainedHistoryStoreInner {
    sessions: HashMap<RetainedHistorySessionId, Arc<RetainedHistorySession>>,
    pending_initial: usize,
}

struct RetainedHistorySessionStore {
    service_owner: u64,
    limits: FileHistoryPageLimits,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    inner: Mutex<RetainedHistoryStoreInner>,
    next_id: AtomicU64,
    next_delivery_id: AtomicU64,
}

struct HistoryInitialReservation {
    store: Arc<RetainedHistorySessionStore>,
    active: bool,
}

impl Drop for HistoryInitialReservation {
    fn drop(&mut self) {
        if self.active {
            let mut inner = self
                .store
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.pending_initial = inner.pending_initial.saturating_sub(1);
        }
    }
}

struct RetainedHistorySession {
    id: RetainedHistorySessionId,
    generation: String,
    snapshot_id: String,
    recorded_commit: String,
    path: String,
    page_size: usize,
    /// Owns the fixed generation pool/required lease for the session lifetime;
    /// no SQLite connection checkout is held between pages.
    pool: Arc<SearcherPool>,
    created_ms: u64,
    /// Unique non-zero token owned by the single in-flight/delivery-pending
    /// continuation attempt for this session (0 = none). This is lock-free so
    /// async callers never block on the state mutex that a blocking worker
    /// may hold across a real Git `next_page`; reserve is CAS None->token,
    /// clear is CAS token->0 by the owning commit/drop only.
    delivery_pending: AtomicU64,
    /// Lock-free terminal flag so guard drop/expiry/cancel fail-closed cleanup
    /// never has to block an async runtime thread on the state mutex.
    terminal: AtomicBool,
    state: Mutex<RetainedHistorySessionState>,
}

impl RetainedHistorySession {
    fn try_reserve_delivery(&self, token: u64) -> bool {
        debug_assert_ne!(token, 0);
        self.delivery_pending
            .compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn release_delivery(&self, token: u64) -> bool {
        self.delivery_pending
            .compare_exchange(token, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn owns_delivery(&self, token: u64) -> bool {
        self.delivery_pending.load(Ordering::Acquire) == token
    }

    fn has_pending_delivery(&self) -> bool {
        self.delivery_pending.load(Ordering::Acquire) != 0
    }

    fn is_terminal(&self) -> bool {
        self.terminal.load(Ordering::Acquire)
    }

    fn mark_terminal(&self) {
        self.terminal.store(true, Ordering::Release);
    }
}

struct RetainedHistorySessionState {
    history: Option<FileHistorySession>,
    last_used_ms: u64,
}

struct PendingOpenHistoryParts {
    history: FileHistorySession,
    recorded_commit: String,
    path: String,
    created_ms: u64,
}

struct OpenHistoryWorkerResult {
    page: FileHistoryPage,
    next: Option<PendingOpenHistoryParts>,
}

struct HistoryContinuationDelivery {
    store: Arc<RetainedHistorySessionStore>,
    session: Arc<RetainedHistorySession>,
    token: u64,
    page_consumed: bool,
    armed: bool,
}

impl HistoryContinuationDelivery {
    fn new(
        store: Arc<RetainedHistorySessionStore>,
        session: Arc<RetainedHistorySession>,
        token: u64,
    ) -> Self {
        Self {
            store,
            session,
            token,
            page_consumed: false,
            armed: true,
        }
    }

    fn mark_page_consumed(&mut self) {
        self.page_consumed = true;
    }

    fn commit(mut self) -> Result<(), RetainedServiceError> {
        if !self.session.release_delivery(self.token) {
            return Err(RetainedServiceError::HistorySessionUnavailable {
                session_id: self.session.id,
            });
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for HistoryContinuationDelivery {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Only the attempt that still owns the pending token may clear it.
        // Before a page is consumed (caller cancelled while waiting for
        // admission), release just the reservation so the untouched session
        // can be retried. After a page was consumed, fail closed while still
        // holding the non-zero token (so no new continuation can reserve):
        // mark terminal/clear history, remove the session entry, then clear
        // our token. Already-handed-out response Arcs keep their pool/lease
        // until dropped.
        if !self.page_consumed {
            self.session.release_delivery(self.token);
            return;
        }
        if !self.session.owns_delivery(self.token) {
            return;
        }
        // Never block a runtime thread on the state mutex: terminal is a
        // lock-free atomic flag, clear history opportunistically if the lock
        // is currently free (otherwise the removed session's last Arc drops
        // the real FileHistorySession), and always remove the store entry
        // before releasing our exclusive token.
        self.session.mark_terminal();
        if let Ok(mut state) = self.session.state.try_lock() {
            state.history = None;
        }
        self.store.remove_session(self.session.id, &self.session);
        self.session.release_delivery(self.token);
    }
}

struct ContinueHistoryWorkerResult {
    page: FileHistoryPage,
    session_id: Option<RetainedHistorySessionId>,
    delivery: Option<HistoryContinuationDelivery>,
}

struct SessionTokenGuard {
    session: Arc<RetainedHistorySession>,
    token: u64,
}

impl Drop for SessionTokenGuard {
    fn drop(&mut self) {
        self.session.release_delivery(self.token);
    }
}

impl RetainedHistorySessionStore {
    fn new(
        service_owner: u64,
        limits: FileHistoryPageLimits,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            service_owner,
            limits,
            clock,
            inner: Mutex::new(RetainedHistoryStoreInner {
                sessions: HashMap::new(),
                pending_initial: 0,
            }),
            next_id: AtomicU64::new(0),
            next_delivery_id: AtomicU64::new(0),
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn expired(&self, created_ms: u64, last_used_ms: u64, now: u64) -> bool {
        now.saturating_sub(created_ms) >= self.limits.max_lifetime_ms
            || now.saturating_sub(last_used_ms) >= self.limits.idle_timeout_ms
    }

    fn purge_expired_locked(&self, inner: &mut RetainedHistoryStoreInner, now: u64) {
        let ids: Vec<RetainedHistorySessionId> = inner.sessions.keys().copied().collect();
        for id in ids {
            let Some(session) = inner.sessions.get(&id).cloned() else {
                continue;
            };
            // Never block on an in-flight per-session Git operation; its
            // expiry is checked again after acquiring the session lock. A
            // non-zero lock-free pending token is an in-flight/delivery owner:
            // expiry must not remove the session behind its guard, which would
            // let a consumed-but-undelivered page be lost instead of being
            // decided fail-closed by the guard commit/drop.
            if session.has_pending_delivery() {
                continue;
            }
            let remove = if session.is_terminal() {
                true
            } else if let Ok(state) = session.state.try_lock() {
                if session.has_pending_delivery() {
                    false
                } else {
                    self.expired(session.created_ms, state.last_used_ms, now)
                }
            } else {
                false
            };
            if remove {
                inner.sessions.remove(&id);
            }
        }
    }

    fn reserve_initial(
        self: &Arc<Self>,
    ) -> Result<HistoryInitialReservation, RetainedServiceError> {
        let now = self.now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.purge_expired_locked(&mut inner, now);
        if inner.sessions.len() + inner.pending_initial >= self.limits.max_active_sessions {
            return Err(RetainedServiceError::HistoryCapacityReached {
                max_active_sessions: self.limits.max_active_sessions,
            });
        }
        inner.pending_initial += 1;
        Ok(HistoryInitialReservation {
            store: Arc::clone(self),
            active: true,
        })
    }

    fn insert_initial_session(
        &self,
        reservation: &mut HistoryInitialReservation,
        session: Arc<RetainedHistorySession>,
    ) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.sessions.insert(session.id, session);
        inner.pending_initial = inner.pending_initial.saturating_sub(1);
        reservation.active = false;
    }

    fn lookup_session(
        &self,
        session_id: RetainedHistorySessionId,
    ) -> Result<Option<Arc<RetainedHistorySession>>, RetainedServiceError> {
        if session_id.service_owner != self.service_owner {
            return Err(RetainedServiceError::ForeignHistorySession { session_id });
        }
        let now = self.now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.purge_expired_locked(&mut inner, now);
        Ok(inner.sessions.get(&session_id).cloned())
    }

    fn remove_session(
        &self,
        session_id: RetainedHistorySessionId,
        session: &Arc<RetainedHistorySession>,
    ) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = inner.sessions.get(&session_id) {
            if Arc::ptr_eq(current, session) {
                inner.sessions.remove(&session_id);
            }
        }
    }

    fn next_session_id(&self) -> RetainedHistorySessionId {
        RetainedHistorySessionId {
            service_owner: self.service_owner,
            serial: self.next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
        }
    }

    fn next_delivery_token(&self) -> u64 {
        loop {
            let token = self
                .next_delivery_id
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            if token != 0 {
                return token;
            }
        }
    }

    fn stats(&self) -> RetainedHistorySessionStats {
        let now = self.now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.purge_expired_locked(&mut inner, now);
        RetainedHistorySessionStats {
            active_sessions: inner.sessions.len(),
            pending_initial: inner.pending_initial,
            max_active_sessions: self.limits.max_active_sessions,
            idle_timeout_ms: self.limits.idle_timeout_ms,
            max_lifetime_ms: self.limits.max_lifetime_ms,
            page_size_default: self.limits.page_size_default,
            page_size_max: self.limits.page_size_max,
            max_commits_scanned: self.limits.max_commits_scanned,
            max_output_bytes: self.limits.max_output_bytes,
        }
    }
}

/// Opt-in service-internal retained-generation request/session harness.
pub struct RetainedService {
    service_owner: u64,
    index_dir: PathBuf,
    repo_root: PathBuf,
    registry: Arc<RetainedPoolRegistry>,
    workers: usize,
    max_queued_requests: usize,
    queue_timeout: Duration,
    sem: Arc<Semaphore>,
    queue_waiting: AtomicUsize,
    queue_saturated_rejections_total: AtomicU64,
    active_jobs: Arc<AtomicUsize>,
    admission: Arc<AdmissionMetrics>,
    history: Arc<RetainedHistorySessionStore>,
}

impl RetainedService {
    pub fn new(
        index_dir: impl Into<PathBuf>,
        repo_root: impl Into<PathBuf>,
        options: RetainedServiceOptions,
    ) -> Result<Arc<Self>, RetainedServiceError> {
        let index_dir = index_dir.into();
        let repo_root = repo_root.into();
        if repo_root.as_os_str().is_empty() {
            return Err(RetainedServiceError::InvalidOptions {
                reason: "authorized repository root must be non-empty".to_string(),
            });
        }
        if options.workers == 0 {
            return Err(RetainedServiceError::InvalidOptions {
                reason: "workers must be at least 1".to_string(),
            });
        }
        if options.max_queued_requests == 0 {
            return Err(RetainedServiceError::InvalidOptions {
                reason: "max_queued_requests must be at least 1".to_string(),
            });
        }
        if options.queue_timeout.is_zero() {
            return Err(RetainedServiceError::InvalidOptions {
                reason: "queue_timeout must be greater than zero".to_string(),
            });
        }
        let RetainedServiceOptions {
            registry: registry_options,
            workers: requested_workers,
            max_queued_requests,
            queue_timeout,
            history: history_options,
        } = options;
        let registry = Arc::new(RetainedPoolRegistry::new(
            index_dir.clone(),
            registry_options,
        )?);
        let total_connections = registry_options.max_total_sqlite_connections().max(1);
        let workers = requested_workers
            .clamp(1, MAX_WORKERS)
            .min(total_connections);
        let (history_limits, history_clock) = history_options.effective();
        let service_owner = allocate_service_owner();
        let history = Arc::new(RetainedHistorySessionStore::new(
            service_owner,
            history_limits,
            history_clock,
        ));
        Ok(Arc::new(Self {
            service_owner,
            index_dir,
            repo_root,
            registry,
            workers,
            max_queued_requests,
            queue_timeout,
            sem: Arc::new(Semaphore::new(workers)),
            queue_waiting: AtomicUsize::new(0),
            queue_saturated_rejections_total: AtomicU64::new(0),
            active_jobs: Arc::new(AtomicUsize::new(0)),
            admission: Arc::new(AdmissionMetrics::default()),
            history,
        }))
    }

    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn max_concurrent_requests(&self) -> usize {
        self.workers
    }

    pub fn max_queued_requests(&self) -> usize {
        self.max_queued_requests
    }

    pub fn queue_timeout(&self) -> Duration {
        self.queue_timeout
    }

    pub fn admission_stats(&self) -> AdmissionStats {
        self.admission.snapshot(
            self.active_jobs.load(Ordering::Relaxed),
            self.sem.available_permits(),
        )
    }

    pub fn history_stats(&self) -> RetainedHistorySessionStats {
        self.history.stats()
    }

    pub fn status(&self) -> RetainedServiceStatus {
        RetainedServiceStatus {
            registry: self.registry.status(),
            max_concurrent_requests: self.workers,
            max_queued_requests: self.max_queued_requests,
            waiting_queued_requests: self.queue_waiting.load(Ordering::Relaxed),
            queue_saturated_rejections_total: self
                .queue_saturated_rejections_total
                .load(Ordering::Relaxed),
            queue_timeout_ms: self.queue_timeout.as_millis().min(u64::MAX as u128) as u64,
            history: self.history.stats(),
        }
    }

    pub fn registry_status(&self) -> PoolRegistryStatus {
        self.registry.status()
    }

    /// Explicit operator initialization of the in-memory default generation.
    pub fn initialize_default(
        &self,
        generation: &str,
    ) -> Result<PreparedRequest, RetainedServiceError> {
        let pool = self.registry.initialize_default(generation)?;
        self.prepared_from_pool(generation, pool)
    }

    /// Explicit operator default-generation CAS.
    pub fn switch_default(
        &self,
        expected: &str,
        target: &str,
    ) -> Result<DefaultSwitchReport, RetainedServiceError> {
        Ok(self.registry.switch_default(expected, target)?)
    }

    /// Explicit operator pin/load. This is the only pinned path that may
    /// cold-load a bounded resident generation; request selection uses
    /// `prepare_request(Pinned)` which never loads.
    pub fn pin_generation(
        &self,
        generation: &str,
    ) -> Result<PreparedRequest, RetainedServiceError> {
        let pool = self.registry.pin_generation(generation)?;
        self.prepared_from_pool(generation, pool)
    }

    pub fn get_resident(
        &self,
        generation: &str,
    ) -> Result<Option<PreparedRequest>, RetainedServiceError> {
        let Some(pool) = self.registry.get_resident(generation)? else {
            return Ok(None);
        };
        Ok(Some(self.prepared_from_pool(generation, pool)?))
    }

    pub fn release_resident(&self, generation: &str) -> Result<bool, RetainedServiceError> {
        Ok(self.registry.release_resident(generation)?)
    }

    fn prepared_from_pool(
        &self,
        generation: &str,
        pool: Arc<SearcherPool>,
    ) -> Result<PreparedRequest, RetainedServiceError> {
        let actual = pool.snapshot_id().to_string();
        if actual != generation {
            return Err(RetainedServiceError::GenerationSnapshotMismatch {
                expected: generation.to_string(),
                actual,
            });
        }
        Ok(PreparedRequest {
            service_owner: self.service_owner,
            generation: generation.to_string(),
            snapshot_id: actual,
            pool,
        })
    }

    /// Atomically capture the selected resident generation's pool Arc without
    /// any registry lock held beyond the selection call. No cold load, no
    /// CURRENT access and no fallback from an explicit pin to the default.
    pub fn prepare_request(
        &self,
        selector: RequestGenerationSelector,
    ) -> Result<PreparedRequest, RetainedServiceError> {
        match selector {
            RequestGenerationSelector::Default => {
                let pool = self.registry.default_pool()?;
                let snapshot_id = pool.snapshot_id().to_string();
                Ok(PreparedRequest {
                    service_owner: self.service_owner,
                    generation: snapshot_id.clone(),
                    snapshot_id,
                    pool,
                })
            }
            RequestGenerationSelector::Pinned(generation) => {
                let Some(pool) = self.registry.get_resident(&generation)? else {
                    return Err(RetainedServiceError::PinNotResident { generation });
                };
                self.prepared_from_pool(&generation, pool)
            }
        }
    }

    fn reserve_queue_waiter(&self) -> Result<&AtomicUsize, RetainedServiceError> {
        let mut current = self.queue_waiting.load(Ordering::Relaxed);
        loop {
            if current >= self.max_queued_requests {
                self.queue_saturated_rejections_total
                    .fetch_add(1, Ordering::Relaxed);
                return Err(RetainedServiceError::QueueSaturated {
                    waiting: current,
                    max_queued: self.max_queued_requests,
                });
            }
            match self.queue_waiting.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(&self.queue_waiting),
                Err(next) => current = next,
            }
        }
    }

    async fn acquire_admission(&self) -> Result<PermitGuard, RetainedServiceError> {
        if let Ok(raw_permit) = self.sem.clone().try_acquire_owned() {
            let wait = WaitGuard::start(Arc::clone(&self.admission));
            wait.acquired();
            return Ok(PermitGuard::new(raw_permit, Arc::clone(&self.admission)));
        }
        let queue_waiter = self.reserve_queue_waiter()?;
        struct QueueWaiterGuard<'a>(&'a AtomicUsize);
        impl Drop for QueueWaiterGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _queue_guard = QueueWaiterGuard(queue_waiter);
        let wait = WaitGuard::start(Arc::clone(&self.admission));
        match tokio::time::timeout(self.queue_timeout, self.sem.clone().acquire_owned()).await {
            Ok(Ok(raw_permit)) => {
                wait.acquired();
                Ok(PermitGuard::new(raw_permit, Arc::clone(&self.admission)))
            }
            Ok(Err(_)) => {
                wait.closed();
                Err(RetainedServiceError::QueueClosed)
            }
            Err(_) => {
                wait.timeout();
                Err(RetainedServiceError::QueueTimeout {
                    timeout_ms: self.queue_timeout.as_millis().min(u64::MAX as u128) as u64,
                })
            }
        }
    }

    async fn execute_prepared_raw<T, F>(
        &self,
        prepared: PreparedRequest,
        f: F,
    ) -> Result<RetainedResponse<T>, RetainedServiceError>
    where
        T: Send + 'static,
        F: FnOnce(&Searcher) -> Result<T, RetainedServiceError> + Send + 'static,
    {
        // Validate ownership before admission: a foreign service handle must
        // never queue, acquire a permit, run the closure, or touch this
        // instance's admission/registry ledger.
        if prepared.service_owner != self.service_owner {
            return Err(RetainedServiceError::ForeignPreparedRequest);
        }
        let permit = self.acquire_admission().await?;
        let pool = Arc::clone(&prepared.pool);
        let generation = prepared.generation.clone();
        let snapshot_id = prepared.snapshot_id.clone();
        let worker_generation = generation.clone();
        let worker_snapshot = snapshot_id.clone();
        let active = Arc::clone(&self.active_jobs);
        let metrics = Arc::clone(&self.admission);
        let join_metrics = Arc::clone(&self.admission);
        let join = tokio::task::spawn_blocking(move || {
            let permit = permit;
            let searcher = match pool.acquire() {
                Some(searcher) => searcher,
                None => {
                    metrics
                        .executions_never_started
                        .fetch_add(1, Ordering::Relaxed);
                    drop(permit);
                    return Err(RetainedServiceError::NoIdleConnection {
                        generation: worker_generation,
                    });
                }
            };
            let actual_snapshot = searcher.snapshot_id().to_string();
            if actual_snapshot != worker_snapshot {
                metrics
                    .executions_never_started
                    .fetch_add(1, Ordering::Relaxed);
                drop(searcher);
                drop(permit);
                return Err(RetainedServiceError::GenerationSnapshotMismatch {
                    expected: worker_snapshot,
                    actual: actual_snapshot,
                });
            }
            let lease = AdmittedLease::new(searcher, permit);
            let execution = ExecutionGuard::start(active, Arc::clone(&metrics));
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(lease.searcher())));
            match outcome {
                Ok(Ok(value)) => {
                    execution.finish(ExecutionOutcome::Success);
                    drop(lease);
                    Ok(value)
                }
                Ok(Err(error)) => {
                    execution.finish(ExecutionOutcome::Error);
                    drop(lease);
                    Err(error)
                }
                Err(_) => {
                    execution.finish(ExecutionOutcome::Panic);
                    drop(lease);
                    Err(RetainedServiceError::ExecutionPanicked)
                }
            }
        });
        let value = match join.await {
            Ok(result) => result?,
            Err(error) => {
                if error.is_cancelled() {
                    join_metrics
                        .executions_never_started
                        .fetch_add(1, Ordering::Relaxed);
                }
                return Err(RetainedServiceError::WorkerFailed {
                    message: error.to_string(),
                });
            }
        };
        Ok(RetainedResponse {
            value,
            body: None,
            generation,
            snapshot_id,
            ownership: prepared,
        })
    }

    /// Execute a closure against a previously captured fixed-generation pool
    /// through bounded admission/checkout/RAII cleanup, serialize its result
    /// while ownership is held, and return a response that keeps ownership
    /// until dropped.
    pub async fn execute_prepared<T, F>(
        &self,
        prepared: PreparedRequest,
        f: F,
    ) -> Result<RetainedResponse<T>, RetainedServiceError>
    where
        T: Serialize + Send + 'static,
        F: FnOnce(&Searcher) -> Result<T, RetainedServiceError> + Send + 'static,
    {
        let raw = self.execute_prepared_raw(prepared, f).await?;
        // Keep `raw` (including its PreparedRequest ownership) alive while
        // serializing the response.
        let body = serde_json::to_vec(&raw.value).map_err(|error| {
            RetainedServiceError::Serialization {
                message: error.to_string(),
            }
        })?;
        Ok(RetainedResponse {
            value: raw.value,
            body: Some(body),
            generation: raw.generation,
            snapshot_id: raw.snapshot_id,
            ownership: raw.ownership,
        })
    }

    pub async fn execute_request<T, F>(
        &self,
        selector: RequestGenerationSelector,
        f: F,
    ) -> Result<RetainedResponse<T>, RetainedServiceError>
    where
        T: Serialize + Send + 'static,
        F: FnOnce(&Searcher) -> Result<T, RetainedServiceError> + Send + 'static,
    {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, f).await
    }

    /// Existing service-side file-window query function on a fixed generation.
    pub async fn file_window_json(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        let path = path.to_string();
        self.execute_prepared(prepared, move |searcher| {
            super::file_window_json(searcher, &path, start_line, end_line)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side point-xref query function on a fixed generation.
    pub async fn point_xref_json(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        line: u32,
        character: u32,
        origin: Option<&str>,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        let path = path.to_string();
        let origin = origin.map(str::to_string);
        self.execute_prepared(prepared, move |searcher| {
            super::point_xref_json(searcher, &path, line, character, origin.as_deref())
                .map_err(|error| RetainedServiceError::from_api(super::point_xref_api_error(error)))
        })
        .await
    }

    /// Open a real #83 `FileHistorySession` first page on a fixed generation.
    /// The returned response holds the selected pool Arc until dropped; an
    /// active session also keeps its own Arc/pool lease in the bounded service
    /// table until terminal/cancel/error/expiry. No per-page checkout is held
    /// between calls; no HTTP token is created or consumed.
    pub async fn open_history_session(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        page_size: usize,
    ) -> Result<RetainedResponse<RetainedHistoryPage>, RetainedServiceError> {
        let limits = self.history.limits;
        if !(1..=limits.page_size_max).contains(&page_size) {
            return Err(RetainedServiceError::InvalidHistoryPageSize {
                page_size,
                max: limits.page_size_max,
            });
        }
        let prepared = self.prepare_request(selector)?;
        // Reserve capacity before admission waiting; this caller-side RAII is
        // the sole owner of the pending reservation. Blocking worker output
        // never contains a reservation, so cancellation drops this future's
        // reservation and the unpublished worker result independently without
        // double-decrementing or leaking capacity.
        let mut reservation = self.history.reserve_initial()?;
        let store = Arc::clone(&self.history);
        let repo_root = self.repo_root.clone();
        let session_snapshot = prepared.snapshot_id.clone();
        let path = path.to_string();
        let raw = self
            .execute_prepared_raw(prepared, move |searcher| {
                if searcher.snapshot_id() != session_snapshot {
                    return Err(RetainedServiceError::GenerationSnapshotMismatch {
                        expected: session_snapshot,
                        actual: searcher.snapshot_id().to_string(),
                    });
                }
                let manifest = super::source_revision_manifest(searcher);
                let options = FileHistorySessionOptions {
                    max_commits_scanned: store.limits.max_commits_scanned,
                    max_output_bytes: store.limits.max_output_bytes,
                };
                let mut history =
                    open_file_history_session_for_snapshot(&repo_root, &manifest, &path, options)?;
                let recorded_commit = history.recorded_commit().to_string();
                let history_path = history.path().to_string();
                let page = history.next_page(page_size)?;
                if page.recorded_commit != recorded_commit || page.path != history_path {
                    return Err(RetainedServiceError::HistoryIdentityMismatch {
                        session_id: None,
                        expected_commit: recorded_commit,
                        expected_path: history_path,
                        actual_commit: page.recorded_commit,
                        actual_path: page.path,
                    });
                }
                if page.has_next {
                    // Use the existing injectable clock here as well; this call
                    // happens after the real Git page completed but before the
                    // result is handed back, so a cancelling caller leaves an
                    // unpublished result that is dropped without inserting any
                    // active session.
                    let created_ms = store.now();
                    Ok(OpenHistoryWorkerResult {
                        page,
                        next: Some(PendingOpenHistoryParts {
                            history,
                            recorded_commit,
                            path: history_path,
                            created_ms,
                        }),
                    })
                } else {
                    Ok(OpenHistoryWorkerResult { page, next: None })
                }
            })
            .await?;
        // No `.await` between the join result and publication/return: dropping
        // the future before this point drops the unpublished parts (and their
        // pool Arc) and the caller reservation, never publishing an unowned
        // active session.
        let RetainedResponse {
            value: outcome,
            body,
            generation,
            snapshot_id,
            ownership,
        } = raw;
        let (session_id, page) = if let Some(parts) = outcome.next {
            let id = self.history.next_session_id();
            let session = Arc::new(RetainedHistorySession {
                id,
                generation: ownership.generation.clone(),
                snapshot_id: ownership.snapshot_id.clone(),
                recorded_commit: parts.recorded_commit,
                path: parts.path,
                page_size,
                pool: Arc::clone(&ownership.pool),
                created_ms: parts.created_ms,
                delivery_pending: AtomicU64::new(0),
                terminal: AtomicBool::new(false),
                state: Mutex::new(RetainedHistorySessionState {
                    history: Some(parts.history),
                    last_used_ms: parts.created_ms,
                }),
            });
            self.history
                .insert_initial_session(&mut reservation, session);
            (Some(id), outcome.page)
        } else {
            (None, outcome.page)
        };
        Ok(RetainedResponse {
            value: RetainedHistoryPage { session_id, page },
            body,
            generation,
            snapshot_id,
            ownership,
        })
    }

    /// Continue one active service history session using its captured fixed
    /// generation pool. Continuation never takes a generation selector, never
    /// re-resolves the default, and never reads CURRENT. The session's real
    /// `FileHistorySession` sequence/budgets remain authoritative.
    pub async fn continue_history_session(
        &self,
        session_id: RetainedHistorySessionId,
    ) -> Result<RetainedResponse<RetainedHistoryPage>, RetainedServiceError> {
        let Some(session) = self.history.lookup_session(session_id)? else {
            return Err(RetainedServiceError::HistorySessionUnavailable { session_id });
        };
        // Reserve the single continuation/delivery slot lock-free before
        // admission or any real Git page consumption: async callers must never
        // block on the state mutex that a blocking worker may hold across a
        // real Git `next_page`. CAS 0 -> own token; a second concurrent
        // continuation (or cancel) gets typed Busy immediately rather than
        // consuming a later page while the first page is undelivered.
        let token = self.history.next_delivery_token();
        if !session.try_reserve_delivery(token) {
            return Err(RetainedServiceError::HistorySessionBusy { session_id });
        }
        let delivery = HistoryContinuationDelivery::new(
            Arc::clone(&self.history),
            Arc::clone(&session),
            token,
        );
        let prepared = PreparedRequest {
            service_owner: self.service_owner,
            generation: session.generation.clone(),
            snapshot_id: session.snapshot_id.clone(),
            pool: Arc::clone(&session.pool),
        };
        let store = Arc::clone(&self.history);
        let session_for_work = Arc::clone(&session);
        let raw = self
            .execute_prepared_raw(prepared, move |searcher| {
                let mut delivery = delivery;
                if searcher.snapshot_id() != session_for_work.snapshot_id {
                    return Err(RetainedServiceError::GenerationSnapshotMismatch {
                        expected: session_for_work.snapshot_id.clone(),
                        actual: searcher.snapshot_id().to_string(),
                    });
                }
                let mut state = session_for_work
                    .state
                    .lock()
                    .map_err(|_| RetainedServiceError::HistorySessionPoisoned)?;
                if session_for_work.is_terminal() {
                    drop(state);
                    return Err(RetainedServiceError::HistorySessionUnavailable { session_id });
                }
                if !session_for_work.owns_delivery(delivery.token) {
                    drop(state);
                    return Err(RetainedServiceError::HistorySessionBusy { session_id });
                }
                let now = store.now();
                if store.expired(session_for_work.created_ms, state.last_used_ms, now) {
                    state.history = None;
                    session_for_work.mark_terminal();
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    return Err(RetainedServiceError::HistorySessionExpired { session_id });
                }
                let Some(history) = state.history.as_mut() else {
                    session_for_work.mark_terminal();
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    return Err(RetainedServiceError::HistorySessionUnavailable { session_id });
                };
                if history.recorded_commit() != session_for_work.recorded_commit
                    || history.path() != session_for_work.path
                {
                    let actual_commit = history.recorded_commit().to_string();
                    let actual_path = history.path().to_string();
                    state.history = None;
                    session_for_work.mark_terminal();
                    state.last_used_ms = now;
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    return Err(RetainedServiceError::HistoryIdentityMismatch {
                        session_id: Some(session_id),
                        expected_commit: session_for_work.recorded_commit.clone(),
                        expected_path: session_for_work.path.clone(),
                        actual_commit,
                        actual_path,
                    });
                }
                let page_result = history.next_page(session_for_work.page_size);
                let page = match page_result {
                    Ok(page) => {
                        delivery.mark_page_consumed();
                        page
                    }
                    Err(error) => {
                        state.history = None;
                        session_for_work.mark_terminal();
                        state.last_used_ms = now;
                        drop(state);
                        store.remove_session(session_id, &session_for_work);
                        return Err(RetainedServiceError::History(error));
                    }
                };
                if page.recorded_commit != session_for_work.recorded_commit
                    || page.path != session_for_work.path
                {
                    let actual_commit = page.recorded_commit;
                    let actual_path = page.path;
                    state.history = None;
                    session_for_work.mark_terminal();
                    state.last_used_ms = now;
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    return Err(RetainedServiceError::HistoryIdentityMismatch {
                        session_id: Some(session_id),
                        expected_commit: session_for_work.recorded_commit.clone(),
                        expected_path: session_for_work.path.clone(),
                        actual_commit,
                        actual_path,
                    });
                }
                if page.has_next {
                    // Refresh idle time only after the page work completes, like
                    // the existing HTTP adapter.
                    state.last_used_ms = store.now();
                    drop(state);
                    // The page has been consumed from the real history
                    // session and `delivery` still owns the pending token.
                    // Only a still-live async caller may receive it; if this
                    // result is cancelled/dropped before handoff, the guard
                    // fails the session closed instead of silently omitting
                    // the consumed page.
                    Ok(ContinueHistoryWorkerResult {
                        page,
                        session_id: Some(session_id),
                        delivery: Some(delivery),
                    })
                } else {
                    state.last_used_ms = now;
                    state.history = None;
                    session_for_work.mark_terminal();
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    Ok(ContinueHistoryWorkerResult {
                        page,
                        session_id: None,
                        delivery: None,
                    })
                }
            })
            .await?;
        // No `.await` after this join result: either the caller receives the
        // page (and commits the delivery guard synchronously) or dropping the
        // future drops the raw response/guard and fails the session closed.
        let RetainedResponse {
            value: outcome,
            body,
            generation,
            snapshot_id,
            ownership,
        } = raw;
        let ContinueHistoryWorkerResult {
            page,
            session_id: next_session_id,
            delivery,
        } = outcome;
        debug_assert_eq!(next_session_id.is_some(), delivery.is_some());
        if let Some(delivery) = delivery {
            delivery.commit()?;
        }
        Ok(RetainedResponse {
            value: RetainedHistoryPage {
                session_id: next_session_id,
                page,
            },
            body,
            generation,
            snapshot_id,
            ownership,
        })
    }

    /// Explicit cancel/cleanup of one active service history session. Removes
    /// the session ownership Arc and drops the real `FileHistorySession`;
    /// returns `false` if already terminal/cancelled/expired/unknown.
    pub fn cancel_history_session(
        &self,
        session_id: RetainedHistorySessionId,
    ) -> Result<bool, RetainedServiceError> {
        let Some(session) = self.history.lookup_session(session_id)? else {
            return Ok(false);
        };
        // Cancel acquires the same lock-free exclusive reservation token as
        // continuation: CAS 0 -> own token, no check-then-lock window and no
        // blocking on the state mutex that a blocking worker may hold across
        // Git work. Concurrent cancel/continue gets typed Busy; the RAII guard
        // releases our token on every return path.
        let token = self.history.next_delivery_token();
        if !session.try_reserve_delivery(token) {
            return Err(RetainedServiceError::HistorySessionBusy { session_id });
        }
        let _reservation = SessionTokenGuard {
            session: Arc::clone(&session),
            token,
        };
        let mut state = match session.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(RetainedServiceError::HistorySessionBusy { session_id });
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(RetainedServiceError::HistorySessionPoisoned);
            }
        };
        if session.is_terminal() {
            return Ok(false);
        }
        state.history = None;
        state.last_used_ms = self.history.now();
        drop(state);
        session.mark_terminal();
        self.history.remove_session(session_id, &session);
        Ok(true)
    }
}
