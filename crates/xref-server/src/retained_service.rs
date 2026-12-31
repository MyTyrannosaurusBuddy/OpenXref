//! Service-internal opt-in fixed-generation request selection, real
//! single-file Git history session ownership (#188 / #34), ordered
//! dual-generation pair request/response ownership foundation (#238 / #34) and
//! fixed-generation directory-history pagination session ownership foundation
//! (#242 / #34).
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
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::Semaphore;

use xref_index::history::{
    open_directory_history_session_for_snapshot, open_file_history_session_for_snapshot,
    DirectoryHistoryError, DirectoryHistoryPage, DirectoryHistorySession,
    DirectoryHistorySessionOptions, FileHistoryPage, FileHistorySession, FileHistorySessionOptions,
    HistoryError,
};
use xref_index::pool_registry::{
    PoolRegistryError, PoolRegistryStatus, RetainedPoolRegistry, RetainedPoolRegistryOptions,
};
use xref_index::search::{AstPlannerBudget, PooledSearcher, Searcher, SearcherPool};
use xref_index::DefaultSwitchReport;

use super::directory_history_pages::{DirectoryHistoryPageLimits, DirectoryHistoryPagesOptions};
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
    #[error("retained history page token is unavailable")]
    HistoryPageTokenUnavailable,
    #[error("retained history page token does not match its session binding")]
    HistoryPageTokenMismatch,
    #[error("retained history page token was already consumed or superseded")]
    HistoryPageTokenConflict,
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
    #[error(transparent)]
    DirectoryHistory(Box<DirectoryHistoryError>),
    #[error(
        "directory history session {session_id:?} belongs to a different retained service instance"
    )]
    ForeignDirectoryHistorySession {
        session_id: RetainedDirectoryHistorySessionId,
    },
    #[error(
        "directory history session capacity reached (max_active_sessions={max_active_sessions})"
    )]
    DirectoryHistoryCapacityReached { max_active_sessions: usize },
    #[error("directory history page size {page_size} must be between 1 and {max}")]
    InvalidDirectoryHistoryPageSize { page_size: usize, max: usize },
    #[error(
        "directory history session {session_id:?} is unavailable, terminal, cancelled or expired"
    )]
    DirectoryHistorySessionUnavailable {
        session_id: RetainedDirectoryHistorySessionId,
    },
    #[error(
        "directory history session {session_id:?} has an in-flight continuation delivery; retry after it is consumed or cancelled"
    )]
    DirectoryHistorySessionBusy {
        session_id: RetainedDirectoryHistorySessionId,
    },
    #[error("directory history session {session_id:?} expired")]
    DirectoryHistorySessionExpired {
        session_id: RetainedDirectoryHistorySessionId,
    },
    #[error("directory history session state lock is poisoned")]
    DirectoryHistorySessionPoisoned,
    #[error("directory history page token is unavailable")]
    DirectoryHistoryPageTokenUnavailable,
    #[error("directory history page token does not match its session binding")]
    DirectoryHistoryPageTokenMismatch,
    #[error("directory history page token was already consumed or superseded")]
    DirectoryHistoryPageTokenConflict,
    #[error(transparent)]
    DirectoryHistoryIdentityMismatch(Box<RetainedDirectoryHistoryIdentityMismatch>),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "directory history session identity mismatch for {session_id:?}: expected commit '{expected_commit}' path '{expected_path}', got commit '{actual_commit}' path '{actual_path}'"
)]
pub struct RetainedDirectoryHistoryIdentityMismatch {
    pub session_id: Option<RetainedDirectoryHistorySessionId>,
    pub expected_commit: String,
    pub expected_path: String,
    pub actual_commit: String,
    pub actual_path: String,
}

impl From<DirectoryHistoryError> for RetainedServiceError {
    fn from(error: DirectoryHistoryError) -> Self {
        Self::DirectoryHistory(Box::new(error))
    }
}

impl From<RetainedDirectoryHistoryIdentityMismatch> for RetainedServiceError {
    fn from(error: RetainedDirectoryHistoryIdentityMismatch) -> Self {
        Self::DirectoryHistoryIdentityMismatch(Box::new(error))
    }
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

/// Ordered dual-generation ownership handle captured before admission (#238 /
/// #34). `old` and `new` are both explicit pinned resident generations; the
/// handle keeps both `Arc<SearcherPool>` owners (and their required #57 reader
/// leases) plus immutable manifest provenance alive through admission, worker
/// execution, serialization and response lifetime. For B/B both fields share
/// the same backing pool/lease; endpoint direction is never swapped.
#[derive(Clone)]
pub struct PreparedPairRequest {
    service_owner: u64,
    old: PreparedRequest,
    new: PreparedRequest,
    old_manifest: Value,
    new_manifest: Value,
}

impl std::fmt::Debug for PreparedPairRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedPairRequest")
            .field("old_generation", &self.old.generation)
            .field("new_generation", &self.new.generation)
            .field("old_snapshot_id", &self.old.snapshot_id)
            .field("new_snapshot_id", &self.new.snapshot_id)
            .field("same_backing_pool", &self.same_backing_pool())
            .finish()
    }
}

impl PreparedPairRequest {
    pub fn old_generation(&self) -> &str {
        &self.old.generation
    }

    pub fn new_generation(&self) -> &str {
        &self.new.generation
    }

    pub fn old_snapshot_id(&self) -> &str {
        &self.old.snapshot_id
    }

    pub fn new_snapshot_id(&self) -> &str {
        &self.new.snapshot_id
    }

    /// Immutable source provenance captured from the loaded old pool at pair
    /// preparation time (never re-read from CURRENT or the filesystem).
    pub fn old_manifest(&self) -> &Value {
        &self.old_manifest
    }

    /// Immutable source provenance captured from the loaded new pool at pair
    /// preparation time (never re-read from CURRENT or the filesystem).
    pub fn new_manifest(&self) -> &Value {
        &self.new_manifest
    }

    /// True when old and new pins resolve to the same resident backing pool
    /// (legal B/B), sharing one required reader lease.
    pub fn same_backing_pool(&self) -> bool {
        self.old.same_backing_pool(&self.new)
    }

    pub fn old_available_connections(&self) -> usize {
        self.old.available_connections()
    }

    pub fn new_available_connections(&self) -> usize {
        self.new.available_connections()
    }

    pub fn old_has_reader_lease(&self) -> bool {
        self.old.has_reader_lease()
    }

    pub fn new_has_reader_lease(&self) -> bool {
        self.new.has_reader_lease()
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
    /// Pending HTTP history page delivery/sequence ownership held until the
    /// response body completes; dropping the response first fails closed.
    pub(crate) http_body_guard: Option<RetainedHttpBodyGuard>,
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

    /// Normal HTTP body completion: commit pending history delivery/sequence
    /// ownership while the response still owns its generation. Must only be
    /// called after the complete body has been handed to the HTTP layer;
    /// dropping the response without this call fails the pending session
    /// closed.
    pub(crate) fn commit_http_body(&mut self) {
        if let Some(guard) = self.http_body_guard.take() {
            guard.commit();
        }
    }
}

/// Successful dual-generation service operation response. `ownership` keeps
/// both captured endpoint pool owners (and their required reader leases) and
/// immutable manifests alive until this response is dropped, covering queueing,
/// execution, JSON serialization and response handoff.
pub struct RetainedPairResponse<T> {
    pub value: T,
    /// Compact JSON bytes serialized while both endpoint owners were held, for
    /// JSON service operations; pairs may leave this `None` internally.
    pub body: Option<Vec<u8>>,
    pub old_generation: String,
    pub new_generation: String,
    pub old_snapshot_id: String,
    pub new_snapshot_id: String,
    ownership: PreparedPairRequest,
}

impl<T: std::fmt::Debug> std::fmt::Debug for RetainedPairResponse<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedPairResponse")
            .field("value", &self.value)
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .field("old_generation", &self.old_generation)
            .field("new_generation", &self.new_generation)
            .field("old_snapshot_id", &self.old_snapshot_id)
            .field("new_snapshot_id", &self.new_snapshot_id)
            .finish()
    }
}

impl<T> RetainedPairResponse<T> {
    pub fn old_generation(&self) -> &str {
        &self.old_generation
    }

    pub fn new_generation(&self) -> &str {
        &self.new_generation
    }

    pub fn old_snapshot_id(&self) -> &str {
        &self.old_snapshot_id
    }

    pub fn new_snapshot_id(&self) -> &str {
        &self.new_snapshot_id
    }

    pub fn old_manifest(&self) -> &Value {
        self.ownership.old_manifest()
    }

    pub fn new_manifest(&self) -> &Value {
        self.ownership.new_manifest()
    }

    pub fn same_backing_pool(&self) -> bool {
        self.ownership.same_backing_pool()
    }

    pub fn old_available_connections(&self) -> usize {
        self.ownership.old_available_connections()
    }

    pub fn new_available_connections(&self) -> usize {
        self.ownership.new_available_connections()
    }

    pub fn old_has_reader_lease(&self) -> bool {
        self.ownership.old_has_reader_lease()
    }

    pub fn new_has_reader_lease(&self) -> bool {
        self.ownership.new_has_reader_lease()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RetainedDirectoryHistorySessionId {
    service_owner: u64,
    serial: u64,
}

impl RetainedDirectoryHistorySessionId {
    /// Local per-service serial (handles from different service instances are
    /// never interchangeable even when their local serials coincide). This is
    /// a distinct type from `RetainedHistorySessionId`, so file and directory
    /// session handles cannot be mixed at compile time.
    pub fn get(self) -> u64 {
        self.serial
    }
}

/// One real `DirectoryHistoryPage` returned by the existing #95 library
/// session. `session_id` is `Some` only while the service-side directory
/// session remains active for another page; it is an internal handle, not an
/// HTTP `dhp1` token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedDirectoryHistoryPage {
    pub session_id: Option<RetainedDirectoryHistorySessionId>,
    pub page: DirectoryHistoryPage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedDirectoryHistorySessionStats {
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
    /// Next HTTP continuation sequence number expected by this session's
    /// opaque `fhp1` token protocol (initial response token has seq 1).
    http_next_seq: AtomicU64,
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

    fn advance_http_seq(&self, expected: u64, next: u64) -> bool {
        self.http_next_seq
            .compare_exchange(expected, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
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

/// HTTP body-lifetime ownership for non-terminal first/continuation history
/// pages. Pending initial pages reserve the session delivery slot until the
/// complete body is delivered; continuation pages hold the #188 delivery
/// guard plus expected/next HTTP sequence and only commit both after normal
/// body completion. Dropping the response before completion (including body
/// never polled, client RST, body error or cancellation) fails the owned
/// session closed without touching any other session/token.
pub(crate) struct FileHttpBodyGuard {
    store: Arc<RetainedHistorySessionStore>,
    session: Arc<RetainedHistorySession>,
    delivery: Option<HistoryContinuationDelivery>,
    advance_seq: Option<(u64, u64)>,
    armed: bool,
}

impl FileHttpBodyGuard {
    fn new(
        store: Arc<RetainedHistorySessionStore>,
        session: Arc<RetainedHistorySession>,
        delivery: HistoryContinuationDelivery,
        advance_seq: Option<(u64, u64)>,
    ) -> Self {
        Self {
            store,
            session,
            delivery: Some(delivery),
            advance_seq,
            armed: true,
        }
    }

    fn fail_closed_session(&self) {
        self.session.mark_terminal();
        if let Ok(mut state) = self.session.state.try_lock() {
            state.history = None;
        }
        self.store.remove_session(self.session.id, &self.session);
    }

    fn commit(mut self) {
        if !self.armed {
            return;
        }
        let mut advanced = true;
        if let Some((expected, next)) = self.advance_seq.take() {
            advanced = self.session.advance_http_seq(expected, next);
        }
        if advanced {
            if let Some(delivery) = self.delivery.take() {
                if delivery.commit().is_err() {
                    self.fail_closed_session();
                }
            }
        } else {
            // Sequence CAS failed while we still own the delivery slot: fail
            // closed only this owned session, never another session.
            if let Some(delivery) = self.delivery.take() {
                drop(delivery);
            }
            if !self.session.is_terminal() {
                self.fail_closed_session();
            }
        }
        self.armed = false;
    }
}

impl Drop for FileHttpBodyGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(delivery) = self.delivery.take() {
            drop(delivery);
        }
        if !self.session.is_terminal() {
            self.fail_closed_session();
        }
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

struct RetainedDirectoryHistoryStoreInner {
    sessions: HashMap<RetainedDirectoryHistorySessionId, Arc<RetainedDirectoryHistorySession>>,
    pending_initial: usize,
}

struct RetainedDirectoryHistorySessionStore {
    service_owner: u64,
    limits: DirectoryHistoryPageLimits,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    inner: Mutex<RetainedDirectoryHistoryStoreInner>,
    next_id: AtomicU64,
    next_delivery_id: AtomicU64,
}

struct DirectoryHistoryInitialReservation {
    store: Arc<RetainedDirectoryHistorySessionStore>,
    active: bool,
}

impl Drop for DirectoryHistoryInitialReservation {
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

struct RetainedDirectoryHistorySession {
    id: RetainedDirectoryHistorySessionId,
    generation: String,
    snapshot_id: String,
    recorded_commit: String,
    path: String,
    page_size: usize,
    /// Owns the fixed generation pool/required reader lease for the session
    /// lifetime; no SQLite connection checkout is held between pages.
    pool: Arc<SearcherPool>,
    created_ms: u64,
    /// Unique non-zero token owned by the single in-flight/delivery-pending
    /// continuation attempt for this session (0 = none). Lock-free so async
    /// callers never block on the state mutex that a blocking worker may hold
    /// across a real Git `next_page`; reserve is CAS 0->token, release is CAS
    /// token->0 by the owning guard/drop only.
    delivery_pending: AtomicU64,
    /// Lock-free terminal flag so guard drop/expiry/cancel fail-closed cleanup
    /// never blocks an async runtime thread on the state mutex.
    terminal: AtomicBool,
    /// Next HTTP continuation sequence number expected by this session's
    /// opaque `dhp1` token protocol (initial response token has seq 1).
    http_next_seq: AtomicU64,
    state: Mutex<RetainedDirectoryHistorySessionState>,
}

impl RetainedDirectoryHistorySession {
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

    fn advance_http_seq(&self, expected: u64, next: u64) -> bool {
        self.http_next_seq
            .compare_exchange(expected, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Best-effort non-blocking drop of the real #95 session. If the state
    /// mutex is poisoned (a worker panicked while holding it), recover the
    /// inner guard without waiting so unwinding/cleanup can still release the
    /// captured history; if another live holder exists, skip without blocking
    /// (the terminal flag + table removal still fail the session closed).
    fn clear_history_nonblocking(&self) {
        match self.state.try_lock() {
            Ok(mut state) => state.history = None,
            Err(std::sync::TryLockError::WouldBlock) => {}
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let mut state = poisoned.into_inner();
                state.history = None;
            }
        }
    }

    /// Fail an unusable/partially consumed session closed while the caller
    /// still holds the exclusive delivery token: mark terminal, clear the real
    /// history without blocking, and remove only this exact session entry.
    fn fail_closed(self: &Arc<Self>, store: &RetainedDirectoryHistorySessionStore) {
        self.mark_terminal();
        self.clear_history_nonblocking();
        store.remove_session(self.id, self);
    }
}

struct RetainedDirectoryHistorySessionState {
    history: Option<DirectoryHistorySession>,
    last_used_ms: u64,
}

struct PendingOpenDirectoryHistoryParts {
    history: DirectoryHistorySession,
    recorded_commit: String,
    path: String,
    created_ms: u64,
}

struct OpenDirectoryHistoryWorkerResult {
    page: DirectoryHistoryPage,
    next: Option<PendingOpenDirectoryHistoryParts>,
}

/// Result of the shared first-page open worker/reservation phase before a
/// session is published. Keeping the pending reservation and captured response
/// ownership together lets the direct service API and HTTP adapter construct a
/// session and arm the HTTP delivery guard before any publish step.
struct OpenedDirectoryHistory {
    reservation: DirectoryHistoryInitialReservation,
    outcome: OpenDirectoryHistoryWorkerResult,
    body: Option<Vec<u8>>,
    generation: String,
    snapshot_id: String,
    ownership: PreparedRequest,
}

struct DirectoryHistoryContinuationDelivery {
    store: Arc<RetainedDirectoryHistorySessionStore>,
    session: Arc<RetainedDirectoryHistorySession>,
    token: u64,
    page_consumed: bool,
    armed: bool,
}

impl DirectoryHistoryContinuationDelivery {
    fn new(
        store: Arc<RetainedDirectoryHistorySessionStore>,
        session: Arc<RetainedDirectoryHistorySession>,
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
            return Err(RetainedServiceError::DirectoryHistorySessionUnavailable {
                session_id: self.session.id,
            });
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for DirectoryHistoryContinuationDelivery {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Before a page is consumed (caller cancelled while waiting for
        // admission, or worker never delivered), release only the reservation
        // so the untouched session can be retried safely -- unless this drop
        // runs during panic unwinding or the session state lock is poisoned:
        // in those cases we must not assume the page/state is still safely
        // retryable, so fail closed while still holding the non-zero token
        // (mark terminal/clear history, remove only this exact session entry,
        // then clear our token). After a page was consumed always fail closed.
        // Any handed-out response Arcs keep their pool/lease until dropped.
        let must_fail_closed =
            self.page_consumed || std::thread::panicking() || self.session.state.is_poisoned();
        if !must_fail_closed {
            self.session.release_delivery(self.token);
            return;
        }
        if !self.session.owns_delivery(self.token) {
            return;
        }
        self.session.fail_closed(&self.store);
        self.session.release_delivery(self.token);
    }
}

/// HTTP body-lifetime ownership for non-terminal first/continuation
/// directory-history pages (#244). Holds the exclusive #242 delivery guard
/// (page already consumed) plus expected/next HTTP sequence metadata; only
/// normal body completion (poll to None) advances the sequence and commits the
/// delivery reservation. Dropping the response before completion (never
/// polled, client RST, body error/cancel) fails this owned session closed
/// without blocking on the Git/state lock or touching any other session.
pub(crate) struct DirectoryHttpBodyGuard {
    store: Arc<RetainedDirectoryHistorySessionStore>,
    session: Arc<RetainedDirectoryHistorySession>,
    delivery: Option<DirectoryHistoryContinuationDelivery>,
    advance_seq: Option<(u64, u64)>,
    armed: bool,
}

impl DirectoryHttpBodyGuard {
    fn new(
        store: Arc<RetainedDirectoryHistorySessionStore>,
        session: Arc<RetainedDirectoryHistorySession>,
        delivery: DirectoryHistoryContinuationDelivery,
        advance_seq: Option<(u64, u64)>,
    ) -> Self {
        Self {
            store,
            session,
            delivery: Some(delivery),
            advance_seq,
            armed: true,
        }
    }

    fn fail_closed_session(&self) {
        self.session.fail_closed(&self.store);
    }

    fn commit(mut self) {
        if !self.armed {
            return;
        }
        let mut advanced = true;
        if let Some((expected, next)) = self.advance_seq.take() {
            advanced = self.session.advance_http_seq(expected, next);
        }
        if advanced {
            if let Some(delivery) = self.delivery.take() {
                if delivery.commit().is_err() {
                    self.fail_closed_session();
                }
            }
        } else {
            if let Some(delivery) = self.delivery.take() {
                drop(delivery);
            }
            if !self.session.is_terminal() {
                self.fail_closed_session();
            }
        }
        self.armed = false;
    }
}

impl Drop for DirectoryHttpBodyGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(delivery) = self.delivery.take() {
            drop(delivery);
        }
        if !self.session.is_terminal() {
            self.fail_closed_session();
        }
    }
}

pub(crate) enum RetainedHttpBodyGuard {
    File(FileHttpBodyGuard),
    Directory(DirectoryHttpBodyGuard),
}

impl RetainedHttpBodyGuard {
    pub(crate) fn commit(self) {
        match self {
            Self::File(guard) => guard.commit(),
            Self::Directory(guard) => guard.commit(),
        }
    }
}

struct ContinueDirectoryHistoryWorkerResult {
    page: DirectoryHistoryPage,
    session_id: Option<RetainedDirectoryHistorySessionId>,
    delivery: Option<DirectoryHistoryContinuationDelivery>,
}

struct DirectorySessionTokenGuard {
    session: Arc<RetainedDirectoryHistorySession>,
    token: u64,
}

impl Drop for DirectorySessionTokenGuard {
    fn drop(&mut self) {
        self.session.release_delivery(self.token);
    }
}

impl RetainedDirectoryHistorySessionStore {
    fn new(
        service_owner: u64,
        limits: DirectoryHistoryPageLimits,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            service_owner,
            limits,
            clock,
            inner: Mutex::new(RetainedDirectoryHistoryStoreInner {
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

    fn purge_expired_locked(&self, inner: &mut RetainedDirectoryHistoryStoreInner, now: u64) {
        let ids: Vec<RetainedDirectoryHistorySessionId> = inner.sessions.keys().copied().collect();
        for id in ids {
            let Some(session) = inner.sessions.get(&id).cloned() else {
                continue;
            };
            // Never block on an in-flight per-session Git operation or remove
            // a session behind a guard: expiry is decided after acquiring the
            // state lock and never while a delivery token is pending.
            if session.has_pending_delivery() {
                continue;
            }
            let remove = if session.is_terminal() {
                true
            } else {
                match session.state.try_lock() {
                    Ok(state) => {
                        if session.has_pending_delivery() {
                            false
                        } else {
                            self.expired(session.created_ms, state.last_used_ms, now)
                        }
                    }
                    Err(std::sync::TryLockError::WouldBlock) => false,
                    Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                        // A poisoned state lock has no usable owner and can no
                        // longer expire via last_used_ms. Remove it boundedly
                        // once no delivery token is pending; a pending guard
                        // is responsible for its own fail-closed cleanup.
                        let mut state = poisoned.into_inner();
                        if session.has_pending_delivery() {
                            false
                        } else {
                            session.mark_terminal();
                            state.history = None;
                            true
                        }
                    }
                }
            };
            if remove {
                inner.sessions.remove(&id);
            }
        }
    }

    fn reserve_initial(
        self: &Arc<Self>,
    ) -> Result<DirectoryHistoryInitialReservation, RetainedServiceError> {
        let now = self.now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.purge_expired_locked(&mut inner, now);
        if inner.sessions.len() + inner.pending_initial >= self.limits.max_active_sessions {
            return Err(RetainedServiceError::DirectoryHistoryCapacityReached {
                max_active_sessions: self.limits.max_active_sessions,
            });
        }
        inner.pending_initial += 1;
        Ok(DirectoryHistoryInitialReservation {
            store: Arc::clone(self),
            active: true,
        })
    }

    fn insert_initial_session(
        &self,
        reservation: &mut DirectoryHistoryInitialReservation,
        session: Arc<RetainedDirectoryHistorySession>,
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
        session_id: RetainedDirectoryHistorySessionId,
    ) -> Result<Option<Arc<RetainedDirectoryHistorySession>>, RetainedServiceError> {
        if session_id.service_owner != self.service_owner {
            return Err(RetainedServiceError::ForeignDirectoryHistorySession { session_id });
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
        session_id: RetainedDirectoryHistorySessionId,
        session: &Arc<RetainedDirectoryHistorySession>,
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

    fn next_session_id(&self) -> RetainedDirectoryHistorySessionId {
        RetainedDirectoryHistorySessionId {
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

    fn stats(&self) -> RetainedDirectoryHistorySessionStats {
        let now = self.now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.purge_expired_locked(&mut inner, now);
        RetainedDirectoryHistorySessionStats {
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

/// Owns one admitted pair execution's single new-pool SQLite checkout, both
/// worker-side endpoint ownership handles and admission permit. Cleanup order
/// is deliberate: return the SQLite connection to the new pool first, then drop
/// both worker endpoint owners, then release the admission permit last. Thus
/// normal success/error/panic, worker cancellation, no-idle and snapshot
/// mismatch paths cannot release the old owner before actual worker exit, and
/// admission idle cannot be observed before the checkout and owner cleanup.
struct PairWorkerLease {
    searcher: Option<PooledSearcher>,
    pair: Option<PreparedPairRequest>,
    permit: Option<PermitGuard>,
}

impl PairWorkerLease {
    fn new(searcher: PooledSearcher, pair: PreparedPairRequest, permit: PermitGuard) -> Self {
        Self {
            searcher: Some(searcher),
            pair: Some(pair),
            permit: Some(permit),
        }
    }

    fn searcher(&self) -> &Searcher {
        self.searcher
            .as_ref()
            .expect("admitted pair lease owns a pooled searcher")
    }

    fn pair(&self) -> &PreparedPairRequest {
        self.pair
            .as_ref()
            .expect("admitted pair lease owns both endpoint handles")
    }
}

impl Drop for PairWorkerLease {
    fn drop(&mut self) {
        // 1) Return the new pool's SQLite store before releasing admission.
        drop(self.searcher.take());
        // 2) Drop the worker's old/new endpoint ownership after execution.
        drop(self.pair.take());
        // 3) Release the admission permit (and settle in_flight) last.
        drop(self.permit.take());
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
    directory_history: Arc<RetainedDirectoryHistorySessionStore>,
    http_token_secret: [u8; 32],
    http_instance_nonce: [u8; 8],
    directory_http_token_secret: [u8; 32],
    directory_http_instance_nonce: [u8; 8],
}

impl RetainedService {
    pub fn new(
        index_dir: impl Into<PathBuf>,
        repo_root: impl Into<PathBuf>,
        options: RetainedServiceOptions,
    ) -> Result<Arc<Self>, RetainedServiceError> {
        Self::new_with_directory_history_options(
            index_dir,
            repo_root,
            options,
            DirectoryHistoryPagesOptions::default(),
        )
    }

    /// Explicit construction with separate service-internal directory-history
    /// pagination session capacity/TTL/page-size/budget options (including the
    /// injectable clock from `DirectoryHistoryPagesOptions`). Keeping this as a
    /// separate constructor preserves every existing `RetainedServiceOptions`
    /// struct literal and the file-history defaults/limits unchanged.
    pub fn new_with_directory_history_options(
        index_dir: impl Into<PathBuf>,
        repo_root: impl Into<PathBuf>,
        options: RetainedServiceOptions,
        directory_history_options: DirectoryHistoryPagesOptions,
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
        let (directory_history_limits, directory_history_clock) =
            directory_history_options.effective();
        let directory_history = Arc::new(RetainedDirectoryHistorySessionStore::new(
            service_owner,
            directory_history_limits,
            directory_history_clock,
        ));
        let mut http_token_secret = [0u8; 32];
        getrandom::fill(&mut http_token_secret)
            .expect("OS randomness is required for retained history page tokens");
        let mut http_instance_nonce = [0u8; 8];
        getrandom::fill(&mut http_instance_nonce)
            .expect("OS randomness is required for retained history page tokens");
        if http_instance_nonce.iter().all(|byte| *byte == 0) {
            http_instance_nonce[0] = 1;
        }
        let mut directory_http_token_secret = [0u8; 32];
        getrandom::fill(&mut directory_http_token_secret)
            .expect("OS randomness is required for retained directory history page tokens");
        let mut directory_http_instance_nonce = [0u8; 8];
        getrandom::fill(&mut directory_http_instance_nonce)
            .expect("OS randomness is required for retained directory history page tokens");
        if directory_http_instance_nonce.iter().all(|byte| *byte == 0) {
            directory_http_instance_nonce[0] = 1;
        }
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
            directory_history,
            http_token_secret,
            http_instance_nonce,
            directory_http_token_secret,
            directory_http_instance_nonce,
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

    pub fn directory_history_stats(&self) -> RetainedDirectoryHistorySessionStats {
        self.directory_history.stats()
    }

    pub(crate) fn history_limits(&self) -> FileHistoryPageLimits {
        self.history.limits
    }

    pub(crate) fn directory_history_limits(&self) -> DirectoryHistoryPageLimits {
        self.directory_history.limits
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

    /// Capture an ordered pair of explicit pinned resident generations before
    /// admission (#238 / #34). Neither endpoint accepts a default selector,
    /// cold-loads, reads CURRENT or falls back. Capture is sequential: the old
    /// pool Arc is acquired first under the registry lock and held across the
    /// second pin capture, so a concurrent `release_resident(old)` is refused
    /// while new is resolved; there is no global atomic pair snapshot (both
    /// generations are immutable and identified by exact pins). If either end
    /// fails, any already-captured Arc is dropped on return (no half leak).
    /// Immutable old/new manifests are captured from the loaded pools' snapshot
    /// metadata without any SQLite checkout. B/B is legal and reuses the same
    /// backing pool/lease; old/new direction is preserved verbatim.
    pub fn prepare_pair_request(
        &self,
        old_generation: &str,
        new_generation: &str,
    ) -> Result<PreparedPairRequest, RetainedServiceError> {
        let old = self.prepare_request(RequestGenerationSelector::Pinned(
            old_generation.to_string(),
        ))?;
        let new = self.prepare_request(RequestGenerationSelector::Pinned(
            new_generation.to_string(),
        ))?;
        let old_manifest = super::snapshot_manifest_from_pool(&old.pool);
        let new_manifest = super::snapshot_manifest_from_pool(&new.pool);
        Ok(PreparedPairRequest {
            service_owner: self.service_owner,
            old,
            new,
            old_manifest,
            new_manifest,
        })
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
            http_body_guard: None,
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
            http_body_guard: None,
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

    async fn execute_prepared_pair_raw<T, F>(
        &self,
        prepared: PreparedPairRequest,
        f: F,
    ) -> Result<RetainedPairResponse<T>, RetainedServiceError>
    where
        T: Send + 'static,
        F: FnOnce(&Searcher, &PreparedPairRequest) -> Result<T, RetainedServiceError>
            + Send
            + 'static,
    {
        // Validate ownership before admission: a pair handle from another
        // RetainedService must never queue, acquire a permit, run the closure,
        // touch pools or alter this instance's admission/registry ledger.
        if prepared.service_owner != self.service_owner {
            return Err(RetainedServiceError::ForeignPreparedRequest);
        }
        let permit = self.acquire_admission().await?;
        let old_generation = prepared.old.generation.clone();
        let new_generation = prepared.new.generation.clone();
        let old_snapshot_id = prepared.old.snapshot_id.clone();
        let new_snapshot_id = prepared.new.snapshot_id.clone();
        // The worker gets its own clone so an aborted caller future dropping
        // its PreparedPairRequest cannot release the old or new owner while
        // the blocking closure is still running. The worker copy is dropped
        // only during worker cleanup after the closure finishes/panics.
        let worker_pair = prepared.clone();
        let worker_new_generation = new_generation.clone();
        let worker_new_snapshot = new_snapshot_id.clone();
        let active = Arc::clone(&self.active_jobs);
        let metrics = Arc::clone(&self.admission);
        let join_metrics = Arc::clone(&self.admission);
        let join = tokio::task::spawn_blocking(move || {
            let permit = permit;
            // Only the new endpoint is checked out for execution. Held old
            // ownership is the captured pool Arc + immutable manifest; B/B
            // therefore takes exactly one checkout on its shared pool.
            let searcher = match worker_pair.new.pool.acquire() {
                Some(searcher) => searcher,
                None => {
                    metrics
                        .executions_never_started
                        .fetch_add(1, Ordering::Relaxed);
                    drop(worker_pair);
                    drop(permit);
                    return Err(RetainedServiceError::NoIdleConnection {
                        generation: worker_new_generation,
                    });
                }
            };
            let actual_snapshot = searcher.snapshot_id().to_string();
            if actual_snapshot != worker_new_snapshot {
                metrics
                    .executions_never_started
                    .fetch_add(1, Ordering::Relaxed);
                drop(searcher);
                drop(worker_pair);
                drop(permit);
                return Err(RetainedServiceError::GenerationSnapshotMismatch {
                    expected: worker_new_snapshot,
                    actual: actual_snapshot,
                });
            }
            let lease = PairWorkerLease::new(searcher, worker_pair, permit);
            let execution = ExecutionGuard::start(active, Arc::clone(&metrics));
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                f(lease.searcher(), lease.pair())
            }));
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
        Ok(RetainedPairResponse {
            value,
            body: None,
            old_generation,
            new_generation,
            old_snapshot_id,
            new_snapshot_id,
            ownership: prepared,
        })
    }

    /// Execute a closure against a previously captured ordered old/new pair
    /// through the same bounded admission and RAII cleanup as
    /// `execute_prepared`. The closure receives the single new generation
    /// `Searcher` checkout plus the borrowed pair ownership (captured old/new
    /// identities and immutable manifests). Both captured endpoint owners stay
    /// alive across queueing, blocking execution, panic/error cleanup and JSON
    /// serialization, and the returned `RetainedPairResponse` keeps both alive
    /// until dropped. A foreign handle is rejected before admission.
    pub async fn execute_prepared_pair<T, F>(
        &self,
        prepared: PreparedPairRequest,
        f: F,
    ) -> Result<RetainedPairResponse<T>, RetainedServiceError>
    where
        T: Serialize + Send + 'static,
        F: FnOnce(&Searcher, &PreparedPairRequest) -> Result<T, RetainedServiceError>
            + Send
            + 'static,
    {
        let raw = self.execute_prepared_pair_raw(prepared, f).await?;
        // Keep `raw` (including its PreparedPairRequest ownership) alive while
        // serializing the response.
        let body = serde_json::to_vec(&raw.value).map_err(|error| {
            RetainedServiceError::Serialization {
                message: error.to_string(),
            }
        })?;
        Ok(RetainedPairResponse {
            value: raw.value,
            body: Some(body),
            old_generation: raw.old_generation,
            new_generation: raw.new_generation,
            old_snapshot_id: raw.old_snapshot_id,
            new_snapshot_id: raw.new_snapshot_id,
            ownership: raw.ownership,
        })
    }

    /// Existing service-side refs query (legacy v1 cursor/offset and explicit
    /// #143 exact_path v2) on a fixed generation. Selection is captured before
    /// admission; stateless cursors never re-select a generation.
    pub(crate) async fn refs_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Refs,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_refs_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side fixed-snapshot stats query on one captured
    /// resident generation. Selection is captured before admission; the shared
    /// `V1Stats`/`v1_stats_in` handler owns snapshot echo, counts, coverage,
    /// languages and error precedence verbatim, with no search deadline,
    /// context budget, cache, second SQL or cross-generation aggregation.
    pub(crate) async fn stats_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Stats,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_stats_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side fixed-snapshot workspace provenance query on one
    /// captured resident generation. Selection is captured before admission;
    /// the shared `V1Workspace`/`v1_workspace_in` handler owns repository,
    /// selection, source_revision normalization and error precedence verbatim,
    /// with no search deadline, context budget, live Git/CURRENT/worktree read,
    /// second normalizer, history session or write.
    pub(crate) async fn workspace_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Workspace,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_workspace_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side file-blame query on a fixed generation using the
    /// service's configured read-only repository root and the selected
    /// immutable generation manifest's recorded source revision. Selection is
    /// captured before admission; no CURRENT read or fallback.
    pub(crate) async fn blame_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FileBlame,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        let repo_root = self.repo_root.clone();
        self.execute_prepared(prepared, move |searcher| {
            super::v1_file_blame_in(searcher, p, Some(repo_root))
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side full-text search query on a fixed generation.
    /// `search_deadline` measures cooperative worker execution from start (not
    /// admission queue wait or total HTTP latency); selection is captured
    /// before admission and `cancel=None` preserves the default HTTP/1
    /// transport semantics (no handler-future-drop fake cancellation).
    pub(crate) async fn search_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Search,
        search_deadline: Duration,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_search_in_with_deadline_and_cancel(searcher, p, search_deadline, None)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side fixed-snapshot text/path AST keyset search on a
    /// fixed generation. Selection is captured before admission; the shared
    /// `v1_search_ast_in` handler preserves query/limit/cursor/plan/error and
    /// cursor-binding semantics, while `search_deadline` and the planner budget
    /// are constructor configuration only (never request-overridable).
    pub(crate) async fn search_ast_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1SearchAst,
        search_deadline: Duration,
        ast_planner_budget: AstPlannerBudget,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_search_ast_in(searcher, p, ast_planner_budget, search_deadline)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side fixed-snapshot context batch on one captured
    /// resident generation. Body/content-type parsing and request validation
    /// happen before this call and never occupy a worker permit. Selection is
    /// captured before admission; `context_deadline = None` starts the fixed
    /// 5000 ms batch deadline at actual worker execution (not queue wait),
    /// while `Some(instant)` is an explicit embedding/test deadline injection
    /// (never request-controlled). Reuses the shared context handler and its
    /// item/budget/error semantics verbatim.
    pub(crate) async fn context_batch_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1ContextRequest,
        context_deadline: Option<Instant>,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            let deadline = context_deadline.unwrap_or_else(|| {
                Instant::now() + Duration::from_millis(super::CONTEXT_BATCH_DEADLINE_MS)
            });
            super::v1_context_in_with_deadline(searcher, p, deadline)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side symbol navigation query on a fixed generation.
    /// Selection is captured before admission; the existing SQLite candidate
    /// query, symbol identity/representative location, name/role/limit/offset
    /// validation and UTF-16/byte coordinates are reused verbatim.
    pub(crate) async fn symbols_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Symbols,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_symbols_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side indexed-file path discovery query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// escaped SQLite LIKE path substring query, path/lang/size/mtime rows,
    /// ordering and limit/offset/error semantics are reused verbatim.
    pub(crate) async fn files_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Files,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_files_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side directory tree query on a fixed generation.
    /// Selection is captured before admission; the existing immutable
    /// directory-index query/paging, legacy depth handling, `tree1:` cursor
    /// codec/validation, entry metadata/order and error precedence are reused
    /// verbatim.
    pub(crate) async fn tree_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Tree,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_tree_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side include/import resolution query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1Include extraction/validation, indexed include occurrence check,
    /// resolver candidate rules/sort/dedup/64 truncation, source file lookup
    /// and response/error precedence are reused verbatim.
    pub(crate) async fn include_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Include,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_include_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side single-file symbol outline query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1FileSymbols extraction/validation, Store::outline_symbols_in_file
    /// filtering/order/limit+1, fixed-generation pack read and Utf16LineIndex
    /// coordinates are reused verbatim.
    pub(crate) async fn file_symbols_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FileSymbols,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_file_symbols_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side xref evidence spans query on a fixed generation.
    /// Selection is captured before admission; the existing V1XrefSpans
    /// extraction/validation, origin visibility policy, Store::spans_in_file /
    /// includes_in_file evidence/segment/include limits and response byte
    /// budget, fixed-generation pack read and Utf16LineIndex coordinates are
    /// reused verbatim.
    pub(crate) async fn xref_spans_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1XrefSpans,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_xref_spans_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side stored one-hop relationships query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1Relationships trim/require-pin contract, v1_relationships_in,
    /// Searcher::relationships_one_hop, relationship_page_json and typed
    /// relationship_query_api_error mappings are reused verbatim.
    pub(crate) async fn relationships_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1Relationships,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_relationships_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side bounded recursive descendant-directory Top-K
    /// query on a fixed generation. Selection is captured before admission;
    /// the existing V1TreeDescendants/validate_tree_descendants_query_parameters
    /// contract, v1_tree_descendants_in, Searcher::directory_descendant_top_k
    /// canonicalization/order/K+1/work accounting and typed errors are reused
    /// verbatim.
    pub(crate) async fn tree_descendants_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1TreeDescendants,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_tree_descendants_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side whole-file single-line literal find query on a
    /// fixed generation. Selection is captured before admission; the existing
    /// V1FileFind whitelist contract, validate_file_find_query_parameters,
    /// v1_file_find_in, Searcher::file_literal_find, fixed 8 MiB source budget
    /// and typed error mappings are reused verbatim.
    pub(crate) async fn file_find_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FileFind,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_file_find_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side raw path-prefix keyset query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1FilesPrefix contract, v1_files_prefix_in, PathDirectoryIndex,
    /// FilePrefixCursor stateless keyset encoding/validation, work accounting
    /// and typed error mappings are reused verbatim.
    pub(crate) async fn files_prefix_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FilesPrefix,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_files_prefix_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side exact-basename Top-K query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1FilesBasename validation contract, v1_files_basename_in,
    /// Searcher::file_basename_top_k and typed error mappings are reused
    /// verbatim.
    pub(crate) async fn files_basename_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FilesBasename,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_files_basename_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side basename-prefix Top-K query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1FilesBasenamePrefix validation contract, v1_files_basename_prefix_in,
    /// Searcher::file_basename_prefix_top_k and typed error mappings are reused
    /// verbatim.
    pub(crate) async fn files_basename_prefix_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FilesBasenamePrefix,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_files_basename_prefix_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side symbol-name prefix Top-K query on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1SymbolsNamePrefix validation contract, v1_symbols_name_prefix_in,
    /// Searcher::symbol_name_prefix_top_k and typed error mappings are reused
    /// verbatim.
    pub(crate) async fn symbols_name_prefix_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1SymbolsNamePrefix,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_symbols_name_prefix_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side single-identity symbol location lookup on a fixed
    /// generation. Selection is captured before admission; the existing
    /// V1SymbolsLocation validation contract, v1_symbols_location_in,
    /// Searcher::symbol_location_by_id and typed error mappings are reused
    /// verbatim.
    pub(crate) async fn symbol_location_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1SymbolsLocation,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_symbols_location_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side literal symbol-name substring Top-K query on a
    /// fixed generation. Selection is captured before admission; the existing
    /// V1SymbolsNameSubstring validation contract,
    /// v1_symbols_name_substring_in, Searcher::symbol_name_substring_top_k
    /// and typed error mappings are reused verbatim. The route is explicitly
    /// enabled by the opt-in retained constructor without changing standalone
    /// default serve disabled 409 or loopback policies.
    pub(crate) async fn symbol_name_substring_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1SymbolsNameSubstring,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_symbols_name_substring_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side fixed-snapshot qualified symbol exact Top-K
    /// query on a fixed generation. Selection is captured before admission;
    /// the existing V1SymbolsNameQualified validation contract,
    /// v1_symbols_name_qualified_in, Searcher::symbol_name_qualified_top_k,
    /// explicit outcome/work counters and typed error mappings are reused
    /// verbatim. The route is explicitly enabled by the opt-in retained
    /// constructor without changing standalone default serve disabled 409 or
    /// loopback policies.
    pub(crate) async fn symbol_name_qualified_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1SymbolsNameQualified,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        self.execute_prepared(prepared, move |searcher| {
            super::v1_symbols_name_qualified_in(searcher, p)
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side bounded recent single-file history query on a
    /// fixed generation using the service's configured fixed non-empty
    /// authorized repository root and the selected immutable generation
    /// manifest's recorded source revision. Selection is captured before
    /// admission; v1_file_history_in, FileHistoryOptions/ApiQuery semantics
    /// and typed history error mappings are reused verbatim. No CURRENT read,
    /// HEAD/worktree fallback or request-selected root/revision exists.
    pub(crate) async fn file_history_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1FileHistory,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        let repo_root = self.repo_root.clone();
        self.execute_prepared(prepared, move |searcher| {
            super::v1_file_history_in(searcher, p, Some(repo_root))
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing service-side bounded first-parent single-directory history
    /// query on a fixed generation using the service's configured fixed
    /// non-empty authorized repository root and the selected immutable
    /// generation manifest's recorded source revision. Selection is captured
    /// before admission; strict query validation runs in the HTTP adapter
    /// before selection, v1_directory_history_in, DirectoryHistoryOptions and
    /// typed history error mappings are reused verbatim. No CURRENT read,
    /// HEAD/worktree fallback or request-selected root/revision exists.
    pub(crate) async fn directory_history_json(
        &self,
        selector: RequestGenerationSelector,
        p: super::V1DirectoryHistory,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_request(selector)?;
        let repo_root = self.repo_root.clone();
        self.execute_prepared(prepared, move |searcher| {
            super::v1_directory_history_in(searcher, p, Some(repo_root))
                .map(|super::Json(value)| value)
                .map_err(RetainedServiceError::from_api)
        })
        .await
    }

    /// Existing #80/#81/#223 fixed-pair single-file text diff on two captured
    /// retained generations (#240 / #34). The fixed ordered old/new identities
    /// were validated against the router's operator configuration before this
    /// call; pair capture happens before admission (no cold load/CURRENT/
    /// fallback), only the new endpoint is checked out, and both captured
    /// owners plus immutable manifests stay alive through worker execution,
    /// JSON serialization and the returned pair response/body. Uses the
    /// service's fixed authorized repository root and the shared diff
    /// validation/rendering/error mapping without duplicating diff logic.
    pub(crate) async fn file_diff_pair_json(
        &self,
        old_generation: &str,
        new_generation: &str,
        path: String,
    ) -> Result<RetainedPairResponse<Value>, RetainedServiceError> {
        let prepared = self.prepare_pair_request(old_generation, new_generation)?;
        let repo_root = self.repo_root.clone();
        self.execute_prepared_pair(prepared, move |searcher, pair| {
            super::check_file_diff_serving_snapshot(searcher.snapshot_id(), pair.new_snapshot_id())
                .map_err(RetainedServiceError::from_api)?;
            super::file_diff_payload_from_manifests(
                &repo_root,
                pair.old_snapshot_id(),
                pair.new_snapshot_id(),
                pair.old_manifest(),
                pair.new_manifest(),
                &path,
            )
            .map_err(RetainedServiceError::from_api)
        })
        .await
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

    fn http_page_sid(&self, serial: u64) -> String {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&self.http_instance_nonce);
        bytes[8..].copy_from_slice(&serial.to_be_bytes());
        super::hex_encode(&bytes)
    }

    fn http_page_mac(&self, sid: &str, seq: u64, snapshot_id: &str, path: &str) -> String {
        let mut hasher = blake3::Hasher::new_keyed(&self.http_token_secret);
        hasher.update(b"xref-file-history-page-token-v1\0");
        hasher.update(sid.as_bytes());
        hasher.update(b"\0");
        hasher.update(seq.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(snapshot_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(path.as_bytes());
        hasher.finalize().to_hex().to_string()
    }

    fn make_http_page_token(
        &self,
        session_id: RetainedHistorySessionId,
        seq: u64,
        snapshot_id: &str,
        path: &str,
    ) -> String {
        let sid = self.http_page_sid(session_id.get());
        let mac = self.http_page_mac(&sid, seq, snapshot_id, path);
        format!("fhp1:{sid}:{seq}:{mac}")
    }

    fn resolve_http_page_token(
        &self,
        raw: &str,
    ) -> Result<(RetainedHistorySessionId, u64, Arc<RetainedHistorySession>), RetainedServiceError>
    {
        let parsed = super::file_history_pages::parse_page_token(raw)
            .map_err(RetainedServiceError::from_api)?;
        let bytes = super::hex_decode(&parsed.sid)
            .ok_or(RetainedServiceError::HistoryPageTokenUnavailable)?;
        if bytes.len() != 16 || bytes[..8] != self.http_instance_nonce[..] {
            return Err(RetainedServiceError::HistoryPageTokenUnavailable);
        }
        let serial = u64::from_be_bytes(
            bytes[8..16]
                .try_into()
                .map_err(|_| RetainedServiceError::HistoryPageTokenUnavailable)?,
        );
        let session_id = RetainedHistorySessionId {
            service_owner: self.service_owner,
            serial,
        };
        let Some(session) = self.history.lookup_session(session_id)? else {
            return Err(RetainedServiceError::HistoryPageTokenUnavailable);
        };
        let expected_mac =
            self.http_page_mac(&parsed.sid, parsed.seq, &session.snapshot_id, &session.path);
        if expected_mac != parsed.mac {
            return Err(RetainedServiceError::HistoryPageTokenMismatch);
        }
        let expected_seq = session.http_next_seq.load(Ordering::Acquire);
        if parsed.seq < expected_seq {
            return Err(RetainedServiceError::HistoryPageTokenConflict);
        }
        if parsed.seq > expected_seq {
            return Err(RetainedServiceError::HistoryPageTokenMismatch);
        }
        Ok((session_id, parsed.seq, session))
    }

    /// Open the first HTTP page and emit the existing #180 JSON envelope with
    /// one opaque `fhp1` continuation token bound to this service instance,
    /// selected generation/snapshot and path. No default/CURRENT fallback.
    pub async fn open_history_page_json(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        page_size: usize,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let response = self.open_history_session(selector, path, page_size).await?;
        let RetainedResponse {
            value,
            body: _,
            generation,
            snapshot_id,
            ownership,
            http_body_guard: _,
        } = response;
        let mut http_body_guard = None;
        let next_token = if let Some(session_id) = value.session_id {
            let session = self
                .history
                .lookup_session(session_id)?
                .ok_or(RetainedServiceError::HistorySessionUnavailable { session_id })?;
            let delivery_token = self.history.next_delivery_token();
            if !session.try_reserve_delivery(delivery_token) {
                return Err(RetainedServiceError::HistorySessionBusy { session_id });
            }
            let mut delivery = HistoryContinuationDelivery::new(
                Arc::clone(&self.history),
                Arc::clone(&session),
                delivery_token,
            );
            delivery.mark_page_consumed();
            http_body_guard = Some(RetainedHttpBodyGuard::File(FileHttpBodyGuard::new(
                Arc::clone(&self.history),
                session,
                delivery,
                None,
            )));
            Some(self.make_http_page_token(session_id, 1, &snapshot_id, &value.page.path))
        } else {
            None
        };
        let value = super::file_history_pages::file_history_page_json(
            &value.page,
            &snapshot_id,
            next_token,
        );
        Ok(RetainedResponse {
            value,
            body: None,
            generation,
            snapshot_id,
            ownership,
            http_body_guard,
        })
    }

    /// Continue one HTTP page exclusively from its opaque token. Syntax,
    /// instance/generation/path binding and sequence validation all happen
    /// before admission; sequence/slot ownership is revalidated under the
    /// session delivery reservation and committed only after the complete HTTP
    /// response body is delivered. Replayed/concurrent/terminal/old-instance
    /// tokens are typed errors and never consume a later page or touch CURRENT.
    pub async fn continue_history_page_json(
        &self,
        raw_token: &str,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let (session_id, seq, session) = self.resolve_http_page_token(raw_token)?;
        let (response, pending_delivery) = self
            .continue_history_session_raw(session_id, Some(seq))
            .await?;
        let RetainedResponse {
            value,
            body: _,
            generation,
            snapshot_id,
            ownership,
            http_body_guard: _,
        } = response;
        let mut pending_delivery = pending_delivery;
        let mut http_body_guard = None;
        let next_token = if let Some(next_session_id) = value.session_id {
            let Some(next_seq) = seq.checked_add(1) else {
                drop(pending_delivery.take());
                return Err(RetainedServiceError::HistoryPageTokenConflict);
            };
            let Some(delivery) = pending_delivery.take() else {
                let _ = self.cancel_history_session(session_id);
                return Err(RetainedServiceError::HistoryPageTokenConflict);
            };
            http_body_guard = Some(RetainedHttpBodyGuard::File(FileHttpBodyGuard::new(
                Arc::clone(&self.history),
                Arc::clone(&session),
                delivery,
                Some((seq, next_seq)),
            )));
            Some(self.make_http_page_token(
                next_session_id,
                next_seq,
                &snapshot_id,
                &value.page.path,
            ))
        } else {
            debug_assert!(pending_delivery.is_none());
            drop(pending_delivery.take());
            None
        };
        let value = super::file_history_pages::file_history_page_json(
            &value.page,
            &snapshot_id,
            next_token,
        );
        Ok(RetainedResponse {
            value,
            body: None,
            generation,
            snapshot_id,
            ownership,
            http_body_guard,
        })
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
            http_body_guard: _,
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
                http_next_seq: AtomicU64::new(1),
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
            http_body_guard: None,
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
        let (response, delivery) = self.continue_history_session_raw(session_id, None).await?;
        if let Some(delivery) = delivery {
            delivery.commit()?;
        }
        Ok(response)
    }

    async fn continue_history_session_raw(
        &self,
        session_id: RetainedHistorySessionId,
        http_expected_seq: Option<u64>,
    ) -> Result<
        (
            RetainedResponse<RetainedHistoryPage>,
            Option<HistoryContinuationDelivery>,
        ),
        RetainedServiceError,
    > {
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
        // HTTP continuation revalidates expected sequence under the same
        // exclusive delivery reservation before admission/Git. A stale request
        // that passed earlier pre-admission validation after a winner advanced
        // the sequence is rejected without consuming a page or touching the
        // winner's session; dropping `delivery` releases only this reservation.
        if let Some(expected_seq) = http_expected_seq {
            let current_seq = session.http_next_seq.load(Ordering::Acquire);
            if expected_seq < current_seq {
                return Err(RetainedServiceError::HistoryPageTokenConflict);
            }
            if expected_seq > current_seq {
                return Err(RetainedServiceError::HistoryPageTokenMismatch);
            }
        }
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
            http_body_guard: _,
        } = raw;
        let ContinueHistoryWorkerResult {
            page,
            session_id: next_session_id,
            delivery,
        } = outcome;
        debug_assert_eq!(next_session_id.is_some(), delivery.is_some());
        if http_expected_seq.is_none() {
            if let Some(delivery) = delivery {
                delivery.commit()?;
            }
            return Ok((
                RetainedResponse {
                    value: RetainedHistoryPage {
                        session_id: next_session_id,
                        page,
                    },
                    body,
                    generation,
                    snapshot_id,
                    ownership,
                    http_body_guard: None,
                },
                None,
            ));
        }
        Ok((
            RetainedResponse {
                value: RetainedHistoryPage {
                    session_id: next_session_id,
                    page,
                },
                body,
                generation,
                snapshot_id,
                ownership,
                http_body_guard: None,
            },
            delivery,
        ))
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

    fn directory_http_page_sid(&self, serial: u64) -> String {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&self.directory_http_instance_nonce);
        bytes[8..].copy_from_slice(&serial.to_be_bytes());
        super::hex_encode(&bytes)
    }

    fn directory_http_page_mac(
        &self,
        sid: &str,
        seq: u64,
        snapshot_id: &str,
        path: &str,
    ) -> String {
        let mut hasher = blake3::Hasher::new_keyed(&self.directory_http_token_secret);
        hasher.update(b"xref-retained-directory-history-page-token-v1\0");
        hasher.update(sid.as_bytes());
        hasher.update(b"\0");
        hasher.update(seq.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(snapshot_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(path.as_bytes());
        hasher.finalize().to_hex().to_string()
    }

    fn make_directory_http_page_token(
        &self,
        session_id: RetainedDirectoryHistorySessionId,
        seq: u64,
        snapshot_id: &str,
        path: &str,
    ) -> String {
        let sid = self.directory_http_page_sid(session_id.get());
        let mac = self.directory_http_page_mac(&sid, seq, snapshot_id, path);
        format!("dhp1:{sid}:{seq}:{mac}")
    }

    fn resolve_directory_http_page_token(
        &self,
        raw: &str,
    ) -> Result<
        (
            RetainedDirectoryHistorySessionId,
            u64,
            Arc<RetainedDirectoryHistorySession>,
        ),
        RetainedServiceError,
    > {
        let parsed = super::directory_history_pages::parse_page_token(raw)
            .map_err(RetainedServiceError::from_api)?;
        let bytes = super::hex_decode(&parsed.sid)
            .ok_or(RetainedServiceError::DirectoryHistoryPageTokenUnavailable)?;
        if bytes.len() != 16 || bytes[..8] != self.directory_http_instance_nonce[..] {
            return Err(RetainedServiceError::DirectoryHistoryPageTokenUnavailable);
        }
        let serial = u64::from_be_bytes(
            bytes[8..16]
                .try_into()
                .map_err(|_| RetainedServiceError::DirectoryHistoryPageTokenUnavailable)?,
        );
        let session_id = RetainedDirectoryHistorySessionId {
            service_owner: self.service_owner,
            serial,
        };
        let Some(session) = self.directory_history.lookup_session(session_id)? else {
            return Err(RetainedServiceError::DirectoryHistoryPageTokenUnavailable);
        };
        let expected_mac = self.directory_http_page_mac(
            &parsed.sid,
            parsed.seq,
            &session.snapshot_id,
            &session.path,
        );
        if expected_mac != parsed.mac {
            return Err(RetainedServiceError::DirectoryHistoryPageTokenMismatch);
        }
        let expected_seq = session.http_next_seq.load(Ordering::Acquire);
        if parsed.seq < expected_seq {
            return Err(RetainedServiceError::DirectoryHistoryPageTokenConflict);
        }
        if parsed.seq > expected_seq {
            return Err(RetainedServiceError::DirectoryHistoryPageTokenMismatch);
        }
        Ok((session_id, parsed.seq, session))
    }

    /// Open the first HTTP directory-history page and emit the existing #96
    /// JSON response with one opaque `dhp1` continuation token bound to this
    /// service instance, selected generation/snapshot and literal directory
    /// path. No default/CURRENT fallback or cold-load. Non-terminal pages keep
    /// the #242 session delivery reservation until the complete HTTP body is
    /// delivered; early drop/RST fails the session closed.
    pub async fn open_directory_history_page_json(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        page_size: usize,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let OpenedDirectoryHistory {
            mut reservation,
            outcome,
            body: _,
            generation,
            snapshot_id,
            ownership,
        } = self
            .open_directory_history_ready(selector, path, page_size)
            .await?;
        let page = outcome.page;
        let (value, http_body_guard) = if let Some(parts) = outcome.next {
            let session = self.make_directory_history_session(&ownership, parts, page_size);
            let session_id = session.id;
            // Arm the exclusive delivery reservation and consumed-page RAII
            // guard BEFORE publishing the session, so a panic anywhere in the
            // handoff drops the guard and fails/removes only this exact
            // unpublished (or just-published) session. No second clock/lookup
            // happens after worker completion in this handoff path.
            let delivery_token = self.directory_history.next_delivery_token();
            if !session.try_reserve_delivery(delivery_token) {
                return Err(RetainedServiceError::DirectoryHistorySessionBusy { session_id });
            }
            let mut delivery = DirectoryHistoryContinuationDelivery::new(
                Arc::clone(&self.directory_history),
                Arc::clone(&session),
                delivery_token,
            );
            delivery.mark_page_consumed();
            let guard = RetainedHttpBodyGuard::Directory(DirectoryHttpBodyGuard::new(
                Arc::clone(&self.directory_history),
                Arc::clone(&session),
                delivery,
                None,
            ));
            let next_token =
                Some(self.make_directory_http_page_token(session_id, 1, &snapshot_id, &page.path));
            let value = super::directory_history_pages::directory_history_page_json(
                &page,
                &snapshot_id,
                next_token,
            );
            self.directory_history
                .insert_initial_session(&mut reservation, session);
            (value, Some(guard))
        } else {
            (
                super::directory_history_pages::directory_history_page_json(
                    &page,
                    &snapshot_id,
                    None,
                ),
                None,
            )
        };
        Ok(RetainedResponse {
            value,
            body: None,
            generation,
            snapshot_id,
            ownership,
            http_body_guard,
        })
    }

    /// Continue one HTTP directory-history page exclusively from its opaque
    /// `dhp1` token. Syntax/session/instance/MAC/binding/sequence validation
    /// happens before admission; sequence/slot ownership is revalidated under
    /// the #242 exclusive delivery reservation and committed only after the
    /// complete HTTP response body is delivered.
    pub async fn continue_directory_history_page_json(
        &self,
        raw_token: &str,
    ) -> Result<RetainedResponse<Value>, RetainedServiceError> {
        let (session_id, seq, session) = self.resolve_directory_http_page_token(raw_token)?;
        let (response, pending_delivery) = self
            .continue_directory_history_session_raw(session_id, Some(seq))
            .await?;
        let RetainedResponse {
            value,
            body: _,
            generation,
            snapshot_id,
            ownership,
            http_body_guard: _,
        } = response;
        let mut pending_delivery = pending_delivery;
        let mut http_body_guard = None;
        let next_token = if let Some(next_session_id) = value.session_id {
            let Some(next_seq) = seq.checked_add(1) else {
                drop(pending_delivery.take());
                return Err(RetainedServiceError::DirectoryHistoryPageTokenConflict);
            };
            let Some(delivery) = pending_delivery.take() else {
                let _ = self.cancel_directory_history_session(session_id);
                return Err(RetainedServiceError::DirectoryHistoryPageTokenConflict);
            };
            http_body_guard = Some(RetainedHttpBodyGuard::Directory(
                DirectoryHttpBodyGuard::new(
                    Arc::clone(&self.directory_history),
                    Arc::clone(&session),
                    delivery,
                    Some((seq, next_seq)),
                ),
            ));
            Some(self.make_directory_http_page_token(
                next_session_id,
                next_seq,
                &snapshot_id,
                &value.page.path,
            ))
        } else {
            debug_assert!(pending_delivery.is_none());
            drop(pending_delivery.take());
            None
        };
        let value = super::directory_history_pages::directory_history_page_json(
            &value.page,
            &snapshot_id,
            next_token,
        );
        Ok(RetainedResponse {
            value,
            body: None,
            generation,
            snapshot_id,
            ownership,
            http_body_guard,
        })
    }

    /// Open a real #95 `DirectoryHistorySession` first page on one fixed
    /// generation. The default selector is captured once at open; pinned
    /// selectors never cold-load. The response holds the selected pool Arc
    /// until dropped; a non-terminal session also keeps one pool Arc/required
    /// reader lease in the bounded directory-session table until
    /// terminal/cancel/error/expiry. No SQLite checkout is held between
    /// pages and no HTTP token is created or consumed.
    pub async fn open_directory_history_session(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        page_size: usize,
    ) -> Result<RetainedResponse<RetainedDirectoryHistoryPage>, RetainedServiceError> {
        let OpenedDirectoryHistory {
            mut reservation,
            outcome,
            body,
            generation,
            snapshot_id,
            ownership,
        } = self
            .open_directory_history_ready(selector, path, page_size)
            .await?;
        let (session_id, page) = if let Some(parts) = outcome.next {
            let session = self.make_directory_history_session(&ownership, parts, page_size);
            let id = session.id;
            self.directory_history
                .insert_initial_session(&mut reservation, session);
            (Some(id), outcome.page)
        } else {
            (None, outcome.page)
        };
        Ok(RetainedResponse {
            value: RetainedDirectoryHistoryPage { session_id, page },
            body,
            generation,
            snapshot_id,
            ownership,
            http_body_guard: None,
        })
    }

    fn make_directory_history_session(
        &self,
        ownership: &PreparedRequest,
        parts: PendingOpenDirectoryHistoryParts,
        page_size: usize,
    ) -> Arc<RetainedDirectoryHistorySession> {
        let id = self.directory_history.next_session_id();
        Arc::new(RetainedDirectoryHistorySession {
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
            http_next_seq: AtomicU64::new(1),
            state: Mutex::new(RetainedDirectoryHistorySessionState {
                history: Some(parts.history),
                last_used_ms: parts.created_ms,
            }),
        })
    }

    async fn open_directory_history_ready(
        &self,
        selector: RequestGenerationSelector,
        path: &str,
        page_size: usize,
    ) -> Result<OpenedDirectoryHistory, RetainedServiceError> {
        let limits = self.directory_history.limits;
        if !(1..=limits.page_size_max).contains(&page_size) {
            return Err(RetainedServiceError::InvalidDirectoryHistoryPageSize {
                page_size,
                max: limits.page_size_max,
            });
        }
        let prepared = self.prepare_request(selector)?;
        // Reserve the separate directory-session quota after capturing the
        // resident Arc and before admission waiting. Caller-side RAII owns the
        // pending reservation; cancelling the future drops it without
        // publishing any unowned active session.
        let reservation = self.directory_history.reserve_initial()?;
        let store = Arc::clone(&self.directory_history);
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
                let options = DirectoryHistorySessionOptions {
                    max_commits_scanned: store.limits.max_commits_scanned,
                    max_output_bytes: store.limits.max_output_bytes,
                };
                let mut history = open_directory_history_session_for_snapshot(
                    &repo_root, &manifest, &path, options,
                )?;
                let recorded_commit = history.recorded_commit().to_string();
                let history_path = history.path().to_string();
                let page = history.next_page(page_size)?;
                if page.recorded_commit != recorded_commit || page.path != history_path {
                    return Err(RetainedDirectoryHistoryIdentityMismatch {
                        session_id: None,
                        expected_commit: recorded_commit,
                        expected_path: history_path,
                        actual_commit: page.recorded_commit,
                        actual_path: page.path,
                    }
                    .into());
                }
                if page.has_next {
                    // Clock is read after the real page work but before the
                    // result is handed back, so cancelling the caller leaves an
                    // unpublished worker result that drops without inserting a
                    // session.
                    let created_ms = store.now();
                    Ok(OpenDirectoryHistoryWorkerResult {
                        page,
                        next: Some(PendingOpenDirectoryHistoryParts {
                            history,
                            recorded_commit,
                            path: history_path,
                            created_ms,
                        }),
                    })
                } else {
                    Ok(OpenDirectoryHistoryWorkerResult { page, next: None })
                }
            })
            .await?;
        let RetainedResponse {
            value: outcome,
            body,
            generation,
            snapshot_id,
            ownership,
            http_body_guard: _,
        } = raw;
        Ok(OpenedDirectoryHistory {
            reservation,
            outcome,
            body,
            generation,
            snapshot_id,
            ownership,
        })
    }

    /// Continue one active service directory-history session using its
    /// captured fixed generation pool, recorded commit, literal directory path
    /// and fixed page_size. Continuation never takes a selector and never
    /// re-resolves default/CURRENT/HEAD or reads the worktree. Concurrent
    /// continuation/cancel gets typed `DirectoryHistorySessionBusy` through a
    /// lock-free delivery reservation without consuming a page or blocking an
    /// async caller on the worker's state mutex/Git mutex.
    pub async fn continue_directory_history_session(
        &self,
        session_id: RetainedDirectoryHistorySessionId,
    ) -> Result<RetainedResponse<RetainedDirectoryHistoryPage>, RetainedServiceError> {
        let (response, delivery) = self
            .continue_directory_history_session_raw(session_id, None)
            .await?;
        if let Some(delivery) = delivery {
            delivery.commit()?;
        }
        Ok(response)
    }

    async fn continue_directory_history_session_raw(
        &self,
        session_id: RetainedDirectoryHistorySessionId,
        http_expected_seq: Option<u64>,
    ) -> Result<
        (
            RetainedResponse<RetainedDirectoryHistoryPage>,
            Option<DirectoryHistoryContinuationDelivery>,
        ),
        RetainedServiceError,
    > {
        let Some(session) = self.directory_history.lookup_session(session_id)? else {
            return Err(RetainedServiceError::DirectoryHistorySessionUnavailable { session_id });
        };
        let token = self.directory_history.next_delivery_token();
        if !session.try_reserve_delivery(token) {
            return Err(RetainedServiceError::DirectoryHistorySessionBusy { session_id });
        }
        let delivery = DirectoryHistoryContinuationDelivery::new(
            Arc::clone(&self.directory_history),
            Arc::clone(&session),
            token,
        );
        if let Some(expected_seq) = http_expected_seq {
            let current_seq = session.http_next_seq.load(Ordering::Acquire);
            if expected_seq < current_seq {
                return Err(RetainedServiceError::DirectoryHistoryPageTokenConflict);
            }
            if expected_seq > current_seq {
                return Err(RetainedServiceError::DirectoryHistoryPageTokenMismatch);
            }
        }
        let prepared = PreparedRequest {
            service_owner: self.service_owner,
            generation: session.generation.clone(),
            snapshot_id: session.snapshot_id.clone(),
            pool: Arc::clone(&session.pool),
        };
        let store = Arc::clone(&self.directory_history);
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
                // Read the injectable clock before taking the session state
                // lock so a panicking test/application clock cannot poison the
                // mutex; any unwind still fails the session closed via the
                // delivery guard.
                let now = store.now();
                let mut state = session_for_work
                    .state
                    .lock()
                    .map_err(|_| RetainedServiceError::DirectoryHistorySessionPoisoned)?;
                if session_for_work.is_terminal() {
                    drop(state);
                    return Err(RetainedServiceError::DirectoryHistorySessionUnavailable {
                        session_id,
                    });
                }
                if !session_for_work.owns_delivery(delivery.token) {
                    drop(state);
                    return Err(RetainedServiceError::DirectoryHistorySessionBusy { session_id });
                }
                if store.expired(session_for_work.created_ms, state.last_used_ms, now) {
                    state.history = None;
                    session_for_work.mark_terminal();
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    return Err(RetainedServiceError::DirectoryHistorySessionExpired {
                        session_id,
                    });
                }
                let Some(history) = state.history.as_mut() else {
                    session_for_work.mark_terminal();
                    drop(state);
                    store.remove_session(session_id, &session_for_work);
                    return Err(RetainedServiceError::DirectoryHistorySessionUnavailable {
                        session_id,
                    });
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
                    return Err(RetainedDirectoryHistoryIdentityMismatch {
                        session_id: Some(session_id),
                        expected_commit: session_for_work.recorded_commit.clone(),
                        expected_path: session_for_work.path.clone(),
                        actual_commit,
                        actual_path,
                    }
                    .into());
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
                        return Err(RetainedServiceError::DirectoryHistory(Box::new(error)));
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
                    return Err(RetainedDirectoryHistoryIdentityMismatch {
                        session_id: Some(session_id),
                        expected_commit: session_for_work.recorded_commit.clone(),
                        expected_path: session_for_work.path.clone(),
                        actual_commit,
                        actual_path,
                    }
                    .into());
                }
                if page.has_next {
                    // Refresh idle time only after page work completes. Release
                    // the state guard before reading the injectable clock so a
                    // panicking clock cannot poison the mutex; the exclusive
                    // delivery token is still held, so no continuation/cancel
                    // can mutate this session while the guard is released. The
                    // page is consumed and `delivery` still owns the pending
                    // token inside the worker result; if the caller future is
                    // cancelled/dropped or the clock panics before handoff, the
                    // delivery guard fails the session closed instead of
                    // skipping or leaking a page.
                    drop(state);
                    let completed_ms = store.now();
                    let mut state = session_for_work
                        .state
                        .lock()
                        .map_err(|_| RetainedServiceError::DirectoryHistorySessionPoisoned)?;
                    state.last_used_ms = completed_ms;
                    drop(state);
                    Ok(ContinueDirectoryHistoryWorkerResult {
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
                    Ok(ContinueDirectoryHistoryWorkerResult {
                        page,
                        session_id: None,
                        delivery: None,
                    })
                }
            })
            .await?;
        // No `.await` after the worker join result: the caller either receives
        // the page with delivery committed synchronously, or dropping the
        // future drops the armed consumed-page guard and fails the session
        // closed without skipping/leaking a page.
        let RetainedResponse {
            value: outcome,
            body,
            generation,
            snapshot_id,
            ownership,
            http_body_guard: _,
        } = raw;
        let ContinueDirectoryHistoryWorkerResult {
            page,
            session_id: next_session_id,
            delivery,
        } = outcome;
        debug_assert_eq!(next_session_id.is_some(), delivery.is_some());
        if http_expected_seq.is_none() {
            if let Some(delivery) = delivery {
                delivery.commit()?;
            }
            return Ok((
                RetainedResponse {
                    value: RetainedDirectoryHistoryPage {
                        session_id: next_session_id,
                        page,
                    },
                    body,
                    generation,
                    snapshot_id,
                    ownership,
                    http_body_guard: None,
                },
                None,
            ));
        }
        Ok((
            RetainedResponse {
                value: RetainedDirectoryHistoryPage {
                    session_id: next_session_id,
                    page,
                },
                body,
                generation,
                snapshot_id,
                ownership,
                http_body_guard: None,
            },
            delivery,
        ))
    }

    /// Explicit cancel/cleanup of one active service directory-history
    /// session. Removes the session ownership Arc and drops the real
    /// `DirectoryHistorySession`; returns `false` if already
    /// terminal/cancelled/expired/unknown. Concurrent continuation/cancel gets
    /// typed Busy through the same lock-free delivery reservation.
    pub fn cancel_directory_history_session(
        &self,
        session_id: RetainedDirectoryHistorySessionId,
    ) -> Result<bool, RetainedServiceError> {
        let Some(session) = self.directory_history.lookup_session(session_id)? else {
            return Ok(false);
        };
        let token = self.directory_history.next_delivery_token();
        if !session.try_reserve_delivery(token) {
            return Err(RetainedServiceError::DirectoryHistorySessionBusy { session_id });
        }
        let _reservation = DirectorySessionTokenGuard {
            session: Arc::clone(&session),
            token,
        };
        // Read the injectable clock before trying the state lock: the token
        // guard keeps this cancel exclusive, and a panicking clock releases
        // only the reservation so the untouched session stays retryable.
        let now = self.directory_history.now();
        let mut state = match session.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(RetainedServiceError::DirectoryHistorySessionBusy { session_id });
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                // Fail closed: remove the unusable owner while still holding
                // the exclusive delivery token, recovering the poisoned guard
                // without blocking. The token guard releases the reservation.
                let mut state = poisoned.into_inner();
                state.history = None;
                drop(state);
                session.mark_terminal();
                self.directory_history.remove_session(session_id, &session);
                return Err(RetainedServiceError::DirectoryHistorySessionPoisoned);
            }
        };
        if session.is_terminal() {
            return Ok(false);
        }
        state.history = None;
        state.last_used_ms = now;
        drop(state);
        session.mark_terminal();
        self.directory_history.remove_session(session_id, &session);
        Ok(true)
    }
}
