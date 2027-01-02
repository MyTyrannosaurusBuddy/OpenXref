//! xref-server: JSON API over the index plus static hosting of the web UI.
#![recursion_limit = "256"]

//!
//! `/api/v1` is the contract: 0-based UTF-16 line/character coordinates,
//! snapshot-scoped ids, bounded pagination.
//!
//! Requests are served from an immutable snapshot shared by a pool of
//! read-only SQLite connections. Blocking work runs on `spawn_blocking`
//! tasks bounded by a semaphore, so no global lock serializes queries.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::{
    extract::{FromRequestParts, Query, RawQuery, State},
    handler::Handler,
    http::header::{self, HeaderValue, CACHE_CONTROL},
    http::request::Parts,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Semaphore;
use tower::ServiceBuilder;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

use xref_index::history::{
    directory_first_parent_history_for_snapshot, pinned_file_blame_for_snapshot,
    pinned_file_diff_for_snapshots, pinned_mount_file_blame_for_snapshot,
    pinned_mount_file_diff_for_snapshots, recent_file_history_for_snapshot,
    recent_mount_file_history_for_snapshot, AuthorizedMountRoot, BlameError, DiffError,
    DirectoryHistoryError, DirectoryHistoryOptions, FileBlameOptions, FileDiffHunk,
    FileDiffLineKind, FileDiffOptions, FileHistoryEntry, FileHistoryOptions, HistoryError,
    MountFileBlame, MountFileBlameError, MountFileDiffError, MountFileHistory,
    MountFileHistoryError, DEFAULT_BLAME_MAX_LINES, DEFAULT_BLAME_MAX_OUTPUT_BYTES,
    DEFAULT_BLAME_TIMEOUT_MS, DEFAULT_DIFF_MAX_LINES, DEFAULT_DIFF_MAX_OUTPUT_BYTES,
    DEFAULT_DIFF_TIMEOUT_MS, DEFAULT_HISTORY_LIMIT, DEFAULT_MAX_COMMITS_SCANNED,
    DEFAULT_MAX_OUTPUT_BYTES, DIFF_CONTEXT_LINES, MAX_COMMITS_SCANNED, MAX_DIFF_MAX_LINES,
    MAX_DIFF_MAX_OUTPUT_BYTES, MAX_DIFF_TIMEOUT_MS, MAX_HISTORY_LIMIT, MAX_OUTPUT_BYTES,
};
use xref_index::relationship_neighborhood::{
    RelationshipNeighborhood, RelationshipNeighborhoodError, RelationshipNeighborhoodOptions,
    DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH, MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
    MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES, MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
    MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
};
use xref_index::search::{
    byte_to_utf16_position, utf16_to_byte_col, validate_full_text_query, AstPlannerBudget,
    BasenameMountQueryError, BasenamePrefixQueryError, DirectoryDescendantQueryError,
    FileLiteralOutcome, FileLiteralQueryError, LiteralSearchError, LiteralSearchOutcome,
    LiteralSearchPage, LiteralSearchRequest, MountOwnedSearchError, QueryError,
    SearchDeadlineExceeded, SearchReadBudget, SearchReadBudgetError, Searcher, SearcherPool,
    SymbolLocationQueryError, SymbolLocationResolution, SymbolPrefixPage, SymbolPrefixPageError,
    SymbolPrefixPageOutcome, SymbolPrefixPageRequest, SymbolPrefixQueryError,
    SymbolQualifiedOutcome, SymbolQualifiedQueryError, SymbolSubstringOutcome,
    SymbolSubstringQueryError, TreeEntry, TreePageCursor, DEFAULT_AST_PLANNER_BUDGET,
    DEFAULT_BASENAME_LIMIT, DEFAULT_DIRECTORY_DESCENDANT_LIMIT, DEFAULT_FILE_LITERAL_LIMIT,
    DEFAULT_LITERAL_SEARCH_BUDGET, DEFAULT_LITERAL_SEARCH_LIMIT, DEFAULT_PATH_PREFIX_LIMIT,
    DEFAULT_SYMBOL_PREFIX_LIMIT, DEFAULT_SYMBOL_QUALIFIED_LIMIT, DEFAULT_SYMBOL_SUBSTRING_LIMIT,
    LITERAL_SEARCH_CURSOR_VERSION, MAX_BASENAME_LIMIT, MAX_DIRECTORY_DESCENDANT_LIMIT,
    MAX_DIRECTORY_DESCENDANT_PATH_BYTES, MAX_FILE_LITERAL_LIMIT, MAX_FILE_LITERAL_NEEDLE_BYTES,
    MAX_FILE_LITERAL_SCAN_BYTES, MAX_LITERAL_SEARCH_CURSOR_BYTES, MAX_LITERAL_SEARCH_LIMIT,
    MAX_LITERAL_SEARCH_QUERY_BYTES, MAX_PATH_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_BYTES,
    MAX_SYMBOL_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES, MAX_SYMBOL_QUALIFIED_BYTES,
    MAX_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_SCAN_ROWS, MAX_SYMBOL_SUBSTRING_BYTES,
    MAX_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_SCAN_ROWS, SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
};
use xref_index::store::{
    FileMeta, RefPathCursor, RefPathPage, RefPathQueryError, RelationshipDirection,
    RelationshipEdge, RelationshipPage, RelationshipQueryError,
};
use xref_index::symbol_details::{
    SymbolDetails, SymbolDetailsLocation, SymbolDetailsOptions, SymbolDetailsQueryError,
    DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT, DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
    DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES, MAX_SYMBOL_DETAILS_LOCATION_LIMIT,
    MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES, MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
};
use xref_search::{
    parse_query, parse_query_ast, CompiledQueryAst, EvalError, EvalFileHits, EvalHit, QueryAst,
};

/// Current-semantics confidence. Import-time `exact` is audit evidence, not
/// proof that the current snapshot has the same macros/generated inputs or
/// compiler flags. HTTP and CLI both expose it as heuristic plus
/// `confidence_scope=import`.
pub fn current_confidence(confidence: &str) -> &str {
    if confidence == "exact" {
        "heuristic"
    } else {
        confidence
    }
}

pub fn confidence_scope(confidence: &str) -> &str {
    if confidence == "exact" {
        "import"
    } else {
        "current"
    }
}

/// Server-side caps.
const MAX_SEARCH_LIMIT: usize = 200;
const MAX_OFFSET: usize = 10_000;
/// Fixed response-size hard cap for the opt-in literal full-text page route.
const LITERAL_SEARCH_RESPONSE_BYTES_MAX: usize = 2 * 1024 * 1024;
const LITERAL_SEARCH_ENDPOINT: &str = "/api/v1/search/literal";
const MAX_FILE_LINES: usize = 5_000;
const DEFAULT_FILE_LINES: usize = 2_000;
const MAX_SPANS: usize = 20_000;
const MAX_TREE_DEPTH: usize = 3;
/// Independent opt-in resumable symbol-name prefix page route (#319), a thin
/// normal loaded-snapshot adapter over #318 `Searcher::symbol_name_prefix_page`.
/// Registered on the default main router only; not added to retained routers,
/// CLI, MCP, context or Web.
pub const SYMBOL_NAME_PREFIX_PAGES_ENDPOINT: &str = "/api/v1/symbols/name-prefix/pages";
/// Fixed response-size hard cap for the opt-in symbol-name prefix page route.
const SYMBOL_NAME_PREFIX_PAGES_RESPONSE_BYTES_MAX: usize = 2 * 1024 * 1024;
/// Independent loopback-opt-in HTTP route for #108 literal symbol-name
/// substring Top-K (#109). Registered always; disabled by default with typed
/// `symbol_name_substring_unavailable` and `features.symbol_name_substring_top_k=false`.
pub const SYMBOL_NAME_SUBSTRING_ENDPOINT: &str = "/api/v1/symbols/name-substring";
/// Independent loopback-opt-in HTTP route for #118 qualified symbol exact
/// Top-K (#119). Registered always; disabled by default with typed
/// `symbol_name_qualified_unavailable` and `features.symbol_name_qualified_top_k=false`.
pub const SYMBOL_NAME_QUALIFIED_ENDPOINT: &str = "/api/v1/symbols/name-qualified";
/// Independent loopback-opt-in HTTP route for #120 recursive descendant
/// directory Top-K (#123). Registered always; disabled by default with typed
/// `tree_descendant_unavailable` and `features.tree_descendant_top_k=false`.
pub const TREE_DESCENDANT_ENDPOINT: &str = "/api/v1/tree/descendants";
/// Read-only fixed-snapshot whole-file single-line literal find route (#156),
/// thin adapter over the #154 library query.
pub const FILE_FIND_ENDPOINT: &str = "/api/v1/file/find";
/// Read-only fixed-snapshot selected-symbol metadata and bounded multi-location
/// details route (#286), a thin adapter over the #284 library query.
pub const SYMBOL_DETAILS_ENDPOINT: &str = "/api/v1/symbols/details";
/// Default read-only fixed-snapshot single-origin bounded raw SCIP
/// relationship neighborhood route (#293), a thin adapter over the #282
/// library BFS query. It is a bounded raw evidence read, not a full call graph.
pub const RELATIONSHIP_NEIGHBORHOOD_ENDPOINT: &str = "/api/v1/symbols/relationship-neighborhood";
/// Independent explicit-opt-in fixed-snapshot single-authorized-mount file
/// history route (#262). Not registered by the default router or default CLI
/// `serve()` (no `--mount-history-root` mapping); an embedder must explicitly
/// build a router with [`router_with_workers_and_mount_file_history`], or an
/// operator may enable it through `serve()`/`xref serve` with an explicit
/// non-empty loopback-only `--mount-history-root` mapping (#266). When and
/// only when the route is registered, capabilities advertise
/// `features.mount_file_history=true` and this endpoint (#279) without exposing
/// roots/mappings/limits. The route is a thin adapter over the #261 library
/// query and never changes the #70 `GET /api/v1/file/history` contract.
pub const MOUNT_FILE_HISTORY_ENDPOINT: &str = "/api/v1/file/mount-history";
/// Independent explicit embedder / loopback-only CLI opt-in fixed-snapshot
/// single-authorized-mount line-blame route (#283/#285). Not registered by the
/// default router, retained adapters, default CLI `serve()` without an explicit
/// flag, or mount-history-only opt-in; an embedder may explicitly build a
/// router with [`router_with_workers_and_mount_file_blame`] or the combined
/// mount-history+mount-blame constructor using its own independent
/// `AuthorizedMountRoot` list, or an operator may pass one or more explicit
/// non-empty loopback-only `--mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT`
/// mappings to `xref serve` (#285). When and only when this route is registered,
/// capabilities add `features.mount_file_blame=true` and this endpoint without
/// exposing roots/mappings/limits. It is a thin adapter over #281
/// `pinned_mount_file_blame_for_snapshot` and never changes #78/#217
/// `GET /api/v1/file/blame` or #262/#266/#279 mount-history.
pub const MOUNT_FILE_BLAME_ENDPOINT: &str = "/api/v1/file/mount-blame";
/// Independent explicit embedder opt-in fixed-pair fixed-snapshot
/// single-authorized-mount same-path text diff route (#292). Not registered by
/// the default router, retained adapters or existing single-repo file diff;
/// only a router explicitly constructed with an already-loaded fixed old/new
/// pool pair and one shared authorized mount-root mapping registers it and
/// advertises `features.mount_file_diff`, this endpoint and the public
/// two-snapshot `mount_file_diff_pair` (never local roots/mappings). It is a
/// thin adapter over #290 `pinned_mount_file_diff_for_snapshots` and never
/// changes #81/#240 `GET /api/v1/file/diff`.
pub const MOUNT_FILE_DIFF_ENDPOINT: &str = "/api/v1/file/mount-diff";
/// Cooperative full-text search execution deadline (from worker start, not
/// admission queue wait). Queue waiting remains governed by queue_timeout.
const DEFAULT_SEARCH_EXECUTION_DEADLINE_MS: u64 = 5_000;
/// Hard evaluation work cap for the opt-in AST search when the candidate
/// planner degrades to full scan (or for any large candidate set).
const MAX_AST_SCAN_FILES: usize = 10_000;
/// Opt-in direct-children pagination limit for `/api/v1/tree` (`depth=1`).
const MAX_TREE_PAGE_SIZE: usize = 500;
/// Independent response-body budget. Store row/tuple budgets bound query
/// work, but long paths/origins and JSON field names still require a byte cap.
/// The first item is always returned (with its evidence trimmed to fit), so a
/// pathological single occurrence cannot make the endpoint unusable.
const MAX_REFS_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_REF_ITEM_BYTES: usize = 256 * 1024;
/// Reserve room for the flags/reason added after array fitting so a value
/// that is representable near the cap is not rejected by the final size
/// check. Only identity/path larger than this can still require 413.
const MAX_REF_ITEM_CONTENT_BYTES: usize = MAX_REF_ITEM_BYTES - 4 * 1024;
const MAX_SPANS_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Bounded Agent context batch limits (#42). Request-level limits are checked
/// before any item read; cumulative work/output limits yield item-level typed
/// `batch_limit_exceeded` errors plus top-level `limit_status`.
const MAX_CONTEXT_ITEMS: usize = 16;
const MAX_CONTEXT_REQUEST_BYTES: usize = 256 * 1024;
const MAX_CONTEXT_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONTEXT_WORK_FILE_BYTES: u64 = 8 * 1024 * 1024;
const CONTEXT_ENVELOPE_RESERVE_BYTES: usize = 8 * 1024;
/// Independent bounded body-read timeout (applies before admission).
const CONTEXT_BODY_READ_TIMEOUT_MS: u64 = 5_000;
/// Fixed cooperative per-batch deadline checked at item boundaries and
/// between/after source reads (cannot interrupt an in-flight syscall).
const CONTEXT_BATCH_DEADLINE_MS: u64 = 5_000;

fn json_size(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

/// Shared actual-read accounting for one `/api/v1/context` batch. Every
/// source file read (input file + cross-file target/definition coordinate
/// reads) is charged against the same budget before `read_file` runs.
#[derive(Debug, Default)]
struct ContextWorkBudget {
    used: u64,
    deadline: Option<Instant>,
}

impl ContextWorkBudget {
    fn with_deadline(deadline: Instant) -> Self {
        Self {
            used: 0,
            deadline: Some(deadline),
        }
    }

    fn check_deadline(&self) -> Result<(), SourceReadError> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Err(SourceReadError::DeadlineExceeded)
        } else {
            Ok(())
        }
    }

    fn check_before_read(&self, size: u64) -> Result<(), u64> {
        if self.used.saturating_add(size) > MAX_CONTEXT_WORK_FILE_BYTES {
            Err(self.used)
        } else {
            Ok(())
        }
    }

    fn charge_after_read(&mut self, actual_bytes: u64) {
        self.used = self.used.saturating_add(actual_bytes);
    }
}

impl SearchReadBudget for ContextWorkBudget {
    fn before_content_read(&mut self, content_length: u64) -> Result<(), SearchReadBudgetError> {
        self.check_deadline()
            .map_err(|_| SearchReadBudgetError::DeadlineExceeded)?;
        self.check_before_read(content_length)
            .map_err(|used| SearchReadBudgetError::WorkLimit { used })
    }

    fn after_content_read(&mut self, actual_bytes: u64) -> Result<(), SearchReadBudgetError> {
        self.charge_after_read(actual_bytes);
        self.check_deadline()
            .map_err(|_| SearchReadBudgetError::DeadlineExceeded)
    }

    fn check_budget_deadline(&mut self) -> Result<(), SearchReadBudgetError> {
        ContextWorkBudget::check_deadline(self).map_err(|_| SearchReadBudgetError::DeadlineExceeded)
    }
}

#[derive(Debug)]
enum SourceReadError {
    Point(PointXrefError),
    /// Typed per-item error from a non-source context item (for example the
    /// relationships item), isolated from sibling items and batch budgets.
    Api(ApiError),
    /// One bounded refs item cannot be represented within the existing refs
    /// item/page byte caps (an item-local error, not a batch budget).
    TooLarge(String),
    WorkLimit(u64),
    DeadlineExceeded,
}

impl From<PointXrefError> for SourceReadError {
    fn from(error: PointXrefError) -> Self {
        SourceReadError::Point(error)
    }
}

impl From<anyhow::Error> for SourceReadError {
    fn from(error: anyhow::Error) -> Self {
        SourceReadError::Point(PointXrefError::from(error))
    }
}

fn read_file_with_budget(
    searcher: &Searcher,
    path: &str,
    budget: Option<&mut ContextWorkBudget>,
) -> Result<(FileMeta, Vec<u8>), SourceReadError> {
    if let Some(budget) = budget.as_deref() {
        budget.check_deadline()?;
    }
    let meta = searcher
        .store()
        .file_by_path(path)
        .map_err(|error| SourceReadError::Point(PointXrefError::from(error)))?
        .ok_or_else(|| {
            SourceReadError::Point(PointXrefError::NotFound(format!("file not found: {path}")))
        })?;
    if let Some(budget) = budget.as_deref() {
        budget
            .check_before_read(meta.content_length)
            .map_err(SourceReadError::WorkLimit)?;
    }
    let bytes = searcher
        .read_file(path)
        .map_err(|error| SourceReadError::Point(PointXrefError::from(error)))?;
    if let Some(budget) = budget {
        budget.charge_after_read(bytes.len() as u64);
        budget.check_deadline()?;
    }
    Ok((meta, bytes))
}

/// Read file text through a per-item cache. A cache miss charges the captured
/// file length against the batch budget before the actual read; a cache hit
/// does not perform or charge a read.
fn file_text_budgeted<'a>(
    searcher: &Searcher,
    cache: &'a mut HashMap<String, String>,
    path: &str,
    budget: Option<&mut ContextWorkBudget>,
) -> Result<&'a str, SourceReadError> {
    if let Some(budget) = budget.as_deref() {
        budget.check_deadline()?;
    }
    if !cache.contains_key(path) {
        let (_meta, bytes) = read_file_with_budget(searcher, path, budget)?;
        cache.insert(
            path.to_string(),
            String::from_utf8_lossy(&bytes).into_owned(),
        );
    }
    Ok(cache.get(path).unwrap())
}

/// Remove one JSON array field and replace it with `[]`, returning its items.
fn take_json_array(value: &mut Value, key: &str) -> Vec<Value> {
    let items = match value.get_mut(key) {
        Some(slot) => slot.take(),
        None => return Vec::new(),
    };
    value[key] = Value::Array(Vec::new());
    items.as_array().cloned().unwrap_or_default()
}

/// Keep a bounded prefix of one JSON array field without repeatedly
/// serializing the whole value. Returns true when items were dropped. The
/// caller must expose that fact (e.g. evidence_partial/origins_truncated);
/// this is not an identity-preserving operation for arbitrary fields.
fn fit_json_array(value: &mut Value, key: &str, items: Vec<Value>, max_bytes: usize) -> bool {
    let mut size = json_size(value);
    let mut kept = Vec::new();
    let mut truncated = false;
    for item in items {
        let item_size = json_size(&item).saturating_add(1);
        if size.saturating_add(item_size) > max_bytes {
            truncated = true;
            break;
        }
        size = size.saturating_add(item_size);
        kept.push(item);
    }
    value[key] = Value::Array(kept);
    truncated
}
/// Upper bound on concurrently executing blocking workers.
const MAX_WORKERS: usize = 64;
/// Readiness disk-check cache TTL. Pool availability is always sampled live.
const READINESS_CACHE_TTL: Duration = Duration::from_millis(1000);

/// Process-local structured admission telemetry (no query text, paths or
/// snapshot data). Fields are sampled independently from atomics; see
/// `docs/api-v1.md` for the counter definitions and sampling caveats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdmissionStats {
    /// `run()` calls that entered the admission wait.
    pub queue_entries_total: u64,
    /// Calls currently waiting for a worker permit.
    pub waiting_now: usize,
    /// Semaphore permits currently available.
    pub available_permits: usize,
    /// Permits currently held from admission through release.
    pub in_flight_now: usize,
    /// Waits that exceeded `queue_timeout` and returned typed `busy`.
    pub queue_timeouts_total: u64,
    /// Waiting futures dropped/cancelled before admission (no blocking work).
    pub queue_cancelled_total: u64,
    /// Waits that ended because the semaphore closed during shutdown.
    pub queue_closed_total: u64,
    /// Calls that acquired a worker permit.
    pub queue_acquired_total: u64,
    /// Sum of wait durations for admitted calls (monotonic ms).
    pub queue_wait_ms_total: u64,
    pub queue_wait_ms_max: u64,
    /// Sum of wait durations for timed-out calls (monotonic ms).
    pub queue_timeout_wait_ms_total: u64,
    pub queue_timeout_wait_ms_max: u64,
    /// Sum of wait durations for calls cancelled while waiting (monotonic ms).
    pub queue_cancelled_wait_ms_total: u64,
    pub queue_cancelled_wait_ms_max: u64,
    /// Sum of wait durations for calls closed during shutdown (monotonic ms).
    pub queue_closed_wait_ms_total: u64,
    pub queue_closed_wait_ms_max: u64,
    /// Blocking workers currently executing (mirrors `/health active_jobs`).
    pub executing_now: usize,
    /// Permits acquired whose blocking work never started (pool acquire
    /// failure or task cancelled before execution).
    pub executions_never_started_total: u64,
    /// Blocking executions that actually began after connection acquisition.
    pub executions_started_total: u64,
    /// Executions that ended successfully/with error/panic (sum of the three).
    /// Cooperative client-cancellation exits are counted separately below and
    /// are never counted as success, error or panic.
    pub executions_finished_total: u64,
    pub executions_succeeded_total: u64,
    pub executions_errored_total: u64,
    pub executions_panicked_total: u64,
    /// Started full-text search executions that stopped at a cooperative
    /// checkpoint because the handler future was dropped/cancelled.
    pub search_cancelled_executions_total: u64,
    /// Admitted full-text search requests whose worker observed cancellation
    /// before heavy work/execution started (after pin/limit/query validation and
    /// with the deadline not yet expired). Never counted as started/finished/
    /// errored or as `search_cancelled_executions_total`.
    pub search_cancelled_before_start_total: u64,
    /// Sum of completed execution durations (monotonic ms; real executions only).
    pub execution_ms_total: u64,
    pub execution_ms_max: u64,
}

#[derive(Debug, Default)]
struct AdmissionMetrics {
    queue_entries: AtomicU64,
    waiting: AtomicUsize,
    queue_timeouts: AtomicU64,
    queue_cancelled: AtomicU64,
    queue_closed: AtomicU64,
    queue_acquired: AtomicU64,
    queue_wait_ms_total: AtomicU64,
    queue_wait_ms_max: AtomicU64,
    queue_timeout_wait_ms_total: AtomicU64,
    queue_timeout_wait_ms_max: AtomicU64,
    queue_cancelled_wait_ms_total: AtomicU64,
    queue_cancelled_wait_ms_max: AtomicU64,
    queue_closed_wait_ms_total: AtomicU64,
    queue_closed_wait_ms_max: AtomicU64,
    in_flight: AtomicUsize,
    executions_never_started: AtomicU64,
    executions_started: AtomicU64,
    executions_finished: AtomicU64,
    executions_succeeded: AtomicU64,
    executions_errored: AtomicU64,
    executions_panicked: AtomicU64,
    search_cancelled_executions: AtomicU64,
    search_cancelled_before_start: AtomicU64,
    execution_ms_total: AtomicU64,
    execution_ms_max: AtomicU64,
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn update_max(counter: &AtomicU64, value: u64) {
    let mut current = counter.load(Ordering::Relaxed);
    while value > current {
        match counter.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(next) => current = next,
        }
    }
}

impl AdmissionMetrics {
    fn snapshot(&self, active_jobs: usize, available_permits: usize) -> AdmissionStats {
        AdmissionStats {
            queue_entries_total: self.queue_entries.load(Ordering::Relaxed),
            waiting_now: self.waiting.load(Ordering::Relaxed),
            available_permits,
            in_flight_now: self.in_flight.load(Ordering::Relaxed),
            queue_timeouts_total: self.queue_timeouts.load(Ordering::Relaxed),
            queue_cancelled_total: self.queue_cancelled.load(Ordering::Relaxed),
            queue_closed_total: self.queue_closed.load(Ordering::Relaxed),
            queue_acquired_total: self.queue_acquired.load(Ordering::Relaxed),
            queue_wait_ms_total: self.queue_wait_ms_total.load(Ordering::Relaxed),
            queue_wait_ms_max: self.queue_wait_ms_max.load(Ordering::Relaxed),
            queue_timeout_wait_ms_total: self.queue_timeout_wait_ms_total.load(Ordering::Relaxed),
            queue_timeout_wait_ms_max: self.queue_timeout_wait_ms_max.load(Ordering::Relaxed),
            queue_cancelled_wait_ms_total: self
                .queue_cancelled_wait_ms_total
                .load(Ordering::Relaxed),
            queue_cancelled_wait_ms_max: self.queue_cancelled_wait_ms_max.load(Ordering::Relaxed),
            queue_closed_wait_ms_total: self.queue_closed_wait_ms_total.load(Ordering::Relaxed),
            queue_closed_wait_ms_max: self.queue_closed_wait_ms_max.load(Ordering::Relaxed),
            executing_now: active_jobs,
            executions_never_started_total: self.executions_never_started.load(Ordering::Relaxed),
            executions_started_total: self.executions_started.load(Ordering::Relaxed),
            executions_finished_total: self.executions_finished.load(Ordering::Relaxed),
            executions_succeeded_total: self.executions_succeeded.load(Ordering::Relaxed),
            executions_errored_total: self.executions_errored.load(Ordering::Relaxed),
            executions_panicked_total: self.executions_panicked.load(Ordering::Relaxed),
            search_cancelled_executions_total: self
                .search_cancelled_executions
                .load(Ordering::Relaxed),
            search_cancelled_before_start_total: self
                .search_cancelled_before_start
                .load(Ordering::Relaxed),
            execution_ms_total: self.execution_ms_total.load(Ordering::Relaxed),
            execution_ms_max: self.execution_ms_max.load(Ordering::Relaxed),
        }
    }
}

mod directory_history_pages;
mod file_history_pages;
mod h2c_search_cancel;
mod retained_http;
mod retained_service;

pub use directory_history_pages::{
    DirectoryHistoryPagesOptions, DEFAULT_DIRECTORY_HISTORY_PAGES_IDLE_TIMEOUT_MS,
    DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_ACTIVE_SESSIONS,
    DEFAULT_DIRECTORY_HISTORY_PAGES_MAX_LIFETIME_MS, DIRECTORY_HISTORY_PAGES_ENDPOINT,
};
pub use file_history_pages::{
    FileHistoryPagesOptions, DEFAULT_FILE_HISTORY_PAGES_IDLE_TIMEOUT_MS,
    DEFAULT_FILE_HISTORY_PAGES_MAX_ACTIVE_SESSIONS, DEFAULT_FILE_HISTORY_PAGES_MAX_LIFETIME_MS,
    FILE_HISTORY_PAGES_ENDPOINT,
};
pub use retained_http::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_router,
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_context_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline_and_budget,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline_and_budget,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router,
};
pub use retained_service::{
    PoolCheckoutLease, PreparedPairRequest, PreparedRequest, RequestGenerationSelector,
    RetainedDirectoryHistoryIdentityMismatch, RetainedDirectoryHistoryPage,
    RetainedDirectoryHistorySessionId, RetainedDirectoryHistorySessionStats, RetainedHistoryPage,
    RetainedHistorySessionId, RetainedHistorySessionStats, RetainedPairResponse, RetainedResponse,
    RetainedService, RetainedServiceError, RetainedServiceOptions, RetainedServiceStatus,
    DEFAULT_RETAINED_SERVICE_MAX_QUEUED_REQUESTS, DEFAULT_RETAINED_SERVICE_QUEUE_TIMEOUT_MS,
    DEFAULT_RETAINED_SERVICE_WORKERS,
};

#[derive(Debug, Clone)]
struct ReadinessCache {
    checked_at: Instant,
    failed_checks: Vec<String>,
}

pub struct AppState {
    pool: Arc<SearcherPool>,
    sem: Arc<Semaphore>,
    workers: usize,
    active_jobs: Arc<AtomicUsize>,
    admission: Arc<AdmissionMetrics>,
    queue_timeout: Duration,
    /// Cooperative full-text search execution deadline, distinct from queue
    /// waiting. `GET /api/v1/search`, opt-in `/api/v1/search/ast` and opt-in
    /// `/api/v1/search/literal` use it.
    search_deadline: Duration,
    /// Candidate planner budget for the opt-in AST search path; defaults to
    /// [`DEFAULT_AST_PLANNER_BUDGET`] and is injectable in tests.
    ast_planner_budget: AstPlannerBudget,
    cors_enabled: bool,
    static_dir: Option<PathBuf>,
    /// Fixed operator-authorized local repository root for the history API.
    /// `None` falls back only to a non-empty `root` explicitly recorded in the
    /// immutable generation manifest (never cwd or another inferred path).
    history_repo_root: Option<PathBuf>,
    /// Operator-configured fixed snapshot pair for `GET /api/v1/file/diff`.
    /// Captured once at startup from the loaded serving (`new`) pool and an
    /// explicitly loaded retained (`old`) pool; never re-read from CURRENT.
    file_diff_pair: Option<Arc<FileDiffPair>>,
    /// Opt-in process-local sessions for `GET /api/v1/file/history/pages`.
    /// `None` keeps the route disabled with typed
    /// `file_history_pages_unavailable`.
    file_history_pages: Option<Arc<file_history_pages::FileHistoryPageStore>>,
    /// Opt-in process-local sessions for `GET /api/v1/directory/history/pages`.
    /// `None` keeps the route disabled with typed
    /// `directory_history_pages_unavailable`.
    directory_history_pages: Option<Arc<directory_history_pages::DirectoryHistoryPageStore>>,
    /// Explicit embedder opt-in for `GET /api/v1/file/mount-history` (#262).
    /// `None` means the route is not registered at all (default router/CLI
    /// serve behavior is unchanged). When `Some`, the captured fixed snapshot
    /// id and caller-authorized mount→local Git root list are immutable for the
    /// lifetime of the router and are never request-selectable.
    mount_file_history: Option<Arc<MountFileHistoryConfig>>,
    /// Explicit embedder or loopback-only CLI opt-in for
    /// `GET /api/v1/file/mount-blame` (#283/#285). Independent from
    /// `mount_file_history` roots/configuration; `None` means the route is not
    /// registered at all.
    mount_file_blame: Option<Arc<MountFileBlameConfig>>,
    /// Explicit embedder opt-in for the independent #292
    /// `GET /api/v1/file/mount-diff` adapter. Captures the fixed old/new pool
    /// pair and one shared caller-authorized mount→local Git root mapping;
    /// `None` keeps the route unregistered and unadvertised.
    mount_file_diff: Option<Arc<MountFileDiffConfig>>,
    /// Explicit operator opt-in for the loopback-only #108 substring route
    /// `GET /api/v1/symbols/name-substring`. `false` keeps the route disabled
    /// with typed `symbol_name_substring_unavailable`.
    symbol_name_substring: bool,
    /// Explicit operator opt-in for the loopback-only #118 qualified route
    /// `GET /api/v1/symbols/name-qualified`. `false` keeps the route disabled
    /// with typed `symbol_name_qualified_unavailable`.
    symbol_name_qualified: bool,
    /// Explicit operator opt-in for the loopback-only #120 descendant route
    /// `GET /api/v1/tree/descendants`. `false` keeps the route disabled with
    /// typed `tree_descendant_unavailable`.
    tree_descendants: bool,
    readiness_cache: Mutex<Option<ReadinessCache>>,
}

/// Fixed embedder opt-in configuration for the independent #262
/// `GET /api/v1/file/mount-history` adapter. It is constructed once from an
/// already-loaded fixed snapshot pool identity plus the caller-authorized
/// captured mount→local Git root mapping, so requests can never choose a
/// repository, mount, project, commit, revision, or alternate root.
#[derive(Debug, Clone)]
struct MountFileHistoryConfig {
    fixed_snapshot_id: String,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
}

/// Independent explicit embedder / loopback-only CLI opt-in configuration for
/// the #283/#285 `GET /api/v1/file/mount-blame` adapter. It captures the fixed loaded
/// snapshot id and its own complete caller-authorized mount→local Git root
/// mapping; it is never shared with `MountFileHistoryConfig`.
#[derive(Debug, Clone)]
struct MountFileBlameConfig {
    fixed_snapshot_id: String,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
}

/// Fixed two-snapshot pair plus one shared authorization list for the
/// independent #292 `GET /api/v1/file/mount-diff` adapter. The old pool stays
/// alive inside this configuration (and its read-only reader lease with it),
/// while the new pool is the serving AppState pool; both snapshot ids and the
/// authorized roots are immutable for the router lifetime and never read from
/// CURRENT, re-derived from requests or exposed in capabilities/errors.
struct MountFileDiffConfig {
    old_snapshot_id: String,
    new_snapshot_id: String,
    old_pool: Arc<SearcherPool>,
    /// True only when the constructor received the exact same loaded pool Arc
    /// for both ends (identity, never display-pin equality): the already
    /// acquired serving Searcher is then reused for both ends instead of a
    /// second checkout from the same pool. Distinct fixed pools with equal
    /// generation labels stay independent and must each be acquired.
    old_pool_is_serving_pool: bool,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
}

/// Fixed two-snapshot pair for the pinned single-file diff route. The old
/// retained pool stays alive inside the pair so its read-only reader lease is
/// held for the server lifetime; both snapshot ids and manifests are captured
/// at startup and never refreshed from CURRENT.
struct FileDiffPair {
    old_snapshot_id: String,
    new_snapshot_id: String,
    old_manifest: Value,
    new_manifest: Value,
    _old_pool: Arc<SearcherPool>,
}

type Shared = Arc<AppState>;

impl AppState {
    #[cfg(test)]
    fn with_timeout(pool: Arc<SearcherPool>, workers: usize, queue_timeout: Duration) -> Arc<Self> {
        Self::with_options(
            pool,
            workers,
            Some(queue_timeout),
            false,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            false,
            false,
            None,
            None,
            None,
        )
    }

    #[cfg(test)]
    fn with_limits(
        pool: Arc<SearcherPool>,
        workers: usize,
        queue_timeout: Duration,
        search_deadline: Duration,
    ) -> Arc<Self> {
        Self::with_options(
            pool,
            workers,
            Some(queue_timeout),
            false,
            None,
            None,
            Some(search_deadline),
            None,
            None,
            None,
            None,
            false,
            false,
            false,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_options(
        pool: Arc<SearcherPool>,
        workers: usize,
        queue_timeout: Option<Duration>,
        cors_enabled: bool,
        static_dir: Option<PathBuf>,
        history_repo_root: Option<PathBuf>,
        search_deadline: Option<Duration>,
        ast_planner_budget: Option<AstPlannerBudget>,
        file_diff_pair: Option<Arc<FileDiffPair>>,
        file_history_pages: Option<Arc<file_history_pages::FileHistoryPageStore>>,
        directory_history_pages: Option<Arc<directory_history_pages::DirectoryHistoryPageStore>>,
        symbol_name_substring: bool,
        symbol_name_qualified: bool,
        tree_descendants: bool,
        mount_file_history: Option<Arc<MountFileHistoryConfig>>,
        mount_file_blame: Option<Arc<MountFileBlameConfig>>,
        mount_file_diff: Option<Arc<MountFileDiffConfig>>,
    ) -> Arc<Self> {
        let queue_timeout = queue_timeout.unwrap_or_else(|| {
            let ms = std::env::var("OPENXREF_QUEUE_TIMEOUT_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(10_000)
                .clamp(1, 300_000);
            Duration::from_millis(ms)
        });
        let workers = workers.clamp(1, MAX_WORKERS).min(pool.workers().max(1));
        Arc::new(Self {
            pool,
            sem: Arc::new(Semaphore::new(workers)),
            workers,
            active_jobs: Arc::new(AtomicUsize::new(0)),
            admission: Arc::new(AdmissionMetrics::default()),
            queue_timeout,
            search_deadline: search_deadline
                .unwrap_or_else(|| Duration::from_millis(DEFAULT_SEARCH_EXECUTION_DEADLINE_MS)),
            ast_planner_budget: ast_planner_budget.unwrap_or(DEFAULT_AST_PLANNER_BUDGET),
            cors_enabled,
            static_dir,
            history_repo_root,
            file_diff_pair,
            file_history_pages,
            directory_history_pages,
            symbol_name_substring,
            symbol_name_qualified,
            tree_descendants,
            mount_file_history,
            mount_file_blame,
            mount_file_diff,
            readiness_cache: Mutex::new(None),
        })
    }

    /// Snapshot the process-local admission counters. This is a diagnostic
    /// read of independent atomics, not a linearizable point-in-time view.
    pub fn admission_stats(&self) -> AdmissionStats {
        let active = self.active_jobs.load(Ordering::Relaxed);
        let available = self.sem.available_permits();
        self.admission.snapshot(active, available)
    }
}

struct WaitGuard {
    metrics: Arc<AdmissionMetrics>,
    started: Instant,
    settled: bool,
}

impl WaitGuard {
    fn start(metrics: Arc<AdmissionMetrics>) -> Self {
        metrics.queue_entries.fetch_add(1, Ordering::Relaxed);
        metrics.waiting.fetch_add(1, Ordering::Relaxed);
        Self {
            metrics,
            started: Instant::now(),
            settled: false,
        }
    }

    fn record_wait(&self, total: &AtomicU64, max: &AtomicU64) -> u64 {
        let ms = elapsed_ms(self.started);
        total.fetch_add(ms, Ordering::Relaxed);
        update_max(max, ms);
        ms
    }

    fn acquired(mut self) {
        self.settled = true;
        self.metrics.waiting.fetch_sub(1, Ordering::Relaxed);
        self.metrics.queue_acquired.fetch_add(1, Ordering::Relaxed);
        self.metrics.in_flight.fetch_add(1, Ordering::Relaxed);
        self.record_wait(
            &self.metrics.queue_wait_ms_total,
            &self.metrics.queue_wait_ms_max,
        );
    }

    fn timeout(mut self) {
        self.settled = true;
        self.metrics.waiting.fetch_sub(1, Ordering::Relaxed);
        self.metrics.queue_timeouts.fetch_add(1, Ordering::Relaxed);
        self.record_wait(
            &self.metrics.queue_timeout_wait_ms_total,
            &self.metrics.queue_timeout_wait_ms_max,
        );
    }

    fn closed(mut self) {
        self.settled = true;
        self.metrics.waiting.fetch_sub(1, Ordering::Relaxed);
        self.metrics.queue_closed.fetch_add(1, Ordering::Relaxed);
        self.record_wait(
            &self.metrics.queue_closed_wait_ms_total,
            &self.metrics.queue_closed_wait_ms_max,
        );
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if !self.settled {
            // The async `run` future was dropped/cancelled while waiting for
            // a permit; no blocking work has been spawned yet.
            self.metrics.waiting.fetch_sub(1, Ordering::Relaxed);
            self.metrics.queue_cancelled.fetch_add(1, Ordering::Relaxed);
            self.record_wait(
                &self.metrics.queue_cancelled_wait_ms_total,
                &self.metrics.queue_cancelled_wait_ms_max,
            );
        }
    }
}

/// Holds an admitted permit and keeps the explicit `in_flight_now` gauge in
/// sync with the permit lifetime, including tasks cancelled before execution.
struct PermitGuard {
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    metrics: Arc<AdmissionMetrics>,
}

impl PermitGuard {
    fn new(permit: tokio::sync::OwnedSemaphorePermit, metrics: Arc<AdmissionMetrics>) -> Self {
        Self {
            permit: Some(permit),
            metrics,
        }
    }
}

impl Drop for PermitGuard {
    fn drop(&mut self) {
        // Settle the gauge before the semaphore permit becomes visible to a
        // new request. Independent atomics are still not a linearizable
        // snapshot; see docs/api-v1.md. Releasing the permit last also means
        // a newly admitted request cannot observe a stale in_flight count
        // from this request when it increments its own.
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
        drop(self.permit.take());
    }
}

/// Owns one admitted request's pooled connection and admission permit.
///
/// The pooled connection must be returned to the pool *before* the admission
/// permit is released. Otherwise a new request can acquire the permit and
/// call `pool.acquire()` while the previous request's store has not yet been
/// pushed back, which produces an avoidable internal `no idle connection`
/// error even though the permit accounting is correct. The explicit `Drop`
/// implementation enforces this ordering on success, error and panic-unwind
/// paths without holding any extra lock across execution.
struct AdmittedLease {
    searcher: Option<xref_index::search::PooledSearcher>,
    permit: Option<PermitGuard>,
}

impl AdmittedLease {
    fn new(searcher: xref_index::search::PooledSearcher, permit: PermitGuard) -> Self {
        Self {
            searcher: Some(searcher),
            permit: Some(permit),
        }
    }

    fn searcher(&self) -> &Searcher {
        self.searcher
            .as_ref()
            .expect("admitted lease owns a pooled searcher")
    }
}

impl Drop for AdmittedLease {
    fn drop(&mut self) {
        // 1) Push the store back into the pool first.
        drop(self.searcher.take());
        #[cfg(test)]
        lease_test_hook::run_after_store_return();
        // 2) Only then release the admission permit (and settle in_flight).
        drop(self.permit.take());
    }
}

#[cfg(test)]
mod lease_test_hook {
    use std::cell::RefCell;

    thread_local! {
        static AFTER_STORE_RETURN: RefCell<Option<Box<dyn FnOnce()>>> =
            const { RefCell::new(None) };
    }

    /// Test-only, thread-local hook installed by a blocking worker closure.
    /// It runs after the pooled searcher is returned and before the admission
    /// permit is released. Never compiled into production binaries.
    pub(super) fn install(hook: Box<dyn FnOnce()>) {
        AFTER_STORE_RETURN.with(|slot| {
            *slot.borrow_mut() = Some(hook);
        });
    }

    pub(super) fn run_after_store_return() {
        let hook = AFTER_STORE_RETURN.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// Process-local cooperative cancellation flag shared by one full-text HTTP
/// search handler future and its blocking worker. It is set only when the
/// handler future is dropped (for example by a transport that observes stream
/// reset), and read at the existing search checkpoints. It never aborts
/// `spawn_blocking` or releases the pooled store/permit early.
#[derive(Debug, Clone, Default)]
struct SearchCancelFlag {
    cancelled: Arc<AtomicBool>,
}

impl SearchCancelFlag {
    #[allow(dead_code)] // ownership core is armed only when a transport supplies a deterministic signal
    fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Drop guard held across the `v1_search` handler `.await`: dropping the
/// handler future flips the shared flag; normal response completion drops it
/// only after the worker result has already been produced/counted.
#[allow(dead_code)] // transport-blocked ownership core; exercised by cfg(test) deterministic tests
struct SearchCancelOnDrop {
    flag: SearchCancelFlag,
}

impl SearchCancelOnDrop {
    #[allow(dead_code)]
    fn new(flag: SearchCancelFlag) -> Self {
        Self { flag }
    }
}

impl Drop for SearchCancelOnDrop {
    fn drop(&mut self) {
        self.flag.cancel();
    }
}

/// Typed internal cooperative-search cancellation marker. Never emitted as a
/// successful response or as a deadline/internal error: the handler future is
/// already gone when the flag is set; metrics record it separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SearchCancelled;

impl std::fmt::Display for SearchCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("full-text search cancelled cooperatively at the next checkpoint")
    }
}

impl std::error::Error for SearchCancelled {}

/// Typed early cooperative cancellation marker: cancellation was observed
/// after pin/limit validation but before parse/regex compile/planning/posting
/// work started. Counted as admitted-but-not-started, never as a running
/// execution cancellation or an internal/504 error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SearchCancelledBeforeStart;

impl std::fmt::Display for SearchCancelledBeforeStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("full-text search cancelled before search work started")
    }
}

impl std::error::Error for SearchCancelledBeforeStart {}

/// Stop cause recorded at the first checkpoint that actually returns true.
/// Fixed priority at one checkpoint: an already-expired wall deadline wins
/// over the cancellation flag. A deadline stop followed by a later flag change
/// is therefore never rewritten; independent errors are never rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchStopCause {
    Deadline,
    Cancelled,
}

fn map_search_checkpoint_error(
    stop_cause: Option<SearchStopCause>,
    error: anyhow::Error,
) -> anyhow::Error {
    if error.downcast_ref::<SearchDeadlineExceeded>().is_some()
        && stop_cause == Some(SearchStopCause::Cancelled)
    {
        anyhow::Error::new(SearchCancelled)
    } else {
        error
    }
}

#[cfg(test)]
mod search_disconnect_test_hook {
    use super::SearchCancelFlag;
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Mutex, OnceLock};

    struct Gate {
        skip: usize,
        seen: usize,
        entered: Sender<(usize, Option<SearchCancelFlag>)>,
        release: Receiver<()>,
    }

    struct PrestartGate {
        entered: Sender<Option<SearchCancelFlag>>,
        release: Receiver<()>,
    }

    fn active() -> &'static Mutex<HashMap<String, Gate>> {
        static ACTIVE: OnceLock<Mutex<HashMap<String, Gate>>> = OnceLock::new();
        ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn prestart_active() -> &'static Mutex<HashMap<String, PrestartGate>> {
        static ACTIVE: OnceLock<Mutex<HashMap<String, PrestartGate>>> = OnceLock::new();
        ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Deterministically block the admitted search worker before execution
    /// starts, after lease acquisition (granted) but before heavy search work.
    pub(super) fn install_prestart(
        query: &str,
    ) -> (Receiver<Option<SearchCancelFlag>>, Sender<()>) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        prestart_active().lock().unwrap().insert(
            query.to_string(),
            PrestartGate {
                entered: entered_tx,
                release: release_rx,
            },
        );
        (entered_rx, release_tx)
    }

    pub(super) fn on_prestart(query: &str, cancel: &SearchCancelFlag) {
        let gate = prestart_active().lock().unwrap().remove(query);
        if let Some(gate) = gate {
            let _ = gate.entered.send(Some(cancel.clone()));
            let _ = gate.release.recv();
        }
    }

    /// Test-only, cfg(test)-compiled checkpoint gate. No production debug
    /// endpoint or release-build hook is added. Gates are keyed by their
    /// unique test query so concurrent tests never interfere. `skip` lets a
    /// deterministic test block at a later checkpoint after real scanning has
    /// already progressed (0 = first checkpoint).
    pub(super) fn install(
        query: &str,
    ) -> (Receiver<(usize, Option<SearchCancelFlag>)>, Sender<()>) {
        install_after(query, 0)
    }

    pub(super) fn install_after(
        query: &str,
        skip: usize,
    ) -> (Receiver<(usize, Option<SearchCancelFlag>)>, Sender<()>) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        active().lock().unwrap().insert(
            query.to_string(),
            Gate {
                skip,
                seen: 0,
                entered: entered_tx,
                release: release_rx,
            },
        );
        (entered_rx, release_tx)
    }

    pub(super) fn on_checkpoint(query: &str, cancel: Option<&SearchCancelFlag>) {
        let gate = {
            let mut map = active().lock().unwrap();
            match map.get_mut(query) {
                Some(gate) if gate.seen < gate.skip => {
                    gate.seen += 1;
                    None
                }
                Some(_) => map.remove(query),
                None => None,
            }
        };
        if let Some(gate) = gate {
            let checkpoint_number = gate.seen + 1;
            let _ = gate.entered.send((checkpoint_number, cancel.cloned()));
            let _ = gate.release.recv();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutionOutcome {
    Success,
    Error,
    Panic,
    Cancelled,
}

/// Tracks an actually-started blocking execution, including panics. The guard
/// is created only after a pooled connection is acquired and `f` is about to
/// run, so connection-acquire failures never inject zero-ms execution samples.
struct ExecutionGuard {
    active: Arc<AtomicUsize>,
    metrics: Arc<AdmissionMetrics>,
    started: Instant,
    outcome: Option<ExecutionOutcome>,
}

impl ExecutionGuard {
    fn start(active: Arc<AtomicUsize>, metrics: Arc<AdmissionMetrics>) -> Self {
        active.fetch_add(1, Ordering::Relaxed);
        metrics.executions_started.fetch_add(1, Ordering::Relaxed);
        Self {
            active,
            metrics,
            started: Instant::now(),
            outcome: None,
        }
    }

    fn finish(mut self, outcome: ExecutionOutcome) {
        self.outcome = Some(outcome);
        // Drop records counters and releases the active gauge.
    }
}

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        let outcome = self.outcome.unwrap_or(ExecutionOutcome::Panic);
        if outcome == ExecutionOutcome::Cancelled {
            // Independent cooperative-cancellation counter: never counted as
            // success/error/panic and never included in execution duration or
            // `executions_finished_total` (preserving existing metrics for all
            // normal/error/other-route executions).
            self.metrics
                .search_cancelled_executions
                .fetch_add(1, Ordering::Relaxed);
            self.active.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        let ms = elapsed_ms(self.started);
        match outcome {
            ExecutionOutcome::Success => {
                self.metrics
                    .executions_succeeded
                    .fetch_add(1, Ordering::Relaxed);
            }
            ExecutionOutcome::Error => {
                self.metrics
                    .executions_errored
                    .fetch_add(1, Ordering::Relaxed);
            }
            ExecutionOutcome::Panic => {
                self.metrics
                    .executions_panicked
                    .fetch_add(1, Ordering::Relaxed);
            }
            ExecutionOutcome::Cancelled => unreachable!("handled above"),
        }
        self.metrics
            .executions_finished
            .fetch_add(1, Ordering::Relaxed);
        self.metrics
            .execution_ms_total
            .fetch_add(ms, Ordering::Relaxed);
        update_max(&self.metrics.execution_ms_max, ms);
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Run `f` on a bounded blocking worker with a pooled read-only connection.
async fn run<T, F>(st: &AppState, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Searcher) -> Result<T, ApiError> + Send + 'static,
{
    run_with_prestart(st, |_| Ok(()), move |searcher, ()| f(searcher)).await
}

/// Shared admission/lease/execution worker. `prestart` runs after a pooled
/// store lease is acquired but before `ExecutionGuard::start`; a typed
/// `search_cancelled_before_start` result is counted independently and never
/// enters started/finished/errored or duration samples. Other prestart errors
/// still start/finish an errored execution to preserve the existing error
/// metrics contract; generic callers pass a no-op prestart.
async fn run_with_prestart<P, T, G, F>(st: &AppState, prestart: G, f: F) -> Result<T, ApiError>
where
    P: Send + 'static,
    T: Send + 'static,
    G: FnOnce(&Searcher) -> Result<P, ApiError> + Send + 'static,
    F: FnOnce(&Searcher, P) -> Result<T, ApiError> + Send + 'static,
{
    let wait = WaitGuard::start(Arc::clone(&st.admission));
    let raw_permit =
        match tokio::time::timeout(st.queue_timeout, st.sem.clone().acquire_owned()).await {
            Ok(Ok(permit)) => {
                wait.acquired();
                permit
            }
            Ok(Err(_)) => {
                wait.closed();
                return Err(ApiError::internal("server shutting down".into()));
            }
            Err(_) => {
                wait.timeout();
                return Err(ApiError::busy(format!(
                    "query queue exceeded {} ms",
                    st.queue_timeout.as_millis()
                )));
            }
        };
    let permit = PermitGuard::new(raw_permit, Arc::clone(&st.admission));
    let pool = Arc::clone(&st.pool);
    let active = Arc::clone(&st.active_jobs);
    let metrics = Arc::clone(&st.admission);
    let join_metrics = Arc::clone(&st.admission);
    let join = tokio::task::spawn_blocking(move || {
        let permit = permit;
        let searcher = match pool.acquire() {
            Some(searcher) => searcher,
            None => {
                // Permit admitted, but no connection was available: this is
                // not an execution and must not enter duration samples.
                metrics
                    .executions_never_started
                    .fetch_add(1, Ordering::Relaxed);
                drop(permit);
                return Err(ApiError::internal("no idle connection".into()));
            }
        };
        let lease = AdmittedLease::new(searcher, permit);
        let pre =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| prestart(lease.searcher())));
        let value = match pre {
            Ok(Ok(value)) => value,
            Ok(Err(error)) if error.code == "search_cancelled_before_start" => {
                metrics
                    .search_cancelled_before_start
                    .fetch_add(1, Ordering::Relaxed);
                drop(lease);
                return Err(error);
            }
            Ok(Err(error)) => {
                let execution = ExecutionGuard::start(active, metrics);
                execution.finish(ExecutionOutcome::Error);
                drop(lease);
                return Err(error);
            }
            Err(payload) => {
                let execution = ExecutionGuard::start(active, metrics);
                execution.finish(ExecutionOutcome::Panic);
                drop(lease);
                std::panic::resume_unwind(payload);
            }
        };
        let execution = ExecutionGuard::start(active, metrics);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(lease.searcher(), value)));
        match outcome {
            Ok(Ok(value)) => {
                execution.finish(ExecutionOutcome::Success);
                drop(lease);
                Ok(value)
            }
            Ok(Err(error)) => {
                let outcome = if error.code == "search_cancelled" {
                    ExecutionOutcome::Cancelled
                } else {
                    ExecutionOutcome::Error
                };
                execution.finish(outcome);
                drop(lease);
                Err(error)
            }
            Err(payload) => {
                execution.finish(ExecutionOutcome::Panic);
                drop(lease);
                std::panic::resume_unwind(payload)
            }
        }
    });
    join.await.map_err(|e| {
        if e.is_cancelled() {
            join_metrics
                .executions_never_started
                .fetch_add(1, Ordering::Relaxed);
        }
        ApiError::internal(format!("worker failed: {e}"))
    })?
}

/// Clamp a requested worker count to what the pool can actually serve.
pub fn effective_workers(requested: usize, available: usize) -> usize {
    requested.clamp(1, MAX_WORKERS).min(available.max(1))
}

pub struct ServerOptions {
    /// Explicit operator-authorized local repository root (`--root`) for the
    /// read-only file history and blame endpoints. `None` means no explicit
    /// override: each request falls back to the **loaded generation's**
    /// non-empty manifest `root` (same snapshot, no pre-read CURRENT), and
    /// fails closed with `history_repository_unavailable` without running Git
    /// when absent. Other routes' startup/serving stays compatible.
    pub root: Option<PathBuf>,
    pub index_dir: PathBuf,
    pub static_dir: Option<PathBuf>,
    pub port: u16,
    pub bind: String,
    pub workers: usize,
    /// Explicit retained generation to load read-only instead of CURRENT.
    /// Missing/incompatible generations fail startup; CURRENT is never edited.
    pub snapshot: Option<String>,
    /// Operator opt-in for `GET /api/v1/file/diff`: load this retained
    /// generation read-only as the fixed `old` snapshot, while the serving
    /// snapshot (`CURRENT`, or `snapshot` when explicitly selected) is `new`.
    /// `None` keeps the diff route disabled with typed `file_diff_unavailable`.
    pub file_diff_old_snapshot: Option<String>,
    /// Explicit operator opt-in for `GET /api/v1/file/history/pages`.
    /// `false` keeps the route disabled with typed
    /// `file_history_pages_unavailable`; when enabled, `serve()` requires a
    /// loopback bind address and refuses non-loopback startup.
    pub file_history_pages: bool,
    /// Explicit operator opt-in for `GET /api/v1/directory/history/pages`.
    /// `false` keeps the route disabled with typed
    /// `directory_history_pages_unavailable`; when enabled, `serve()` requires
    /// a loopback bind address and refuses non-loopback startup.
    pub directory_history_pages: bool,
    /// Explicit operator opt-in for the loopback-only #108 route
    /// `GET /api/v1/symbols/name-substring`. `false` keeps the route disabled
    /// with typed `symbol_name_substring_unavailable`; when enabled, `serve()`
    /// requires a loopback bind address and refuses non-loopback startup
    /// before opening any index pool/router.
    pub symbol_name_substring: bool,
    /// Explicit operator opt-in for the loopback-only #118 route
    /// `GET /api/v1/symbols/name-qualified`. `false` keeps the route disabled
    /// with typed `symbol_name_qualified_unavailable`; when enabled, `serve()`
    /// requires a loopback bind address and refuses non-loopback startup
    /// before opening any index pool/router.
    pub symbol_name_qualified: bool,
    /// Explicit operator opt-in for the loopback-only #120 route
    /// `GET /api/v1/tree/descendants`. `false` keeps the route disabled with
    /// typed `tree_descendant_unavailable`; when enabled, `serve()` requires
    /// a loopback bind address and refuses non-loopback startup before
    /// opening any index pool/router.
    pub tree_descendants: bool,
    /// Explicit operator opt-in for #182 loopback-only h2c HTTP/2 prior
    /// knowledge serving with per-stream `RST_STREAM(CANCEL)` cooperative
    /// cancellation for `GET /api/v1/search` only. `false` keeps the unchanged
    /// default HTTP/1 `axum::serve` transport; when enabled, `serve()` requires
    /// a loopback bind address and refuses non-loopback startup before opening
    /// any index pool/router. Other routes keep normal behavior (no cancel).
    pub h2c_search_cancel: bool,
    /// Explicit operator-authorized mount→local Git root list for the
    /// loopback-only opt-in `GET /api/v1/file/mount-history` route (#266).
    /// Empty keeps the route unregistered (default CLI `serve()` still returns
    /// 404 without `static_dir` or the existing SPA static fallback with one).
    /// When non-empty, every mapping entry must be a normalized
    /// workspace-relative mount key plus a platform-absolute local directory
    /// path, duplicates are rejected, and `serve()` refuses non-loopback binds
    /// before opening any index pool/router. Requests may only supply
    /// `snapshot_id`, `path` and the bounded #70 history options; unmapped
    /// mounts/paths fail closed and no root is ever derived from `--root`,
    /// CURRENT, HEAD, cwd, manifest revisions/names or request parameters.
    pub mount_history_roots: Vec<AuthorizedMountRoot>,
    /// Explicit operator-authorized mount→local Git root list for the
    /// loopback-only opt-in `GET /api/v1/file/mount-blame` route (#285/#283).
    /// Empty keeps the route unregistered (default CLI `serve()` still returns
    /// 404 without `static_dir` or the existing SPA static fallback with one).
    /// This list is completely independent from `mount_history_roots`: history
    /// flags never authorize blame and blame flags never authorize history,
    /// though the same mount may be explicitly present in both lists. When
    /// non-empty, mappings use the same normalized workspace-relative mount
    /// key/platform-absolute root structural rules, duplicates are rejected,
    /// and `serve()` refuses non-loopback binds before opening any index
    /// pool/router. Requests can only supply snapshot_id/path/start_line/
    /// end_line with fixed #283/#281 budgets; unmapped/wrong roots fail closed
    /// typed before Git and no root is ever derived from --root/CURRENT/HEAD/
    /// cwd/manifest revisions or request parameters.
    pub mount_blame_roots: Vec<AuthorizedMountRoot>,
    /// Explicit old fixed snapshot generation for the loopback-only opt-in
    /// `GET /api/v1/file/mount-diff` route (#294). Must be paired with an
    /// explicit non-empty `snapshot` serving generation and non-empty
    /// `mount_diff_roots`; there is no implicit CURRENT/old fallback.
    pub mount_diff_old_snapshot: Option<String>,
    /// Independent operator-authorized mount→local Git root list for the
    /// loopback-only opt-in `GET /api/v1/file/mount-diff` route (#294). Empty
    /// leaves the route unregistered; separate from history/blame root lists
    /// (same mount must be explicitly authorized in each list).
    pub mount_diff_roots: Vec<AuthorizedMountRoot>,
    /// Exact origins allowed for cross-origin requests. Empty = CORS off.
    pub cors_origins: Vec<String>,
}

/// Build the axum app. Exposed for tests.
pub fn router(pool: Arc<SearcherPool>, static_dir: Option<PathBuf>) -> Router {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    router_with_workers(pool, static_dir, workers, Vec::new())
}

pub fn router_with_workers(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
) -> Router {
    router_with_workers_and_limits(pool, static_dir, workers, cors_origins, None, None)
}

/// Build the axum app with an explicit fixed local repository root authorized
/// for read-only file history. The HTTP request can never select or override
/// this root; `None` uses the loaded generation manifest's captured `root`.
pub fn router_with_workers_and_history_root(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
) -> Router {
    router_with_workers_and_limits(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
    )
}

/// Build the axum app with an operator-configured fixed snapshot pair for
/// `GET /api/v1/file/diff`: `pool` is the serving `new` snapshot and `old_pool`
/// is a loaded retained `old` generation (callers serving the fixed pair
/// should load both ends with reader leases; `serve()` enforces required
/// leases fail-closed). `None` keeps the diff route disabled while all existing
/// routes behave as before.
pub fn router_with_workers_and_file_diff_pair(
    pool: Arc<SearcherPool>,
    old_pool: Option<Arc<SearcherPool>>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        old_pool,
        None,
        None,
        false,
        false,
        false,
    )
}

/// Build the axum app with an explicitly constructed paged file-history store
/// (`GET /api/v1/file/history/pages`). This is the programmatic-equivalent
/// explicit opt-in to `--file-history-pages`; `None` keeps the route disabled
/// with typed `file_history_pages_unavailable`. Callers embedding the router
/// on a network listener are responsible for applying the same loopback-only
/// access boundary as `serve()`.
pub fn router_with_workers_and_file_history_pages(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    file_history_pages: Option<FileHistoryPagesOptions>,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        file_history_pages,
        None,
        false,
        false,
        false,
    )
}

/// Build the axum app with an explicitly constructed paged directory-history
/// store (`GET /api/v1/directory/history/pages`). This is the
/// programmatic-equivalent explicit opt-in to `--directory-history-pages`;
/// `None` keeps the route disabled with typed
/// `directory_history_pages_unavailable`. Callers embedding the router on a
/// network listener are responsible for applying the same loopback-only access
/// boundary as `serve()`.
pub fn router_with_workers_and_directory_history_pages(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    directory_history_pages: Option<DirectoryHistoryPagesOptions>,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        directory_history_pages,
        false,
        false,
        false,
    )
}

/// Build the axum app with both paged-history stores explicitly configured.
/// File and directory session identifiers are type-bound and cannot cross-use;
/// each store has its own capacity, TTLs and budgets. `None` on either side
/// keeps that route disabled with its typed unavailable error. The same
/// loopback-only listener requirement as `serve()` applies to embedders.
pub fn router_with_workers_and_paged_histories(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    file_history_pages: Option<FileHistoryPagesOptions>,
    directory_history_pages: Option<DirectoryHistoryPagesOptions>,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        file_history_pages,
        directory_history_pages,
        false,
        false,
        false,
    )
}

/// Build the axum app with explicit opt-in for the loopback-only #108 literal
/// symbol-name substring route (`GET /api/v1/symbols/name-substring`). This is
/// the programmatic-equivalent explicit opt-in to `--symbol-name-substring`;
/// `false` keeps the route disabled with typed
/// `symbol_name_substring_unavailable`. Callers embedding the router on a
/// network listener are responsible for applying the same loopback-only
/// access boundary as `serve()`.
pub fn router_with_workers_and_symbol_name_substring(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    symbol_name_substring: bool,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        None,
        symbol_name_substring,
        false,
        false,
    )
}

/// Build the axum app with explicit opt-in for the loopback-only #118 qualified
/// symbol exact route (`GET /api/v1/symbols/name-qualified`). This is the
/// programmatic-equivalent explicit opt-in to `--symbol-name-qualified`;
/// `false` keeps the route disabled with typed
/// `symbol_name_qualified_unavailable`. Callers embedding the router on a
/// network listener are responsible for applying the same loopback-only
/// access boundary as `serve()`.
pub fn router_with_workers_and_symbol_name_qualified(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    symbol_name_qualified: bool,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        None,
        false,
        symbol_name_qualified,
        false,
    )
}

/// Build the axum app with explicit opt-in for the loopback-only #120
/// recursive descendant-directory route (`GET /api/v1/tree/descendants`).
/// This is the programmatic-equivalent explicit opt-in to `--tree-descendants`;
/// `false` keeps the route disabled with typed `tree_descendant_unavailable`.
/// Callers embedding the router on a network listener are responsible for
/// applying the same loopback-only access boundary as `serve()`.
pub fn router_with_workers_and_tree_descendants(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    tree_descendants: bool,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
        tree_descendants,
    )
}

/// Build the axum app with the explicit embedder opt-in for the independent
/// fixed-snapshot single-authorized-mount file history route
/// `GET /api/v1/file/mount-history` (#262).
///
/// `pool` must already be loaded from one immutable fixed snapshot (never a
/// live CURRENT re-read per request); the constructor captures that loaded
/// snapshot id once. `authorized_mount_roots` is the complete caller-authorized
/// captured mount identity→local Git worktree root mapping; requests can only
/// provide `snapshot_id`, `path` and the bounded #70 history options, never a
/// root, mount, project, commit or revision. Every root check and provenance
/// validation is delegated to #261
/// `recent_mount_file_history_for_snapshot` before any Git child process runs.
///
/// The route is registered with GET plus an explicit HEAD 405/Allow: GET and
/// is absent from the default router, default CLI `serve()` (no
/// `--mount-history-root`), retained HTTP adapters and existing constructors.
/// The CLI/`serve()` opt-in (#266) builds the same router through
/// [`router_with_workers_settings_with_mount_history`] with a non-empty
/// explicit mapping and loopback validation. Without a configured
/// `static_dir` the default router returns 404 for this unregistered path; with
/// a configured `static_dir` the existing SPA static fallback serves
/// `index.html` HTML, never mount-history JSON. Default capabilities remain
/// unchanged (37 endpoints / 35 features / 76 limits); only when this route is
/// explicitly registered does `GET /api/v1/capabilities` add
/// `features.mount_file_history=true` and the `/api/v1/file/mount-history`
/// endpoint (never roots/mappings/limits), and `GET /api/v1/file/history`
/// remains intentionally unchanged for both default and opt-in serving.
/// Callers embedding the router on a network listener remain responsible for
/// the same access boundary as `serve()`.
pub fn router_with_workers_and_mount_file_history(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
) -> Router {
    router_with_workers_settings_with_mount_history(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        Some(authorized_mount_roots),
        None,
        None,
    )
}

/// Build the axum app with the explicit embedder or loopback-only CLI opt-in
/// for the independent fixed-snapshot single-authorized-mount line-blame route
/// `GET /api/v1/file/mount-blame` (#283/#285).
///
/// `pool` must already be loaded from one immutable fixed snapshot; the
/// constructor captures that loaded snapshot id once. `authorized_mount_roots`
/// is this route's own complete caller-authorized captured mount identity→local
/// Git worktree root mapping; it is independent from any mount-history
/// configuration and requests can only provide `snapshot_id`, `path`,
/// `start_line` and `end_line`, never a root, mount, project, commit, revision
/// or budget. All pin/path/range/provenance/authorization/root validation and
/// the bounded read-only blame query are delegated to #281
/// `pinned_mount_file_blame_for_snapshot` with fixed `FileBlameOptions::default()`
/// (max_lines=200/max_output_bytes=262144/timeout_ms=5000).
///
/// The route is registered with GET plus an explicit HEAD 405/Allow: GET and
/// is absent from the default router, default CLI `serve()`, retained HTTP
/// adapters, mount-history-only opt-in and existing constructors when no
/// explicit route configuration or CLI `--mount-blame-root` mapping is given.
/// The CLI exposes the separate repeatable non-empty loopback-only
/// `--mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT` (#285) with its own roots.
/// Without `static_dir` an unregistered path returns 404;
/// with `static_dir` the existing SPA fallback serves HTML, never mount-blame
/// JSON. Default capabilities remain 37 endpoints / 35 features / 76 limits;
/// only when this route is actually registered does `GET /api/v1/capabilities`
/// add `features.mount_file_blame=true` and
/// `/api/v1/file/mount-blame` (independent of `mount_file_history` and never
/// exposing roots/mappings/limits). Callers embedding on a network listener
/// remain responsible for the loopback-only access boundary.
pub fn router_with_workers_and_mount_file_blame(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
) -> Router {
    router_with_workers_settings_with_mount_history(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        None,
        Some(authorized_mount_roots),
        None,
    )
}

/// Build the axum app with the explicit embedder opt-in for the independent
/// fixed-pair fixed-snapshot single-authorized-mount same-path text diff route
/// `GET /api/v1/file/mount-diff` (#292).
///
/// `new_pool` is the already-loaded immutable fixed serving snapshot pool and
/// `old_pool` is the already-loaded immutable fixed old snapshot pool (each
/// keeps its reader ownership for the router lifetime; A=A is a valid fixed
/// pair). `authorized_mount_roots` is the one complete caller-authorized
/// mount identity→local Git worktree root mapping shared by both ends; it is
/// never request-selectable, and no root/mapping is exposed in capabilities or
/// errors. Requests may only supply `old_snapshot_id`, `new_snapshot_id`,
/// literal `path` and the bounded #80 options (max_output_bytes/max_lines/
/// timeout_ms). The route is GET with explicit HEAD 405 + `Allow: GET`, absent
/// from default/retained/single-repo diff routers, and only registered here.
/// Capabilities add `features.mount_file_diff`, the endpoint and the closed
/// public `mount_file_diff_pair` only when this constructor is used; existing
/// `GET /api/v1/file/diff` and mount-history/mount-blame routes are unchanged.
pub fn router_with_workers_and_mount_file_diff(
    old_pool: Arc<SearcherPool>,
    new_pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
) -> Router {
    router_with_workers_settings_with_mount_history(
        new_pool,
        static_dir,
        workers,
        cors_origins,
        None,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        None,
        None,
        Some((old_pool, authorized_mount_roots)),
    )
}

/// Build the axum app with both explicit mount routes enabled using their own
/// independent authorization lists. `authorized_mount_history_roots` is used
/// solely by `GET /api/v1/file/mount-history` and
/// `authorized_mount_blame_roots` solely by `GET /api/v1/file/mount-blame`;
/// neither route can borrow or fall back to the other's mappings. Capabilities
/// advertise both independent optional feature/endpoint pairs only because both
/// routes are actually registered here.
#[allow(clippy::too_many_arguments)]
pub fn router_with_workers_and_mount_file_history_and_blame(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    authorized_mount_history_roots: Vec<AuthorizedMountRoot>,
    authorized_mount_blame_roots: Vec<AuthorizedMountRoot>,
) -> Router {
    router_with_workers_settings_with_mount_history(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
        false,
        Some(authorized_mount_history_roots),
        Some(authorized_mount_blame_roots),
        None,
    )
}

/// Build the axum app with explicit optional per-process limits. `None` keeps
/// the defaults (`OPENXREF_QUEUE_TIMEOUT_MS` / 5 s search deadline).
pub fn router_with_workers_and_limits(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    search_deadline: Option<Duration>,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        search_deadline,
        None,
        None,
        None,
        None,
        false,
        false,
        false,
    )
}

/// Build the axum app with an explicit AST planner budget for the opt-in
/// text/path AST search route (tests/embedding use; default is production).
pub fn router_with_workers_and_ast_budget(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    ast_planner_budget: AstPlannerBudget,
) -> Router {
    router_with_workers_settings(
        pool,
        static_dir,
        workers,
        cors_origins,
        None,
        None,
        Some(ast_planner_budget),
        None,
        None,
        None,
        false,
        false,
        false,
    )
}

fn snapshot_manifest_from_pool(pool: &Arc<SearcherPool>) -> Value {
    // Read the immutable provenance already loaded into the pool without
    // taking a SQLite checkout: a pair request captures both manifests before
    // admission and the old endpoint never needs a second checkout.
    let mut manifest = serde_json::Map::new();
    if let Some(root) = pool.source_root() {
        manifest.insert("root".to_string(), json!(root.to_string_lossy()));
    }
    if let Some(source) = pool.source_revision_metadata() {
        manifest.insert("source_revision".to_string(), source.clone());
    }
    if let Some(workspace) = pool.workspace_repositories_metadata() {
        manifest.insert("workspace_repositories".to_string(), workspace.clone());
    }
    Value::Object(manifest)
}

fn file_diff_pair_from_pools(
    new_pool: &Arc<SearcherPool>,
    old_pool: Arc<SearcherPool>,
) -> Arc<FileDiffPair> {
    Arc::new(FileDiffPair {
        old_snapshot_id: old_pool.snapshot_id().to_string(),
        new_snapshot_id: new_pool.snapshot_id().to_string(),
        old_manifest: snapshot_manifest_from_pool(&old_pool),
        new_manifest: snapshot_manifest_from_pool(new_pool),
        _old_pool: old_pool,
    })
}

#[allow(clippy::too_many_arguments)]
fn router_with_workers_settings(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    search_deadline: Option<Duration>,
    ast_planner_budget: Option<AstPlannerBudget>,
    old_diff_pool: Option<Arc<SearcherPool>>,
    file_history_pages: Option<FileHistoryPagesOptions>,
    directory_history_pages: Option<DirectoryHistoryPagesOptions>,
    symbol_name_substring: bool,
    symbol_name_qualified: bool,
    tree_descendants: bool,
) -> Router {
    router_with_workers_settings_with_mount_history(
        pool,
        static_dir,
        workers,
        cors_origins,
        history_repo_root,
        search_deadline,
        ast_planner_budget,
        old_diff_pool,
        file_history_pages,
        directory_history_pages,
        symbol_name_substring,
        symbol_name_qualified,
        tree_descendants,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn router_with_workers_settings_with_mount_history(
    pool: Arc<SearcherPool>,
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    history_repo_root: Option<PathBuf>,
    search_deadline: Option<Duration>,
    ast_planner_budget: Option<AstPlannerBudget>,
    old_diff_pool: Option<Arc<SearcherPool>>,
    file_history_pages: Option<FileHistoryPagesOptions>,
    directory_history_pages: Option<DirectoryHistoryPagesOptions>,
    symbol_name_substring: bool,
    symbol_name_qualified: bool,
    tree_descendants: bool,
    mount_file_history: Option<Vec<AuthorizedMountRoot>>,
    mount_file_blame: Option<Vec<AuthorizedMountRoot>>,
    mount_file_diff: Option<(Arc<SearcherPool>, Vec<AuthorizedMountRoot>)>,
) -> Router {
    let workers = effective_workers(workers, pool.workers());
    let file_diff_pair = old_diff_pool.map(|old| file_diff_pair_from_pools(&pool, old));
    let file_history_pages = file_history_pages.map(file_history_pages::FileHistoryPageStore::new);
    let directory_history_pages =
        directory_history_pages.map(directory_history_pages::DirectoryHistoryPageStore::new);
    let mount_file_history_enabled = mount_file_history.is_some();
    let mount_file_history = mount_file_history.map(|authorized_mount_roots| {
        Arc::new(MountFileHistoryConfig {
            fixed_snapshot_id: pool.snapshot_id().to_string(),
            authorized_mount_roots,
        })
    });
    let mount_file_blame_enabled = mount_file_blame.is_some();
    let mount_file_blame = mount_file_blame.map(|authorized_mount_roots| {
        Arc::new(MountFileBlameConfig {
            fixed_snapshot_id: pool.snapshot_id().to_string(),
            authorized_mount_roots,
        })
    });
    let mount_file_diff_enabled = mount_file_diff.is_some();
    let mount_file_diff = mount_file_diff.map(|(old_pool, authorized_mount_roots)| {
        let old_pool_is_serving_pool = Arc::ptr_eq(&old_pool, &pool);
        Arc::new(MountFileDiffConfig {
            old_snapshot_id: old_pool.snapshot_id().to_string(),
            new_snapshot_id: pool.snapshot_id().to_string(),
            old_pool,
            old_pool_is_serving_pool,
            authorized_mount_roots,
        })
    });
    let valid_origins: Vec<axum::http::HeaderValue> = cors_origins
        .iter()
        .filter_map(|o| {
            let uri: axum::http::Uri = o.parse().ok()?;
            if !matches!(uri.scheme_str(), Some("http") | Some("https"))
                || uri.authority().is_none()
            {
                return None;
            }
            o.parse().ok()
        })
        .collect();
    let state = AppState::with_options(
        pool,
        workers,
        None,
        !valid_origins.is_empty(),
        static_dir.clone(),
        history_repo_root,
        search_deadline,
        ast_planner_budget,
        file_diff_pair,
        file_history_pages,
        directory_history_pages,
        symbol_name_substring,
        symbol_name_qualified,
        tree_descendants,
        mount_file_history,
        mount_file_blame,
        mount_file_diff,
    );
    let mut v1 = Router::new()
        .route("/api/v1/search", get(v1_search))
        .route("/api/v1/search/ast", get(v1_search_ast))
        .route(
            LITERAL_SEARCH_ENDPOINT,
            get(v1_search_literal).head(v1_search_literal_head_not_allowed),
        )
        .route("/api/v1/file", get(v1_file))
        .route(
            FILE_FIND_ENDPOINT,
            get(v1_file_find).head(v1_file_find_head_not_allowed),
        )
        .route("/api/v1/file/history", get(v1_file_history))
        .route(
            "/api/v1/directory/history",
            get(v1_directory_history).head(v1_directory_history_head_not_allowed),
        )
        .route(
            FILE_HISTORY_PAGES_ENDPOINT,
            get(file_history_pages::v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            DIRECTORY_HISTORY_PAGES_ENDPOINT,
            get(directory_history_pages::v1_directory_history_pages)
                .head(directory_history_pages::directory_history_pages_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(v1_file_blame))
        .route("/api/v1/file/diff", get(v1_file_diff))
        .route("/api/v1/file/symbols", get(v1_file_symbols))
        .route("/api/v1/tree", get(v1_tree))
        .route(
            TREE_DESCENDANT_ENDPOINT,
            get(v1_tree_descendants).head(v1_tree_descendants_head_not_allowed),
        )
        .route("/api/v1/include", get(v1_include))
        .route("/api/v1/xref/spans", get(v1_xref_spans))
        .route("/api/v1/xref", get(v1_xref))
        .route("/api/v1/context", post(v1_context))
        .route("/api/v1/symbols", get(v1_symbols))
        .route(
            "/api/v1/symbols/name-prefix",
            get(v1_symbols_name_prefix).head(v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            SYMBOL_NAME_PREFIX_PAGES_ENDPOINT,
            get(v1_symbols_name_prefix_pages).head(v1_symbols_name_prefix_pages_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(v1_symbols_location).head(v1_symbols_location_head_not_allowed),
        )
        .route(
            SYMBOL_DETAILS_ENDPOINT,
            get(v1_symbols_details).head(v1_symbols_details_head_not_allowed),
        )
        .route(
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            any(v1_relationship_neighborhood_any),
        )
        .route(
            SYMBOL_NAME_SUBSTRING_ENDPOINT,
            get(v1_symbols_name_substring).head(v1_symbols_name_substring_head_not_allowed),
        )
        .route(
            SYMBOL_NAME_QUALIFIED_ENDPOINT,
            get(v1_symbols_name_qualified).head(v1_symbols_name_qualified_head_not_allowed),
        )
        .route("/api/v1/files", get(v1_files))
        .route("/api/v1/files/prefix", get(v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(v1_files_basename).head(v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(v1_files_basename_prefix).head(v1_files_basename_head_not_allowed),
        )
        .route("/api/v1/refs", get(v1_refs).head(v1_refs_head_not_allowed))
        .route("/api/v1/relationships", get(v1_relationships))
        .route("/api/v1/stats", get(v1_stats))
        .route("/api/v1/health", get(v1_health))
        .route("/api/v1/capabilities", get(v1_capabilities))
        .route("/api/v1/workspace", get(v1_workspace))
        .route("/api/v1/snapshots", get(v1_snapshots));
    if mount_file_history_enabled {
        // #262 explicit opt-in only: the default router/CLI serve never
        // registers this independent route.
        v1 = v1.route(
            MOUNT_FILE_HISTORY_ENDPOINT,
            get(v1_file_mount_history).head(v1_file_mount_history_head_not_allowed),
        );
    }
    if mount_file_blame_enabled {
        // #283/#285 explicit embedding or loopback-only CLI opt-in;
        // independent from mount-history and never enabled by default/retained
        // routers or history-only opt-in.
        v1 = v1.route(
            MOUNT_FILE_BLAME_ENDPOINT,
            get(v1_file_mount_blame).head(v1_file_mount_blame_head_not_allowed),
        );
    }
    if mount_file_diff_enabled {
        // #292 explicit embedder fixed-pair opt-in only; independent from
        // default/retained/single-repo file diff and mount history/blame.
        v1 = v1.route(
            MOUNT_FILE_DIFF_ENDPOINT,
            get(v1_file_mount_diff).head(v1_file_mount_diff_head_not_allowed),
        );
    }
    #[cfg(test)]
    {
        // Test-only route (never compiled into production binaries) that arms
        // the cooperative ownership guard for deterministic handler-future
        // drop tests. Real TCP tests use the unchanged /api/v1/search route.
        v1 = v1.route("/api/v1/test/search-cancel", get(v1_search_test_handler));
    }

    let mut api = v1.with_state(state);
    // CORS is off by default; only explicitly allowlisted origins are served.
    if !valid_origins.is_empty() {
        api = api.layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(valid_origins))
                .allow_methods([axum::http::Method::GET, axum::http::Method::POST]),
        );
    }
    match static_dir {
        Some(dir) => {
            let index = dir.join("index.html");
            // Hashed assets and index.html must not be served from stale
            // heuristic browser cache after a deployment.
            let static_files = ServiceBuilder::new()
                .layer(SetResponseHeaderLayer::if_not_present(
                    CACHE_CONTROL,
                    HeaderValue::from_static("no-cache"),
                ))
                .service(ServeDir::new(dir).fallback(ServeFile::new(index)));
            api.fallback_service(static_files)
        }
        None => api,
    }
}

fn validate_authorized_mount_roots(
    authorized: &[AuthorizedMountRoot],
    route_label: &str,
) -> Result<(), String> {
    let mut seen = HashSet::new();
    for entry in authorized {
        let mount = entry.mount.as_str();
        let valid_mount = !mount.is_empty()
            && mount.len() <= xref_index::history::MAX_PATH_BYTES
            && !mount.contains('\0')
            && !mount.chars().any(char::is_control)
            && !mount.contains('\\')
            && !mount.starts_with('/')
            && !mount.contains(':')
            && !mount
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..");
        if !valid_mount {
            return Err(format!(
                "mount key {:?} is not a normalized workspace-relative mount path",
                entry.mount
            ));
        }
        if !seen.insert(mount) {
            return Err(format!(
                "duplicate {route_label} mapping for mount {:?}",
                entry.mount
            ));
        }
        let root = &entry.repo_root;
        if root.as_os_str().is_empty() {
            return Err(format!(
                "local root for mount {:?} must not be empty",
                entry.mount
            ));
        }
        if root.to_string_lossy().contains('\0') {
            return Err(format!(
                "local root for mount {:?} must not contain NUL",
                entry.mount
            ));
        }
        if !root.is_absolute() {
            return Err(format!(
                "local root for mount {:?} must be an absolute path for this platform",
                entry.mount
            ));
        }
    }
    Ok(())
}

/// Validate an explicit operator-authorized mount→local Git root mapping for
/// the loopback-only opt-in `GET /api/v1/file/mount-history` route (#266).
///
/// An empty mapping is valid and means the route stays unregistered. A
/// non-empty mapping rejects empty/invalid/duplicate mount keys (same
/// normalized workspace-relative rules as the #261 library API) and
/// empty/relative local roots under the current platform's absolute-path
/// semantics (Windows drive/UNC vs POSIX roots). Root existence/canonical
/// equality is deliberately left to the shared #261 validation so an
/// unverifiable/wrong root still fails closed with typed HTTP 409 before any
/// Git child process runs.
pub fn validate_mount_history_roots(authorized: &[AuthorizedMountRoot]) -> Result<(), String> {
    validate_authorized_mount_roots(authorized, "mount-history")
}

/// Validate an explicit operator-authorized mount→local Git root mapping for
/// the independent loopback-only opt-in `GET /api/v1/file/mount-blame` route
/// (#285/#283). Uses the same structural rules as #266/#261 but with
/// blame-specific duplicate diagnostics; the mapping is independent from
/// mount-history and root existence/canonical equality still fails closed in
/// #281/#283 at request time with typed HTTP 409 before any Git child.
pub fn validate_mount_blame_roots(authorized: &[AuthorizedMountRoot]) -> Result<(), String> {
    validate_authorized_mount_roots(authorized, "mount-blame")
}

/// Validate an explicit operator-authorized mount→local Git root mapping for
/// the independent loopback-only opt-in `GET /api/v1/file/mount-diff` route
/// (#294/#292). Uses the same structural normalized-mount/platform-absolute
/// rules as #266/#285 with mount-diff-specific duplicate diagnostics; the
/// mapping is independent from history/blame root lists and canonical root
/// equality still fails closed in #290 at request time with typed HTTP 409
/// before any Git child.
pub fn validate_mount_diff_roots(authorized: &[AuthorizedMountRoot]) -> Result<(), String> {
    validate_authorized_mount_roots(authorized, "mount-diff")
}

#[cfg(test)]
mod mount_history_config_tests {
    use super::validate_mount_history_roots;
    use std::path::PathBuf;
    use xref_index::history::AuthorizedMountRoot;

    fn abs_root(suffix: &str) -> PathBuf {
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"C:\openxref root {suffix}\a=b"))
        }
        #[cfg(not(windows))]
        {
            PathBuf::from(format!("/tmp/openxref root {suffix}/a=b"))
        }
    }

    #[test]
    fn empty_mapping_stays_disabled_and_valid_mappings_are_accepted() {
        assert!(validate_mount_history_roots(&[]).is_ok());
        let roots = vec![
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: abs_root("one"),
            },
            AuthorizedMountRoot {
                mount: "vendor/two".to_string(),
                repo_root: abs_root("two"),
            },
        ];
        assert!(validate_mount_history_roots(&roots).is_ok());
    }

    #[test]
    fn invalid_duplicate_and_relative_mappings_are_rejected() {
        let root = abs_root("invalid");
        for key in [
            "", "/abs", "a/", "a//b", "a/./b", "a/../b", "a\\b", "a:b", "a\nb",
        ] {
            let roots = vec![AuthorizedMountRoot {
                mount: key.to_string(),
                repo_root: root.clone(),
            }];
            let error = validate_mount_history_roots(&roots).unwrap_err();
            assert!(error.contains("mount key"), "{key:?}: {error}");
        }
        let duplicate = vec![
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: root.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: root.clone(),
            },
        ];
        assert!(validate_mount_history_roots(&duplicate)
            .unwrap_err()
            .contains("duplicate"));
        for relative in ["relative/path", ".", "..", "C:drive-relative"] {
            let roots = vec![AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: PathBuf::from(relative),
            }];
            let error = validate_mount_history_roots(&roots).unwrap_err();
            assert!(error.contains("absolute"), "{relative:?}: {error}");
        }
        let empty = vec![AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: PathBuf::new(),
        }];
        assert!(validate_mount_history_roots(&empty)
            .unwrap_err()
            .contains("must not be empty"));
    }
}

/// Open the index and serve until the process is stopped.
pub fn serve(opts: &ServerOptions) -> Result<()> {
    let bind_ip = opts.bind.parse::<IpAddr>().ok().or_else(|| {
        opts.bind
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|inner| inner.parse::<IpAddr>().ok())
    });
    let addr: SocketAddr = match bind_ip {
        Some(ip) => SocketAddr::new(ip, opts.port),
        None => format!("{}:{}", opts.bind, opts.port)
            .parse()
            .map_err(|e| anyhow::anyhow!("bad bind address: {e}"))?,
    };
    // Explicit opt-in loopback validation happens before opening any index
    // pool or building the router (#84 lesson): a non-loopback bind must fail
    // immediately even when the index is unavailable.
    if opts.symbol_name_substring && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--symbol-name-substring enables the loopback-only symbol name substring endpoint and requires a loopback --bind address; got {addr}"
        );
    }
    if opts.symbol_name_qualified && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--symbol-name-qualified enables the loopback-only qualified symbol endpoint and requires a loopback --bind address; got {addr}"
        );
    }
    if opts.tree_descendants && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--tree-descendants enables the loopback-only descendant directory endpoint and requires a loopback --bind address; got {addr}"
        );
    }
    if opts.file_history_pages && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--file-history-pages enables the loopback-only paged history endpoint and requires a loopback --bind address; got {addr}"
        );
    }
    if opts.directory_history_pages && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--directory-history-pages enables the loopback-only paged directory history endpoint and requires a loopback --bind address; got {addr}"
        );
    }
    if opts.h2c_search_cancel && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--h2c-search-cancel enables the loopback-only HTTP/2 prior-knowledge search cancellation mode and requires a loopback --bind address; got {addr}"
        );
    }
    let mount_history_enabled = !opts.mount_history_roots.is_empty();
    if mount_history_enabled {
        if let Err(reason) = validate_mount_history_roots(&opts.mount_history_roots) {
            anyhow::bail!("invalid --mount-history-root configuration: {reason}");
        }
        if !addr.ip().is_loopback() {
            anyhow::bail!(
                "--mount-history-root enables the loopback-only mount file history endpoint and requires a loopback --bind address; got {addr}"
            );
        }
    }
    let mount_blame_enabled = !opts.mount_blame_roots.is_empty();
    if mount_blame_enabled {
        if let Err(reason) = validate_mount_blame_roots(&opts.mount_blame_roots) {
            anyhow::bail!("invalid --mount-blame-root configuration: {reason}");
        }
        if !addr.ip().is_loopback() {
            anyhow::bail!(
                "--mount-blame-root enables the loopback-only mount file blame endpoint and requires a loopback --bind address; got {addr}"
            );
        }
    }
    let mount_diff_requested =
        !opts.mount_diff_roots.is_empty() || opts.mount_diff_old_snapshot.is_some();
    let mount_diff_enabled = !opts.mount_diff_roots.is_empty();
    if mount_diff_requested {
        if opts.file_diff_old_snapshot.is_some() {
            anyhow::bail!(
                "--mount-diff-old-snapshot/--mount-diff-root cannot be combined with --file-diff-old-snapshot (single-repo fixed file diff) in one serve; choose one fixed diff configuration"
            );
        }
        let new_pin = opts.snapshot.as_deref().map(str::trim).unwrap_or("");
        if new_pin.is_empty() {
            anyhow::bail!(
                "--mount-diff-old-snapshot/--mount-diff-root require an explicit non-empty --snapshot <new-generation>; implicit CURRENT is not allowed for mount file diff"
            );
        }
        if new_pin == "CURRENT" {
            anyhow::bail!(
                "--snapshot must name an explicit retained generation for mount file diff; reserved CURRENT pointer selection is not allowed"
            );
        }
        let old_pin = opts
            .mount_diff_old_snapshot
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if old_pin.is_empty() {
            anyhow::bail!(
                "--mount-diff-root requires an explicit non-empty --mount-diff-old-snapshot <old-generation>"
            );
        }
        if old_pin == "CURRENT" {
            anyhow::bail!(
                "--mount-diff-old-snapshot must name an explicit retained generation; reserved CURRENT pointer selection is not allowed"
            );
        }
        if !mount_diff_enabled {
            anyhow::bail!(
                "--mount-diff-old-snapshot requires at least one --mount-diff-root MOUNT=ABSOLUTE_LOCAL_ROOT mapping"
            );
        }
        if let Err(reason) = validate_mount_diff_roots(&opts.mount_diff_roots) {
            anyhow::bail!("invalid --mount-diff-root configuration: {reason}");
        }
        if !addr.ip().is_loopback() {
            anyhow::bail!(
                "--mount-diff-root enables the loopback-only mount file diff endpoint and requires a loopback --bind address; got {addr}"
            );
        }
    }
    // Clamp before the pool opens any connection: a huge worker setting must
    // not create thousands of SQLite connections at startup.
    let workers = opts.workers.clamp(1, MAX_WORKERS);
    let file_diff_enabled = opts.file_diff_old_snapshot.is_some();
    let diff_enabled = file_diff_enabled || mount_diff_enabled;
    // When a fixed diff pair is enabled, both serving (new) and old retained
    // snapshots must hold reader leases for their actual loaded generations
    // (fail-closed if a lease cannot be acquired). Diff-disabled serving keeps
    // the existing startup semantics: CURRENT via open() (no lease), explicit
    // --snapshot via open_generation() (best-effort lease).
    let pool = if diff_enabled {
        match opts.snapshot.as_deref() {
            Some(generation) => SearcherPool::open_generation_with_required_lease(
                &opts.index_dir,
                generation,
                workers,
            )
            .with_context(|| {
                format!(
                    "open requested retained generation '{generation}' with required reader lease"
                )
            })?,
            None => SearcherPool::open_current_with_required_lease(&opts.index_dir, workers)
                .context(
                    "open CURRENT serving snapshot with required reader lease for file diff",
                )?,
        }
    } else {
        match opts.snapshot.as_deref() {
            Some(generation) => SearcherPool::open_generation(&opts.index_dir, generation, workers)
                .with_context(|| format!("open requested retained generation '{generation}'"))?,
            None => SearcherPool::open(&opts.index_dir, workers)?,
        }
    };
    let old_diff_pool = match opts.file_diff_old_snapshot.as_deref() {
        Some(old_snapshot) => Some(
            SearcherPool::open_generation_with_required_lease(&opts.index_dir, old_snapshot, 1)
                .with_context(|| {
                    format!(
                        "open file diff old retained generation '{old_snapshot}' with required reader lease"
                    )
                })?,
        ),
        None => None,
    };
    let mount_diff_old_pool = if mount_diff_enabled {
        let old_snapshot = opts.mount_diff_old_snapshot.as_deref().unwrap();
        if old_snapshot == pool.snapshot_id() {
            // Same actual loaded generation/Arc: reuse the serving pool so
            // #292's Arc::ptr_eq identity uses the same-reader path (A=A
            // capacity-1 remains usable across requests) instead of a second
            // checkout; distinct captures/generations stay independent.
            Some(std::sync::Arc::clone(&pool))
        } else {
            Some(
                SearcherPool::open_generation_with_required_lease(
                    &opts.index_dir,
                    old_snapshot,
                    1,
                )
                .with_context(|| {
                    format!(
                        "open mount file diff old generation '{old_snapshot}' with required reader lease"
                    )
                })?,
            )
        }
    } else {
        None
    };
    let workers = effective_workers(workers, pool.workers());
    let mount_file_history = mount_history_enabled.then(|| opts.mount_history_roots.clone());
    let mount_file_blame = mount_blame_enabled.then(|| opts.mount_blame_roots.clone());
    let mount_file_diff =
        mount_diff_old_pool.map(|old_pool| (old_pool, opts.mount_diff_roots.clone()));
    let app = router_with_workers_settings_with_mount_history(
        pool,
        opts.static_dir.clone(),
        workers,
        opts.cors_origins.clone(),
        opts.root.clone(),
        None,
        None,
        old_diff_pool,
        opts.file_history_pages
            .then(FileHistoryPagesOptions::default),
        opts.directory_history_pages
            .then(DirectoryHistoryPagesOptions::default),
        opts.symbol_name_substring,
        opts.symbol_name_qualified,
        opts.tree_descendants,
        mount_file_history,
        mount_file_blame,
        mount_file_diff,
    );
    let rt = tokio::runtime::Runtime::new()?;
    let h2c_search_cancel = opts.h2c_search_cancel;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        if h2c_search_cancel {
            println!(
                "OpenXref listening on http://{addr} (HTTP/2 prior-knowledge h2c; explicit opt-in; RST_STREAM(CANCEL) cancels GET /api/v1/search only)"
            );
            h2c_search_cancel::serve_h2c(listener, app).await?;
        } else {
            println!("OpenXref listening on http://{addr}");
            axum::serve(listener, app).await?;
        }
        Ok::<_, anyhow::Error>(())
    })
}

// ---------------------------------------------------------------------------
// v1 helpers
// ---------------------------------------------------------------------------

/// Validate a request's snapshot id against the loaded snapshot.
fn check_snapshot(searcher: &Searcher, snapshot_id: Option<&str>) -> Result<(), ApiError> {
    if let Some(sid) = snapshot_id {
        if sid != searcher.snapshot_id() {
            return Err(ApiError::conflict(format!(
                "snapshot {sid} is not the loaded snapshot {}",
                searcher.snapshot_id()
            )));
        }
    }
    Ok(())
}

/// File content from the snapshot, cached per request (single-route callers
/// use no batch work budget).
fn file_text<'a>(
    searcher: &Searcher,
    cache: &'a mut HashMap<String, String>,
    path: &str,
) -> Result<&'a str, ApiError> {
    file_text_budgeted(searcher, cache, path, None).map_err(source_read_api_error)
}

// ---------------------------------------------------------------------------
// /api/v1 handlers
// ---------------------------------------------------------------------------

/// Validated offset for paged endpoints. Clamping silently would repeat a
/// page: a clamped request returns the same rows and the same next token.
fn paged_offset(offset: Option<usize>) -> Result<usize, ApiError> {
    let offset = offset.unwrap_or(0);
    if offset > MAX_OFFSET {
        return Err(ApiError::bad_request(format!(
            "offset {offset} exceeds the server limit of {MAX_OFFSET}"
        )));
    }
    Ok(offset)
}

/// Next page token, never past the server offset limit: a token beyond it
/// would be rejected and could never make progress.
fn next_page(offset: usize, returned: usize, has_more: bool) -> Value {
    if has_more && returned > 0 && offset + returned <= MAX_OFFSET {
        json!(offset + returned)
    } else {
        Value::Null
    }
}

/// Typed query extractor: malformed known parameters become the stable JSON
/// ApiError envelope instead of axum's plain-text QueryRejection response.
/// Unknown extra parameters remain ignored for forward compatibility.
struct ApiQuery<T>(T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    T: serde::de::DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Query(value) =
            Query::<T>::from_request_parts(parts, state)
                .await
                .map_err(|rejection| {
                    ApiError::bad_request(format!(
                        "invalid query parameters: {}",
                        rejection.body_text()
                    ))
                })?;
        Ok(ApiQuery(value))
    }
}

#[derive(Deserialize, Clone)]
struct V1Search {
    q: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    /// Explicit optional fixed-snapshot mount-owned search selector (#273).
    /// Absent keeps the existing unscoped path byte-for-byte unchanged.
    mount: Option<String>,
    /// Explicit opt-in scope evidence literal (`scope_evidence=1`, #309).
    /// Absent keeps the closed eight-field response and all old clients
    /// byte-for-byte unchanged.
    scope_evidence: Option<String>,
}

/// True when the raw query pair has an explicit mount parameter after one
/// strict form/percent decoding of its key (e.g. `mount` or `m%6Funt`).
/// Unscoped requests never trigger #273 strict selector decoding.
fn search_query_has_explicit_mount(raw: &str) -> bool {
    raw.split('&').any(|pair| {
        if pair.is_empty() {
            return false;
        }
        let raw_key = pair.split_once('=').map_or(pair, |(key, _)| key);
        raw_key == "mount" || percent_decode_query_component(raw_key).as_deref() == Some("mount")
    })
}

/// True when the raw query carries an explicit scope-evidence opt-in key after
/// one strict form/percent decoding of its key (#309). Absent keys keep every
/// old request's unknown/malformed decoding policy unchanged.
fn search_query_has_explicit_scope_evidence(raw: &str) -> bool {
    raw.split('&').any(|pair| {
        if pair.is_empty() {
            return false;
        }
        let raw_key = pair.split_once('=').map_or(pair, |(key, _)| key);
        raw_key == "scope_evidence"
            || percent_decode_query_component(raw_key).as_deref() == Some("scope_evidence")
    })
}

/// Closed strict once-decoded query validation for the explicit #309
/// `scope_evidence=1` opt-in branch. Only runs when the opt-in key is present:
/// old unscoped/mount-only requests keep their exact existing policy.
fn validate_search_scope_evidence_query_parameters(raw: &str) -> Result<(), ApiError> {
    let mut seen = std::collections::BTreeSet::new();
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
        let value = percent_decode_query_component(raw_value).ok_or_else(|| {
            ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            ))
        })?;
        if !matches!(
            key.as_str(),
            "q" | "snapshot_id" | "limit" | "offset" | "mount" | "scope_evidence"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted with scope_evidence=1 on /api/v1/search; only q, snapshot_id, limit, offset, mount and scope_evidence are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted with scope_evidence=1 on /api/v1/search"
            )));
        }
        if key == "scope_evidence" && value != "1" {
            return Err(ApiError::bad_request(
                "scope_evidence must be exactly 1".to_string(),
            ));
        }
    }
    Ok(())
}

/// Strict once-decoded validation for mount-scoped GET /api/v1/search (#273).
/// Only runs when an explicit `mount` selector or the #309 `scope_evidence`
/// opt-in is present: absent selectors keep the existing default query
/// decoding/validation policy unchanged. Decoded duplicate `mount`/
/// `snapshot_id` keys and malformed percent/UTF-8 in any pair of a #273 scoped
/// request are rejected before admission/candidate reads; the #309 opt-in
/// branch validates its closed once-decoded query shape.
fn validate_search_mount_query_parameters(
    raw: Option<&str>,
    mount_present: bool,
    scope_evidence_present: bool,
) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    if scope_evidence_present || search_query_has_explicit_scope_evidence(raw) {
        return validate_search_scope_evidence_query_parameters(raw);
    }
    let scoped = mount_present || search_query_has_explicit_mount(raw);
    if !scoped {
        return Ok(());
    }
    let mut mount_count = 0usize;
    let mut snapshot_count = 0usize;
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
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
        match key.as_str() {
            "mount" => {
                mount_count += 1;
                if mount_count > 1 {
                    return Err(ApiError::bad_request(
                        "duplicate query parameter \"mount\" is not accepted by /api/v1/search"
                            .to_string(),
                    ));
                }
            }
            "snapshot_id" => {
                snapshot_count += 1;
                if snapshot_count > 1 {
                    return Err(ApiError::bad_request(
                        "duplicate query parameter \"snapshot_id\" is not accepted by /api/v1/search"
                            .to_string(),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Explicit non-empty exact snapshot pin requirement for mount-scoped search.
/// No trim/normalization/fallback: missing/empty pin is malformed 400, while
/// any non-empty mismatch (including padded/CURRENT/old pin) is the existing
/// 409 snapshot_mismatch before mount selector semantics are checked.
fn validate_search_scope_pin(searcher: &Searcher, p: &V1Search) -> Result<(), ApiError> {
    if p.mount.is_some() || p.scope_evidence.is_some() {
        match p.snapshot_id.as_deref() {
            None | Some("") => Err(ApiError::bad_request(
                "mount-scoped full-text search requires an explicit non-empty snapshot_id"
                    .to_string(),
            )),
            Some(pin) => check_snapshot(searcher, Some(pin)),
        }
    } else {
        check_snapshot(searcher, p.snapshot_id.as_deref())
    }
}

/// Validate and classify the #309 `scope_evidence=1` opt-in. A literal other
/// than exactly `1`, or missing/empty `mount`, is a request-level 400 before
/// any evaluator/fanout work; explicit pin presence/match keeps #273's
/// pin-first priority (wrong pin 409 before selector/opt-in semantics).
fn validate_search_scope_evidence_options(p: &V1Search) -> Result<bool, ApiError> {
    let Some(value) = p.scope_evidence.as_deref() else {
        return Ok(false);
    };
    if value != "1" {
        return Err(ApiError::bad_request(
            "scope_evidence must be exactly 1".to_string(),
        ));
    }
    if matches!(p.mount.as_deref(), None | Some("")) {
        return Err(ApiError::bad_request(
            "scope_evidence=1 requires an explicit non-empty mount selector".to_string(),
        ));
    }
    Ok(true)
}

fn validate_retained_mount_scope_pin(p: &V1Search) -> Result<(), ApiError> {
    if (p.mount.is_some() || p.scope_evidence.is_some())
        && matches!(p.snapshot_id.as_deref(), None | Some(""))
    {
        return Err(ApiError::bad_request(
            "mount-scoped full-text search requires an explicit non-empty snapshot_id".to_string(),
        ));
    }
    Ok(())
}

/// Optional request extension present only when the opt-in #182 loopback h2c
/// adapter routes `GET /api/v1/search`. Default HTTP/1 requests never carry it.
struct OptionalH2SearchCancel(Option<SearchCancelFlag>);

impl<S: Send + Sync> FromRequestParts<S> for OptionalH2SearchCancel {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<h2c_search_cancel::H2SearchCancelContext>()
                .map(|context| context.flag.clone()),
        ))
    }
}

async fn v1_search(
    State(st): State<Shared>,
    RawQuery(raw): RawQuery,
    ApiQuery(p): ApiQuery<V1Search>,
    OptionalH2SearchCancel(h2_cancel): OptionalH2SearchCancel,
) -> Result<Json<Value>, ApiError> {
    validate_search_mount_query_parameters(
        raw.as_deref(),
        p.mount.is_some(),
        p.scope_evidence.is_some(),
    )?;
    if let Some(cancel) = h2_cancel {
        // #182 explicit opt-in h2c only: the flag is armed strictly by the
        // per-stream RST_STREAM(CANCEL) adapter before it drops the handler
        // future; all other reset reasons/connection errors do not arm it.
        return v1_search_with_explicit_cancel(&st, p, cancel).await;
    }
    let search_deadline = st.search_deadline;
    // TRANSPORT LIMITATION (#179): the default axum::serve/hyper HTTP/1
    // transport drops this handler future on ANY peer FIN, including a
    // legitimate half-close while the client still waits for the response.
    // Binding cancellation to handler-future drop here would therefore cancel
    // valid half-closed clients. Keep the default HTTP/1 production route
    // unchanged (cancel=None); #182's explicit opt-in loopback h2c mode above
    // takes the extension branch only on an observed RST_STREAM(CANCEL).
    run(&st, move |s| {
        v1_search_in_with_deadline_and_cancel(s, p, search_deadline, None)
    })
    .await
}

/// Pre-start cooperative cancellation boundary for an admitted search worker.
/// Structural validation stays before cancellation so invalid pin/limit/query
/// requests keep their typed 400/409 errors even when the flag is already set.
/// Planning, posting evaluation and file scanning never start after this cancels;
/// parse/regex syntax validation is retained for that error precedence. An
/// already-expired deadline wins over cancellation: return Ok and let the normal
/// started deadline path produce its exact typed 504 and metrics.
fn search_early_cancel_precheck(
    searcher: &Searcher,
    p: &V1Search,
    search_deadline: Duration,
    cancel: &SearchCancelFlag,
) -> Result<(), ApiError> {
    #[cfg(test)]
    search_disconnect_test_hook::on_prestart(&p.q, cancel);
    if !cancel.is_cancelled() {
        return Ok(());
    }
    validate_search_scope_pin(searcher, p)?;
    validate_search_scope_evidence_options(p)?;
    let limit = p.limit.unwrap_or(100).clamp(1, MAX_SEARCH_LIMIT);
    let offset = paged_offset(p.offset)?;
    let _want = limit
        .checked_add(offset)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| ApiError::bad_request("limit + offset overflows usize".into()))?;
    if let Some(mount) = p.mount.as_deref() {
        searcher
            .validate_mount_search_selector(mount)
            .map_err(mount_search_http_error)?;
    }
    let query = parse_query(&p.q);
    validate_full_text_query(&query).map_err(|error| ApiError::from(anyhow::Error::new(error)))?;
    let deadline = Instant::now().checked_add(search_deadline);
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Ok(());
    }
    Err(ApiError::from(anyhow::Error::new(
        SearchCancelledBeforeStart,
    )))
}

/// Explicit cooperative-cancellation core for full-text search: the caller
/// owns the flag and arms it only on an unambiguous transport signal (#182
/// h2c RST_STREAM(CANCEL) or cfg(test) deterministic tests), without binding
/// arbitrary handler-future drop to cancellation. Default HTTP/1 passes
/// `cancel=None`; the #182 opt-in h2c route arms the per-stream flag only.
async fn v1_search_with_explicit_cancel(
    st: &AppState,
    p: V1Search,
    cancel: SearchCancelFlag,
) -> Result<Json<Value>, ApiError> {
    let search_deadline = st.search_deadline;
    let pre_cancel = cancel.clone();
    let pre_p = p.clone();
    run_with_prestart(
        st,
        move |s| search_early_cancel_precheck(s, &pre_p, search_deadline, &pre_cancel),
        move |s, ()| v1_search_in_with_deadline_and_cancel(s, p, search_deadline, Some(&cancel)),
    )
    .await
}

#[cfg(test)]
async fn v1_search_test_with_cancel_ownership(
    st: &AppState,
    p: V1Search,
) -> Result<Json<Value>, ApiError> {
    let cancel = SearchCancelFlag::new();
    let handler_drop_guard = SearchCancelOnDrop::new(cancel.clone());
    let result = v1_search_with_explicit_cancel(st, p, cancel).await;
    drop(handler_drop_guard);
    result
}

#[cfg(test)]
async fn v1_search_test_with_cancel_flag(
    st: &AppState,
    p: V1Search,
    cancel: SearchCancelFlag,
) -> Result<Json<Value>, ApiError> {
    v1_search_with_explicit_cancel(st, p, cancel).await
}

#[cfg(test)]
async fn v1_search_test_handler(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Search>,
) -> Result<Json<Value>, ApiError> {
    v1_search_test_with_cancel_ownership(&st, p).await
}

/// Shared text-search response used by HTTP and the structured CLI. `limit`
/// and `offset` are already validated by the caller.
pub fn full_search_json(
    searcher: &Searcher,
    q: &str,
    limit: usize,
    offset: usize,
) -> anyhow::Result<Value> {
    full_search_json_with_deadline(searcher, q, limit, offset, None)
}

/// Full-text search response with an optional cooperative execution deadline.
/// Deadline expiry returns typed `SearchDeadlineExceeded` mapped by the HTTP
/// boundary to 504 `search_deadline_exceeded`; the CLI path passes `None`.
pub fn full_search_json_with_deadline(
    searcher: &Searcher,
    q: &str,
    limit: usize,
    offset: usize,
    deadline: Option<Instant>,
) -> anyhow::Result<Value> {
    full_search_json_with_deadline_and_cancel(searcher, q, limit, offset, deadline, None)
}

fn full_search_json_with_deadline_and_cancel(
    searcher: &Searcher,
    q: &str,
    limit: usize,
    offset: usize,
    deadline: Option<Instant>,
    cancel: Option<&SearchCancelFlag>,
) -> anyhow::Result<Value> {
    full_search_json_with_deadline_cancel_and_budget(
        searcher, q, limit, offset, deadline, cancel, None, None,
    )
}

/// Shared full-text search execution core used by GET `/api/v1/search` and the
/// bounded context `search` item. Context passes its single batch deadline and
/// the shared [`ContextWorkBudget`] hook so candidate verification reads and
/// coordinate-render reads are admitted/charged before any real content read;
/// GET passes `None` and keeps its original behavior unchanged.
#[allow(clippy::too_many_arguments)]
fn full_search_json_with_deadline_cancel_and_budget(
    searcher: &Searcher,
    q: &str,
    limit: usize,
    offset: usize,
    deadline: Option<Instant>,
    cancel: Option<&SearchCancelFlag>,
    budget: Option<&mut ContextWorkBudget>,
    mount: Option<&str>,
) -> anyhow::Result<Value> {
    full_search_json_with_deadline_cancel_and_budget_scoped(
        searcher, q, limit, offset, deadline, cancel, budget, mount, false,
    )
}

/// Shared full-text search core with the #309 optional scope-evidence field.
/// `scope_evidence=true` is only reachable from the closed opt-in HTTP branch:
/// the mount value in the response is the exact canonical mount returned by
/// the #272 evaluator-resolved scope, never a request query echo, and is added
/// only on a successful 200 outcome (including empty/complete=false pages).
#[allow(clippy::too_many_arguments)]
fn full_search_json_with_deadline_cancel_and_budget_scoped(
    searcher: &Searcher,
    q: &str,
    limit: usize,
    offset: usize,
    deadline: Option<Instant>,
    cancel: Option<&SearchCancelFlag>,
    mut budget: Option<&mut ContextWorkBudget>,
    mount: Option<&str>,
    scope_evidence: bool,
) -> anyhow::Result<Value> {
    if limit == 0 || limit > MAX_SEARCH_LIMIT {
        return Err(QueryError(format!("limit must be between 1 and {MAX_SEARCH_LIMIT}")).into());
    }
    if offset > MAX_OFFSET {
        return Err(QueryError(format!(
            "offset {offset} exceeds the server limit of {MAX_OFFSET}"
        ))
        .into());
    }
    let want = limit
        .checked_add(offset)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| QueryError("limit + offset overflows usize".into()))?;
    let query = parse_query(q);
    let stop_cause = std::cell::Cell::new(None::<SearchStopCause>);
    let mut checkpoint = || {
        #[cfg(test)]
        search_disconnect_test_hook::on_checkpoint(q, cancel);
        if stop_cause.get().is_some() {
            return true;
        }
        // Fixed priority at one checkpoint: an already-expired wall deadline
        // wins over the cancellation flag. The first stop cause is final and
        // independent errors are never rewritten by a later flag change.
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            stop_cause.set(Some(SearchStopCause::Deadline));
            true
        } else if cancel.is_some_and(|flag| flag.is_cancelled()) {
            stop_cause.set(Some(SearchStopCause::Cancelled));
            true
        } else {
            false
        }
    };
    let search_budget = budget
        .as_deref_mut()
        .map(|budget| budget as &mut dyn SearchReadBudget);
    let (out, resolved_mount) = match mount {
        None => (
            searcher
                .search_with_checkpoint_and_budget(&query, want, &mut checkpoint, search_budget)
                .map_err(|error| map_search_checkpoint_error(stop_cause.get(), error))?,
            None,
        ),
        Some(mount) => {
            let (out, resolved_mount) = searcher
                .search_in_mount_with_checkpoint_and_budget_and_scope(
                    mount,
                    &query,
                    want,
                    &mut checkpoint,
                    search_budget,
                )
                .map_err(|error| map_mount_search_checkpoint_error(stop_cause.get(), error))?;
            (out, Some(resolved_mount))
        }
    };
    let mut cache: HashMap<String, String> = HashMap::new();
    let mut hits = Vec::new();
    for h in out.hits.iter().skip(offset).take(limit) {
        // Coordinate assembly uses the same fixed deadline-before-cancel
        // priority and checks at each retained hit boundary.
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(SearchDeadlineExceeded {
                scanned_files: out.scanned_files,
                candidate_files: out.candidate_files,
            }
            .into());
        }
        if cancel.is_some_and(|flag| flag.is_cancelled()) {
            return Err(SearchCancelled.into());
        }
        let text = match file_text_budgeted(searcher, &mut cache, &h.path, budget.as_deref_mut()) {
            Ok(text) => text,
            Err(SourceReadError::WorkLimit(used)) => {
                return Err(SearchReadBudgetError::WorkLimit { used }.into());
            }
            Err(SourceReadError::DeadlineExceeded) => {
                return Err(SearchReadBudgetError::DeadlineExceeded.into());
            }
            Err(error) => return Err(source_read_api_error(error).into()),
        };
        let (sl, sc) = byte_to_utf16_position(text, h.start_byte as usize);
        let (el, ec) = byte_to_utf16_position(text, h.end_byte as usize);
        hits.push(json!({
            "path": h.path, "kind": h.kind, "text": h.text,
            "start_byte": h.start_byte, "end_byte": h.end_byte,
            "start_line": sl, "start_character": sc,
            "end_line": el, "end_character": ec,
            "highlight_start": h.highlight_start,
            "highlight_end": h.highlight_end,
        }));
    }
    // `has_more` is about retained hits; `complete` also covers local caps.
    let has_more = out.hits.len() > offset + hits.len();
    let next_offset = next_page(offset, hits.len(), has_more);
    let complete = !out.truncated && !has_more;
    let mut response = json!({
        "snapshot_id": searcher.snapshot_id(),
        "hits": hits,
        "next_offset": next_offset,
        "complete": complete,
        "truncated": out.truncated,
        "candidate_files": out.candidate_files,
        "scanned_files": out.scanned_files,
        "full_scan": out.full_scan,
    });
    if scope_evidence {
        let Some(resolved_mount) = resolved_mount else {
            return Err(
                QueryError("scope_evidence=1 requires an explicit mount selector".into()).into(),
            );
        };
        response
            .as_object_mut()
            .expect("search response is an object")
            .insert("mount".to_string(), Value::String(resolved_mount));
    }
    Ok(response)
}

#[cfg(test)]
fn v1_search_in_with_deadline(
    searcher: &Searcher,
    p: V1Search,
    search_deadline: Duration,
) -> Result<Json<Value>, ApiError> {
    v1_search_in_with_deadline_and_cancel(searcher, p, search_deadline, None)
}

fn v1_search_in_with_deadline_and_cancel(
    searcher: &Searcher,
    p: V1Search,
    search_deadline: Duration,
    cancel: Option<&SearchCancelFlag>,
) -> Result<Json<Value>, ApiError> {
    validate_search_scope_pin(searcher, &p)?;
    let scope_evidence = validate_search_scope_evidence_options(&p)?;
    let limit = p.limit.unwrap_or(100).clamp(1, MAX_SEARCH_LIMIT);
    let offset = paged_offset(p.offset)?;
    let deadline = Instant::now().checked_add(search_deadline);
    Ok(Json(
        full_search_json_with_deadline_cancel_and_budget_scoped(
            searcher,
            &p.q,
            limit,
            offset,
            deadline,
            cancel,
            None,
            p.mount.as_deref(),
            scope_evidence,
        )?,
    ))
}

/// Default/maximum AST page item count (a hit or an empty-hit matched file is
/// one item). Mirrors the legacy 500-hit per-file cap so a single >500-hit
/// file can span pages while a page stays bounded.
const AST_PAGE_LIMIT_DEFAULT: usize = 500;
const AST_PAGE_LIMIT_MAX: usize = 500;
const AST_CURSOR_VERSION: u32 = 1;
const AST_CURSOR_MAX_ENCODED_BYTES: usize = 256 * 1024;
const AST_CURSOR_MAX_CONTRIBUTOR_BYTES: usize = 64 * 1024;
const AST_PLAN_MODE_EXACT: &str = "exact_candidates";
const AST_PLAN_MODE_FULL: &str = "full_scan";
const AST_PLAN_MODE_DEGRADED: &str = "full_scan_degraded";

#[derive(Deserialize)]
struct V1SearchAst {
    q: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AstCursor {
    v: u32,
    snapshot_id: String,
    query_digest: String,
    plan_mode: String,
    last_item: Option<AstCursorItem>,
    resume: AstCursorResume,
    /// Set only while resuming inside the same file: carries the full-file
    /// contributing text values and UTF-16 resume position so later pages
    /// evaluate only the remaining suffix without losing AND/OR/NOT truth.
    #[serde(default)]
    file_context: Option<AstCursorFileContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AstCursorFileContext {
    path: String,
    contributing_values: Vec<String>,
    /// Per-contributor probed state, aligned with `contributing_values`.
    /// Continuations reuse the already-discovered next hit (or exhausted EOF
    /// marker) instead of re-scanning the remaining file for sparse literals.
    #[serde(default)]
    contributor_states: Vec<AstContributorState>,
    /// Legacy cursor field accepted only for fallback compatibility; new
    /// cursors never emit it and usability requires `contributor_states`.
    #[serde(default, skip_serializing)]
    contributor_offsets: Vec<usize>,
    resume_start_byte: usize,
    start_line: u32,
    start_character: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum AstContributorState {
    Next { start_byte: usize, end_byte: usize },
    Exhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AstCursorItem {
    Hit {
        path: String,
        start_byte: usize,
        end_byte: usize,
    },
    File {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum AstCursorResume {
    /// Evaluate candidate path `path` (inclusive); when `last_item` is a Hit
    /// on the same path, hits at or before it are skipped.
    At { path: String },
    /// Start strictly after candidate path `path`.
    After { path: String },
}

fn ast_hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn ast_hex_decode(raw: &str) -> Option<Vec<u8>> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let bytes = raw.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn encode_ast_cursor(cursor: &AstCursor) -> Option<String> {
    let bytes = serde_json::to_vec(cursor).ok()?;
    Some(ast_hex_encode(&bytes))
}

fn encode_ast_cursor_required(cursor: &AstCursor) -> Result<String, ApiError> {
    encode_ast_cursor(cursor)
        .ok_or_else(|| ApiError::internal("failed to encode AST search cursor".into()))
}

fn ast_file_context_is_usable(
    context: &AstCursorFileContext,
    last_item: &Option<AstCursorItem>,
    resume: &AstCursorResume,
) -> bool {
    let total_bytes: usize = context.contributing_values.iter().map(String::len).sum();
    !context.path.is_empty()
        && !context.contributing_values.is_empty()
        && context
            .contributing_values
            .iter()
            .all(|value| !value.is_empty())
        && context.contributor_states.len() == context.contributing_values.len()
        && context.contributor_states.iter().all(|state| match state {
            AstContributorState::Next {
                start_byte,
                end_byte,
            } => start_byte <= end_byte,
            AstContributorState::Exhausted => true,
        })
        && total_bytes <= AST_CURSOR_MAX_CONTRIBUTOR_BYTES
        && matches!(
            last_item,
            Some(AstCursorItem::Hit {
                path,
                start_byte,
                ..
            }) if path == &context.path && start_byte == &context.resume_start_byte
        )
        && matches!(resume, AstCursorResume::At { path } if path == &context.path)
}

fn decode_ast_cursor(raw: &str) -> Result<AstCursor, ApiError> {
    if raw.is_empty() || raw.len() > AST_CURSOR_MAX_ENCODED_BYTES || !raw.len().is_multiple_of(2) {
        return Err(ApiError::invalid_cursor(
            "cursor is empty, too long, or not hex-encoded".into(),
        ));
    }
    let Some(bytes) = ast_hex_decode(raw) else {
        return Err(ApiError::invalid_cursor(
            "cursor is not valid lowercase/uppercase hex".into(),
        ));
    };
    let mut cursor: AstCursor = serde_json::from_slice(&bytes)
        .map_err(|error| ApiError::invalid_cursor(format!("cursor is malformed: {error}")))?;
    if cursor.v != AST_CURSOR_VERSION {
        return Err(ApiError::unsupported_cursor_version(format!(
            "cursor version {} is not supported (expected {})",
            cursor.v, AST_CURSOR_VERSION
        )));
    }
    let digest_valid = cursor.query_digest.len() == 64
        && cursor
            .query_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit());
    let mode_valid = matches!(
        cursor.plan_mode.as_str(),
        AST_PLAN_MODE_EXACT | AST_PLAN_MODE_FULL | AST_PLAN_MODE_DEGRADED
    );
    let resume_valid = match &cursor.resume {
        AstCursorResume::At { path } | AstCursorResume::After { path } => !path.is_empty(),
    };
    let item_valid = match &cursor.last_item {
        None => true,
        Some(AstCursorItem::Hit { path, .. } | AstCursorItem::File { path }) => !path.is_empty(),
    };
    if cursor.snapshot_id.is_empty() || !digest_valid || !mode_valid || !resume_valid || !item_valid
    {
        return Err(ApiError::invalid_cursor(
            "cursor has missing or invalid fields".into(),
        ));
    }
    // `file_context` is an optimization hint: an oversized/empty/inconsistent
    // context (including one minted by an older/verbose encoder) is ignored
    // so the next page safely falls back to full-file evaluation instead of
    // rejecting a well-formed cursor with 400.
    if let Some(context) = &cursor.file_context {
        if !ast_file_context_is_usable(context, &cursor.last_item, &cursor.resume) {
            cursor.file_context = None;
        }
    }
    Ok(cursor)
}

fn ast_query_digest(ast: &QueryAst) -> Result<String, ApiError> {
    let canonical = serde_json::to_vec(ast)
        .map_err(|error| ApiError::internal(format!("failed to serialize query AST: {error}")))?;
    Ok(blake3::hash(&canonical).to_hex().to_string())
}

fn ast_plan_mode(plan_files_present: bool, budget_hit: bool) -> &'static str {
    if plan_files_present {
        AST_PLAN_MODE_EXACT
    } else if budget_hit {
        AST_PLAN_MODE_DEGRADED
    } else {
        AST_PLAN_MODE_FULL
    }
}

async fn v1_search_ast(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SearchAst>,
) -> Result<Json<Value>, ApiError> {
    let budget = st.ast_planner_budget;
    let search_deadline = st.search_deadline;
    run(&st, move |s| {
        v1_search_ast_in(s, p, budget, search_deadline)
    })
    .await
}

/// Strict once-decoded query whitelist for `GET /api/v1/search/literal`:
/// only `snapshot_id`, `q`, `limit` and `cursor` are accepted. Keys and values
/// are form/percent-decoded exactly once as valid UTF-8 with valid percent
/// escapes; unknown, duplicate and malformed parameters are typed 400 before
/// admission. Validation never writes decoded values back.
fn validate_search_literal_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "q" | "limit" | "cursor") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {LITERAL_SEARCH_ENDPOINT}; only snapshot_id, q, limit and cursor are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {LITERAL_SEARCH_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct V1SearchLiteral {
    snapshot_id: Option<String>,
    q: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
}

/// Strict decimal page limit for literal resumable search: default 100,
/// range 1..=200, never clamped. Empty, signed, fractional, non-digit and
/// out-of-range values are typed 400.
fn parse_literal_search_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_LITERAL_SEARCH_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_LITERAL_SEARCH_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_LITERAL_SEARCH_LIMIT}"
        ))
    })?;
    if !(1..=MAX_LITERAL_SEARCH_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_LITERAL_SEARCH_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

fn literal_search_outcome_str(outcome: LiteralSearchOutcome) -> &'static str {
    match outcome {
        LiteralSearchOutcome::Exhausted => "exhausted",
        LiteralSearchOutcome::HasMore => "has_more",
        LiteralSearchOutcome::BudgetExhausted => "budget_exhausted",
    }
}

fn literal_search_api_error(error: LiteralSearchError) -> ApiError {
    let message = error.to_string();
    match error {
        LiteralSearchError::SnapshotMismatch {
            requested,
            loaded,
        } => ApiError::conflict(format!(
            "literal search snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
        )),
        LiteralSearchError::UnsupportedQueryShape { .. }
        | LiteralSearchError::InvalidQueryLiteral { .. }
        | LiteralSearchError::InvalidLimit { .. } => ApiError::bad_request(message),
        LiteralSearchError::InvalidCursor { .. }
        | LiteralSearchError::CursorPositionInvalid { .. }
        | LiteralSearchError::CursorTooLarge { .. } => ApiError::invalid_cursor(message),
        LiteralSearchError::UnsupportedCursorVersion { .. } => {
            ApiError::unsupported_cursor_version(message)
        }
        LiteralSearchError::CursorSnapshotMismatch {
            requested,
            loaded,
        } => ApiError::conflict(format!(
            "literal search cursor snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
        )),
        LiteralSearchError::CursorQueryMismatch => ApiError::cursor_query_mismatch(message),
        LiteralSearchError::CursorCaseMismatch => ApiError::cursor_case_mismatch(message),
        LiteralSearchError::NonAdvancingCursor => ApiError::non_advancing_cursor(message),
        LiteralSearchError::DeadlineExceeded { .. } => {
            ApiError::search_deadline_exceeded(message)
        }
        LiteralSearchError::ContentMissing { .. } | LiteralSearchError::Search { .. } => {
            ApiError::internal("literal full-text search failed".to_string())
        }
    }
}

fn literal_search_coordinates_json() -> Value {
    json!({
        "byte_offset_unit": "utf8_bytes",
        "byte_offset_base": 0,
        "byte_range": "half_open",
        "line_base": 1,
        "column_unit": "utf8_bytes",
        "column_base": 1,
        "highlight_unit": "utf16_code_units",
        "highlight_base": 0,
    })
}

fn literal_search_response_json(page: &LiteralSearchPage, continuation: bool) -> Value {
    let hits: Vec<Value> = page
        .hits
        .iter()
        .map(|hit| {
            json!({
                "path": &hit.path,
                "kind": &hit.kind,
                "text": &hit.text,
                "start_byte": hit.start_byte,
                "end_byte": hit.end_byte,
                "line": hit.line,
                "col": hit.col,
                "highlight_start": hit.highlight_start,
                "highlight_end": hit.highlight_end,
            })
        })
        .collect();
    let budget_reason = page.work.budget_exhausted_kind.map(|kind| kind.as_str());
    let global_no_match =
        !continuation && page.outcome == LiteralSearchOutcome::Exhausted && page.hits.is_empty();
    let continuable = page.next_cursor.is_some();
    json!({
        "snapshot_id": &page.snapshot_id,
        "literal": &page.literal,
        "pattern_kind": page.pattern_kind.as_str(),
        "case_sensitive": page.case_sensitive,
        "limit": page.limit,
        "continuation": continuation,
        "global_no_match": global_no_match,
        "hits": hits,
        "outcome": literal_search_outcome_str(page.outcome),
        "next_cursor": &page.next_cursor,
        "continuable": continuable,
        "budget_exhausted_reason": budget_reason,
        "coordinates": literal_search_coordinates_json(),
        "work": {
            "algorithm": page.work.algorithm,
            "cursor_version": page.work.cursor_version,
            "limit": page.work.limit,
            "full_scan": page.work.full_scan,
            "non_ascii_superset_applied": page.work.non_ascii_superset_applied,
            "candidate_planner_runs": page.work.candidate_planner_runs,
            "candidate_files": page.work.candidate_files,
            "candidate_order_rank_lookups": page.work.candidate_order_rank_lookups,
            "candidate_order_sorted_files": page.work.candidate_order_sorted_files,
            "candidate_metadata_files": page.work.candidate_metadata_files,
            "candidate_metadata_bytes": page.work.candidate_metadata_bytes,
            "scanned_files": page.work.scanned_files,
            "content_read_files": page.work.content_read_files,
            "content_read_bytes": page.work.content_read_bytes,
            "content_decoded_bytes": page.work.content_decoded_bytes,
            "regex_evaluated_bytes": page.work.regex_evaluated_bytes,
            "matches_generated": page.work.matches_generated,
            "position_conversions": page.work.position_conversions,
            "line_table_builds": page.work.line_table_builds,
            "line_table_bytes": page.work.line_table_bytes,
            "entries_returned": page.work.entries_returned,
            "recomputed_previous_page_hits": page.work.recomputed_previous_page_hits,
            "budget_exhausted_kind": budget_reason,
        },
    })
}

fn literal_search_response_bytes(
    page: &LiteralSearchPage,
    continuation: bool,
) -> Result<Vec<u8>, ApiError> {
    let value = literal_search_response_json(page, continuation);
    let bytes = serde_json::to_vec(&value).map_err(|_| {
        ApiError::internal("failed to serialize literal search response".to_string())
    })?;
    if bytes.len() > LITERAL_SEARCH_RESPONSE_BYTES_MAX {
        return Err(ApiError::too_large(format!(
            "literal search response exceeds the fixed limit of {LITERAL_SEARCH_RESPONSE_BYTES_MAX} bytes"
        )));
    }
    Ok(bytes)
}

async fn v1_search_literal_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

async fn v1_search_literal(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SearchLiteral>,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    validate_search_literal_query_parameters(raw.as_deref())?;
    let search_deadline = st.search_deadline;
    run(&st, move |s| v1_search_literal_in(s, p, search_deadline)).await
}

fn v1_search_literal_in(
    searcher: &Searcher,
    p: V1SearchLiteral,
    search_deadline: Duration,
) -> Result<Response, ApiError> {
    let deadline = Instant::now().checked_add(search_deadline);
    let mut now = || Instant::now();
    v1_search_literal_in_with_clock(searcher, p, deadline, &mut now)
}

fn v1_search_literal_in_with_clock(
    searcher: &Searcher,
    p: V1SearchLiteral,
    deadline: Option<Instant>,
    now: &mut dyn FnMut() -> Instant,
) -> Result<Response, ApiError> {
    v1_search_literal_in_with_checkpoint(searcher, p, &mut || {
        deadline.is_some_and(|deadline| now() >= deadline)
    })
}

fn v1_search_literal_in_with_checkpoint(
    searcher: &Searcher,
    p: V1SearchLiteral,
    check_deadline: &mut dyn FnMut() -> bool,
) -> Result<Response, ApiError> {
    // Pin presence/equality, limit and query/cursor validation order follows
    // #314's library order and precedes the deadline gate. Missing/empty pin
    // is a typed 400; any non-empty wrong pin is 409 snapshot_mismatch.
    let snapshot_id = match p.snapshot_id.as_deref() {
        Some(pin) if !pin.is_empty() => pin,
        _ => {
            return Err(ApiError::bad_request(
                "literal full-text search requires an explicit non-empty snapshot_id".to_string(),
            ))
        }
    };
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_literal_search_limit(p.limit.as_deref())?;
    let query = parse_query(p.q.as_deref().unwrap_or(""));
    let request = LiteralSearchRequest {
        limit,
        cursor: p.cursor.clone(),
        budget: DEFAULT_LITERAL_SEARCH_BUDGET,
    };
    let page = searcher
        .search_literal_fulltext_page_with_checkpoint(snapshot_id, &query, request, check_deadline)
        .map_err(literal_search_api_error)?;
    if check_deadline() {
        return Err(ApiError::search_deadline_exceeded(
            "literal full-text search deadline exceeded before response rendering".to_string(),
        ));
    }
    let continuation = p.cursor.is_some();
    let bytes = literal_search_response_bytes(&page, continuation)?;
    if check_deadline() {
        return Err(ApiError::search_deadline_exceeded(
            "literal full-text search deadline exceeded while serializing the response".to_string(),
        ));
    }
    let mut response = Response::new(axum::body::Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

fn ast_eval_api_error(error: EvalError) -> ApiError {
    let message = error.to_string();
    match error {
        EvalError::CandidatePlanStorage { .. }
        | EvalError::UnknownFileId { .. }
        | EvalError::AstInvariant { .. } => ApiError::internal(message),
        _ => ApiError::bad_request(message),
    }
}

/// Opt-in minimal text/path AST HTTP search. Reuses `parse_query_ast`,
/// `CompiledQueryAst` exact semantics and the conservative candidate planner
/// with the configured budget. The legacy `/api/v1/search` route is unchanged.
fn v1_search_ast_in(
    searcher: &Searcher,
    p: V1SearchAst,
    budget: AstPlannerBudget,
    search_deadline: Duration,
) -> Result<Json<Value>, ApiError> {
    v1_search_ast_in_with_scan_limit(searcher, p, budget, search_deadline, MAX_AST_SCAN_FILES)
}

fn v1_search_ast_in_with_scan_limit(
    searcher: &Searcher,
    p: V1SearchAst,
    budget: AstPlannerBudget,
    search_deadline: Duration,
    max_scan_files: usize,
) -> Result<Json<Value>, ApiError> {
    // The execution deadline starts before parse/compile/planning, not only
    // when the file-content scan begins.
    let deadline = Instant::now().checked_add(search_deadline);
    v1_search_ast_in_with_deadline(searcher, p, budget, deadline, max_scan_files)
}

fn ast_check_deadline(
    deadline: Option<Instant>,
    now: &mut dyn FnMut() -> Instant,
    scanned_files: usize,
    candidate_files: usize,
) -> Result<(), ApiError> {
    if deadline.is_some_and(|deadline| now() >= deadline) {
        let error: anyhow::Error = SearchDeadlineExceeded {
            scanned_files,
            candidate_files,
        }
        .into();
        return Err(error.into());
    }
    Ok(())
}

/// Work counters for evidence only: bytes passed to text evaluators, raw hit
/// ranges generated (before page trimming), and bytes scanned for UTF-16
/// line/character positioning. Counts exclude planner work and are not a
/// timing benchmark.
#[derive(Debug, Clone, Copy, Default)]
struct AstWorkMetrics {
    evaluator_bytes: usize,
    generated_hits: usize,
    utf16_prefix_bytes: usize,
}

struct AstUtf16Tracker {
    byte: usize,
    line: u32,
    character: u32,
}

impl AstUtf16Tracker {
    fn new(byte: usize, line: u32, character: u32) -> Self {
        Self {
            byte,
            line,
            character,
        }
    }

    /// Advance monotonically to `target` (a char boundary) and return the
    /// 0-based UTF-16 `(line, character)` there. Only newly traversed bytes are
    /// counted/scanned, never the whole file prefix.
    fn advance_to(&mut self, text: &str, target: usize, work: &mut AstWorkMetrics) -> (u32, u32) {
        let target = target.min(text.len());
        if target < self.byte || !text.is_char_boundary(target) {
            return (self.line, self.character);
        }
        work.utf16_prefix_bytes = work
            .utf16_prefix_bytes
            .saturating_add(target.saturating_sub(self.byte));
        for ch in text[self.byte..target].chars() {
            if ch == '\n' {
                self.line = self.line.saturating_add(1);
                self.character = 0;
            } else {
                self.character = self.character.saturating_add(ch.len_utf16() as u32);
            }
        }
        self.byte = target;
        (self.line, self.character)
    }
}

fn ast_next_literal(text: &str, value: &str, from: usize) -> Option<(usize, usize)> {
    if value.is_empty() || from > text.len() || !text.is_char_boundary(from) {
        return None;
    }
    let relative = text[from..].find(value)?;
    let start = from + relative;
    Some((start, start + value.len()))
}

fn ast_next_literal_counted(
    text: &str,
    value: &str,
    from: usize,
    work: &mut AstWorkMetrics,
) -> Option<(usize, usize)> {
    let result = ast_next_literal(text, value, from);
    let scanned = match result {
        Some((_, end)) => end.saturating_sub(from),
        None => text.len().saturating_sub(from.min(text.len())),
    };
    work.evaluator_bytes = work.evaluator_bytes.saturating_add(scanned);
    result
}

/// Per-contributor chain offsets after a full-file evaluation stopped at
/// `key`. Each offset is the previous chain occurrence end (or 0), so a later
/// continuation resumes the exact same leftmost-first non-overlapping chain
/// on the full text rather than re-aligning at a slice boundary.
/// Probe each contributor's leftmost-first non-overlapping chain on the full
/// text until its first occurrence strictly after `key`; record that next
/// occurrence (or exhausted EOF) so continuation pages never rescan a sparse
/// literal's whole tail again.
fn literal_next_states_after_key(
    text: &str,
    values: &[String],
    key: (usize, usize),
    work: &mut AstWorkMetrics,
) -> Vec<AstContributorState> {
    values
        .iter()
        .map(|value| {
            let mut offset = 0usize;
            loop {
                match ast_next_literal_counted(text, value, offset, work) {
                    Some((start, end)) if (start, end) > key => {
                        return AstContributorState::Next {
                            start_byte: start,
                            end_byte: end,
                        };
                    }
                    Some((_, end)) => offset = end,
                    None => return AstContributorState::Exhausted,
                }
            }
        })
        .collect()
}

/// Merge each contributor's already-probed next occurrence from its own
/// chain on the full file text. Popping a candidate advances only that
/// contributor's state to the next probed occurrence (or exhausted); an
/// acceptable lookahead hit is left unconsumed in `states` for the next page.
fn contributing_hits_from_states(
    text: &str,
    values: &[String],
    states: &[AstContributorState],
    filter_after: Option<(usize, usize)>,
    limit: usize,
    work: &mut AstWorkMetrics,
) -> (Vec<EvalHit>, Vec<AstContributorState>, bool) {
    let mut current_states = states.to_vec();
    let mut heap: BinaryHeap<Reverse<(usize, usize, usize)>> = BinaryHeap::new();
    for (index, state) in current_states.iter().enumerate() {
        if let AstContributorState::Next {
            start_byte,
            end_byte,
        } = *state
        {
            heap.push(Reverse((start_byte, end_byte, index)));
        }
    }
    let mut out = Vec::new();
    let mut last_seen: Option<(usize, usize)> = None;
    let mut has_more = false;
    while let Some(Reverse((start, end, index))) = heap.pop() {
        work.generated_hits = work.generated_hits.saturating_add(1);
        let range = (start, end);
        let is_duplicate = last_seen == Some(range);
        if !is_duplicate {
            last_seen = Some(range);
        }
        let acceptable =
            !is_duplicate && filter_after.is_none_or(|(start, end)| range > (start, end));
        if acceptable && out.len() >= limit {
            has_more = true;
            // Do not consume/advance this state: next page must emit it.
            break;
        }
        let next = ast_next_literal_counted(text, &values[index], end, work);
        current_states[index] = match next {
            Some((next_start, next_end)) => AstContributorState::Next {
                start_byte: next_start,
                end_byte: next_end,
            },
            None => AstContributorState::Exhausted,
        };
        if let Some((next_start, next_end)) = next {
            heap.push(Reverse((next_start, next_end, index)));
        }
        if acceptable {
            out.push(EvalHit {
                start_byte: start,
                end_byte: end,
            });
        }
    }
    (out, current_states, has_more)
}

struct AstFileEmission {
    emitted: usize,
    has_more_in_file: bool,
    contributors: Vec<String>,
    contributor_states: Vec<AstContributorState>,
    /// `(start_byte, start_line, start_character)` of the last emitted hit.
    last_hit_start: Option<(usize, u32, u32)>,
}

#[allow(clippy::too_many_arguments)]
fn emit_ast_meta(
    searcher: &Searcher,
    compiled: &CompiledQueryAst,
    meta: &FileMeta,
    file_context: Option<&AstCursorFileContext>,
    filter_after: Option<(usize, usize)>,
    remaining_limit: usize,
    matched_files: &mut Vec<Value>,
    last_item: &mut Option<AstCursorItem>,
    work: &mut AstWorkMetrics,
) -> Result<AstFileEmission, ApiError> {
    let bytes = searcher.read_file_meta(meta)?;
    let text = String::from_utf8_lossy(&bytes);
    let continuation = file_context.filter(|context| {
        context.path == meta.path
            && context.resume_start_byte <= text.len()
            && text.is_char_boundary(context.resume_start_byte)
            && context.contributor_states.len() == context.contributing_values.len()
    });
    let (selected, contributors, contributor_states, tracker_start, has_more_in_file) =
        if let Some(context) = continuation {
            let resume_start = context.resume_start_byte;
            let (selected, next_states, has_more) = contributing_hits_from_states(
                &text,
                &context.contributing_values,
                &context.contributor_states,
                filter_after,
                remaining_limit,
                work,
            );
            (
                selected,
                context.contributing_values.clone(),
                next_states,
                (resume_start, context.start_line, context.start_character),
                has_more,
            )
        } else {
            work.evaluator_bytes = work.evaluator_bytes.saturating_add(text.len());
            let Some(EvalFileHits { hits, contributors }) = compiled
                .evaluate_file_with_contributors(&meta.path, &text)
                .map_err(ast_eval_api_error)?
            else {
                return Ok(AstFileEmission {
                    emitted: 0,
                    has_more_in_file: false,
                    contributors: Vec::new(),
                    contributor_states: Vec::new(),
                    last_hit_start: None,
                });
            };
            work.generated_hits = work.generated_hits.saturating_add(hits.len());
            if hits.is_empty() {
                matched_files.push(json!({
                    "path": meta.path,
                    "hits": [],
                }));
                *last_item = Some(AstCursorItem::File {
                    path: meta.path.clone(),
                });
                return Ok(AstFileEmission {
                    emitted: 1,
                    has_more_in_file: false,
                    contributors,
                    contributor_states: Vec::new(),
                    last_hit_start: None,
                });
            }
            let mut remaining = hits.into_iter().filter(|hit| {
                filter_after
                    .is_none_or(|(start, end)| (hit.start_byte, hit.end_byte) > (start, end))
            });
            let mut selected = Vec::new();
            for hit in remaining.by_ref().take(remaining_limit) {
                selected.push(hit);
            }
            let has_more = remaining.next().is_some();
            let states = if has_more {
                let last_key = selected
                    .last()
                    .map(|hit| (hit.start_byte, hit.end_byte))
                    .unwrap_or((0, 0));
                literal_next_states_after_key(&text, &contributors, last_key, work)
            } else {
                Vec::new()
            };
            (
                selected,
                contributors,
                states,
                (0usize, 0u32, 0u32),
                has_more,
            )
        };
    if selected.is_empty() {
        return Ok(AstFileEmission {
            emitted: 0,
            has_more_in_file: false,
            contributors,
            contributor_states,
            last_hit_start: None,
        });
    }
    let mut tracker = AstUtf16Tracker::new(tracker_start.0, tracker_start.1, tracker_start.2);
    let mut json_hits: Vec<Value> = Vec::with_capacity(selected.len());
    let mut last_hit_start = None;
    for hit in &selected {
        let (sl, sc) = tracker.advance_to(&text, hit.start_byte, work);
        let mut end_tracker = AstUtf16Tracker::new(hit.start_byte, sl, sc);
        let (el, ec) = end_tracker.advance_to(&text, hit.end_byte, work);
        json_hits.push(json!({
            "start_byte": hit.start_byte,
            "end_byte": hit.end_byte,
            "start_line": sl,
            "start_character": sc,
            "end_line": el,
            "end_character": ec,
        }));
        *last_item = Some(AstCursorItem::Hit {
            path: meta.path.clone(),
            start_byte: hit.start_byte,
            end_byte: hit.end_byte,
        });
        last_hit_start = Some((hit.start_byte, sl, sc));
    }
    matched_files.push(json!({
        "path": meta.path,
        "hits": json_hits,
    }));
    Ok(AstFileEmission {
        emitted: selected.len(),
        has_more_in_file,
        contributors,
        contributor_states,
        last_hit_start,
    })
}

fn ast_meta_has_match(
    searcher: &Searcher,
    compiled: &CompiledQueryAst,
    meta: &FileMeta,
    work: &mut AstWorkMetrics,
) -> Result<bool, ApiError> {
    let bytes = searcher.read_file_meta(meta)?;
    let text = String::from_utf8_lossy(&bytes);
    work.evaluator_bytes = work.evaluator_bytes.saturating_add(text.len());
    let Some(hits) = compiled
        .evaluate_file(&meta.path, &text)
        .map_err(ast_eval_api_error)?
    else {
        return Ok(false);
    };
    work.generated_hits = work.generated_hits.saturating_add(hits.len());
    Ok(true)
}

fn ast_paths_resume_index(paths: &[String], resume: Option<&AstCursorResume>) -> usize {
    match resume {
        None => 0,
        Some(AstCursorResume::At { path }) => {
            paths.partition_point(|candidate| candidate.as_str() < path.as_str())
        }
        Some(AstCursorResume::After { path }) => {
            paths.partition_point(|candidate| candidate.as_str() <= path.as_str())
        }
    }
}

fn ast_full_resume_offset(searcher: &Searcher, resume: Option<&AstCursorResume>) -> usize {
    match resume {
        None => 0,
        Some(AstCursorResume::At { path }) => searcher.file_scan_resume_index(path, true),
        Some(AstCursorResume::After { path }) => searcher.file_scan_resume_index(path, false),
    }
}

enum AstLookahead {
    More { path: String },
    NoMore,
    Cap { resume: AstCursorResume },
}

/// Look one matching item ahead after an exact page limit so `next_cursor` is
/// non-null only when more results exist (or when the scan cap leaves
/// unexamined candidates that a cursor can resume). Scanned files count
/// against the same page cap; deadline expiry is a typed 504.
#[allow(clippy::too_many_arguments)]
fn ast_lookahead(
    searcher: &Searcher,
    compiled: &CompiledQueryAst,
    plan_files: Option<&[String]>,
    start: AstCursorResume,
    scanned_files: &mut usize,
    max_scan_files: usize,
    deadline: Option<Instant>,
    now: &mut dyn FnMut() -> Instant,
    candidate_files: usize,
    work: &mut AstWorkMetrics,
) -> Result<AstLookahead, ApiError> {
    match plan_files {
        Some(paths) => {
            let mut index = ast_paths_resume_index(paths, Some(&start));
            let mut last_scanned: Option<String> = None;
            while index < paths.len() {
                if *scanned_files >= max_scan_files {
                    let resume = last_scanned
                        .map(|path| AstCursorResume::After { path })
                        .unwrap_or(start.clone());
                    return Ok(AstLookahead::Cap { resume });
                }
                ast_check_deadline(deadline, now, *scanned_files, candidate_files)?;
                let remaining = max_scan_files - *scanned_files;
                let take = remaining.min(AST_FILE_METAS_CHUNK);
                let end = (index + take).min(paths.len());
                let metas = searcher.store().file_metas_by_paths(&paths[index..end])?;
                for meta in &metas {
                    if *scanned_files >= max_scan_files {
                        let resume = last_scanned
                            .map(|path| AstCursorResume::After { path })
                            .unwrap_or(start.clone());
                        return Ok(AstLookahead::Cap { resume });
                    }
                    ast_check_deadline(deadline, now, *scanned_files, candidate_files)?;
                    *scanned_files += 1;
                    last_scanned = Some(meta.path.clone());
                    if ast_meta_has_match(searcher, compiled, meta, work)? {
                        return Ok(AstLookahead::More {
                            path: meta.path.clone(),
                        });
                    }
                }
                index = end;
            }
            Ok(AstLookahead::NoMore)
        }
        None => {
            let total = searcher.file_count();
            let mut offset = ast_full_resume_offset(searcher, Some(&start));
            let mut last_scanned: Option<String> = None;
            while offset < total {
                if *scanned_files >= max_scan_files {
                    let resume = last_scanned
                        .map(|path| AstCursorResume::After { path })
                        .unwrap_or(start.clone());
                    return Ok(AstLookahead::Cap { resume });
                }
                ast_check_deadline(deadline, now, *scanned_files, candidate_files)?;
                let remaining = max_scan_files - *scanned_files;
                let take = remaining.min(AST_FILE_METAS_CHUNK);
                let page = searcher.file_metas_in_order_page(offset, take);
                if page.is_empty() {
                    break;
                }
                for meta in &page {
                    if *scanned_files >= max_scan_files {
                        let resume = last_scanned
                            .map(|path| AstCursorResume::After { path })
                            .unwrap_or(start.clone());
                        return Ok(AstLookahead::Cap { resume });
                    }
                    ast_check_deadline(deadline, now, *scanned_files, candidate_files)?;
                    *scanned_files += 1;
                    last_scanned = Some(meta.path.clone());
                    if ast_meta_has_match(searcher, compiled, meta, work)? {
                        return Ok(AstLookahead::More {
                            path: meta.path.clone(),
                        });
                    }
                }
                offset += page.len();
            }
            Ok(AstLookahead::NoMore)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ast_search_response(
    searcher: &Searcher,
    matched_files: Vec<Value>,
    candidate_files: usize,
    scanned_files: usize,
    full_scan: bool,
    budget_hit: bool,
    scan_cap_hit: bool,
    next_cursor: Option<String>,
) -> Value {
    let partial = next_cursor.is_some();
    let exhausted = budget_hit;
    let truncated = budget_hit || scan_cap_hit;
    let complete = !truncated && !partial;
    let partial_reason = match (budget_hit, scan_cap_hit) {
        (true, true) => Some("candidate_planner_budget_exhausted;ast_scan_file_limit_reached"),
        (true, false) => Some("candidate_planner_budget_exhausted"),
        (false, true) => Some("ast_scan_file_limit_reached"),
        (false, false) => None,
    };
    json!({
        "snapshot_id": searcher.snapshot_id(),
        "files": matched_files,
        "next_cursor": next_cursor,
        "partial": partial,
        "exhausted": exhausted,
        "complete": complete,
        "truncated": truncated,
        "partial_reason": partial_reason,
        "candidate_files": candidate_files,
        "scanned_files": scanned_files,
        "full_scan": full_scan,
    })
}

/// Metadata lookup chunk size for finite AST candidate sets. Candidate paths
/// are fetched only through the unique `files.path_key` index in bounded
/// batches; the full `files` table is never materialized for candidates.
const AST_FILE_METAS_CHUNK: usize = 256;

fn build_ast_cursor(
    snapshot_id: &str,
    query_digest: &str,
    plan_mode: &str,
    last_item: &Option<AstCursorItem>,
    resume: AstCursorResume,
) -> Result<String, ApiError> {
    build_ast_cursor_with_context(
        snapshot_id,
        query_digest,
        plan_mode,
        last_item,
        resume,
        None,
    )
}

fn build_ast_cursor_with_context(
    snapshot_id: &str,
    query_digest: &str,
    plan_mode: &str,
    last_item: &Option<AstCursorItem>,
    resume: AstCursorResume,
    file_context: Option<AstCursorFileContext>,
) -> Result<String, ApiError> {
    // Never mint a cursor carrying an unusable context; decoding such a
    // context would ignore it anyway, so drop it on the encoding side too.
    let file_context =
        file_context.filter(|context| ast_file_context_is_usable(context, last_item, &resume));
    encode_ast_cursor_required(&AstCursor {
        v: AST_CURSOR_VERSION,
        snapshot_id: snapshot_id.to_string(),
        query_digest: query_digest.to_string(),
        plan_mode: plan_mode.to_string(),
        last_item: last_item.clone(),
        resume,
        file_context,
    })
}

fn ast_filter_after(
    resume_start: Option<&AstCursorResume>,
    last_item: Option<&AstCursorItem>,
    meta_path: &str,
) -> Option<(usize, usize)> {
    match (resume_start, last_item) {
        (
            Some(AstCursorResume::At { path }),
            Some(AstCursorItem::Hit {
                path: item_path,
                start_byte,
                end_byte,
            }),
        ) if path == meta_path && item_path == meta_path => Some((*start_byte, *end_byte)),
        _ => None,
    }
}

fn v1_search_ast_in_with_deadline(
    searcher: &Searcher,
    p: V1SearchAst,
    budget: AstPlannerBudget,
    deadline: Option<Instant>,
    max_scan_files: usize,
) -> Result<Json<Value>, ApiError> {
    let mut now = || Instant::now();
    v1_search_ast_in_with_clock(searcher, p, budget, deadline, max_scan_files, &mut now)
}

fn v1_search_ast_in_with_clock(
    searcher: &Searcher,
    p: V1SearchAst,
    budget: AstPlannerBudget,
    deadline: Option<Instant>,
    max_scan_files: usize,
    now: &mut dyn FnMut() -> Instant,
) -> Result<Json<Value>, ApiError> {
    let mut work = AstWorkMetrics::default();
    v1_search_ast_in_with_clock_work(
        searcher,
        p,
        budget,
        deadline,
        max_scan_files,
        now,
        &mut work,
    )
}

fn v1_search_ast_in_with_clock_work(
    searcher: &Searcher,
    p: V1SearchAst,
    budget: AstPlannerBudget,
    deadline: Option<Instant>,
    max_scan_files: usize,
    now: &mut dyn FnMut() -> Instant,
    work: &mut AstWorkMetrics,
) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    ast_check_deadline(deadline, now, 0, 0)?;
    let limit = p.limit.unwrap_or(AST_PAGE_LIMIT_DEFAULT);
    if limit == 0 || limit > AST_PAGE_LIMIT_MAX {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {AST_PAGE_LIMIT_MAX}"
        )));
    }
    let cursor = match p.cursor.as_deref() {
        Some(raw) => {
            let cursor = decode_ast_cursor(raw)?;
            if cursor.snapshot_id != searcher.snapshot_id() {
                return Err(ApiError::conflict(format!(
                    "cursor snapshot {} is not the loaded snapshot {}",
                    cursor.snapshot_id,
                    searcher.snapshot_id()
                )));
            }
            Some(cursor)
        }
        None => None,
    };
    let ast = parse_query_ast(&p.q).map_err(|error| {
        ApiError::bad_request(format!("invalid query AST ({}): {error}", error.kind()))
    })?;
    let compiled = CompiledQueryAst::compile(&ast).map_err(ast_eval_api_error)?;
    let query_digest = ast_query_digest(&ast)?;
    if let Some(cursor) = &cursor {
        if cursor.query_digest != query_digest {
            return Err(ApiError::cursor_query_mismatch(
                "cursor query fingerprint does not match the requested query".into(),
            ));
        }
    }
    ast_check_deadline(deadline, now, 0, 0)?;
    let plan = searcher
        .plan_query_ast_candidates_with_budget(&ast, budget)
        .map_err(ast_eval_api_error)?;
    let plan_mode = ast_plan_mode(plan.files.is_some(), plan.budget_hit);
    if let Some(cursor) = &cursor {
        if cursor.plan_mode != plan_mode {
            return Err(ApiError::cursor_plan_mismatch(format!(
                "cursor plan mode {} does not match current plan mode {}",
                cursor.plan_mode, plan_mode
            )));
        }
    }
    let candidate_files = plan
        .files
        .as_ref()
        .map(Vec::len)
        .unwrap_or_else(|| searcher.file_count());
    ast_check_deadline(deadline, now, 0, candidate_files)?;

    let initial_last_item = cursor.as_ref().and_then(|cursor| cursor.last_item.clone());
    let initial_file_context = cursor
        .as_ref()
        .and_then(|cursor| cursor.file_context.clone());
    let resume_start = cursor.as_ref().map(|cursor| cursor.resume.clone());
    let mut last_item = initial_last_item.clone();
    let mut matched_files: Vec<Value> = Vec::new();
    let mut scanned_files = 0usize;
    let mut emitted_items = 0usize;
    let mut scan_cap_hit = false;
    let mut next_cursor: Option<String> = None;
    let mut last_scanned_path: Option<String> = None;
    let mut page_done = false;

    match &plan.files {
        Some(paths) => {
            if paths.is_empty() {
                // Empty exact candidates return without touching any file
                // metadata query or the full `files` table.
                ast_check_deadline(deadline, now, 0, 0)?;
                return Ok(Json(ast_search_response(
                    searcher,
                    matched_files,
                    0,
                    0,
                    plan.full_scan,
                    plan.budget_hit,
                    false,
                    None,
                )));
            }
            let mut path_index = ast_paths_resume_index(paths, resume_start.as_ref());
            while path_index < paths.len() && !page_done {
                if scanned_files >= max_scan_files {
                    scan_cap_hit = true;
                    let resume = last_scanned_path
                        .as_ref()
                        .map(|path| AstCursorResume::After { path: path.clone() })
                        .or_else(|| resume_start.clone())
                        .unwrap_or_else(|| AstCursorResume::At {
                            path: paths[path_index].clone(),
                        });
                    next_cursor = Some(build_ast_cursor(
                        searcher.snapshot_id(),
                        &query_digest,
                        plan_mode,
                        &last_item,
                        resume,
                    )?);
                    break;
                }
                ast_check_deadline(deadline, now, scanned_files, candidate_files)?;
                let remaining_cap = max_scan_files - scanned_files;
                let take = remaining_cap.min(AST_FILE_METAS_CHUNK);
                let end = (path_index + take).min(paths.len());
                let metas = searcher
                    .store()
                    .file_metas_by_paths(&paths[path_index..end])?;
                for meta in &metas {
                    if scanned_files >= max_scan_files {
                        scan_cap_hit = true;
                        let resume = last_scanned_path
                            .as_ref()
                            .map(|path| AstCursorResume::After { path: path.clone() })
                            .or_else(|| resume_start.clone())
                            .unwrap_or_else(|| AstCursorResume::At {
                                path: meta.path.clone(),
                            });
                        next_cursor = Some(build_ast_cursor(
                            searcher.snapshot_id(),
                            &query_digest,
                            plan_mode,
                            &last_item,
                            resume,
                        )?);
                        page_done = true;
                        break;
                    }
                    ast_check_deadline(deadline, now, scanned_files, candidate_files)?;
                    scanned_files += 1;
                    last_scanned_path = Some(meta.path.clone());
                    let filter = ast_filter_after(
                        resume_start.as_ref(),
                        initial_last_item.as_ref(),
                        &meta.path,
                    );
                    let emission = emit_ast_meta(
                        searcher,
                        &compiled,
                        meta,
                        initial_file_context.as_ref(),
                        filter,
                        limit - emitted_items,
                        &mut matched_files,
                        &mut last_item,
                        work,
                    )?;
                    emitted_items += emission.emitted;
                    if emission.has_more_in_file {
                        let resume = AstCursorResume::At {
                            path: meta.path.clone(),
                        };
                        let file_context = emission.last_hit_start.map(
                            |(resume_start_byte, start_line, start_character)| {
                                AstCursorFileContext {
                                    path: meta.path.clone(),
                                    contributing_values: emission.contributors.clone(),
                                    contributor_states: emission.contributor_states.clone(),
                                    contributor_offsets: Vec::new(),
                                    resume_start_byte,
                                    start_line,
                                    start_character,
                                }
                            },
                        );
                        next_cursor = Some(build_ast_cursor_with_context(
                            searcher.snapshot_id(),
                            &query_digest,
                            plan_mode,
                            &last_item,
                            resume,
                            file_context,
                        )?);
                        page_done = true;
                        break;
                    }
                    if emitted_items >= limit {
                        let look = ast_lookahead(
                            searcher,
                            &compiled,
                            Some(paths),
                            AstCursorResume::After {
                                path: meta.path.clone(),
                            },
                            &mut scanned_files,
                            max_scan_files,
                            deadline,
                            now,
                            candidate_files,
                            work,
                        )?;
                        match look {
                            AstLookahead::More { path } => {
                                next_cursor = Some(build_ast_cursor(
                                    searcher.snapshot_id(),
                                    &query_digest,
                                    plan_mode,
                                    &last_item,
                                    AstCursorResume::At { path },
                                )?);
                            }
                            AstLookahead::Cap { resume } => {
                                scan_cap_hit = true;
                                next_cursor = Some(build_ast_cursor(
                                    searcher.snapshot_id(),
                                    &query_digest,
                                    plan_mode,
                                    &last_item,
                                    resume,
                                )?);
                            }
                            AstLookahead::NoMore => {}
                        }
                        page_done = true;
                        break;
                    }
                }
                if page_done {
                    break;
                }
                path_index = end;
                if path_index < paths.len() && scanned_files >= max_scan_files {
                    scan_cap_hit = true;
                    let resume = last_scanned_path
                        .as_ref()
                        .map(|path| AstCursorResume::After { path: path.clone() })
                        .or_else(|| resume_start.clone())
                        .unwrap_or_else(|| AstCursorResume::At {
                            path: paths[path_index].clone(),
                        });
                    next_cursor = Some(build_ast_cursor(
                        searcher.snapshot_id(),
                        &query_digest,
                        plan_mode,
                        &last_item,
                        resume,
                    )?);
                    break;
                }
            }
        }
        None => {
            // Full-scan fallback (normal or planner-budget degraded) streams
            // metadata from the already loaded immutable snapshot in
            // deterministic (path, id) order: bounded pages, no full-table SQL
            // query, and no per-request full sort.
            let total = searcher.file_count();
            let mut offset = ast_full_resume_offset(searcher, resume_start.as_ref());
            while offset < total && !page_done {
                if scanned_files >= max_scan_files {
                    scan_cap_hit = true;
                    let fallback = match &resume_start {
                        Some(resume) => resume.clone(),
                        None => match searcher.file_metas_in_order_page(offset, 1).first() {
                            Some(meta) => AstCursorResume::At {
                                path: meta.path.clone(),
                            },
                            None => break,
                        },
                    };
                    let resume = last_scanned_path
                        .as_ref()
                        .map(|path| AstCursorResume::After { path: path.clone() })
                        .unwrap_or(fallback);
                    next_cursor = Some(build_ast_cursor(
                        searcher.snapshot_id(),
                        &query_digest,
                        plan_mode,
                        &last_item,
                        resume,
                    )?);
                    break;
                }
                ast_check_deadline(deadline, now, scanned_files, candidate_files)?;
                let remaining = max_scan_files - scanned_files;
                let take = remaining.min(AST_FILE_METAS_CHUNK);
                let page = searcher.file_metas_in_order_page(offset, take);
                if page.is_empty() {
                    break;
                }
                for meta in &page {
                    if scanned_files >= max_scan_files {
                        scan_cap_hit = true;
                        let resume = last_scanned_path
                            .as_ref()
                            .map(|path| AstCursorResume::After { path: path.clone() })
                            .or_else(|| resume_start.clone())
                            .unwrap_or_else(|| AstCursorResume::At {
                                path: meta.path.clone(),
                            });
                        next_cursor = Some(build_ast_cursor(
                            searcher.snapshot_id(),
                            &query_digest,
                            plan_mode,
                            &last_item,
                            resume,
                        )?);
                        page_done = true;
                        break;
                    }
                    ast_check_deadline(deadline, now, scanned_files, candidate_files)?;
                    scanned_files += 1;
                    last_scanned_path = Some(meta.path.clone());
                    let filter = ast_filter_after(
                        resume_start.as_ref(),
                        initial_last_item.as_ref(),
                        &meta.path,
                    );
                    let emission = emit_ast_meta(
                        searcher,
                        &compiled,
                        meta,
                        initial_file_context.as_ref(),
                        filter,
                        limit - emitted_items,
                        &mut matched_files,
                        &mut last_item,
                        work,
                    )?;
                    emitted_items += emission.emitted;
                    if emission.has_more_in_file {
                        let resume = AstCursorResume::At {
                            path: meta.path.clone(),
                        };
                        let file_context = emission.last_hit_start.map(
                            |(resume_start_byte, start_line, start_character)| {
                                AstCursorFileContext {
                                    path: meta.path.clone(),
                                    contributing_values: emission.contributors.clone(),
                                    contributor_states: emission.contributor_states.clone(),
                                    contributor_offsets: Vec::new(),
                                    resume_start_byte,
                                    start_line,
                                    start_character,
                                }
                            },
                        );
                        next_cursor = Some(build_ast_cursor_with_context(
                            searcher.snapshot_id(),
                            &query_digest,
                            plan_mode,
                            &last_item,
                            resume,
                            file_context,
                        )?);
                        page_done = true;
                        break;
                    }
                    if emitted_items >= limit {
                        let look = ast_lookahead(
                            searcher,
                            &compiled,
                            None,
                            AstCursorResume::After {
                                path: meta.path.clone(),
                            },
                            &mut scanned_files,
                            max_scan_files,
                            deadline,
                            now,
                            candidate_files,
                            work,
                        )?;
                        match look {
                            AstLookahead::More { path } => {
                                next_cursor = Some(build_ast_cursor(
                                    searcher.snapshot_id(),
                                    &query_digest,
                                    plan_mode,
                                    &last_item,
                                    AstCursorResume::At { path },
                                )?);
                            }
                            AstLookahead::Cap { resume } => {
                                scan_cap_hit = true;
                                next_cursor = Some(build_ast_cursor(
                                    searcher.snapshot_id(),
                                    &query_digest,
                                    plan_mode,
                                    &last_item,
                                    resume,
                                )?);
                            }
                            AstLookahead::NoMore => {}
                        }
                        page_done = true;
                        break;
                    }
                }
                if page_done {
                    break;
                }
                offset += page.len();
                if offset < total && scanned_files >= max_scan_files {
                    scan_cap_hit = true;
                    if let Some(path) = last_scanned_path.clone() {
                        next_cursor = Some(build_ast_cursor(
                            searcher.snapshot_id(),
                            &query_digest,
                            plan_mode,
                            &last_item,
                            AstCursorResume::After { path },
                        )?);
                    }
                    break;
                }
            }
        }
    }
    // The deadline may expire during the final file evaluation (or while a
    // capped scan/lookahead ends); never return a 200 result after expiry.
    ast_check_deadline(deadline, now, scanned_files, candidate_files)?;
    Ok(Json(ast_search_response(
        searcher,
        matched_files,
        candidate_files,
        scanned_files,
        plan.full_scan,
        plan.budget_hit,
        scan_cap_hit,
        next_cursor,
    )))
}
#[derive(Deserialize)]
struct V1FileSymbols {
    path: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    /// Outline is for navigation. Variables are hidden by default and can be
    /// requested explicitly for data-oriented clients.
    include_variables: Option<bool>,
    /// Fields are excluded from the navigation outline by default too.
    include_fields: Option<bool>,
    /// Reserved semantic filter; currently rejected instead of silently
    /// returning unfiltered outline results.
    origin: Option<String>,
}

async fn v1_file_symbols(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileSymbols>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_file_symbols_in(s, p)).await
}

fn v1_file_symbols_in(searcher: &Searcher, p: V1FileSymbols) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    if p.origin.is_some() {
        return Err(ApiError::bad_request(
            "file symbols does not support origin filtering yet; use /api/v1/xref or /api/v1/refs for origin-aware evidence"
                .to_string(),
        ));
    }
    let meta = searcher
        .store()
        .file_by_path(&p.path)?
        .ok_or_else(|| ApiError::not_found(format!("file not found: {}", p.path)))?;
    let limit = p.limit.unwrap_or(500).clamp(1, 2_000);
    let mut rows = searcher.store().outline_symbols_in_file(
        meta.id,
        limit + 1,
        p.include_variables.unwrap_or(false),
        p.include_fields.unwrap_or(false),
    )?;
    let truncated = rows.len() > limit;
    rows.truncate(limit);
    let text = String::from_utf8_lossy(&searcher.read_file(&p.path)?).into_owned();
    let index = Utf16LineIndex::new(&text);
    let symbols: Vec<Value> = rows
        .into_iter()
        .map(|s| {
            let (sl, sc) = index.position(s.start_byte as usize);
            let (el, ec) = index.position(s.end_byte as usize);
            json!({
                "symbol_id": s.id,
                "name": s.name,
                "kind": s.kind,
                "start_byte": s.start_byte,
                "end_byte": s.end_byte,
                "start_line": sl,
                "start_character": sc,
                "end_line": el,
                "end_character": ec,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "path": p.path,
        "symbols": symbols,
        "truncated": truncated,
    })))
}

#[derive(Deserialize)]
struct V1File {
    path: String,
    snapshot_id: Option<String>,
    start_line: Option<usize>,
    end_line: Option<usize>,
}

async fn v1_file(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1File>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_file_in(s, p)).await
}

fn v1_file_in(searcher: &Searcher, p: V1File) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    file_window_json(searcher, &p.path, p.start_line, p.end_line).map(Json)
}

#[derive(Deserialize)]
struct V1FileHistory {
    path: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    max_commits_scanned: Option<usize>,
    max_output_bytes: Option<usize>,
}

async fn v1_file_history(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileHistory>,
) -> Result<Json<Value>, ApiError> {
    let configured_root = st.history_repo_root.clone();
    run(&st, move |s| v1_file_history_in(s, p, configured_root)).await
}

fn history_entry_json(entry: &FileHistoryEntry) -> Value {
    json!({
        "commit": entry.commit,
        "parents": entry.parents,
        "author_name": entry.author_name,
        "author_email": entry.author_email,
        "author_time": entry.author_time,
        "committer_time": entry.committer_time,
        "subject": entry.subject,
    })
}

fn authorized_history_root(
    searcher: &Searcher,
    configured_root: Option<PathBuf>,
    operation: &str,
) -> Result<PathBuf, ApiError> {
    configured_root
        .or_else(|| searcher.source_root().map(Path::to_path_buf))
        .ok_or_else(|| {
            ApiError::history_repository_unavailable(format!(
                "no fixed authorized local repository root is configured for {operation}"
            ))
        })
}

fn source_revision_manifest(searcher: &Searcher) -> Value {
    match searcher.source_revision_metadata() {
        Some(source) => json!({ "source_revision": source }),
        None => json!({}),
    }
}

/// `GET /api/v1/file/history` — bounded read-only recent history for one
/// literal repo-relative path, starting at the clean commit recorded in the
/// pinned immutable snapshot. The repository root is fixed by the server
/// configuration (or the loaded generation manifest); no request parameter
/// can select a repository or revision.
fn v1_file_history_in(
    searcher: &Searcher,
    p: V1FileHistory,
    configured_root: Option<PathBuf>,
) -> Result<Json<Value>, ApiError> {
    let raw_snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if raw_snapshot_id.trim().is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/history and must be non-empty".to_string(),
        ));
    }
    // Keep the supplied non-blank pin byte-literal for exact snapshot identity:
    // trimming must never turn a wrong whitespace-wrapped pin into a match.
    check_snapshot(searcher, Some(raw_snapshot_id))?;
    let repo_root = authorized_history_root(searcher, configured_root, "history")?;
    let options = FileHistoryOptions {
        limit: p.limit.unwrap_or(DEFAULT_HISTORY_LIMIT),
        max_commits_scanned: p.max_commits_scanned.unwrap_or(DEFAULT_MAX_COMMITS_SCANNED),
        max_output_bytes: p.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
    };
    let manifest = source_revision_manifest(searcher);
    let history = recent_file_history_for_snapshot(&repo_root, &manifest, &p.path, options)
        .map_err(history_api_error)?;
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "recorded_commit": history.recorded_commit,
        "path": history.path,
        "limit": history.limit,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries.iter().map(history_entry_json).collect::<Vec<_>>(),
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct V1FileMountHistory {
    snapshot_id: Option<String>,
    path: Option<String>,
    limit: Option<String>,
    max_commits_scanned: Option<String>,
    max_output_bytes: Option<String>,
}

async fn v1_file_mount_history_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// Strict query whitelist and once-only form/percent decoding validation for
/// `GET /api/v1/file/mount-history` (#262): only `snapshot_id`, `path`,
/// `limit`, `max_commits_scanned` and `max_output_bytes` are accepted. The
/// generic extractor performs the single form decode; this validator only
/// checks raw percent escapes/UTF-8 and never writes decoded values back, so
/// literals such as `+`, `%2B` and Unicode are not double-decoded or trimmed.
fn validate_mount_file_history_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
            "snapshot_id" | "path" | "limit" | "max_commits_scanned" | "max_output_bytes"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {MOUNT_FILE_HISTORY_ENDPOINT}; only snapshot_id, path, limit, max_commits_scanned and max_output_bytes are supported and repository, mount, project and revision selection is fixed by the embedding server"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {MOUNT_FILE_HISTORY_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal history budget for the mount-history route: default when
/// omitted, accepted range 1..=max, never clamped. Empty, signed, fractional,
/// non-digit and out-of-range values are typed 400.
fn parse_mount_file_history_budget(
    raw: Option<&str>,
    name: &str,
    default: usize,
    max: usize,
) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}"
        )));
    }
    let value: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}"
        ))
    })?;
    if !(1..=max).contains(&value) {
        return Err(ApiError::bad_request(format!(
            "{name} {value} must be between 1 and {max}; values are not clamped"
        )));
    }
    Ok(value)
}

async fn v1_file_mount_history(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileMountHistory>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_mount_file_history_query_parameters(raw.as_deref())?;
    let config = st.mount_file_history.clone().ok_or_else(|| {
        ApiError::mount_file_history_unavailable(
            "the opt-in mount file history route is not enabled for this server".to_string(),
        )
    })?;
    let raw_snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if raw_snapshot_id.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "snapshot_id is required for {MOUNT_FILE_HISTORY_ENDPOINT} and must be non-empty"
        )));
    }
    // Byte-literal exact pin check before admission/Git: never trim a
    // non-blank request pin into a match for the fixed loaded snapshot.
    if raw_snapshot_id != config.fixed_snapshot_id {
        return Err(ApiError::conflict(format!(
            "snapshot pin does not match the loaded fixed snapshot for {MOUNT_FILE_HISTORY_ENDPOINT}"
        )));
    }
    let path = p.path.as_deref().ok_or_else(|| {
        ApiError::bad_request(format!(
            "path is required for {MOUNT_FILE_HISTORY_ENDPOINT} and must be a workspace-relative literal path"
        ))
    })?;
    if path.is_empty() {
        return Err(ApiError::bad_request(format!(
            "path for {MOUNT_FILE_HISTORY_ENDPOINT} must be non-empty"
        )));
    }
    let options = FileHistoryOptions {
        limit: parse_mount_file_history_budget(
            p.limit.as_deref(),
            "limit",
            DEFAULT_HISTORY_LIMIT,
            MAX_HISTORY_LIMIT,
        )?,
        max_commits_scanned: parse_mount_file_history_budget(
            p.max_commits_scanned.as_deref(),
            "max_commits_scanned",
            DEFAULT_MAX_COMMITS_SCANNED,
            MAX_COMMITS_SCANNED,
        )?,
        max_output_bytes: parse_mount_file_history_budget(
            p.max_output_bytes.as_deref(),
            "max_output_bytes",
            DEFAULT_MAX_OUTPUT_BYTES,
            MAX_OUTPUT_BYTES,
        )?,
    };
    let snapshot_id = raw_snapshot_id.to_string();
    let workspace_path = path.to_string();
    run(&st, move |searcher| {
        v1_file_mount_history_in(searcher, &config, &snapshot_id, &workspace_path, options)
    })
    .await
}

fn mount_file_history_json(result: &MountFileHistory) -> Value {
    let history = &result.history;
    json!({
        "snapshot_id": result.snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "recorded_commit": result.recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "limit": history.limit,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries.iter().map(history_entry_json).collect::<Vec<_>>(),
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })
}

/// `GET /api/v1/file/mount-history` (#262) thin adapter over #261
/// `recent_mount_file_history_for_snapshot`. This route is only registered by
/// the explicit embedder opt-in constructor; it never reads CURRENT, live
/// HEAD, cwd or request-selected roots, and its response never includes the
/// huge workspace provenance block or local absolute repository roots
/// (selected mounts with an absolute-path-shaped project name fail closed in
/// the shared #261 validation before any Git query).
fn v1_file_mount_history_in(
    searcher: &Searcher,
    config: &MountFileHistoryConfig,
    snapshot_id: &str,
    workspace_path: &str,
    options: FileHistoryOptions,
) -> Result<Json<Value>, ApiError> {
    if searcher.snapshot_id() != config.fixed_snapshot_id {
        return Err(ApiError::internal(
            "loaded snapshot does not match the fixed mount file history snapshot".to_string(),
        ));
    }
    let history = recent_mount_file_history_for_snapshot(
        searcher,
        snapshot_id,
        workspace_path,
        &config.authorized_mount_roots,
        options,
    )
    .map_err(mount_file_history_api_error)?;
    Ok(Json(mount_file_history_json(&history)))
}

fn mount_file_history_git_api_error(error: HistoryError) -> ApiError {
    match error {
        HistoryError::InvalidLimit { limit, max } => {
            ApiError::bad_request(format!("history limit {limit} must be between 1 and {max}"))
        }
        HistoryError::InvalidCommitScanCap { capacity, max } => ApiError::bad_request(format!(
            "history commit scan cap {capacity} must be between 1 and {max}"
        )),
        HistoryError::InvalidOutputByteCap { bytes, max } => ApiError::bad_request(format!(
            "history output byte cap {bytes} must be between 1 and {max}"
        )),
        HistoryError::InvalidPath { reason, .. } => {
            ApiError::bad_request(format!("invalid path for mount file history: {reason}"))
        }
        HistoryError::InvalidCommitId { .. } | HistoryError::SnapshotRevisionUnavailable { .. } => {
            ApiError::snapshot_revision_unavailable(
                "recorded mount revision is not a usable clean git commit".to_string(),
            )
        }
        HistoryError::NotGitRepository { .. } => ApiError::history_repository_unavailable(
            "authorized mount root is not a single git worktree root".to_string(),
        ),
        HistoryError::UnsupportedRepository { .. } => ApiError::history_repository_unsupported(
            "authorized mount repository is not supported for read-only history".to_string(),
        ),
        HistoryError::UnsupportedGitVersion { .. } => ApiError::history_git_unsupported(
            "git version is not supported; upgrade git to >= 2.45 (GIT_NO_LAZY_FETCH is available from git 2.45)"
                .to_string(),
        ),
        HistoryError::PathUnavailable { commit, path, .. } => ApiError::not_found(format!(
            "path {path:?} is not a tracked blob at recorded mount commit {commit}"
        )),
        HistoryError::CommitUnavailable { commit, .. } => ApiError::history_object_missing(format!(
            "recorded mount commit {commit} is not available in the authorized mount repository"
        )),
        HistoryError::MissingObject { object, .. } => {
            ApiError::history_object_missing(format!(
                "required git object {object} is missing or unreadable in the authorized mount repository"
            ))
        }
        HistoryError::MalformedCommit { .. } | HistoryError::GitCommand { .. } => {
            ApiError::internal("mount file history git operation failed".to_string())
        }
    }
}

fn mount_file_history_api_error(error: MountFileHistoryError) -> ApiError {
    match error {
        MountFileHistoryError::History(inner) => mount_file_history_git_api_error(inner),
        MountFileHistoryError::SnapshotMismatch { .. } => {
            ApiError::conflict("snapshot pin does not match the loaded fixed snapshot".to_string())
        }
        MountFileHistoryError::WorkspaceRepositoriesUnavailable { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "snapshot has no usable multi-repository workspace provenance for mount file history"
                    .to_string(),
            )
        }
        MountFileHistoryError::InvalidWorkspaceRepositories { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "snapshot multi-repository workspace provenance is invalid for mount file history"
                    .to_string(),
            )
        }
        MountFileHistoryError::InvalidMountAuthorization { .. } => {
            ApiError::mount_file_authorization_unavailable(
                "caller-authorized mount mapping is invalid for mount file history".to_string(),
            )
        }
        MountFileHistoryError::MountNotFound { .. } => ApiError::not_found(
            "workspace path does not belong to any captured mount in this fixed snapshot"
                .to_string(),
        ),
        MountFileHistoryError::AmbiguousMount { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "workspace path is ambiguous across captured mounts in this fixed snapshot"
                    .to_string(),
            )
        }
        MountFileHistoryError::UncapturedFile { .. } => ApiError::mount_file_uncaptured(
            "workspace path was not captured in this fixed snapshot".to_string(),
        ),
        MountFileHistoryError::MountProvenanceUnavailable {
            mount, kind, status, ..
        } => ApiError::mount_file_provenance_unavailable(format!(
            "captured mount {mount:?} is not a clean verified git revision for mount file history (kind={kind}, status={status})"
        )),
        MountFileHistoryError::MountNotAuthorized { mount } => {
            ApiError::mount_file_authorization_unavailable(format!(
                "captured mount {mount:?} has no caller-authorized local Git root for mount file history"
            ))
        }
        MountFileHistoryError::MountRootMismatch { mount, .. } => {
            ApiError::mount_file_authorization_unavailable(format!(
                "authorized local Git root for mount {mount:?} does not match the fixed captured mount root"
            ))
        }
        MountFileHistoryError::SnapshotStore { .. } => ApiError::internal(
            "failed to read fixed snapshot metadata for mount file history".to_string(),
        ),
    }
}

#[derive(Deserialize)]
struct V1FileMountBlame {
    snapshot_id: Option<String>,
    path: Option<String>,
    start_line: usize,
    end_line: usize,
}

async fn v1_file_mount_blame_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// Strict query whitelist and once-only form/percent decode validation for the
/// explicit-opt-in `GET /api/v1/file/mount-blame` (#283): only required
/// `snapshot_id`, `path`, `start_line` and `end_line` are accepted. No budget,
/// repository, mount, project, revision or root parameter is accepted.
fn validate_mount_file_blame_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
            "snapshot_id" | "path" | "start_line" | "end_line"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {MOUNT_FILE_BLAME_ENDPOINT}; only snapshot_id, path, start_line and end_line are supported and repository, root, mount, project, revision and blame budget selection are fixed by the embedding server"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {MOUNT_FILE_BLAME_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

async fn v1_file_mount_blame(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileMountBlame>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_mount_file_blame_query_parameters(raw.as_deref())?;
    let config = st.mount_file_blame.clone().ok_or_else(|| {
        ApiError::internal(
            "the opt-in mount file blame route is not enabled for this server".to_string(),
        )
    })?;
    let raw_snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if raw_snapshot_id.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "snapshot_id is required for {MOUNT_FILE_BLAME_ENDPOINT} and must be non-empty"
        )));
    }
    // Byte-literal exact pin check before admission/Git: never trim a
    // non-blank request pin into a match for the fixed loaded snapshot.
    if raw_snapshot_id != config.fixed_snapshot_id {
        return Err(ApiError::conflict(format!(
            "snapshot pin does not match the loaded fixed snapshot for {MOUNT_FILE_BLAME_ENDPOINT}"
        )));
    }
    let path = p.path.as_deref().ok_or_else(|| {
        ApiError::bad_request(format!(
            "path is required for {MOUNT_FILE_BLAME_ENDPOINT} and must be a workspace-relative literal path"
        ))
    })?;
    if path.is_empty() {
        return Err(ApiError::bad_request(format!(
            "path for {MOUNT_FILE_BLAME_ENDPOINT} must be non-empty"
        )));
    }
    let snapshot_id = raw_snapshot_id.to_string();
    let workspace_path = path.to_string();
    let start_line = p.start_line;
    let end_line = p.end_line;
    run(&st, move |searcher| {
        v1_file_mount_blame_in(
            searcher,
            &config,
            &snapshot_id,
            &workspace_path,
            start_line,
            end_line,
        )
    })
    .await
}

fn mount_file_blame_json(result: &MountFileBlame) -> Value {
    let blame = &result.blame;
    json!({
        "snapshot_id": result.snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "recorded_commit": result.recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "start_line": blame.start_line,
        "end_line": blame.end_line,
        "max_lines": blame.max_lines,
        "max_output_bytes": blame.max_output_bytes,
        "timeout_ms": blame.timeout_ms,
        "lines": blame.lines.iter().map(|line| json!({
            "line_number": line.line_number,
            "commit": line.commit,
            "source_path": line.source_path,
            "original_line": line.original_line,
        })).collect::<Vec<_>>(),
        "output_bytes": blame.output_bytes,
        "complete": blame.complete,
        "truncated": blame.truncated,
        "shallow": blame.shallow,
        "moves_copies_followed": blame.moves_copies_followed,
        "attribution_note": blame.attribution_note,
        "incomplete_reasons": blame
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })
}

/// `GET /api/v1/file/mount-blame` (#283/#285) thin adapter over #281
/// `pinned_mount_file_blame_for_snapshot`. This route is only registered by
/// the explicit embedder opt-in constructors or the explicit repeatable
/// non-empty loopback-only CLI `--mount-blame-root` configuration; it never reads CURRENT, live
/// HEAD, worktree, cwd or request-selected roots, never changes the shared
/// single-repo blame or mount-history routes, and never exposes host paths,
/// authorization mappings or Git stderr.
fn v1_file_mount_blame_in(
    searcher: &Searcher,
    config: &MountFileBlameConfig,
    snapshot_id: &str,
    workspace_path: &str,
    start_line: usize,
    end_line: usize,
) -> Result<Json<Value>, ApiError> {
    if searcher.snapshot_id() != config.fixed_snapshot_id {
        return Err(ApiError::internal(
            "loaded snapshot does not match the fixed mount file blame snapshot".to_string(),
        ));
    }
    let blame = pinned_mount_file_blame_for_snapshot(
        searcher,
        snapshot_id,
        workspace_path,
        start_line,
        end_line,
        &config.authorized_mount_roots,
        FileBlameOptions::default(),
    )
    .map_err(mount_file_blame_api_error)?;
    Ok(Json(mount_file_blame_json(&blame)))
}

fn mount_file_blame_git_api_error(error: HistoryError) -> ApiError {
    match error {
        HistoryError::InvalidLimit { limit, max } => {
            ApiError::bad_request(format!("history limit {limit} must be between 1 and {max}"))
        }
        HistoryError::InvalidCommitScanCap { capacity, max } => ApiError::bad_request(format!(
            "history commit scan cap {capacity} must be between 1 and {max}"
        )),
        HistoryError::InvalidOutputByteCap { bytes, max } => ApiError::bad_request(format!(
            "history output byte cap {bytes} must be between 1 and {max}"
        )),
        HistoryError::InvalidPath { reason, .. } => {
            ApiError::bad_request(format!("invalid path for mount file blame: {reason}"))
        }
        HistoryError::InvalidCommitId { .. } | HistoryError::SnapshotRevisionUnavailable { .. } => {
            ApiError::snapshot_revision_unavailable(
                "recorded mount revision is not a usable clean git commit".to_string(),
            )
        }
        HistoryError::NotGitRepository { .. } => ApiError::history_repository_unavailable(
            "authorized mount root is not a single git worktree root".to_string(),
        ),
        HistoryError::UnsupportedRepository { .. } => ApiError::history_repository_unsupported(
            "authorized mount repository is not supported for read-only blame".to_string(),
        ),
        HistoryError::UnsupportedGitVersion { .. } => ApiError::history_git_unsupported(
            "git version is not supported; upgrade git to >= 2.45 (GIT_NO_LAZY_FETCH is available from git 2.45)"
                .to_string(),
        ),
        HistoryError::PathUnavailable { commit, path, .. } => ApiError::not_found(format!(
            "path {path:?} is not a tracked blob at recorded mount commit {commit}"
        )),
        HistoryError::CommitUnavailable { commit, .. } => ApiError::history_object_missing(format!(
            "recorded mount commit {commit} is not available in the authorized mount repository"
        )),
        HistoryError::MissingObject { object, .. } => {
            ApiError::history_object_missing(format!(
                "required git object {object} is missing or unreadable in the authorized mount repository"
            ))
        }
        HistoryError::MalformedCommit { .. } | HistoryError::GitCommand { .. } => {
            ApiError::internal("mount file blame git operation failed".to_string())
        }
    }
}

fn mount_file_blame_api_error(error: MountFileBlameError) -> ApiError {
    match error {
        MountFileBlameError::History(inner) => mount_file_blame_git_api_error(inner),
        MountFileBlameError::Blame(inner) => match inner {
            BlameError::History(history) => mount_file_blame_git_api_error(history),
            BlameError::InvalidLineRange { .. }
            | BlameError::LineRangeTooLarge { .. }
            | BlameError::LineOutOfRange { .. } => ApiError::bad_request(inner.to_string()),
            BlameError::UnsupportedConfiguration { .. } => {
                ApiError::history_repository_unsupported(inner.to_string())
            }
            BlameError::InvalidMaxLines { .. }
            | BlameError::InvalidOutputByteCap { .. }
            | BlameError::InvalidTimeoutMs { .. }
            | BlameError::MalformedOutput { .. } => ApiError::internal(inner.to_string()),
        },
        MountFileBlameError::SnapshotMismatch { .. } => {
            ApiError::conflict("snapshot pin does not match the loaded fixed snapshot".to_string())
        }
        MountFileBlameError::WorkspaceRepositoriesUnavailable { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "snapshot has no usable multi-repository workspace provenance for mount file blame"
                    .to_string(),
            )
        }
        MountFileBlameError::InvalidWorkspaceRepositories { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "snapshot multi-repository workspace provenance is invalid for mount file blame"
                    .to_string(),
            )
        }
        MountFileBlameError::InvalidMountAuthorization { .. } => {
            ApiError::mount_file_authorization_unavailable(
                "caller-authorized mount mapping is invalid for mount file blame".to_string(),
            )
        }
        MountFileBlameError::MountNotFound { .. } => ApiError::not_found(
            "workspace path does not belong to any captured mount in this fixed snapshot"
                .to_string(),
        ),
        MountFileBlameError::AmbiguousMount { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "workspace path is ambiguous across captured mounts in this fixed snapshot"
                    .to_string(),
            )
        }
        MountFileBlameError::UncapturedFile { .. } => ApiError::mount_file_uncaptured(
            "workspace path was not captured in this fixed snapshot".to_string(),
        ),
        MountFileBlameError::MountProvenanceUnavailable {
            mount, kind, status, ..
        } => ApiError::mount_file_provenance_unavailable(format!(
            "captured mount {mount:?} is not a clean verified git revision for mount file blame (kind={kind}, status={status})"
        )),
        MountFileBlameError::MountNotAuthorized { mount } => {
            ApiError::mount_file_authorization_unavailable(format!(
                "captured mount {mount:?} has no caller-authorized local Git root for mount file blame"
            ))
        }
        MountFileBlameError::MountRootMismatch { mount, .. } => {
            ApiError::mount_file_authorization_unavailable(format!(
                "authorized local Git root for mount {mount:?} does not match the fixed captured mount root"
            ))
        }
        MountFileBlameError::SnapshotStore { .. } => ApiError::internal(
            "failed to read fixed snapshot metadata for mount file blame".to_string(),
        ),
    }
}

#[derive(Deserialize)]
struct V1FileMountDiff {
    old_snapshot_id: Option<String>,
    new_snapshot_id: Option<String>,
    path: Option<String>,
    max_output_bytes: Option<String>,
    max_lines: Option<String>,
    timeout_ms: Option<String>,
}

async fn v1_file_mount_diff_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// Strict query whitelist and once-only form/percent decoding validation for
/// `GET /api/v1/file/mount-diff` (#292): required old_snapshot_id,
/// new_snapshot_id and path plus the bounded #80 options max_output_bytes,
/// max_lines and timeout_ms only. No root/mount/project/commit/revision/HEAD/
/// CURRENT or arbitrary option parameter is accepted.
fn validate_mount_file_diff_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
            "old_snapshot_id"
                | "new_snapshot_id"
                | "path"
                | "max_output_bytes"
                | "max_lines"
                | "timeout_ms"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {MOUNT_FILE_DIFF_ENDPOINT}; only old_snapshot_id, new_snapshot_id, path, max_output_bytes, max_lines and timeout_ms are supported and roots, mounts, commits, revisions, HEAD and CURRENT are fixed by the embedding server"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {MOUNT_FILE_DIFF_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

fn parse_mount_file_diff_budget(
    raw: Option<&str>,
    name: &str,
    default: usize,
    max: usize,
) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}; values are not clamped"
        )));
    }
    let value: u64 = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}; values are not clamped"
        ))
    })?;
    if value == 0 || value > max as u64 {
        return Err(ApiError::bad_request(format!(
            "{name} {value} must be between 1 and {max}; values are not clamped"
        )));
    }
    usize::try_from(value).map_err(|_| {
        ApiError::bad_request(format!("{name} {value} exceeds the platform integer range"))
    })
}

fn parse_mount_file_diff_timeout(
    raw: Option<&str>,
    default: u64,
    max: u64,
) -> Result<u64, ApiError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid timeout_ms {raw:?}: expected an integer between 1 and {max}; values are not clamped"
        )));
    }
    let value: u64 = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid timeout_ms {raw:?}: expected an integer between 1 and {max}; values are not clamped"
        ))
    })?;
    if value == 0 || value > max {
        return Err(ApiError::bad_request(format!(
            "timeout_ms {value} must be between 1 and {max}; values are not clamped"
        )));
    }
    Ok(value)
}

fn validate_mount_file_diff_request<'a>(
    p: &'a V1FileMountDiff,
    config: &MountFileDiffConfig,
) -> Result<(&'a str, &'a str, &'a str), ApiError> {
    let old_snapshot = p.old_snapshot_id.as_deref().unwrap_or("");
    if old_snapshot.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "old_snapshot_id is required for {MOUNT_FILE_DIFF_ENDPOINT} and must be non-empty"
        )));
    }
    let new_snapshot = p.new_snapshot_id.as_deref().unwrap_or("");
    if new_snapshot.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "new_snapshot_id is required for {MOUNT_FILE_DIFF_ENDPOINT} and must be non-empty"
        )));
    }
    let path = p.path.as_deref().unwrap_or("");
    if path.is_empty() {
        return Err(ApiError::bad_request(format!(
            "path is required for {MOUNT_FILE_DIFF_ENDPOINT} and must be a non-empty literal workspace path"
        )));
    }
    if config.old_snapshot_id != config.new_snapshot_id
        && old_snapshot == config.new_snapshot_id
        && new_snapshot == config.old_snapshot_id
    {
        return Err(ApiError::conflict(format!(
            "old_snapshot_id/new_snapshot_id are swapped relative to the configured fixed mount diff pair for {MOUNT_FILE_DIFF_ENDPOINT}"
        )));
    }
    if old_snapshot != config.old_snapshot_id || new_snapshot != config.new_snapshot_id {
        return Err(ApiError::conflict(format!(
            "old_snapshot_id/new_snapshot_id must exactly match the configured fixed mount diff pair for {MOUNT_FILE_DIFF_ENDPOINT}"
        )));
    }
    Ok((old_snapshot, new_snapshot, path))
}

fn mount_file_diff_json(result: &xref_index::history::MountFileDiff) -> Value {
    let diff = &result.diff;
    json!({
        "old_snapshot_id": result.old_snapshot.snapshot_id,
        "new_snapshot_id": result.new_snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "old_recorded_commit": result.old_recorded_commit,
        "new_recorded_commit": result.new_recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "path": diff.path,
        "old_commit": diff.old_commit,
        "new_commit": diff.new_commit,
        "old_blob": diff.old_blob,
        "new_blob": diff.new_blob,
        "same_blob": diff.same_blob,
        "context_lines": diff.context_lines,
        "max_output_bytes": diff.max_output_bytes,
        "max_lines": diff.max_lines,
        "timeout_ms": diff.timeout_ms,
        "hunks": diff.hunks.iter().map(file_diff_hunk_json).collect::<Vec<_>>(),
        "output_bytes": diff.output_bytes,
        "line_count": diff.line_count,
        "complete": diff.complete,
        "truncated": diff.truncated,
        "shallow": diff.shallow,
        "diff_note": diff.diff_note,
        "incomplete_reasons": diff
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })
}

fn mount_file_diff_git_api_error(error: HistoryError) -> ApiError {
    match error {
        HistoryError::InvalidLimit { .. }
        | HistoryError::InvalidCommitScanCap { .. }
        | HistoryError::InvalidOutputByteCap { .. } => {
            ApiError::bad_request("invalid bounded option for mount file diff".to_string())
        }
        HistoryError::InvalidPath { .. } => ApiError::bad_request(
            "workspace path for mount file diff must be a normalized literal workspace-relative path"
                .to_string(),
        ),
        HistoryError::InvalidCommitId { .. } | HistoryError::SnapshotRevisionUnavailable { .. } => {
            ApiError::snapshot_revision_unavailable(
                "recorded mount revision is not a usable clean git commit".to_string(),
            )
        }
        HistoryError::NotGitRepository { .. } => ApiError::history_repository_unavailable(
            "authorized mount root is not a single git worktree root".to_string(),
        ),
        HistoryError::UnsupportedRepository { .. } => ApiError::history_repository_unsupported(
            "authorized mount repository is not supported for read-only diff".to_string(),
        ),
        HistoryError::UnsupportedGitVersion { .. } => ApiError::history_git_unsupported(
            "git version is not supported; upgrade git to >= 2.45 (GIT_NO_LAZY_FETCH is available from git 2.45)"
                .to_string(),
        ),
        HistoryError::PathUnavailable { .. } => ApiError::not_found(
            "path is not a tracked blob at the recorded mount commit".to_string(),
        ),
        HistoryError::CommitUnavailable { commit, .. } => ApiError::history_object_missing(format!(
            "recorded mount commit {commit} is not available in the authorized mount repository"
        )),
        HistoryError::MissingObject { object, .. } => ApiError::history_object_missing(format!(
            "required git object {object} is missing or unreadable in the authorized mount repository"
        )),
        HistoryError::MalformedCommit { .. } | HistoryError::GitCommand { .. } => {
            ApiError::internal("mount file diff git operation failed".to_string())
        }
    }
}

fn mount_file_diff_diff_api_error(error: DiffError) -> ApiError {
    match error {
        DiffError::History(inner) => mount_file_diff_git_api_error(inner),
        DiffError::RepositoryIdentityMismatch { .. } => {
            ApiError::file_diff_repository_identity_mismatch(
                "old/new fixed mount snapshots do not identify the same authorized git checkout"
                    .to_string(),
            )
        }
        DiffError::UnsupportedChange { .. } => ApiError::file_diff_unsupported_change(
            "unsupported diff change: only same-path regular text blobs are supported".to_string(),
        ),
        DiffError::UnsupportedConfiguration { .. } => ApiError::history_repository_unsupported(
            "effective git diff configuration is not supported for read-only mount diff"
                .to_string(),
        ),
        DiffError::NonTextBlob { .. } => ApiError::file_diff_non_text_blob(
            "non-text or non-UTF-8 blob cannot be diffed".to_string(),
        ),
        DiffError::InputBlobTooLarge { .. } => ApiError::file_diff_input_too_large(
            "one side of the diff exceeds the fixed 4 MiB text-diff input limit".to_string(),
        ),
        DiffError::InvalidMaxOutputBytes { .. }
        | DiffError::InvalidMaxLines { .. }
        | DiffError::InvalidTimeoutMs { .. } => {
            ApiError::bad_request("invalid bounded diff option".to_string())
        }
        DiffError::MalformedOutput { .. } => {
            ApiError::internal("mount file diff output parsing failed".to_string())
        }
    }
}

fn mount_file_diff_api_error(error: MountFileDiffError) -> ApiError {
    match error {
        MountFileDiffError::History(inner) => mount_file_diff_git_api_error(inner),
        MountFileDiffError::Diff(inner) => mount_file_diff_diff_api_error(inner),
        MountFileDiffError::SnapshotMismatch { .. } => ApiError::conflict(format!(
            "snapshot pin does not match the loaded fixed snapshot for {MOUNT_FILE_DIFF_ENDPOINT}"
        )),
        MountFileDiffError::WorkspaceRepositoriesUnavailable { .. }
        | MountFileDiffError::InvalidWorkspaceRepositories { .. }
        | MountFileDiffError::AmbiguousMount { .. }
        | MountFileDiffError::MountProvenanceUnavailable { .. }
        | MountFileDiffError::CapturedBlobMismatch { .. } => {
            ApiError::mount_file_provenance_unavailable(
                "fixed snapshots do not have matching verified mount provenance for mount file diff"
                    .to_string(),
            )
        }
        MountFileDiffError::InvalidMountAuthorization { .. }
        | MountFileDiffError::MountNotAuthorized { .. }
        | MountFileDiffError::MountRootMismatch { .. } => {
            ApiError::mount_file_authorization_unavailable(
                "caller-authorized mount mapping is missing or does not match for mount file diff"
                    .to_string(),
            )
        }
        MountFileDiffError::MountNotFound { .. } => ApiError::not_found(
            "workspace path does not belong to any captured mount in both fixed snapshots"
                .to_string(),
        ),
        MountFileDiffError::UncapturedFile { .. } => ApiError::mount_file_uncaptured(
            "workspace path is uncaptured or missing on at least one fixed snapshot side; add/delete/rename are not inferred and no request parameter can restore it".to_string(),
        ),
        MountFileDiffError::MountMismatch { .. }
        | MountFileDiffError::ProjectMismatch { .. }
        | MountFileDiffError::RepositoryRootMismatch { .. } => {
            ApiError::file_diff_repository_identity_mismatch(
                "old/new fixed snapshots do not resolve the same mount, project or authorized checkout"
                    .to_string(),
            )
        }
        MountFileDiffError::SnapshotStore { .. } => ApiError::internal(
            "failed to read fixed snapshot metadata for mount file diff".to_string(),
        ),
    }
}

fn v1_file_mount_diff_in(
    searcher: &Searcher,
    config: &MountFileDiffConfig,
    old_snapshot_id: &str,
    new_snapshot_id: &str,
    workspace_path: &str,
    options: FileDiffOptions,
) -> Result<Json<Value>, ApiError> {
    if searcher.snapshot_id() != config.new_snapshot_id {
        return Err(ApiError::conflict(format!(
            "serving snapshot does not match the configured new_snapshot_id for {MOUNT_FILE_DIFF_ENDPOINT}"
        )));
    }
    let old_searcher = if config.old_pool_is_serving_pool {
        // Same loaded pool Arc at both ends (legal fixed A=A): reuse the
        // already-acquired serving Searcher; never checkout the same pool a
        // second time. Equal display pins on distinct pool captures stay
        // independent because only Arc identity is recognized here.
        None
    } else {
        Some(config.old_pool.acquire().ok_or_else(|| {
            ApiError::busy(
                "no idle reader for fixed old mount diff snapshot; retry after in-flight request completes"
                    .to_string(),
            )
        })?)
    };
    let result = pinned_mount_file_diff_for_snapshots(
        old_searcher.as_deref().unwrap_or(searcher),
        old_snapshot_id,
        searcher,
        new_snapshot_id,
        workspace_path,
        &config.authorized_mount_roots,
        options,
    )
    .map_err(mount_file_diff_api_error)?;
    Ok(Json(mount_file_diff_json(&result)))
}

async fn v1_file_mount_diff(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileMountDiff>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_mount_file_diff_query_parameters(raw.as_deref())?;
    let config = st
        .mount_file_diff
        .clone()
        .ok_or_else(|| ApiError::internal("mount file diff route is not configured".to_string()))?;
    let (old_snapshot_id, new_snapshot_id, workspace_path) =
        validate_mount_file_diff_request(&p, &config)?;
    let options = FileDiffOptions {
        max_output_bytes: parse_mount_file_diff_budget(
            p.max_output_bytes.as_deref(),
            "max_output_bytes",
            DEFAULT_DIFF_MAX_OUTPUT_BYTES,
            MAX_DIFF_MAX_OUTPUT_BYTES,
        )?,
        max_lines: parse_mount_file_diff_budget(
            p.max_lines.as_deref(),
            "max_lines",
            DEFAULT_DIFF_MAX_LINES,
            MAX_DIFF_MAX_LINES,
        )?,
        timeout_ms: parse_mount_file_diff_timeout(
            p.timeout_ms.as_deref(),
            DEFAULT_DIFF_TIMEOUT_MS,
            MAX_DIFF_TIMEOUT_MS,
        )?,
    };
    let old_snapshot_id = old_snapshot_id.to_string();
    let new_snapshot_id = new_snapshot_id.to_string();
    let workspace_path = workspace_path.to_string();
    run(&st, move |searcher| {
        v1_file_mount_diff_in(
            searcher,
            &config,
            &old_snapshot_id,
            &new_snapshot_id,
            &workspace_path,
            options,
        )
    })
    .await
}

#[derive(Deserialize)]
struct V1DirectoryHistory {
    snapshot_id: Option<String>,
    path: Option<String>,
    max_commits_scanned: Option<String>,
    max_output_bytes: Option<String>,
}

async fn v1_directory_history_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/directory/history`: only `snapshot_id`, `path`,
/// `max_commits_scanned` and `max_output_bytes` are accepted. Keys and values
/// are validated once as strict percent-encoded UTF-8 without writing decoded
/// values back, so the generic extractor performs the single form decode and
/// there is no second decode. Unknown, duplicate and malformed parameters are
/// typed 400.
fn validate_directory_history_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
            "snapshot_id" | "path" | "max_commits_scanned" | "max_output_bytes"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/directory/history; only snapshot_id, path, max_commits_scanned and max_output_bytes are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/directory/history"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal directory-history budget: default when omitted, accepted
/// range 1..=max, never clamped. Empty, signed, fractional, non-digit and
/// out-of-range values are typed 400.
fn parse_directory_history_budget(
    raw: Option<&str>,
    name: &str,
    default: usize,
    max: usize,
) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}"
        )));
    }
    let value: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}"
        ))
    })?;
    if !(1..=max).contains(&value) {
        return Err(ApiError::bad_request(format!(
            "{name} {value} must be between 1 and {max}; values are not clamped"
        )));
    }
    Ok(value)
}

async fn v1_directory_history(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1DirectoryHistory>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_directory_history_query_parameters(raw.as_deref())?;
    let configured_root = st.history_repo_root.clone();
    run(&st, move |s| v1_directory_history_in(s, p, configured_root)).await
}

/// `GET /api/v1/directory/history` — bounded read-only first-parent history
/// for one literal repo-relative directory at the clean commit recorded in the
/// pinned immutable snapshot (#93). This is a thin adapter over #92
/// `directory_first_parent_history_for_snapshot`; it never reorders/filters
/// entries, scans the store, switches reader/current, or returns repository
/// root paths/cursors.
fn v1_directory_history_in(
    searcher: &Searcher,
    p: V1DirectoryHistory,
    configured_root: Option<PathBuf>,
) -> Result<Json<Value>, ApiError> {
    let raw_snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if raw_snapshot_id.trim().is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/directory/history and must be non-empty"
                .to_string(),
        ));
    }
    // Keep the supplied non-blank pin byte-literal for exact snapshot identity:
    // trimming must never turn a wrong whitespace-wrapped pin into a match.
    check_snapshot(searcher, Some(raw_snapshot_id))?;
    let path = p.path.as_deref().ok_or_else(|| {
        ApiError::bad_request(
            "path is required for /api/v1/directory/history and must be a repo-relative directory path"
                .to_string(),
        )
    })?;
    let max_commits_scanned = parse_directory_history_budget(
        p.max_commits_scanned.as_deref(),
        "max_commits_scanned",
        DEFAULT_MAX_COMMITS_SCANNED,
        MAX_COMMITS_SCANNED,
    )?;
    let max_output_bytes = parse_directory_history_budget(
        p.max_output_bytes.as_deref(),
        "max_output_bytes",
        DEFAULT_MAX_OUTPUT_BYTES,
        MAX_OUTPUT_BYTES,
    )?;
    let repo_root = authorized_history_root(searcher, configured_root, "directory history")?;
    let manifest = source_revision_manifest(searcher);
    let options = DirectoryHistoryOptions {
        max_commits_scanned,
        max_output_bytes,
    };
    let history = directory_first_parent_history_for_snapshot(&repo_root, &manifest, path, options)
        .map_err(directory_history_api_error)?;
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "recorded_commit": history.recorded_commit,
        "path": history.path,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries.iter().map(history_entry_json).collect::<Vec<_>>(),
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "has_next": history.has_next,
        "range_exhausted": history.range_exhausted,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })))
}

fn directory_history_api_error(error: DirectoryHistoryError) -> ApiError {
    let message = error.to_string();
    match error {
        DirectoryHistoryError::History(inner) => history_api_error(inner),
        DirectoryHistoryError::DirectoryUnavailable { .. } => ApiError::not_found(message),
    }
}

#[derive(Deserialize)]
pub(crate) struct V1FileBlame {
    path: String,
    pub(crate) snapshot_id: Option<String>,
    start_line: usize,
    end_line: usize,
}

fn percent_decode_query_component(raw: &str) -> Option<String> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' => {
                if index + 2 >= bytes.len() {
                    return None;
                }
                let high = hex(bytes[index + 1])?;
                let low = hex(bytes[index + 2])?;
                out.push((high << 4) | low);
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn validate_blame_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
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
            "snapshot_id" | "path" | "start_line" | "end_line"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/file/blame; only snapshot_id, path, start_line and end_line are supported and server blame budgets are fixed"
            )));
        }
        // Validate every value's percent escapes and UTF-8 strictly, but keep
        // the generic extractor's already-decoded value (one form decoding;
        // never write this validation result back or decode twice).
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

async fn v1_file_blame(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileBlame>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_blame_query_parameters(raw.as_deref())?;
    let configured_root = st.history_repo_root.clone();
    run(&st, move |s| v1_file_blame_in(s, p, configured_root)).await
}

/// `GET /api/v1/file/blame` — bounded read-only line-range blame for one
/// normalized repo-relative path at the clean commit recorded in the pinned
/// immutable snapshot. Budgets are fixed to the library defaults (200 lines /
/// 256 KiB / 5 s); request parameters cannot add budgets or select a
/// repository/revision. 5 s is a library subprocess option, not an HTTP SLO.
pub(crate) fn v1_file_blame_in(
    searcher: &Searcher,
    p: V1FileBlame,
    configured_root: Option<PathBuf>,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().map(str::trim).unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/blame and must be non-empty".to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let repo_root = authorized_history_root(searcher, configured_root, "blame")?;
    let manifest = source_revision_manifest(searcher);
    let options = FileBlameOptions::default();
    let blame = pinned_file_blame_for_snapshot(
        &repo_root,
        &manifest,
        &p.path,
        p.start_line,
        p.end_line,
        options,
    )
    .map_err(blame_api_error)?;
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "recorded_commit": blame.recorded_commit,
        "path": blame.path,
        "start_line": blame.start_line,
        "end_line": blame.end_line,
        "max_lines": blame.max_lines,
        "max_output_bytes": blame.max_output_bytes,
        "timeout_ms": blame.timeout_ms,
        "lines": blame.lines.iter().map(|line| json!({
            "line_number": line.line_number,
            "commit": line.commit,
            "source_path": line.source_path,
            "original_line": line.original_line,
        })).collect::<Vec<_>>(),
        "output_bytes": blame.output_bytes,
        "complete": blame.complete,
        "truncated": blame.truncated,
        "shallow": blame.shallow,
        "moves_copies_followed": blame.moves_copies_followed,
        "attribution_note": blame.attribution_note,
        "incomplete_reasons": blame
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })))
}

fn blame_api_error(error: BlameError) -> ApiError {
    let message = error.to_string();
    match error {
        BlameError::History(inner) => history_api_error(inner),
        BlameError::InvalidLineRange { .. }
        | BlameError::LineRangeTooLarge { .. }
        | BlameError::LineOutOfRange { .. } => ApiError::bad_request(message),
        BlameError::UnsupportedConfiguration { .. } => {
            ApiError::history_repository_unsupported(message)
        }
        BlameError::InvalidMaxLines { .. }
        | BlameError::InvalidOutputByteCap { .. }
        | BlameError::InvalidTimeoutMs { .. }
        | BlameError::MalformedOutput { .. } => ApiError::internal(message),
    }
}

#[derive(Deserialize)]
struct V1FileDiff {
    old_snapshot_id: Option<String>,
    new_snapshot_id: Option<String>,
    path: Option<String>,
}

fn validate_file_diff_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "old_snapshot_id" | "new_snapshot_id" | "path") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/file/diff; only old_snapshot_id, new_snapshot_id and path are supported and server diff budgets, roots and commits are fixed"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/file/diff"
            )));
        }
        // Validate every value's percent escapes and UTF-8 strictly but keep
        // the generic extractor's once-decoded value; never write this back or
        // decode a second time.
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

async fn v1_file_diff(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileDiff>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_file_diff_query_parameters(raw.as_deref())?;
    let configured_root = st.history_repo_root.clone();
    let pair = st.file_diff_pair.clone();
    run(&st, move |s| v1_file_diff_in(s, p, configured_root, pair)).await
}

fn required_file_diff_pin<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, ApiError> {
    let value = value.as_deref().unwrap_or("");
    if value.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "{name} is required for /api/v1/file/diff and must be non-empty"
        )));
    }
    Ok(value)
}

fn required_file_diff_path(value: &Option<String>) -> Result<&str, ApiError> {
    let value = value.as_deref().unwrap_or("");
    if value.is_empty() {
        return Err(ApiError::bad_request(
            "path is required for /api/v1/file/diff and must be non-empty".to_string(),
        ));
    }
    Ok(value)
}

fn file_diff_hunk_json(hunk: &FileDiffHunk) -> Value {
    json!({
        "old_start": hunk.old_start,
        "old_lines": hunk.old_lines,
        "new_start": hunk.new_start,
        "new_lines": hunk.new_lines,
        "header": hunk.header,
        "lines": hunk.lines.iter().map(|line| {
            let kind = match line.kind {
                FileDiffLineKind::Context => "context",
                FileDiffLineKind::Deletion => "deletion",
                FileDiffLineKind::Addition => "addition",
                FileDiffLineKind::NoNewline => "no_newline",
            };
            json!({
                "kind": kind,
                "old_line": line.old_line,
                "new_line": line.new_line,
                "text": line.text,
            })
        }).collect::<Vec<_>>(),
    })
}

/// Shared validation for the fixed-pair single-file diff request: required
/// old/new pins (Rust trim used only to reject blank values; non-empty raw pins
/// stay byte-literal), required non-empty path, then configured pair swap /
/// exact-match validation. The caller must run this before admission/root/Git
/// work (the retained adapter calls it before pair capture; standalone calls it
/// inside its worker before the serving-snapshot/root/diff checks).
fn validate_file_diff_against_pair<'a>(
    p: &'a V1FileDiff,
    old_snapshot_id: &str,
    new_snapshot_id: &str,
) -> Result<&'a str, ApiError> {
    let old_snapshot = required_file_diff_pin(&p.old_snapshot_id, "old_snapshot_id")?;
    let new_snapshot = required_file_diff_pin(&p.new_snapshot_id, "new_snapshot_id")?;
    let path = required_file_diff_path(&p.path)?;
    if old_snapshot == new_snapshot_id
        && new_snapshot == old_snapshot_id
        && old_snapshot != new_snapshot
    {
        return Err(ApiError::conflict(format!(
            "old_snapshot_id/new_snapshot_id are swapped relative to the configured fixed diff pair (old={old_snapshot_id}, new={new_snapshot_id})"
        )));
    }
    if old_snapshot != old_snapshot_id || new_snapshot != new_snapshot_id {
        return Err(ApiError::conflict(format!(
            "old_snapshot_id/new_snapshot_id must exactly match the configured fixed diff pair (old={old_snapshot_id}, new={new_snapshot_id})"
        )));
    }
    Ok(path)
}

fn check_file_diff_serving_snapshot(
    serving_snapshot_id: &str,
    configured_new_snapshot_id: &str,
) -> Result<(), ApiError> {
    if serving_snapshot_id != configured_new_snapshot_id {
        return Err(ApiError::conflict(format!(
            "serving snapshot {serving_snapshot_id} does not match configured diff new_snapshot_id {configured_new_snapshot_id}"
        )));
    }
    Ok(())
}

/// Shared #80/#81/#223 diff computation + closed 20-field rendering over the
/// configured fixed pair manifests and fixed authorized repository root.
fn file_diff_payload_from_manifests(
    repo_root: &Path,
    old_snapshot_id: &str,
    new_snapshot_id: &str,
    old_manifest: &Value,
    new_manifest: &Value,
    path: &str,
) -> Result<Value, ApiError> {
    let diff = pinned_file_diff_for_snapshots(
        repo_root,
        old_manifest,
        new_manifest,
        path,
        FileDiffOptions::default(),
    )
    .map_err(diff_api_error)?;
    Ok(json!({
        "old_snapshot_id": old_snapshot_id,
        "new_snapshot_id": new_snapshot_id,
        "path": diff.path,
        "old_commit": diff.old_commit,
        "new_commit": diff.new_commit,
        "old_blob": diff.old_blob,
        "new_blob": diff.new_blob,
        "same_blob": diff.same_blob,
        "context_lines": diff.context_lines,
        "max_output_bytes": diff.max_output_bytes,
        "max_lines": diff.max_lines,
        "timeout_ms": diff.timeout_ms,
        "hunks": diff.hunks.iter().map(file_diff_hunk_json).collect::<Vec<_>>(),
        "output_bytes": diff.output_bytes,
        "line_count": diff.line_count,
        "complete": diff.complete,
        "truncated": diff.truncated,
        "shallow": diff.shallow,
        "diff_note": diff.diff_note,
        "incomplete_reasons": diff
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    }))
}

/// `GET /api/v1/file/diff` — thin adapter over #80
/// `pinned_file_diff_for_snapshots` for one operator-configured fixed snapshot
/// pair (`old` retained generation loaded with reader lease, `new` serving
/// snapshot). Budgets are fixed to `FileDiffOptions::default()`; request
/// parameters cannot add budgets, roots, commits or revisions, and both pins
/// must exactly match the startup-captured pair.
fn v1_file_diff_in(
    searcher: &Searcher,
    p: V1FileDiff,
    configured_root: Option<PathBuf>,
    pair: Option<Arc<FileDiffPair>>,
) -> Result<Json<Value>, ApiError> {
    let pair = pair.ok_or_else(|| {
        ApiError::file_diff_unavailable(
            "GET /api/v1/file/diff is not enabled on this server; start xref serve with --file-diff-old-snapshot <retained-generation> to configure the fixed old/new snapshot pair"
                .to_string(),
        )
    })?;
    let path = validate_file_diff_against_pair(&p, &pair.old_snapshot_id, &pair.new_snapshot_id)?;
    check_file_diff_serving_snapshot(searcher.snapshot_id(), &pair.new_snapshot_id)?;
    let repo_root = authorized_history_root(searcher, configured_root, "diff")?;
    file_diff_payload_from_manifests(
        &repo_root,
        &pair.old_snapshot_id,
        &pair.new_snapshot_id,
        &pair.old_manifest,
        &pair.new_manifest,
        path,
    )
    .map(Json)
}

fn diff_api_error(error: DiffError) -> ApiError {
    let message = error.to_string();
    match error {
        DiffError::History(inner) => history_api_error(inner),
        DiffError::RepositoryIdentityMismatch { .. } => {
            ApiError::file_diff_repository_identity_mismatch(message)
        }
        DiffError::UnsupportedChange { .. } => ApiError::file_diff_unsupported_change(message),
        DiffError::UnsupportedConfiguration { .. } => {
            ApiError::history_repository_unsupported(message)
        }
        DiffError::NonTextBlob { .. } => ApiError::file_diff_non_text_blob(message),
        DiffError::InputBlobTooLarge { .. } => ApiError::file_diff_input_too_large(message),
        DiffError::InvalidMaxOutputBytes { .. }
        | DiffError::InvalidMaxLines { .. }
        | DiffError::InvalidTimeoutMs { .. }
        | DiffError::MalformedOutput { .. } => ApiError::internal(message),
    }
}

/// Shared bounded file-window read used by GET /file and POST /context.
fn file_window_json(
    searcher: &Searcher,
    path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<Value, ApiError> {
    file_window_json_budgeted(searcher, path, start_line, end_line, None)
        .map_err(source_read_api_error)
}

fn source_read_api_error(error: SourceReadError) -> ApiError {
    match error {
        SourceReadError::Point(error) => point_xref_api_error(error),
        SourceReadError::Api(error) => error,
        SourceReadError::TooLarge(message) => ApiError::too_large(message),
        SourceReadError::WorkLimit(_) => {
            ApiError::internal("context work budget used outside a context batch".into())
        }
        SourceReadError::DeadlineExceeded => {
            ApiError::internal("context deadline used outside a context batch".into())
        }
    }
}

fn file_window_json_budgeted(
    searcher: &Searcher,
    path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    budget: Option<&mut ContextWorkBudget>,
) -> Result<Value, SourceReadError> {
    let (meta, bytes) = read_file_with_budget(searcher, path, budget)?;
    let content = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = content.split('\n').collect();
    let start = start_line.unwrap_or(0);
    if start > all.len() {
        return Err(SourceReadError::Point(PointXrefError::BadRequest(format!(
            "invalid line range: start={start}, total={}",
            all.len()
        ))));
    }
    let end = end_line.unwrap_or_else(|| start.saturating_add(DEFAULT_FILE_LINES));
    if end < start {
        return Err(SourceReadError::Point(PointXrefError::BadRequest(format!(
            "invalid line range: start={start}, end={end}, total={}",
            all.len()
        ))));
    }
    let want_end = end.min(start.saturating_add(MAX_FILE_LINES)).min(all.len());
    let lines: Vec<&str> = all[start..want_end].to_vec();
    Ok(json!({
        "snapshot_id": searcher.snapshot_id(),
        "path": path,
        "lang": meta.lang,
        "encoding": "utf-8-lossy",
        "start_line": start,
        "end_line": want_end,
        "total_lines": all.len(),
        "lines": lines,
    }))
}

#[derive(Deserialize)]
struct V1Tree {
    snapshot_id: Option<String>,
    path: Option<String>,
    depth: Option<usize>,
    /// Explicit opt-in page size. Absent without `cursor` preserves the legacy
    /// unpaginated response and any depth.
    limit: Option<usize>,
    /// Opaque `tree1:` cursor bound to snapshot + normalized directory.
    cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TreeCursorPayload {
    v: u32,
    snapshot_id: String,
    dir: String,
    after_kind: String,
    after_path: String,
}

fn encode_tree_cursor(payload: &TreeCursorPayload) -> String {
    let body = serde_json::to_vec(payload).expect("tree cursor payload serializes");
    format!("tree1:{}", hex_encode(&body))
}

fn decode_tree_cursor(raw: &str) -> Result<TreeCursorPayload, ApiError> {
    let body = raw
        .strip_prefix("tree1:")
        .and_then(hex_decode)
        .ok_or_else(|| ApiError::bad_request("invalid tree cursor".to_string()))?;
    let payload: TreeCursorPayload = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("invalid tree cursor payload".to_string()))?;
    if payload.v != 1 {
        return Err(ApiError::bad_request(
            "unsupported tree cursor version".to_string(),
        ));
    }
    if payload.snapshot_id.is_empty() || payload.snapshot_id.len() > 4096 {
        return Err(ApiError::bad_request(
            "invalid tree cursor snapshot".to_string(),
        ));
    }
    if payload.dir.len() > 4096 || payload.dir.contains('\0') {
        return Err(ApiError::bad_request(
            "invalid tree cursor directory".to_string(),
        ));
    }
    if payload.after_kind != "dir" && payload.after_kind != "file" {
        return Err(ApiError::bad_request(
            "invalid tree cursor entry kind".to_string(),
        ));
    }
    if payload.after_path.is_empty()
        || payload.after_path.len() > 4096
        || payload.after_path.contains('\0')
    {
        return Err(ApiError::bad_request(
            "invalid tree cursor boundary".to_string(),
        ));
    }
    if !payload.dir.is_empty()
        && !payload
            .after_path
            .strip_prefix(&payload.dir)
            .is_some_and(|rest| rest.starts_with('/'))
    {
        return Err(ApiError::bad_request(
            "tree cursor boundary is outside its directory".to_string(),
        ));
    }
    Ok(payload)
}

fn tree_entry_json(entry: TreeEntry) -> Value {
    json!({
        "path": entry.path,
        "dir": entry.is_dir,
        "lang": entry.lang,
        "size": entry.size,
        "mtime": entry.mtime,
    })
}

async fn v1_tree(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Tree>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_tree_in(s, p)).await
}

fn v1_tree_in(searcher: &Searcher, p: V1Tree) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let depth = p.depth.unwrap_or(1).clamp(1, MAX_TREE_DEPTH);
    // Compatibility: no new parameters keeps the exact legacy response shape
    // and full-result behavior for every supported depth.
    if p.limit.is_none() && p.cursor.is_none() {
        let entries: Vec<Value> = searcher
            .tree(p.path.as_deref().unwrap_or(""), depth)
            .into_iter()
            .map(tree_entry_json)
            .collect();
        return Ok(Json(json!({
            "snapshot_id": searcher.snapshot_id(),
            "entries": entries,
        })));
    }
    let limit = p.limit.ok_or_else(|| {
        ApiError::bad_request("tree pagination requires an explicit limit".to_string())
    })?;
    if !(1..=MAX_TREE_PAGE_SIZE).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "tree limit must be between 1 and {MAX_TREE_PAGE_SIZE}"
        )));
    }
    if depth != 1 {
        return Err(ApiError::bad_request(
            "tree pagination is supported only for effective depth=1".to_string(),
        ));
    }
    let prefix = p.path.as_deref().unwrap_or("").trim_matches('/');
    let cursor = p.cursor.as_deref().map(decode_tree_cursor).transpose()?;
    if let Some(c) = &cursor {
        if c.snapshot_id != searcher.snapshot_id() {
            return Err(ApiError::conflict(format!(
                "tree cursor represents snapshot {} but loaded snapshot is {}",
                c.snapshot_id,
                searcher.snapshot_id()
            )));
        }
        if c.dir != prefix {
            return Err(ApiError::bad_request(format!(
                "tree cursor belongs to directory {:?}, not normalized {:?}",
                c.dir, prefix
            )));
        }
    }
    let after = cursor.as_ref().map(|c| TreePageCursor {
        after_is_dir: c.after_kind == "dir",
        after_path: c.after_path.clone(),
    });
    let (entries, has_more, _work) = searcher.tree_page(prefix, limit, after.as_ref());
    let next_cursor = if has_more {
        entries.last().map(|last| {
            encode_tree_cursor(&TreeCursorPayload {
                v: 1,
                snapshot_id: searcher.snapshot_id().to_string(),
                dir: prefix.to_string(),
                after_kind: if last.is_dir { "dir" } else { "file" }.to_string(),
                after_path: last.path.clone(),
            })
        })
    } else {
        None
    };
    let entries: Vec<Value> = entries.into_iter().map(tree_entry_json).collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "entries": entries,
        "complete": next_cursor.is_none(),
        "next_cursor": next_cursor,
    })))
}

/// `HEAD /api/v1/tree/descendants` is explicitly rejected with `405` and
/// `Allow: GET`, with zero query extraction, database work or side effects.
async fn v1_tree_descendants_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1TreeDescendants {
    snapshot_id: Option<String>,
    directory: Option<String>,
    limit: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/tree/descendants`: only `snapshot_id`, `directory` and
/// `limit` are accepted; keys and values must each decode once as valid UTF-8
/// with valid percent escapes. Validation never writes the decoded value
/// back, so the generic extractor's single decoding remains untouched.
fn validate_tree_descendants_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "directory" | "limit") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/tree/descendants; only snapshot_id, directory and limit are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/tree/descendants"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal `limit` for the descendant directory endpoint: default 20,
/// accepted range 1..=100, never clamped.
fn parse_tree_descendants_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_DIRECTORY_DESCENDANT_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_DIRECTORY_DESCENDANT_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_DIRECTORY_DESCENDANT_LIMIT}"
        ))
    })?;
    if !(1..=MAX_DIRECTORY_DESCENDANT_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_DIRECTORY_DESCENDANT_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

fn tree_descendants_api_error(error: DirectoryDescendantQueryError) -> ApiError {
    match error {
        DirectoryDescendantQueryError::InvalidLimit { .. }
        | DirectoryDescendantQueryError::InvalidDirectory { .. } => {
            ApiError::bad_request(error.to_string())
        }
        DirectoryDescendantQueryError::SnapshotMismatch { .. } => {
            ApiError::conflict(error.to_string())
        }
    }
}

async fn v1_tree_descendants(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1TreeDescendants>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_tree_descendants_query_parameters(raw.as_deref())?;
    if !st.tree_descendants {
        return Err(ApiError::tree_descendant_unavailable(
            "GET /api/v1/tree/descendants is not enabled on this server; start xref serve with --tree-descendants on a loopback bind address to enable the loopback-only bounded recursive descendant directory endpoint"
                .to_string(),
        ));
    }
    run(&st, move |s| v1_tree_descendants_in(s, p)).await
}

/// Read-only recursive descendant-directory Top-K endpoint over the
/// already-loaded immutable snapshot (#123). The adapter only calls the pinned
/// #120 library query `Searcher::directory_descendant_top_k` once on the
/// snapshot-shared `PathDirectoryIndex` (no extra index build, scan or sort)
/// and surfaces canonical directory, identity order, `truncated` and query
/// work counters verbatim. Binary-search probes and a possible non-matching
/// boundary check may touch unrelated paths; work reports the actual bounded
/// access counts.
fn v1_tree_descendants_in(
    searcher: &Searcher,
    p: V1TreeDescendants,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/tree/descendants and must be non-empty"
                .to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_tree_descendants_limit(p.limit.as_deref())?;
    let directory = p.directory.as_deref().unwrap_or("");
    let page = searcher
        .directory_descendant_top_k(snapshot_id, directory, Some(limit))
        .map_err(tree_descendants_api_error)?;
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| json!({ "path": &entry.path }))
        .collect();
    Ok(Json(json!({
        "snapshot_id": &page.snapshot_id,
        "directory": &page.directory,
        "limit": page.limit,
        "entries": entries,
        "truncated": page.truncated,
        "work": {
            "algorithm": page.work.algorithm,
            "binary_search_probes": page.work.binary_search_probes,
            "sequential_paths_checked": page.work.sequential_paths_checked,
            "paths_accessed": page.work.paths_accessed,
            "entries_returned": page.work.entries_returned,
        },
    })))
}

/// UTF-16 position lookup for one file. Building the line starts once keeps
/// a spans response linear in the window instead of rescanning the file for
/// every span.
struct Utf16LineIndex<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Utf16LineIndex<'a> {
    fn new(text: &'a str) -> Self {
        let mut starts = Vec::with_capacity(text.bytes().filter(|b| *b == b'\n').count() + 1);
        starts.push(0);
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Self { text, starts }
    }

    fn position(&self, byte: usize) -> (u32, u32) {
        let mut byte = byte.min(self.text.len());
        while byte > 0 && !self.text.is_char_boundary(byte) {
            byte -= 1;
        }
        let line = self
            .starts
            .partition_point(|start| *start <= byte)
            .saturating_sub(1);
        let line_start = self.starts[line];
        let character = self.text[line_start..byte].encode_utf16().count() as u32;
        (line as u32, character)
    }
}

#[derive(Deserialize)]
struct V1XrefSpans {
    path: String,
    start_line: Option<usize>,
    end_line: Option<usize>,
    snapshot_id: Option<String>,
    origin: Option<String>,
    /// Optional lower cap for reproducing/observing `incomplete` evidence.
    /// Clamped to the server hard cap; it can never raise it.
    cap: Option<usize>,
}

async fn v1_xref_spans(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1XrefSpans>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_xref_spans_in(s, p)).await
}

fn v1_xref_spans_in(searcher: &Searcher, p: V1XrefSpans) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let meta = searcher
        .store()
        .file_by_path(&p.path)?
        .ok_or_else(|| ApiError::not_found(format!("file not found: {}", p.path)))?;
    let content = String::from_utf8_lossy(&searcher.read_file(&p.path)?).into_owned();
    let lines: Vec<&str> = content.split('\n').collect();
    let start = p.start_line.unwrap_or(0);
    if start > lines.len() {
        return Err(ApiError::bad_request(format!(
            "invalid line range: start={start}, total={}",
            lines.len()
        )));
    }
    let end = p
        .end_line
        .unwrap_or_else(|| start.saturating_add(DEFAULT_FILE_LINES));
    if end < start {
        return Err(ApiError::bad_request(format!(
            "invalid line range: start={start}, end={end}, total={}",
            lines.len()
        )));
    }
    let want_end = end
        .min(start.saturating_add(MAX_FILE_LINES))
        .min(lines.len());
    // A caller may lower the span cap to inspect evidence completeness; the
    // server hard cap is still the upper bound.
    let span_cap = p.cap.unwrap_or(MAX_SPANS).clamp(1, MAX_SPANS);
    let page = searcher.store().spans_in_file(
        meta.id,
        start as u32,
        want_end as u32,
        p.origin.as_deref(),
        span_cap,
    )?;
    let include_page = searcher
        .store()
        .includes_in_file(meta.id, start as u32, want_end as u32)?;
    let mut invalid_includes = 0usize;
    let index = Utf16LineIndex::new(&content);
    let mut prepared_includes: Vec<Value> = Vec::new();
    for inc in include_page.includes {
        let Some(line_text) = lines.get(inc.line.saturating_sub(1) as usize) else {
            invalid_includes += 1;
            continue;
        };
        // Format 18 records the exact target column. If it does not point
        // at the target, skip the decoration instead of `find`-ing the
        // first arbitrary textual match.
        let recorded = inc.col.saturating_sub(1) as usize;
        let byte = match line_text.get(recorded..) {
            Some(rest) if rest.starts_with(&inc.target) => recorded,
            _ => {
                invalid_includes += 1;
                continue;
            }
        };
        let sc = line_text[..byte].encode_utf16().count() as u32;
        let ec = sc + inc.target.encode_utf16().count() as u32;
        prepared_includes.push(json!({
            "start_line": inc.line.saturating_sub(1),
            "start_character": sc,
            "end_line": inc.line.saturating_sub(1),
            "end_character": ec,
            "target": inc.target,
            "quoted": inc.quoted,
        }));
    }

    // Strict total-response budget: reserve room for the envelope (including
    // a worst-case partial_reason and counter digits) so arrays + envelope
    // never exceed MAX_SPANS_RESPONSE_BYTES. Spans are serialized first and
    // get priority; includes may only consume the remaining budget.
    let envelope = json!({
        "snapshot_id": searcher.snapshot_id(),
        "path": p.path,
        "start_line": start,
        "end_line": want_end,
        "complete": true,
        "truncated": false,
        "response_bytes": 0,
        "partial_reason": Value::Null,
        "includes_truncated": false,
        "spans_truncated": false,
        "includes_skipped_invalid": invalid_includes,
        "work": {
            "definition_rows": page.definition_rows_scanned,
            "reference_rows": page.reference_rows_scanned,
            "include_rows": include_page.rows_scanned,
            "include_target_bytes": include_page.target_bytes_scanned,
        },
        "spans": [],
        "includes": [],
    });
    const ENVELOPE_RESERVE_BYTES: usize = 1024;
    let item_budget = MAX_SPANS_RESPONSE_BYTES
        .saturating_sub(json_size(&envelope).saturating_add(ENVELOPE_RESERVE_BYTES));

    let mut response_bytes = 0usize;
    let mut used_budget = 0usize;
    let mut span_byte_budget_hit = false;
    let mut spans: Vec<Value> = Vec::new();
    for s in &page.spans {
        let (sl, sc) = index.position(s.start_byte as usize);
        let (el, ec) = index.position(s.end_byte as usize);
        let value = json!({
            "start_line": sl,
            "start_character": sc,
            "end_line": el,
            "end_character": ec,
            "name": s.name,
            "kind": s.kind,
            "role": s.role,
            "status": s.status,
            "symbol_id": s.symbol_id,
            "candidate_count": s.candidate_count,
            "candidate_count_raw": s.candidate_count_raw,
            "origins": s.origins,
            "scheme": s.scheme,
            "confidence": s.confidence.as_deref().map(current_confidence),
            "confidence_scope": s.confidence.as_deref().map(confidence_scope),
            "incomplete": s.incomplete,
            "partial_reason": s.partial_reason,
            "primary_is_final": s.partial_reason.is_none(),
            "candidates_truncated": s.candidates_truncated,
        });
        let size = json_size(&value);
        let comma = usize::from(!spans.is_empty());
        if used_budget.saturating_add(size).saturating_add(comma) > item_budget {
            span_byte_budget_hit = true;
            break;
        }
        used_budget = used_budget.saturating_add(size).saturating_add(comma);
        response_bytes = response_bytes.saturating_add(size);
        spans.push(value);
    }
    let mut include_byte_budget_hit = false;
    let mut includes: Vec<Value> = Vec::new();
    for value in prepared_includes {
        let size = json_size(&value);
        let comma = usize::from(!includes.is_empty());
        if used_budget.saturating_add(size).saturating_add(comma) > item_budget {
            include_byte_budget_hit = true;
            break;
        }
        used_budget = used_budget.saturating_add(size).saturating_add(comma);
        response_bytes = response_bytes.saturating_add(size);
        includes.push(value);
    }
    let includes_truncated = include_page.truncated || include_byte_budget_hit;
    let spans_truncated = page.truncated || span_byte_budget_hit;
    let truncated = includes_truncated || spans_truncated;
    let mut reasons: Vec<&str> = Vec::new();
    if page.truncated {
        reasons
            .push("spans_budget: span cap, overlap segment budget, or evidence row budget reached");
    }
    if span_byte_budget_hit {
        reasons.push("spans_budget: response byte budget reached while serializing spans");
    }
    if include_page.truncated {
        reasons.push("includes_budget: include row/byte budget reached");
    }
    if include_byte_budget_hit {
        reasons.push("includes_budget: response byte budget reached while serializing includes");
    }
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "path": p.path,
        "start_line": start,
        "end_line": want_end,
        "complete": !truncated,
        "truncated": truncated,
        "response_bytes": response_bytes,
        "partial_reason": if reasons.is_empty() {
            Value::Null
        } else {
            json!(reasons.join("; "))
        },
        "includes_truncated": includes_truncated,
        "spans_truncated": spans_truncated,
        "includes_skipped_invalid": invalid_includes,
        "work": {
            "definition_rows": page.definition_rows_scanned,
            "reference_rows": page.reference_rows_scanned,
            "include_rows": include_page.rows_scanned,
            "include_target_bytes": include_page.target_bytes_scanned,
        },
        "spans": spans,
        "includes": includes,
    })))
}

#[derive(Deserialize)]
struct V1Include {
    path: String,
    /// 0-based source line of the indexed include occurrence. When present,
    /// it must exactly match an indexed target/quoted pair. When omitted, the
    /// endpoint performs a heuristic target lookup without occurrence
    /// validation. Returned target coordinates are 0-based.
    line: Option<u32>,
    target: String,
    quoted: Option<bool>,
    snapshot_id: Option<String>,
    /// Not supported for this endpoint: include resolution currently merges
    /// all evidence origins. Rejecting beats silently ignoring the filter.
    origin: Option<String>,
}

async fn v1_include(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Include>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_include_in(s, p)).await
}

fn v1_include_in(searcher: &Searcher, p: V1Include) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    if p.origin.is_some() {
        return Err(ApiError::bad_request(
            "origin filtering is not supported for /api/v1/include: include resolution currently merges evidence origins"
                .to_string(),
        ));
    }
    let meta = searcher
        .store()
        .file_by_path(&p.path)?
        .ok_or_else(|| ApiError::not_found(format!("file not found: {}", p.path)))?;
    let quoted = p.quoted.unwrap_or(false);
    if let Some(line0) = p.line {
        // The request must point at a real indexed include occurrence, not an
        // arbitrary line that merely echoes the target text.
        let exists = searcher.store().include_occurrence_exists(
            meta.id,
            line0.saturating_add(1),
            &p.target,
            quoted,
        )?;
        if !exists {
            return Ok(Json(json!({
                "snapshot_id": searcher.snapshot_id(),
                "path": p.path,
                "line": p.line,
                "target": p.target,
                "truncated": false,
                "status": "unresolved",
                "reason": "no indexed include occurrence at this line",
                "targets": [],
            })));
        }
    }
    let resolution = xref_index::resolver::resolve_include_paths(
        searcher.store(),
        meta.id,
        &p.target,
        quoted,
        Some(&meta.lang),
    )?;
    let targets: Vec<Value> = resolution
        .paths
        .iter()
        .map(|path| json!({ "path": path, "line": 0, "character": 0 }))
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "path": p.path,
        "line": p.line,
        "target": p.target,
        "truncated": resolution.truncated,
        "status": if targets.is_empty() {
            "unresolved"
        } else if targets.len() == 1 && !resolution.truncated {
            "resolved"
        } else {
            "ambiguous"
        },
        "targets": targets,
    })))
}

#[derive(Deserialize)]
struct V1Xref {
    path: String,
    line: u32,
    character: u32,
    snapshot_id: Option<String>,
    /// Optional import context; omitted means merge all valid origins.
    origin: Option<String>,
}

async fn v1_xref(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Xref>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_xref_in(s, p)).await
}

#[derive(Debug)]
pub enum PointXrefError {
    NotFound(String),
    BadRequest(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for PointXrefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PointXrefError::NotFound(message) | PointXrefError::BadRequest(message) => {
                f.write_str(message)
            }
            PointXrefError::Internal(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for PointXrefError {}

impl From<ApiError> for PointXrefError {
    fn from(error: ApiError) -> Self {
        match error.code {
            "not_found" => PointXrefError::NotFound(error.message),
            "bad_request" => PointXrefError::BadRequest(error.message),
            _ => PointXrefError::Internal(anyhow::anyhow!(error.message)),
        }
    }
}

impl From<anyhow::Error> for PointXrefError {
    fn from(e: anyhow::Error) -> Self {
        if let Some(q) = e.downcast_ref::<QueryError>() {
            return PointXrefError::BadRequest(q.0.clone());
        }
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            if io.kind() == std::io::ErrorKind::NotFound {
                return PointXrefError::NotFound(format!("{:#}", e));
            }
        }
        PointXrefError::Internal(e)
    }
}

/// Shared point-xref parsing and evidence response for HTTP and CLI JSON.
/// Coordinates are 0-based line and 0-based UTF-16 character offset, matching
/// `GET /api/v1/xref`.
pub fn point_xref_json(
    searcher: &Searcher,
    path: &str,
    line: u32,
    character: u32,
    origin: Option<&str>,
) -> std::result::Result<Value, PointXrefError> {
    point_xref_json_budgeted(searcher, path, line, character, origin, None).map_err(|error| {
        match error {
            SourceReadError::Point(error) => error,
            SourceReadError::Api(_) => PointXrefError::Internal(anyhow::anyhow!(
                "non-point API error used outside a context batch"
            )),
            SourceReadError::TooLarge(message) => {
                PointXrefError::Internal(anyhow::anyhow!(message))
            }
            SourceReadError::WorkLimit(_) => PointXrefError::Internal(anyhow::anyhow!(
                "context work budget used outside a context batch"
            )),
            SourceReadError::DeadlineExceeded => PointXrefError::Internal(anyhow::anyhow!(
                "context deadline used outside a context batch"
            )),
        }
    })
}

fn point_xref_json_budgeted(
    searcher: &Searcher,
    path: &str,
    line: u32,
    character: u32,
    origin: Option<&str>,
    mut budget: Option<&mut ContextWorkBudget>,
) -> std::result::Result<Value, SourceReadError> {
    let (meta, bytes) = read_file_with_budget(searcher, path, budget.as_deref_mut())?;
    // Per-item cache: the input file is cached by the read above, and each
    // distinct cross-file target/definition path is read (and charged) once
    // per item. Cache hits neither re-read nor re-charge work. Separate items
    // keep separate caches.
    let mut cache: HashMap<String, String> = HashMap::new();
    cache.insert(
        path.to_string(),
        String::from_utf8_lossy(&bytes).into_owned(),
    );
    let byte_col = {
        let content = cache.get(path).expect("input file content cached");
        let lines: Vec<&str> = content.split('\n').collect();
        if line as usize >= lines.len() {
            return Err(PointXrefError::BadRequest(format!(
                "line {line} is out of range ({} lines)",
                lines.len()
            ))
            .into());
        }
        let line_text = lines[line as usize].trim_end_matches('\r');
        utf16_to_byte_col(line_text, character)
    };

    let x = searcher
        .store()
        .xref_at_with_origin(meta.id, line + 1, byte_col, origin)?;
    let mut targets: Vec<Value> = Vec::new();
    for t in &x.targets {
        if let Some(budget) = budget.as_deref() {
            budget.check_deadline()?;
        }
        let location = match &t.location {
            Some(l) => {
                let text =
                    file_text_budgeted(searcher, &mut cache, &l.path, budget.as_deref_mut())?;
                let (sl, sc) = byte_to_utf16_position(text, l.start_byte as usize);
                let (el, ec) = byte_to_utf16_position(text, l.end_byte as usize);
                Some(json!({
                    "path": l.path,
                    "start_byte": l.start_byte, "end_byte": l.end_byte,
                    "start_line": sl, "start_character": sc,
                    "end_line": el, "end_character": ec,
                }))
            }
            None => None,
        };
        // A target's representative location may be the declaration the user
        // clicked, or an external/no-location row from the first origin. Keep
        // that for display, but derive definitions independently from the
        // target's evidence origins: never gate them on t.location.
        let evidence_origins: HashSet<String> = t.origins.iter().cloned().collect();
        let mut definitions: Vec<Value> = Vec::new();
        let mut locations: Vec<Value> = Vec::new();
        if !evidence_origins.is_empty() {
            if let Some(budget) = budget.as_deref() {
                budget.check_deadline()?;
            }
            for l in searcher
                .store()
                .locations_for_symbol_in_origins(t.symbol_id, Some(&evidence_origins))?
            {
                if let Some(budget) = budget.as_deref() {
                    budget.check_deadline()?;
                }
                let text =
                    file_text_budgeted(searcher, &mut cache, &l.path, budget.as_deref_mut())?;
                let (sl, sc) = byte_to_utf16_position(text, l.start_byte as usize);
                let (el, ec) = byte_to_utf16_position(text, l.end_byte as usize);
                let value = json!({
                    "path": l.path,
                    "start_byte": l.start_byte, "end_byte": l.end_byte,
                    "start_line": sl, "start_character": sc,
                    "end_line": el, "end_character": ec,
                    "role": l.role,
                    "origins": l.origins,
                    "confidence": current_confidence(&l.confidence),
                    "confidence_scope": confidence_scope(&l.confidence),
                });
                locations.push(value.clone());
                if l.role == "definition" {
                    definitions.push(value);
                }
            }
        }
        let definition = if definitions.len() == 1 {
            Some(definitions[0].clone())
        } else {
            None
        };
        targets.push(json!({
            "symbol_id": t.symbol_id, "rank": t.rank,
            "confidence": current_confidence(&t.confidence),
            "confidence_scope": confidence_scope(&t.confidence),
            "name": t.name, "kind": t.kind, "role": t.role,
            "scheme": t.scheme, "raw_symbol": t.raw_symbol,
            "location": location,
            "definition": definition,
            "definitions": definitions,
            "locations": locations,
            "via": t.via,
            "origins": t.origins,
        }));
    }
    Ok(json!({
        "snapshot_id": searcher.snapshot_id(),
        "status": x.status,
        "primary_symbol_id": x.primary_symbol_id,
        "targets": targets,
        // Navigation and references must use the explicit primary, never
        // targets[0]: target order is display order, not semantic order.
        "refs_for": x.primary_symbol_id,
        "refs_endpoint": "/api/v1/refs",
        "via_reference": x.via_ref,
        "candidate_count": x.candidate_count,
        "candidate_count_raw": x.candidate_count_raw,
        "candidates_truncated": x.candidates_truncated,
    }))
}

fn point_xref_api_error(error: PointXrefError) -> ApiError {
    match error {
        PointXrefError::NotFound(message) => ApiError::not_found(message),
        PointXrefError::BadRequest(message) => ApiError::bad_request(message),
        PointXrefError::Internal(error) => ApiError::from(error),
    }
}

fn v1_xref_in(searcher: &Searcher, p: V1Xref) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    point_xref_json(searcher, &p.path, p.line, p.character, p.origin.as_deref())
        .map(Json)
        .map_err(point_xref_api_error)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct V1ContextRequest {
    snapshot_id: String,
    items: Vec<ContextItem>,
}

impl V1ContextRequest {
    pub(crate) fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }
}

/// Records whether an optional JSON object key was present at all. This keeps
/// an explicit `"exact_path": null` distinguishable from the absent legacy
/// request so it can be rejected as a typed item error instead of silently
/// falling back to the unfiltered refs protocol.
#[derive(Default)]
enum ContextJsonField {
    #[default]
    Absent,
    Present(Value),
}

impl ContextJsonField {
    fn is_present(&self) -> bool {
        matches!(self, Self::Present(_))
    }
}

/// Present-only optional unsigned integer for #304 relationship_neighborhood
/// item options. Unlike the legacy `Option<usize>` fields (which accept JSON
/// null as absent), these options are either omitted (default) or a strict JSON
/// unsigned integer; explicit null/negative/float/string/out-of-usize values
/// are request-level 400 before item work.
fn deserialize_context_present_option_usize<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    usize::deserialize(deserializer).map(Some)
}

/// Present-only optional string for the #311 search item explicit `mount`
/// selector. Omitted keeps the legacy eight-field search item unchanged;
/// present JSON null/number/bool/array/object values are request-level 400
/// before any item work (never treated as absent or as an item-local mount
/// error). The string itself is accepted verbatim (including empty/invalid/
/// Unicode/space/`+`/`%` forms) and validated item-locally by the same #272/
/// #309 evaluator scope semantics as GET /api/v1/search.
fn deserialize_context_present_option_string<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

/// Legacy context refs `limit` keeps the old `Option<usize>` schema:
/// absent/null => default clamp, and invalid JSON values reject the whole
/// request before any item work.
fn legacy_context_refs_limit(
    field: &ContextJsonField,
) -> std::result::Result<Option<usize>, String> {
    match field {
        ContextJsonField::Absent => Ok(None),
        ContextJsonField::Present(Value::Null) => Ok(None),
        ContextJsonField::Present(value) => serde_json::from_value::<usize>(value.clone())
            .map(Some)
            .map_err(|error| error.to_string()),
    }
}

/// Exact-path context refs `limit` accepts only absent or a JSON unsigned
/// integer representable as `usize`. Range checks (1..=1000) stay in the
/// shared #143 query path; negatives, overflows, floats and wrong JSON types
/// become item-local typed bad requests instead of request parse failures.
fn exact_context_refs_limit(
    field: &ContextJsonField,
) -> std::result::Result<Option<usize>, String> {
    match field {
        ContextJsonField::Absent => Ok(None),
        ContextJsonField::Present(Value::Number(number)) => {
            if let Some(value) = number.as_u64() {
                usize::try_from(value).map(Some).map_err(|_| {
                    "limit is too large to represent; values are not clamped for exact_path"
                        .to_string()
                })
            } else if let Some(value) = number.as_i64() {
                // as_u64 failed, so this is a negative integer.
                Err(format!(
                    "limit {value} must be between 1 and 1000; values are not clamped for exact_path"
                ))
            } else {
                Err(
                    "limit must be an integer between 1 and 1000; values are not clamped for exact_path"
                        .to_string(),
                )
            }
        }
        ContextJsonField::Present(_) => Err(
            "limit must be an integer between 1 and 1000; values are not clamped for exact_path"
                .to_string(),
        ),
    }
}

impl<'de> Deserialize<'de> for ContextJsonField {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Value::deserialize(deserializer).map(ContextJsonField::Present)
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ContextItem {
    File {
        path: String,
        #[serde(default)]
        start_line: Option<usize>,
        #[serde(default)]
        end_line: Option<usize>,
    },
    Xref {
        path: String,
        line: u32,
        character: u32,
        #[serde(default)]
        origin: Option<String>,
    },
    /// Bounded refs page for an existing symbol in the batch's pinned
    /// snapshot. Optional literal `exact_path` reuses the #141/#143 exact-path
    /// query and response contract; only an exact_path item may explicitly
    /// carry one server-issued v2 cursor for keyset continuation (#267).
    /// Missing `exact_path` keeps the legacy schema with no context cursor.
    Refs {
        symbol_id: i64,
        /// Captured raw so exact-mode negatives/overflows/non-integers can be
        /// isolated as item-local typed errors. Legacy items (without
        /// `exact_path`) are validated before item work in `v1_context` to
        /// preserve the request-level schema rejection.
        #[serde(default)]
        limit: ContextJsonField,
        #[serde(default)]
        origin: Option<String>,
        #[serde(default)]
        exact_path: ContextJsonField,
        /// Accepted only to produce a typed item-local error when paired with
        /// `exact_path`; without `exact_path` it stays a request-level 400
        /// unknown field for backward-compatible schema behavior.
        #[serde(default)]
        offset: ContextJsonField,
        /// Explicit exact_path continuation cursor (#267). Captured raw so
        /// null/non-string values are item-local typed errors rather than
        /// first-page fallback. Without exact_path any present value stays a
        /// request-level 400 unknown field.
        #[serde(default)]
        cursor: ContextJsonField,
    },
    /// First bounded one-hop relationship evidence page for an existing symbol
    /// in the batch's pinned snapshot. Reuses the accepted
    /// `/api/v1/relationships` contract verbatim; no graph inference, source
    /// reads, or continuation.
    Relationships {
        symbol_id: i64,
        direction: String,
        #[serde(default)]
        origin: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Bounded first page of full-text search in the batch's pinned snapshot
    /// (#263). Only `q`, optional strict `limit` (default 100, hard max 200,
    /// never clamped) and optional omitted-only literal string `mount` (#311;
    /// absent keeps the legacy eight-field unscoped response unchanged) are
    /// accepted; no item snapshot_id/root/offset/cursor. Continuation stays on
    /// GET /api/v1/search with the explicit pin/offset (and scope_evidence=1
    /// plus mount for scoped continuation).
    Search {
        q: String,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(
            default,
            deserialize_with = "deserialize_context_present_option_string"
        )]
        mount: Option<String>,
    },
    /// Fixed-snapshot identity location evidence for an existing symbol in
    /// the batch's pinned snapshot (#270). Reuses the accepted
    /// `/api/v1/symbols/location` contract verbatim; no worktree read,
    /// candidate search, or location fabrication. Only a required signed i64
    /// JSON `symbol_id` is accepted; values <= 0 are item-local typed
    /// bad_request (non-i64/missing/unknown fields are request-level 400
    /// before item work). Real pinned-content scans used to build per-file
    /// line-start indexes are admitted/charged through the shared batch
    /// source-work budget; unknown ids, cheap pre-scan rejections, known
    /// identities with no candidate rows and cache reuse within one item do
    /// not charge bytes, while charging follows actual scans rather than the
    /// final status (a scanned invalid candidate resolving to
    /// `no_readable_location` still charges actual bytes).
    SymbolLocation { symbol_id: i64 },
    /// Fixed-snapshot bounded single-origin raw SCIP relationship neighborhood
    /// (#304). Reuses the accepted #282 `Searcher::relationship_neighborhood`
    /// evaluator and #293 closed 13-field GET response projection verbatim;
    /// reads no source-file content (zero source work) and inherits the batch
    /// top-level exact snapshot pin. Required strict JSON i64 `symbol_id`
    /// (positive after wire parse; <=0 is item-local bad_request), required raw
    /// non-empty `origin` (unknown is a complete root-only success, NUL is
    /// item-local bad_request), required `direction` string
    /// incoming|outgoing, and optional strict JSON integers `depth` (1..=2
    /// default 1), `max_nodes` (1..=64 default 64), `max_edges` (1..=100
    /// default 100) and `max_output_bytes` (1..=262144 default 262144).
    /// Omitted options use library defaults; explicit null/wrong-type/negative/
    /// float/out-of-usize values and missing/unknown fields reject the request
    /// before item work; in-range wire integers outside the allowed ranges are
    /// item-local typed bad_request preserving siblings.
    RelationshipNeighborhood {
        symbol_id: i64,
        origin: String,
        direction: String,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        depth: Option<usize>,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        max_nodes: Option<usize>,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        max_edges: Option<usize>,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        max_output_bytes: Option<usize>,
    },
    /// Fixed-snapshot selected-symbol details (#307) reusing the #284/#286
    /// bounded details evaluator and closed 24-field JSON projection. Required
    /// signed i64 `symbol_id` (positive semantically; <=0 is item-local typed
    /// bad_request), optional omitted-only strict unsigned integers
    /// `location_limit` (1..=100 default 20), `max_output_bytes` (1..=262144
    /// default 262144) and `max_source_read_bytes` (1..=67108864 default
    /// 8388608). The per-item source cap is checked by #284 before the shared
    /// batch hook; outer admission/accounting uses the same `ContextWorkBudget`
    /// so actual new pinned-content line-index scans are charged, invalid
    /// candidates that scanned still charge, metadata-only/unknown/no-stored
    /// paths charge zero, and the item cap can never bypass the batch 8 MiB cap.
    SymbolDetails {
        symbol_id: i64,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        location_limit: Option<usize>,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        max_output_bytes: Option<usize>,
        #[serde(default, deserialize_with = "deserialize_context_present_option_usize")]
        max_source_read_bytes: Option<usize>,
    },
}

fn context_error_item(index: usize, kind: &str, error: &ApiError) -> Value {
    json!({
        "index": index,
        "kind": kind,
        "ok": false,
        "error": {
            "error": error.message,
            "code": error.code,
            "retryable": error.status == StatusCode::SERVICE_UNAVAILABLE,
        },
    })
}

fn context_limit_item(
    index: usize,
    kind: &str,
    message: &str,
    limit_kind: &str,
    limit: u64,
    used: u64,
) -> Value {
    json!({
        "index": index,
        "kind": kind,
        "ok": false,
        "error": {
            "error": message,
            "code": "batch_limit_exceeded",
            "retryable": false,
            "limit": { "kind": limit_kind, "limit": limit, "used": used },
        },
    })
}

fn context_deadline_item(index: usize, kind: &str, message: &str, elapsed_ms: u64) -> Value {
    json!({
        "index": index,
        "kind": kind,
        "ok": false,
        "error": {
            "error": message,
            "code": "batch_deadline_exceeded",
            "retryable": true,
            "limit": {
                "kind": "deadline",
                "limit": CONTEXT_BATCH_DEADLINE_MS,
                "used": elapsed_ms,
            },
        },
    })
}

fn context_content_type_supported(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        raw.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    })
}

async fn read_context_body(
    body: axum::body::Body,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, ApiError> {
    match tokio::time::timeout(timeout, axum::body::to_bytes(body, limit + 1)).await {
        Err(_) => Err(ApiError::bad_request(format!(
            "context request body read timed out after {} ms; no items were read",
            timeout.as_millis()
        ))),
        Ok(Err(_)) => Err(ApiError::request_too_large(format!(
            "context request body exceeds {} bytes; no items were read",
            limit
        ))),
        Ok(Ok(bytes)) => {
            if bytes.len() > limit {
                Err(ApiError::request_too_large(format!(
                    "context request body exceeds {} bytes; no items were read",
                    limit
                )))
            } else {
                Ok(bytes.to_vec())
            }
        }
    }
}

/// Shared fixed-contract request parser for `POST /api/v1/context` (#132/#183).
/// Content-Type/Length prechecks, bounded 5s body read, closed JSON schema
/// (including #263 strict `search` items), legacy/exact refs validation and
/// snapshot/items validation are identical for the default router and the
/// explicit opt-in retained context adapter.
/// This runs before any retained admission/pin capture or default worker work.
pub(crate) async fn parse_context_request(
    request: axum::extract::Request,
) -> Result<V1ContextRequest, ApiError> {
    let content_type = request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if !context_content_type_supported(content_type) {
        return Err(ApiError::unsupported_media_type(
            "Content-Type must be application/json (case-insensitive; optional parameters such as charset are allowed)"
                .into(),
        ));
    }
    if let Some(raw_length) = request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
    {
        if let Ok(length) = raw_length.trim().parse::<u64>() {
            if length > MAX_CONTEXT_REQUEST_BYTES as u64 {
                return Err(ApiError::request_too_large(format!(
                    "context request body exceeds {} bytes; no items were read",
                    MAX_CONTEXT_REQUEST_BYTES
                )));
            }
        }
    }
    // Body read is independent of admission (does not hold a worker permit)
    // but is bounded by both MAX_CONTEXT_REQUEST_BYTES and a fixed read
    // timeout, so slow or oversized clients cannot hang connections.
    let body = read_context_body(
        request.into_body(),
        MAX_CONTEXT_REQUEST_BYTES,
        Duration::from_millis(CONTEXT_BODY_READ_TIMEOUT_MS),
    )
    .await?;
    let p: V1ContextRequest = serde_json::from_slice(&body)
        .map_err(|error| ApiError::bad_request(format!("invalid context JSON body: {error}")))?;
    // `offset` and raw `limit` are captured on refs items so exact mode can
    // isolate offset conflicts and integer-field errors as item-local typed
    // errors. Without exact_path they must keep the legacy request-level
    // schema rejection before any item is read.
    for item in &p.items {
        if let ContextItem::Refs {
            limit,
            exact_path,
            offset,
            cursor,
            ..
        } = item
        {
            if offset.is_present() && !exact_path.is_present() {
                return Err(ApiError::bad_request(
                    "invalid context JSON body: unknown field `offset`, expected one of `symbol_id`, `limit`, `origin`"
                        .to_string(),
                ));
            }
            if cursor.is_present() && !exact_path.is_present() {
                return Err(ApiError::bad_request(
                    "invalid context JSON body: unknown field `cursor`, expected one of `symbol_id`, `limit`, `origin`"
                        .to_string(),
                ));
            }
            if !exact_path.is_present() {
                if let Err(error) = legacy_context_refs_limit(limit) {
                    return Err(ApiError::bad_request(format!(
                        "invalid context JSON body: {error}"
                    )));
                }
            }
        }
    }
    if p.snapshot_id.trim().is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/context and must be non-empty".into(),
        ));
    }
    if p.items.is_empty() {
        return Err(ApiError::bad_request(
            "context items must contain at least 1 item".into(),
        ));
    }
    if p.items.len() > MAX_CONTEXT_ITEMS {
        return Err(ApiError::bad_request(format!(
            "context items count {} exceeds maximum {}; no items were read",
            p.items.len(),
            MAX_CONTEXT_ITEMS
        )));
    }
    Ok(p)
}

async fn v1_context(
    State(st): State<Shared>,
    request: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let p = parse_context_request(request).await?;
    run(&st, move |s| v1_context_in(s, p)).await
}

fn v1_context_in(searcher: &Searcher, p: V1ContextRequest) -> Result<Json<Value>, ApiError> {
    let deadline = Instant::now() + Duration::from_millis(CONTEXT_BATCH_DEADLINE_MS);
    v1_context_in_with_deadline(searcher, p, deadline)
}

fn finalize_context_response_bytes(mut response: Value) -> (Value, usize) {
    response["response_bytes"] = json!(0u64);
    let base_without_digits = json_size(&response).saturating_sub(1);
    let mut size = base_without_digits.saturating_add(1);
    for _ in 0..8 {
        let next = base_without_digits.saturating_add(size.to_string().len());
        if next == size {
            break;
        }
        size = next;
    }
    response["response_bytes"] = json!(size);
    let actual = json_size(&response);
    if actual != size {
        response["response_bytes"] = json!(actual);
        size = actual;
    }
    (response, size)
}

pub(crate) fn v1_context_in_with_deadline(
    searcher: &Searcher,
    p: V1ContextRequest,
    deadline: Instant,
) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, Some(&p.snapshot_id))?;
    let started = Instant::now();
    let requested = p.items.len();
    let mut results: Vec<Value> = Vec::with_capacity(requested);
    let mut items_processed = 0usize;
    let mut successful_items = 0usize;
    let mut failed_items = 0usize;
    let mut skipped_items = 0usize;
    let mut file_ok = 0usize;
    let mut xref_ok = 0usize;
    let mut refs_ok = 0usize;
    let mut relationships_ok = 0usize;
    let mut search_ok = 0usize;
    let mut symbol_location_ok = 0usize;
    let mut relationship_neighborhood_ok = 0usize;
    let mut symbol_details_ok = 0usize;
    let mut work_budget = ContextWorkBudget::with_deadline(deadline);
    let mut used_items: usize = 0;
    let mut limit_hit = false;
    let mut limit_kind: Option<&'static str> = None;
    let mut limit_limit: u64 = 0;
    let mut limit_used: u64 = 0;

    for (index, item) in p.items.iter().enumerate() {
        let kind = match item {
            ContextItem::File { .. } => "file",
            ContextItem::Xref { .. } => "xref",
            ContextItem::Refs { .. } => "refs",
            ContextItem::Relationships { .. } => "relationships",
            ContextItem::Search { .. } => "search",
            ContextItem::SymbolLocation { .. } => "symbol_location",
            ContextItem::RelationshipNeighborhood { .. } => "relationship_neighborhood",
            ContextItem::SymbolDetails { .. } => "symbol_details",
        };
        if limit_hit {
            skipped_items += 1;
            let item_value = if limit_kind == Some("deadline") {
                context_deadline_item(
                    index,
                    kind,
                    "not processed: context batch deadline was reached at an earlier item",
                    elapsed_ms(started),
                )
            } else {
                context_limit_item(
                    index,
                    kind,
                    "not processed: context batch limit was reached at an earlier item",
                    limit_kind.unwrap_or("unknown"),
                    limit_limit,
                    limit_used,
                )
            };
            used_items = used_items.saturating_add(json_size(&item_value));
            results.push(item_value);
            continue;
        }
        if Instant::now() >= deadline {
            let elapsed = elapsed_ms(started);
            limit_hit = true;
            limit_kind = Some("deadline");
            limit_limit = CONTEXT_BATCH_DEADLINE_MS;
            limit_used = elapsed;
            skipped_items += 1;
            let item_value = context_deadline_item(
                index,
                kind,
                "context batch deadline reached before item was processed",
                elapsed,
            );
            used_items = used_items.saturating_add(json_size(&item_value));
            results.push(item_value);
            continue;
        }
        items_processed += 1;
        // Every actual source-file content read for this item (input file and
        // cross-file target/definition coordinate reads) goes through the one
        // shared batch budget before `read_file` runs and checks the batch
        // deadline cooperatively at read boundaries.
        let outcome = match item {
            ContextItem::File {
                path,
                start_line,
                end_line,
            } => file_window_json_budgeted(
                searcher,
                path,
                *start_line,
                *end_line,
                Some(&mut work_budget),
            ),
            ContextItem::Xref {
                path,
                line,
                character,
                origin,
            } => point_xref_json_budgeted(
                searcher,
                path,
                *line,
                *character,
                origin.as_deref(),
                Some(&mut work_budget),
            ),
            ContextItem::Refs {
                symbol_id,
                limit,
                origin,
                exact_path,
                offset,
                cursor,
            } => {
                if exact_path.is_present() {
                    context_refs_exact_path_item_json(
                        searcher,
                        ContextRefsExactPathItem {
                            snapshot_id: &p.snapshot_id,
                            symbol_id: *symbol_id,
                            limit_field: limit,
                            origin: origin.as_deref(),
                            exact_path_field: exact_path,
                            offset_field: offset,
                            cursor_field: cursor,
                        },
                        &mut work_budget,
                    )
                } else {
                    let legacy_limit = match legacy_context_refs_limit(limit) {
                        Ok(limit) => limit,
                        Err(error) => {
                            return Err(ApiError::bad_request(format!(
                                "invalid context JSON body: {error}"
                            )));
                        }
                    };
                    context_refs_item_json(
                        searcher,
                        *symbol_id,
                        legacy_limit,
                        origin.as_deref(),
                        &mut work_budget,
                    )
                }
            }
            ContextItem::Relationships {
                symbol_id,
                direction,
                origin,
                limit,
            } => context_relationships_item_json(
                searcher,
                *symbol_id,
                direction,
                origin.as_deref(),
                *limit,
                &mut work_budget,
            ),
            ContextItem::Search { q, limit, mount } => context_search_item_json(
                searcher,
                q,
                *limit,
                mount.as_deref(),
                deadline,
                &mut work_budget,
            ),
            ContextItem::SymbolLocation { symbol_id } => context_symbol_location_item_json(
                searcher,
                &p.snapshot_id,
                *symbol_id,
                &mut work_budget,
            ),
            ContextItem::RelationshipNeighborhood {
                symbol_id,
                origin,
                direction,
                depth,
                max_nodes,
                max_edges,
                max_output_bytes,
            } => context_relationship_neighborhood_item_json(
                searcher,
                &p.snapshot_id,
                *symbol_id,
                origin,
                direction,
                *depth,
                *max_nodes,
                *max_edges,
                *max_output_bytes,
                &mut work_budget,
            ),
            ContextItem::SymbolDetails {
                symbol_id,
                location_limit,
                max_output_bytes,
                max_source_read_bytes,
            } => context_symbol_details_item_json(
                searcher,
                &p.snapshot_id,
                *symbol_id,
                *location_limit,
                *max_output_bytes,
                *max_source_read_bytes,
                &mut work_budget,
            ),
        };
        match outcome {
            Ok(data) => {
                let item_value = json!({
                    "index": index,
                    "kind": kind,
                    "ok": true,
                    "data": data,
                });
                let item_size = json_size(&item_value);
                if used_items
                    .saturating_add(item_size)
                    .saturating_add(CONTEXT_ENVELOPE_RESERVE_BYTES)
                    > MAX_CONTEXT_RESPONSE_BYTES
                {
                    limit_hit = true;
                    limit_kind = Some("response_bytes");
                    limit_limit = MAX_CONTEXT_RESPONSE_BYTES as u64;
                    limit_used = used_items as u64;
                    let item_value = context_limit_item(
                        index,
                        kind,
                        "cumulative output byte budget would be exceeded by this item",
                        "response_bytes",
                        MAX_CONTEXT_RESPONSE_BYTES as u64,
                        used_items as u64,
                    );
                    used_items = used_items.saturating_add(json_size(&item_value));
                    failed_items += 1;
                    results.push(item_value);
                    continue;
                }
                used_items = used_items.saturating_add(item_size);
                successful_items += 1;
                match kind {
                    "file" => file_ok += 1,
                    "xref" => xref_ok += 1,
                    "refs" => refs_ok += 1,
                    "relationships" => relationships_ok += 1,
                    "search" => search_ok += 1,
                    "symbol_location" => symbol_location_ok += 1,
                    "relationship_neighborhood" => relationship_neighborhood_ok += 1,
                    "symbol_details" => symbol_details_ok += 1,
                    _ => {}
                }
                results.push(item_value);
            }
            Err(SourceReadError::WorkLimit(used)) => {
                limit_hit = true;
                limit_kind = Some("request_work_bytes");
                limit_limit = MAX_CONTEXT_WORK_FILE_BYTES;
                limit_used = used;
                let item_value = context_limit_item(
                    index,
                    kind,
                    "cumulative actual source-file read work budget exceeded before reading a required file",
                    "request_work_bytes",
                    MAX_CONTEXT_WORK_FILE_BYTES,
                    used,
                );
                used_items = used_items.saturating_add(json_size(&item_value));
                failed_items += 1;
                results.push(item_value);
            }
            Err(SourceReadError::DeadlineExceeded) => {
                let elapsed = elapsed_ms(started);
                limit_hit = true;
                limit_kind = Some("deadline");
                limit_limit = CONTEXT_BATCH_DEADLINE_MS;
                limit_used = elapsed;
                let item_value = context_deadline_item(
                    index,
                    kind,
                    "context batch deadline exceeded during item processing",
                    elapsed,
                );
                used_items = used_items.saturating_add(json_size(&item_value));
                failed_items += 1;
                results.push(item_value);
            }
            Err(SourceReadError::Point(error)) => {
                let error = point_xref_api_error(error);
                let item_value = context_error_item(index, kind, &error);
                let item_size = json_size(&item_value);
                if used_items
                    .saturating_add(item_size)
                    .saturating_add(CONTEXT_ENVELOPE_RESERVE_BYTES)
                    > MAX_CONTEXT_RESPONSE_BYTES
                {
                    limit_hit = true;
                    limit_kind = Some("response_bytes");
                    limit_limit = MAX_CONTEXT_RESPONSE_BYTES as u64;
                    limit_used = used_items as u64;
                    let item_value = context_limit_item(
                        index,
                        kind,
                        "cumulative output byte budget would be exceeded by this item",
                        "response_bytes",
                        MAX_CONTEXT_RESPONSE_BYTES as u64,
                        used_items as u64,
                    );
                    used_items = used_items.saturating_add(json_size(&item_value));
                    failed_items += 1;
                    results.push(item_value);
                } else {
                    used_items = used_items.saturating_add(item_size);
                    failed_items += 1;
                    results.push(item_value);
                }
            }
            Err(SourceReadError::Api(error)) => {
                let item_value = context_error_item(index, kind, &error);
                let item_size = json_size(&item_value);
                if used_items
                    .saturating_add(item_size)
                    .saturating_add(CONTEXT_ENVELOPE_RESERVE_BYTES)
                    > MAX_CONTEXT_RESPONSE_BYTES
                {
                    limit_hit = true;
                    limit_kind = Some("response_bytes");
                    limit_limit = MAX_CONTEXT_RESPONSE_BYTES as u64;
                    limit_used = used_items as u64;
                    let item_value = context_limit_item(
                        index,
                        kind,
                        "cumulative output byte budget would be exceeded by this item",
                        "response_bytes",
                        MAX_CONTEXT_RESPONSE_BYTES as u64,
                        used_items as u64,
                    );
                    used_items = used_items.saturating_add(json_size(&item_value));
                    failed_items += 1;
                    results.push(item_value);
                } else {
                    used_items = used_items.saturating_add(item_size);
                    failed_items += 1;
                    results.push(item_value);
                }
            }
            Err(SourceReadError::TooLarge(message)) => {
                let error = ApiError::too_large(message);
                let item_value = context_error_item(index, kind, &error);
                let item_size = json_size(&item_value);
                if used_items
                    .saturating_add(item_size)
                    .saturating_add(CONTEXT_ENVELOPE_RESERVE_BYTES)
                    > MAX_CONTEXT_RESPONSE_BYTES
                {
                    limit_hit = true;
                    limit_kind = Some("response_bytes");
                    limit_limit = MAX_CONTEXT_RESPONSE_BYTES as u64;
                    limit_used = used_items as u64;
                    let item_value = context_limit_item(
                        index,
                        kind,
                        "cumulative output byte budget would be exceeded by this item",
                        "response_bytes",
                        MAX_CONTEXT_RESPONSE_BYTES as u64,
                        used_items as u64,
                    );
                    used_items = used_items.saturating_add(json_size(&item_value));
                    failed_items += 1;
                    results.push(item_value);
                } else {
                    used_items = used_items.saturating_add(item_size);
                    failed_items += 1;
                    results.push(item_value);
                }
            }
        }
    }

    let limit_status = if limit_hit {
        json!({
            "hit": true,
            "kind": limit_kind.unwrap_or("unknown"),
            "limit": limit_limit,
            "used": limit_used,
        })
    } else {
        json!({ "hit": false, "kind": null, "limit": null, "used": null })
    };
    let response = json!({
        "schema_version": 1,
        "snapshot_id": searcher.snapshot_id(),
        "items": results,
        "complete": !limit_hit,
        "partial_reason": if limit_hit {
            json!(format!(
                "context batch limit reached: {} (used {}, limit {})",
                limit_kind.unwrap_or("unknown"),
                limit_used,
                limit_limit
            ))
        } else {
            Value::Null
        },
        "limit_status": limit_status,
        "response_bytes": 0u64,
        "work": {
            "items_requested": requested,
            "items_processed": items_processed,
            "successful_items": successful_items,
            "failed_items": failed_items,
            "skipped_items": skipped_items,
            "file_items_ok": file_ok,
            "xref_items_ok": xref_ok,
            "refs_items_ok": refs_ok,
            "relationships_items_ok": relationships_ok,
            "search_items_ok": search_ok,
            "symbol_location_items_ok": symbol_location_ok,
            "relationship_neighborhood_items_ok": relationship_neighborhood_ok,
            "symbol_details_items_ok": symbol_details_ok,
            "file_bytes_read": work_budget.used,
            "budget": {
                "items": MAX_CONTEXT_ITEMS,
                "request_bytes": MAX_CONTEXT_REQUEST_BYTES,
                "response_bytes": MAX_CONTEXT_RESPONSE_BYTES,
                "work_file_bytes": MAX_CONTEXT_WORK_FILE_BYTES,
                "deadline_ms": CONTEXT_BATCH_DEADLINE_MS,
            },
        },
    });
    let (response, response_bytes) = finalize_context_response_bytes(response);
    if response_bytes > MAX_CONTEXT_RESPONSE_BYTES {
        return Err(ApiError::internal(format!(
            "context response byte invariant exceeded: {response_bytes} > {MAX_CONTEXT_RESPONSE_BYTES}"
        )));
    }
    debug_assert_eq!(
        successful_items + failed_items + skipped_items,
        requested,
        "context item accounting must partition every requested item"
    );
    Ok(Json(response))
}

#[derive(Deserialize)]
struct V1Symbols {
    name: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    /// Optional `definition` / `declaration` filter.
    role: Option<String>,
    /// Not supported for this endpoint: identities are shared across
    /// origins. Rejecting beats silently ignoring the parameter.
    origin: Option<String>,
}

async fn v1_symbols(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Symbols>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_symbols_in(s, p)).await
}

fn v1_symbols_in(searcher: &Searcher, p: V1Symbols) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    if p.origin.is_some() {
        return Err(ApiError::bad_request(
            "origin filtering is not supported for /api/v1/symbols: symbol identities are shared across origins"
                .to_string(),
        ));
    }
    let limit = p.limit.unwrap_or(50).clamp(1, 500);
    let offset = paged_offset(p.offset)?;
    let role = match p.role.as_deref() {
        None => None,
        Some("definition") => Some("definition"),
        Some("declaration") => Some("declaration"),
        Some(_) => {
            return Err(ApiError::bad_request(
                "role must be definition or declaration".to_string(),
            ))
        }
    };
    let rows = searcher
        .store()
        .search_symbols(&p.name, limit + offset + 1, role)?;
    let mut cache: HashMap<String, String> = HashMap::new();
    let mut symbols: Vec<Value> = Vec::new();
    for s in rows.iter().skip(offset).take(limit) {
        let text = file_text(searcher, &mut cache, &s.path)?;
        let (sl, sc) = byte_to_utf16_position(text, s.start_byte as usize);
        let (el, ec) = byte_to_utf16_position(text, s.end_byte as usize);
        symbols.push(json!({
            "symbol_id": s.id, "name": s.name, "kind": s.kind,
            "path": s.path, "role": s.role,
            "start_byte": s.start_byte, "end_byte": s.end_byte,
            "start_line": sl, "start_character": sc,
            "end_line": el, "end_character": ec,
        }));
    }
    let has_more = rows.len() > offset + symbols.len();
    let next_offset = next_page(offset, symbols.len(), has_more);
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        // Each entry is one symbol with its representative location
        // (definition first); pages are ordered by (name, symbol id).
        "symbols": symbols,
        "next_offset": next_offset,
        "complete": !has_more,
    })))
}

#[derive(Deserialize)]
struct V1Files {
    path: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn v1_files(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Files>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_files_in(s, p)).await
}

fn v1_files_in(searcher: &Searcher, p: V1Files) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let limit = p.limit.unwrap_or(100).clamp(1, 500);
    let offset = paged_offset(p.offset)?;
    let rows = searcher.store().search_files(&p.path, limit + offset + 1)?;
    let files: Vec<Value> = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(|row| {
            json!({
                "path": &row.path,
                "lang": &row.lang,
                "size": row.size,
                "mtime": row.mtime,
            })
        })
        .collect();
    let has_more = rows.len() > offset + files.len();
    let next_offset = next_page(offset, files.len(), has_more);
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "files": files,
        "next_offset": next_offset,
        "complete": !has_more,
    })))
}

/// Raw path-prefix cursor endpoint constants (#74): opt-in route, default 20
/// / hard cap 100 matching library #60; `truncated` means another page is
/// available via `next_cursor`, never dropped data.
const FILE_PREFIX_CURSOR_VERSION: u32 = 1;
const FILE_PREFIX_CURSOR_MAX_ENCODED_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
struct V1FilesPrefix {
    prefix: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePrefixCursor {
    v: u32,
    snapshot_id: String,
    prefix: String,
    last_path: String,
}

fn encode_file_prefix_cursor(cursor: &FilePrefixCursor) -> Result<String, ApiError> {
    let bytes = serde_json::to_vec(cursor)
        .map_err(|error| ApiError::internal(format!("failed to encode path cursor: {error}")))?;
    Ok(hex_encode(&bytes))
}

fn decode_file_prefix_cursor(raw: &str) -> Result<FilePrefixCursor, ApiError> {
    if raw.is_empty()
        || raw.len() > FILE_PREFIX_CURSOR_MAX_ENCODED_BYTES
        || !raw.len().is_multiple_of(2)
    {
        return Err(ApiError::invalid_cursor(
            "cursor is empty, too long, or not hex-encoded".into(),
        ));
    }
    let Some(bytes) = hex_decode(raw) else {
        return Err(ApiError::invalid_cursor(
            "cursor is not valid lowercase/uppercase hex".into(),
        ));
    };
    let cursor: FilePrefixCursor = serde_json::from_slice(&bytes)
        .map_err(|error| ApiError::invalid_cursor(format!("cursor is malformed: {error}")))?;
    if cursor.v != FILE_PREFIX_CURSOR_VERSION {
        return Err(ApiError::unsupported_cursor_version(format!(
            "cursor version {} is not supported (expected {})",
            cursor.v, FILE_PREFIX_CURSOR_VERSION
        )));
    }
    if cursor.snapshot_id.is_empty()
        || cursor.last_path.is_empty()
        || cursor.prefix.len() > 4096
        || !cursor.last_path.starts_with(&cursor.prefix)
    {
        return Err(ApiError::invalid_cursor(
            "cursor has missing or inconsistent prefix/snapshot/last_path fields".into(),
        ));
    }
    Ok(cursor)
}

async fn v1_files_prefix(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FilesPrefix>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_files_prefix_in(s, p)).await
}

/// Opt-in raw path-prefix keyset endpoint. Existing `/api/v1/files` substring
/// & offset behavior is untouched; this route reuses the #60 immutable path
/// index (raw case-sensitive `starts_with`, path ascending), seeks by the last
/// path with `upper_bound`, and reads zero SQL metadata rows.
fn v1_files_prefix_in(searcher: &Searcher, p: V1FilesPrefix) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    if p.prefix.len() > 4096 {
        return Err(ApiError::bad_request(
            "path prefix exceeds 4096 bytes".into(),
        ));
    }
    let limit = p.limit.unwrap_or(DEFAULT_PATH_PREFIX_LIMIT);
    if !(1..=MAX_PATH_PREFIX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_PATH_PREFIX_LIMIT}"
        )));
    }
    let cursor = match p.cursor.as_deref() {
        Some(raw) => {
            let cursor = decode_file_prefix_cursor(raw)?;
            if cursor.snapshot_id != searcher.snapshot_id() {
                return Err(ApiError::conflict(format!(
                    "cursor snapshot {} is not the loaded snapshot {}",
                    cursor.snapshot_id,
                    searcher.snapshot_id()
                )));
            }
            if cursor.prefix != p.prefix {
                return Err(ApiError::cursor_prefix_mismatch(format!(
                    "cursor prefix {:?} does not match requested prefix {:?}",
                    cursor.prefix, p.prefix
                )));
            }
            Some(cursor)
        }
        None => None,
    };
    let after = cursor.as_ref().map(|cursor| cursor.last_path.as_str());
    let page = searcher
        .file_path_prefix_page(&p.prefix, Some(limit), after)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let next_cursor = if page.truncated {
        let last_path = page
            .entries
            .last()
            .map(|entry| entry.path.clone())
            .ok_or_else(|| ApiError::internal("truncated path page has no entries".into()))?;
        Some(encode_file_prefix_cursor(&FilePrefixCursor {
            v: FILE_PREFIX_CURSOR_VERSION,
            snapshot_id: searcher.snapshot_id().to_string(),
            prefix: p.prefix.clone(),
            last_path,
        })?)
    } else {
        None
    };
    let files: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "prefix": &p.prefix,
        "files": files,
        "next_cursor": next_cursor,
        "truncated": page.truncated,
        "complete": !page.truncated,
        "work": {
            "algorithm": page.work.algorithm,
            "binary_search_probes": page.work.binary_search_probes,
            "sequential_paths_checked": page.work.sequential_paths_checked,
            "paths_accessed": page.work.paths_accessed,
            "entries_returned": page.work.entries_returned,
            "metadata_rows_read": 0,
        },
    })))
}

/// `HEAD /api/v1/files/basename` and `HEAD /api/v1/files/basename-prefix` are
/// explicitly rejected with `405` and `Allow: GET`. Both routes are read-only,
/// but rejecting HEAD at the method router keeps the contract explicit and
/// avoids any implicit HEAD->GET fallback/extraction work.
async fn v1_files_basename_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1FilesBasename {
    snapshot_id: Option<String>,
    basename: Option<String>,
    limit: Option<String>,
    /// Explicit optional fixed-snapshot mount selector (#300). Absent keeps the
    /// original unscoped request, response and work behavior unchanged.
    mount: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/files/basename`: only `snapshot_id`, `basename`, `limit` and
/// the explicit optional `mount` selector (#300) are accepted; keys and values
/// must each decode once as valid UTF-8 with valid percent escapes. Validation
/// never writes the decoded value back, so the generic extractor's single form
/// decoding remains untouched and there is no second decode. Unknown, duplicate
/// and malformed parameters are typed 400.
fn validate_files_basename_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "basename" | "limit" | "mount") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/files/basename; only snapshot_id, basename, limit and mount are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/files/basename"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal `limit` for the basename endpoint (same policy as #84's
/// `page_size`): default 20, accepted range 1..=100, never clamped. Empty,
/// signed (`+1`), fractional, non-digit and out-of-range values are typed 400.
fn parse_basename_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_BASENAME_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_BASENAME_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_BASENAME_LIMIT}"
        ))
    })?;
    if !(1..=MAX_BASENAME_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_BASENAME_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

async fn v1_files_basename(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FilesBasename>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_files_basename_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_files_basename_in(s, p)).await
}

/// Read-only exact-basename Top-K endpoint over the already-loaded immutable
/// snapshot (#87). The adapter only calls the accepted #86 library query
/// `Searcher::file_basename_top_k`; it does not scan/sort/filter the path table
/// and never opens or switches the index. Empty/separator/NUL/oversized
/// basename validation stays in the library (#86 criteria) and maps to typed
/// 400; an explicit pin that differs from the loaded snapshot is 409 and is
/// never redirected to CURRENT or another generation.
///
/// When the explicit optional #300 `mount` selector is present, the adapter
/// instead calls the accepted #278 `Searcher::file_basename_top_k_in_mount`
/// library entry directly (no global Top-K post-filtering, re-sorting or full
/// bucket scan). Unscoped requests keep the original five-field response and
/// behavior byte-for-byte unchanged; scoped requests return the additional
/// opt-in `mount` echo and complete `BasenameMountTopKWork` `work` object.
fn v1_files_basename_in(searcher: &Searcher, p: V1FilesBasename) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/files/basename and must be non-empty".to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    if let Some(mount) = p.mount.as_deref() {
        return v1_files_basename_in_mount(
            searcher,
            snapshot_id,
            mount,
            p.basename.as_deref().unwrap_or(""),
            p.limit.as_deref(),
        );
    }
    let limit = parse_basename_limit(p.limit.as_deref())?;
    let basename = p.basename.as_deref().unwrap_or("");
    let page = searcher
        .file_basename_top_k(basename, Some(limit))
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let files: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "basename": &page.basename,
        "limit": page.limit,
        "files": files,
        "truncated": page.truncated,
    })))
}

/// Opt-in explicit-mount exact-basename Top-K HTTP path (#300), sharing the
/// exact pin-before-selector priority and #278 `file_basename_top_k_in_mount`
/// evaluator. Selector/catalog/selection errors use the same fixed safe codes
/// and messages as #273; no request mount, host path or metadata internals are
/// echoed. Work counters are forwarded directly from `BasenameMountTopKWork`
/// without recomputation.
fn v1_files_basename_in_mount(
    searcher: &Searcher,
    snapshot_id: &str,
    mount: &str,
    basename: &str,
    raw_limit: Option<&str>,
) -> Result<Json<Value>, ApiError> {
    let limit = match parse_basename_limit(raw_limit) {
        Ok(limit) => limit,
        Err(error) => {
            // #278 validation order is explicit pin -> selector/catalog/selection
            // -> limit -> basename. Only on the invalid-raw-limit error path,
            // check the selector first so typed selector errors keep that
            // priority without duplicating selector validation on success.
            searcher
                .validate_mount_search_selector(mount)
                .map_err(mount_search_http_error)?;
            return Err(error);
        }
    };
    let page = searcher
        .file_basename_top_k_in_mount(snapshot_id, mount, basename, Some(limit))
        .map_err(basename_mount_api_error)?;
    let files: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            })
        })
        .collect();
    let work = &page.work;
    Ok(Json(json!({
        "snapshot_id": &page.snapshot_id,
        "mount": &page.mount,
        "basename": &page.basename,
        "limit": page.limit,
        "files": files,
        "truncated": page.truncated,
        "work": {
            "algorithm": work.algorithm,
            "selector_validation_probes": work.selector_validation_probes,
            "mount_scope_lookups": work.mount_scope_lookups,
            "bucket_lookups": work.bucket_lookups,
            "ownership_checks": work.ownership_checks,
            "candidate_entries_accessed": work.candidate_entries_accessed,
            "path_comparisons": work.path_comparisons,
            "entries_returned": work.entries_returned,
        },
    })))
}

/// Fixed safe HTTP mapping for #300 mount-scoped basename library errors.
/// Selector/catalog/selection errors match #273 codes/messages exactly and
/// never echo the request mount, host paths or manifest metadata internals.
fn basename_mount_api_error(error: BasenameMountQueryError) -> ApiError {
    match &error {
        BasenameMountQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        BasenameMountQueryError::EmptyMountSelector
        | BasenameMountQueryError::InvalidMountSelector { .. } => ApiError::bad_request(
            "mount selector must be a non-empty normalized workspace-relative mount identity"
                .to_string(),
        ),
        BasenameMountQueryError::WorkspaceMountCatalogUnavailable { .. } => ApiError {
            status: StatusCode::CONFLICT,
            code: "mount_search_catalog_unavailable",
            message: "this snapshot has no explicit workspace mount catalog; mount-scoped search is unavailable".to_string(),
        },
        BasenameMountQueryError::UnsupportedWorkspaceMountCatalog { .. } => ApiError {
            status: StatusCode::CONFLICT,
            code: "mount_search_catalog_unsupported",
            message: "this snapshot's workspace mount catalog is unsupported; mount-scoped search is unavailable".to_string(),
        },
        BasenameMountQueryError::UnknownMount { .. } => ApiError::not_found(
            "mount selector is not present in this snapshot's workspace mount catalog".to_string(),
        ),
        BasenameMountQueryError::MountNotInCapturedSelection { .. } => ApiError::not_found(
            "mount selector is not in this snapshot's captured mount selection".to_string(),
        ),
        BasenameMountQueryError::InvalidLimit { .. }
        | BasenameMountQueryError::InvalidBasename { .. } => {
            ApiError::bad_request(error.to_string())
        }
        BasenameMountQueryError::MissingMetadata { .. } => ApiError::internal(error.to_string()),
    }
}

#[derive(Deserialize)]
struct V1FilesBasenamePrefix {
    snapshot_id: Option<String>,
    prefix: Option<String>,
    limit: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/files/basename-prefix`: only `snapshot_id`, `prefix` and
/// `limit` are accepted; keys and values must each decode once as valid UTF-8
/// with valid percent escapes. Validation never writes the decoded value
/// back, so the generic extractor's single form decoding remains untouched
/// and there is no second decode. Unknown, duplicate and malformed parameters
/// are typed 400.
fn validate_files_basename_prefix_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "prefix" | "limit") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/files/basename-prefix; only snapshot_id, prefix and limit are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/files/basename-prefix"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Split #89's typed library errors for HTTP: invalid query/limit stay typed
/// 400, snapshot pin mismatch is typed 409, and internal snapshot-invariant
/// failures (e.g. missing metadata for an indexed id) are server errors, never
/// "no match" or 400.
fn basename_prefix_api_error(error: BasenamePrefixQueryError) -> ApiError {
    match error {
        BasenamePrefixQueryError::InvalidLimit { .. }
        | BasenamePrefixQueryError::InvalidPrefix { .. } => {
            ApiError::bad_request(error.to_string())
        }
        BasenamePrefixQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        BasenamePrefixQueryError::MissingMetadata { .. } => ApiError::internal(error.to_string()),
    }
}

async fn v1_files_basename_prefix(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FilesBasenamePrefix>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_files_basename_prefix_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_files_basename_prefix_in(s, p)).await
}

/// Read-only basename-prefix Top-K endpoint over the already-loaded immutable
/// snapshot (#90). The adapter only calls the pinned #89 library query
/// `Searcher::file_basename_prefix_top_k`; it does not sort, filter, scan or
/// open/switch the index. Invalid prefix/limit errors map to typed 400,
/// snapshot mismatches to typed 409 without fallback, and internal invariant
/// failures such as MissingMetadata to 5xx. No total/cursor/work/file_id is
/// exposed in the response.
fn v1_files_basename_prefix_in(
    searcher: &Searcher,
    p: V1FilesBasenamePrefix,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/files/basename-prefix and must be non-empty"
                .to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_basename_limit(p.limit.as_deref())?;
    let prefix = p.prefix.as_deref().unwrap_or("");
    let page = searcher
        .file_basename_prefix_top_k(snapshot_id, prefix, Some(limit))
        .map_err(basename_prefix_api_error)?;
    let files: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "prefix": &page.prefix,
        "limit": page.limit,
        "files": files,
        "truncated": page.truncated,
    })))
}

/// `HEAD /api/v1/symbols/name-prefix` is explicitly rejected with `405` and
/// `Allow: GET`, with zero query extraction or database work.
async fn v1_symbols_name_prefix_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1SymbolsNamePrefix {
    snapshot_id: Option<String>,
    prefix: Option<String>,
    limit: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/symbols/name-prefix`: only `snapshot_id`, `prefix` and `limit`
/// are accepted; keys and values must each decode once as valid UTF-8 with
/// valid percent escapes. Validation never writes the decoded value back, so
/// the generic extractor's single form decoding remains untouched and there
/// is no second decode. Unknown, duplicate and malformed parameters are typed
/// 400.
fn validate_symbols_name_prefix_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "prefix" | "limit") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/symbols/name-prefix; only snapshot_id, prefix and limit are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/symbols/name-prefix"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal `limit` for the symbol-name-prefix endpoint: default 20,
/// accepted range 1..=100, never clamped. Empty, signed (`+1`), fractional,
/// non-digit and out-of-range values are typed 400.
fn parse_symbol_name_prefix_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SYMBOL_PREFIX_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_SYMBOL_PREFIX_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_SYMBOL_PREFIX_LIMIT}"
        ))
    })?;
    if !(1..=MAX_SYMBOL_PREFIX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_SYMBOL_PREFIX_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

/// Split #102 typed library errors for HTTP: invalid query/limit stay typed
/// 400, snapshot pin mismatch is typed 409, and storage/internal failures are
/// a generic 500 that never echoes SQL, paths or other internal error text.
fn symbol_name_prefix_api_error(error: SymbolPrefixQueryError) -> ApiError {
    match error {
        SymbolPrefixQueryError::InvalidLimit { .. }
        | SymbolPrefixQueryError::InvalidPrefix { .. } => ApiError::bad_request(error.to_string()),
        SymbolPrefixQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        SymbolPrefixQueryError::Storage { .. } => {
            ApiError::internal("symbol name prefix query failed".to_string())
        }
    }
}

async fn v1_symbols_name_prefix(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SymbolsNamePrefix>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_symbols_name_prefix_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_symbols_name_prefix_in(s, p)).await
}

/// Read-only symbol-name-prefix Top-K endpoint over the already-loaded
/// immutable snapshot (#103). The adapter only calls the pinned #102 library
/// query `Searcher::symbol_name_prefix_top_k`; it does not sort, filter, scan
/// or open/switch the index. Invalid prefix/limit errors map to typed 400,
/// snapshot mismatches to typed 409 without fallback, and library storage
/// failures to a generic 500. No total/cursor/work/location is exposed.
fn v1_symbols_name_prefix_in(
    searcher: &Searcher,
    p: V1SymbolsNamePrefix,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-prefix and must be non-empty"
                .to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_symbol_name_prefix_limit(p.limit.as_deref())?;
    let prefix = p.prefix.as_deref().unwrap_or("");
    let page = searcher
        .symbol_name_prefix_top_k(snapshot_id, prefix, Some(limit))
        .map_err(symbol_name_prefix_api_error)?;
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "prefix": &page.prefix,
        "limit": page.limit,
        "entries": entries,
        "truncated": page.truncated,
    })))
}

/// `HEAD /api/v1/symbols/name-prefix/pages` is explicitly rejected with `405`
/// and `Allow: GET`, with zero query extraction or database work.
async fn v1_symbols_name_prefix_pages_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1SymbolsNamePrefixPages {
    snapshot_id: Option<String>,
    prefix: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
}

/// Strict once-decoded query whitelist for
/// `GET /api/v1/symbols/name-prefix/pages`: only `snapshot_id`, `prefix`,
/// `limit` and `cursor` are accepted. Keys and values must each decode once as
/// valid UTF-8 with valid percent escapes; validation never writes decoded
/// values back and there is no second decode. Unknown, duplicate and malformed
/// parameters are typed 400 before admission.
fn validate_symbols_name_prefix_pages_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "prefix" | "limit" | "cursor") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {SYMBOL_NAME_PREFIX_PAGES_ENDPOINT}; only snapshot_id, prefix, limit and cursor are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {SYMBOL_NAME_PREFIX_PAGES_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

fn symbol_name_prefix_pages_outcome_str(outcome: SymbolPrefixPageOutcome) -> &'static str {
    match outcome {
        SymbolPrefixPageOutcome::Exhausted => "exhausted",
        SymbolPrefixPageOutcome::Truncated => "truncated",
    }
}

/// Split #318 typed library errors for HTTP. Query/limit/prefix errors are 400
/// bad_request; cursor syntax/checksum/version/key errors keep their typed 400
/// codes; snapshot pin mismatch (request or cursor) is 409 snapshot_mismatch;
/// cursor prefix binding is 409 cursor_prefix_mismatch; storage/internal
/// failures become a sanitized generic 500 without SQL/path/environment text.
/// A cursor token is only an opaque continuation binding: its unkeyed checksum
/// provides integrity/binding validation, not authorization or service
/// issuance proof.
fn symbol_name_prefix_pages_api_error(error: SymbolPrefixPageError) -> ApiError {
    let message = error.to_string();
    match error {
        SymbolPrefixPageError::InvalidLimit { .. }
        | SymbolPrefixPageError::InvalidPrefix { .. } => ApiError::bad_request(message),
        SymbolPrefixPageError::SnapshotMismatch { .. } => ApiError::conflict(message),
        SymbolPrefixPageError::InvalidCursor { .. }
        | SymbolPrefixPageError::InvalidCursorKey { .. }
        | SymbolPrefixPageError::CursorTooLarge { .. } => ApiError::invalid_cursor(message),
        SymbolPrefixPageError::UnsupportedCursorVersion { .. } => {
            ApiError::unsupported_cursor_version(message)
        }
        SymbolPrefixPageError::CursorSnapshotMismatch { .. } => ApiError::conflict(message),
        SymbolPrefixPageError::CursorPrefixMismatch => ApiError::cursor_prefix_mismatch(message),
        SymbolPrefixPageError::Storage { .. } => {
            ApiError::internal("symbol name prefix page query failed".to_string())
        }
    }
}

fn symbol_name_prefix_pages_response_json(page: &SymbolPrefixPage, continuation: bool) -> Value {
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect();
    let outcome = symbol_name_prefix_pages_outcome_str(page.outcome);
    let global_no_match = !continuation
        && page.outcome == SymbolPrefixPageOutcome::Exhausted
        && page.entries.is_empty();
    json!({
        "snapshot_id": &page.snapshot_id,
        "prefix": &page.prefix,
        "limit": page.limit,
        "continuation": continuation,
        "entries": entries,
        "outcome": outcome,
        "next_cursor": &page.next_cursor,
        "global_no_match": global_no_match,
        "work": {
            "algorithm": page.work.algorithm,
            "cursor_version": page.work.cursor_version,
            "limit": page.work.limit,
            "continuation": page.work.continuation,
            "cursor_key_lookup_probes": page.work.cursor_key_lookup_probes,
            "cursor_key_lookup_rows_accessed": page.work.cursor_key_lookup_rows_accessed,
            "cursor_key_lookup_sqlite_vm_steps": page.work.cursor_key_lookup_sqlite_vm_steps,
            "same_name_seek_probes": page.work.same_name_seek_probes,
            "same_name_rows_accessed": page.work.same_name_rows_accessed,
            "same_name_sqlite_vm_steps": page.work.same_name_sqlite_vm_steps,
            "range_seek_probes": page.work.range_seek_probes,
            "range_rows_accessed": page.work.range_rows_accessed,
            "range_sqlite_vm_steps": page.work.range_sqlite_vm_steps,
            "candidate_rows_accessed": page.work.candidate_rows_accessed,
            "entries_returned": page.work.entries_returned,
            "sqlite_vm_steps": page.work.sqlite_vm_steps,
        },
    })
}

/// Guard against a 200 continuation response echoing the supplied cursor
/// byte-for-byte (no progress). The opaque token is only compared, never
/// parsed, recomputed or treated as an authorization/service-issued proof.
fn symbol_name_prefix_pages_ensure_advancing_cursor(
    input_cursor: Option<&str>,
    next_cursor: Option<&str>,
) -> Result<(), ApiError> {
    if let (Some(input), Some(next)) = (input_cursor, next_cursor) {
        if input.as_bytes() == next.as_bytes() {
            return Err(ApiError::internal(
                "symbol name prefix page continuation cursor did not advance".to_string(),
            ));
        }
    }
    Ok(())
}

fn symbol_name_prefix_pages_validate_page(
    page: &SymbolPrefixPage,
    continuation: bool,
    input_cursor: Option<&str>,
) -> Result<(), ApiError> {
    let truncated = page.outcome == SymbolPrefixPageOutcome::Truncated;
    if page.next_cursor.is_some() != truncated {
        return Err(ApiError::internal(
            "symbol name prefix page outcome does not match next_cursor presence".to_string(),
        ));
    }
    if page.entries.len() > page.limit
        || (truncated && page.entries.len() != page.limit)
        || page.work.entries_returned != page.entries.len()
        || page.work.limit != page.limit
        || page.work.continuation != continuation
    {
        return Err(ApiError::internal(
            "symbol name prefix page entry/work invariant failed".to_string(),
        ));
    }
    let expected_candidates = if truncated {
        page.limit.saturating_add(1)
    } else {
        page.entries.len()
    };
    if page.work.candidate_rows_accessed != expected_candidates {
        return Err(ApiError::internal(
            "symbol name prefix page candidate-row invariant failed".to_string(),
        ));
    }
    if let Some(token) = &page.next_cursor {
        if token.is_empty()
            || !token.is_ascii()
            || token.len() > MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES
        {
            return Err(ApiError::internal(
                "symbol name prefix page cursor token invariant failed".to_string(),
            ));
        }
    }
    symbol_name_prefix_pages_ensure_advancing_cursor(input_cursor, page.next_cursor.as_deref())?;
    Ok(())
}

fn symbol_name_prefix_pages_response_bytes(
    page: &SymbolPrefixPage,
    continuation: bool,
    input_cursor: Option<&str>,
) -> Result<Vec<u8>, ApiError> {
    symbol_name_prefix_pages_validate_page(page, continuation, input_cursor)?;
    let value = symbol_name_prefix_pages_response_json(page, continuation);
    let bytes = serde_json::to_vec(&value).map_err(|_| {
        ApiError::internal("failed to serialize symbol name prefix page response".to_string())
    })?;
    if bytes.len() > SYMBOL_NAME_PREFIX_PAGES_RESPONSE_BYTES_MAX {
        return Err(ApiError::too_large(format!(
            "symbol name prefix page response exceeds the fixed limit of {SYMBOL_NAME_PREFIX_PAGES_RESPONSE_BYTES_MAX} bytes"
        )));
    }
    Ok(bytes)
}

async fn v1_symbols_name_prefix_pages(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SymbolsNamePrefixPages>,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    validate_symbols_name_prefix_pages_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_symbols_name_prefix_pages_in(s, p)).await
}

/// Read-only resumable symbol-name prefix page endpoint over the already-loaded
/// immutable snapshot (#319). Thin adapter over #318
/// `Searcher::symbol_name_prefix_page`; it validates the explicit pin, strict
/// limit, literal prefix and opaque cursor only through the library, forwards
/// entries/outcome/next_cursor/work field-for-field, and never opens/switches
/// CURRENT, retries, parses/recomputes the cursor or fabricates a total.
fn v1_symbols_name_prefix_pages_in(
    searcher: &Searcher,
    p: V1SymbolsNamePrefixPages,
) -> Result<Response, ApiError> {
    let snapshot_id = match p.snapshot_id.as_deref() {
        Some(pin) if !pin.is_empty() => pin,
        _ => return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-prefix/pages and must be non-empty"
                .to_string(),
        )),
    };
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_symbol_name_prefix_limit(p.limit.as_deref())?;
    let prefix = p.prefix.as_deref().unwrap_or("");
    let request = SymbolPrefixPageRequest {
        limit,
        cursor: p.cursor.clone(),
    };
    let page = searcher
        .symbol_name_prefix_page(snapshot_id, prefix, request)
        .map_err(symbol_name_prefix_pages_api_error)?;
    let continuation = p.cursor.is_some();
    let bytes = symbol_name_prefix_pages_response_bytes(&page, continuation, p.cursor.as_deref())?;
    let mut response = Response::new(axum::body::Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

/// `HEAD /api/v1/symbols/name-substring` is explicitly rejected with `405`
/// and `Allow: GET`, with zero query extraction or database work.
async fn v1_symbols_name_substring_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1SymbolsNameSubstring {
    snapshot_id: Option<String>,
    substring: Option<String>,
    limit: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/symbols/name-substring`: only `snapshot_id`, `substring` and
/// `limit` are accepted; keys and values must each decode once as valid UTF-8
/// with valid percent escapes. Validation never writes the decoded value
/// back, so the generic extractor's single form decoding remains untouched
/// and there is no second decode. Unknown, duplicate and malformed
/// parameters are typed 400.
fn validate_symbols_name_substring_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "substring" | "limit") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/symbols/name-substring; only snapshot_id, substring and limit are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/symbols/name-substring"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal `limit` for the symbol-name-substring endpoint: default 20,
/// accepted range 1..=100, never clamped. Empty, signed (`+1`), fractional,
/// non-digit and out-of-range values are typed 400.
fn parse_symbol_name_substring_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_SYMBOL_SUBSTRING_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_SYMBOL_SUBSTRING_LIMIT}"
        ))
    })?;
    if !(1..=MAX_SYMBOL_SUBSTRING_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_SYMBOL_SUBSTRING_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

/// Split #108 typed library errors for HTTP: invalid limit/substring stay
/// typed 400, snapshot pin mismatch is typed 409, and storage/internal
/// failures are a generic 500 that never echoes SQL, paths or other internal
/// error text.
fn symbol_name_substring_api_error(error: SymbolSubstringQueryError) -> ApiError {
    match error {
        SymbolSubstringQueryError::InvalidLimit { .. }
        | SymbolSubstringQueryError::InvalidSubstring { .. } => {
            ApiError::bad_request(error.to_string())
        }
        SymbolSubstringQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        SymbolSubstringQueryError::Storage { .. } => {
            ApiError::internal("symbol name substring query failed".to_string())
        }
    }
}

/// Map the three explicit #108 terminal states verbatim to stable wire
/// strings. `BudgetExhausted` is a partial result and must never be flattened
/// to 404 or `complete`.
fn symbol_name_substring_outcome_str(outcome: SymbolSubstringOutcome) -> &'static str {
    match outcome {
        SymbolSubstringOutcome::Complete => "complete",
        SymbolSubstringOutcome::Truncated => "truncated",
        SymbolSubstringOutcome::BudgetExhausted => "budget_exhausted",
    }
}

async fn v1_symbols_name_substring(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SymbolsNameSubstring>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_symbols_name_substring_query_parameters(raw.as_deref())?;
    if !st.symbol_name_substring {
        return Err(ApiError::symbol_name_substring_unavailable(
            "GET /api/v1/symbols/name-substring is not enabled on this server; start xref serve with --symbol-name-substring on a loopback bind address to enable the loopback-only bounded literal substring endpoint"
                .to_string(),
        ));
    }
    run(&st, move |s| v1_symbols_name_substring_in(s, p)).await
}

/// Read-only literal symbol-name substring Top-K endpoint over the
/// already-loaded immutable snapshot (#109). The adapter only calls the pinned
/// #108 library query `Searcher::symbol_name_substring_top_k` once; it does
/// not sort, filter, scan, locate or augment results, and never opens or
/// switches the index. The explicit library outcome is surfaced verbatim as
/// `complete` / `truncated` / `budget_exhausted`. No total/cursor/work/
/// location is exposed.
fn v1_symbols_name_substring_in(
    searcher: &Searcher,
    p: V1SymbolsNameSubstring,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-substring and must be non-empty"
                .to_string(),
        ));
    }
    // Pin validation happens before any limit/substring value handling or
    // library scan. A wrong pin is typed 409 and never falls back to CURRENT
    // or reads the worktree.
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_symbol_name_substring_limit(p.limit.as_deref())?;
    let substring = p.substring.as_deref().unwrap_or("");
    let page = searcher
        .symbol_name_substring_top_k(snapshot_id, substring, Some(limit))
        .map_err(symbol_name_substring_api_error)?;
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": &page.snapshot_id,
        "substring": &page.substring,
        "limit": page.limit,
        "entries": entries,
        "outcome": symbol_name_substring_outcome_str(page.outcome),
    })))
}

/// `HEAD /api/v1/symbols/name-qualified` is explicitly rejected with `405`
/// and `Allow: GET`, with zero query extraction or database work.
async fn v1_symbols_name_qualified_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1SymbolsNameQualified {
    snapshot_id: Option<String>,
    container: Option<String>,
    name: Option<String>,
    limit: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/symbols/name-qualified`: only `snapshot_id`, `container`,
/// `name` and `limit` are accepted; keys and values must each decode once as
/// valid UTF-8 with valid percent escapes. Validation never writes the decoded
/// value back, so the generic extractor's single form decoding remains
/// untouched and there is no second decode. Unknown, duplicate and malformed
/// parameters are typed 400.
fn validate_symbols_name_qualified_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "container" | "name" | "limit") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/symbols/name-qualified; only snapshot_id, container, name and limit are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/symbols/name-qualified"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal `limit` for the qualified symbol endpoint: default 20,
/// accepted range 1..=100, never clamped. Empty, signed (`+1`), fractional,
/// non-digit and out-of-range values are typed 400.
fn parse_symbol_name_qualified_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SYMBOL_QUALIFIED_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_SYMBOL_QUALIFIED_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_SYMBOL_QUALIFIED_LIMIT}"
        ))
    })?;
    if !(1..=MAX_SYMBOL_QUALIFIED_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_SYMBOL_QUALIFIED_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

/// Split #118 typed library errors for HTTP: invalid limit/container/name stay
/// typed 400, snapshot pin mismatch is typed 409, and storage/internal failures
/// are a generic 500 that never echoes SQL, paths or other internal error text.
fn symbol_name_qualified_api_error(error: SymbolQualifiedQueryError) -> ApiError {
    match error {
        SymbolQualifiedQueryError::InvalidLimit { .. }
        | SymbolQualifiedQueryError::InvalidContainer { .. }
        | SymbolQualifiedQueryError::InvalidSymbolName { .. } => {
            ApiError::bad_request(error.to_string())
        }
        SymbolQualifiedQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        SymbolQualifiedQueryError::Storage { .. } => {
            ApiError::internal("symbol name qualified query failed".to_string())
        }
    }
}

/// Map the four explicit #118 terminal states verbatim to stable wire
/// strings. `BudgetExhausted` and `MissingQualificationMetadata` are never
/// flattened to 404/zero-results or `complete`.
fn symbol_name_qualified_outcome_str(outcome: SymbolQualifiedOutcome) -> &'static str {
    match outcome {
        SymbolQualifiedOutcome::Complete => "complete",
        SymbolQualifiedOutcome::Truncated => "truncated",
        SymbolQualifiedOutcome::BudgetExhausted => "budget_exhausted",
        SymbolQualifiedOutcome::MissingQualificationMetadata => "missing_qualification_metadata",
    }
}

async fn v1_symbols_name_qualified(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SymbolsNameQualified>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_symbols_name_qualified_query_parameters(raw.as_deref())?;
    if !st.symbol_name_qualified {
        return Err(ApiError::symbol_name_qualified_unavailable(
            "GET /api/v1/symbols/name-qualified is not enabled on this server; start xref serve with --symbol-name-qualified on a loopback bind address to enable the loopback-only bounded qualified symbol exact endpoint"
                .to_string(),
        ));
    }
    run(&st, move |s| v1_symbols_name_qualified_in(s, p)).await
}

/// Read-only qualified symbol exact Top-K endpoint over the already-loaded
/// immutable snapshot (#119). The adapter only calls the pinned #118 library
/// query `Searcher::symbol_name_qualified_top_k` once with the independent
/// literal `container` and `name` inputs; it does not trim, case-fold,
/// normalize, split or synthesize a qualified name, and does not sort, filter,
/// scan, locate or augment results. The explicit library outcome and work
/// counters are surfaced verbatim; no total/cursor/location is exposed.
fn v1_symbols_name_qualified_in(
    searcher: &Searcher,
    p: V1SymbolsNameQualified,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-qualified and must be non-empty"
                .to_string(),
        ));
    }
    // Pin validation happens before any limit/container/name handling or
    // library scan. A wrong pin is typed 409 and never falls back to CURRENT
    // or reads the worktree.
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_symbol_name_qualified_limit(p.limit.as_deref())?;
    let container = p.container.as_deref().unwrap_or("");
    let name = p.name.as_deref().unwrap_or("");
    let page = searcher
        .symbol_name_qualified_top_k(snapshot_id, container, name, Some(limit))
        .map_err(symbol_name_qualified_api_error)?;
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot_id": &page.snapshot_id,
        "container": &page.container,
        "name": &page.name,
        "limit": page.limit,
        "entries": entries,
        "outcome": symbol_name_qualified_outcome_str(page.outcome),
        "work": {
            "algorithm": page.work.algorithm,
            "scan_budget": page.work.scan_budget,
            "scanned_rows": page.work.scanned_rows,
            "matches_seen": page.work.matches_seen,
            "unqualified_container_rows": page.work.unqualified_container_rows,
            "entries_returned": page.work.entries_returned,
            "cursor_probes": page.work.cursor_probes,
            "sqlite_vm_steps": page.work.sqlite_vm_steps,
        },
    })))
}

/// `HEAD /api/v1/symbols/location` is explicitly rejected with `405` and
/// `Allow: GET`, with zero query extraction, location lookup or side effects.
async fn v1_symbols_location_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1SymbolsLocation {
    snapshot_id: Option<String>,
    symbol_id: Option<String>,
}

/// Strict query whitelist and encoding check for
/// `GET /api/v1/symbols/location`: only `snapshot_id` and `symbol_id` are
/// accepted; keys and values must each decode once as valid UTF-8 with valid
/// percent escapes. Validation never writes the decoded value back, so the
/// generic extractor's single form decoding remains untouched and there is no
/// second decode. Unknown, duplicate and malformed parameters are typed 400.
fn validate_symbols_location_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "symbol_id") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/symbols/location; only snapshot_id and symbol_id are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/symbols/location"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict positive decimal `symbol_id` shared by the #105 location endpoint
/// and the #286 details endpoint: ASCII digits only, parsed without clamping;
/// rejects missing/empty, zero, signs, leading whitespace, fractions, hex
/// spellings and overflow as typed 400.
fn parse_symbols_positive_symbol_id(raw: Option<&str>, route_label: &str) -> Result<i64, ApiError> {
    let raw = raw.ok_or_else(|| {
        ApiError::bad_request(format!(
            "symbol_id is required for {route_label} and must be a positive decimal integer"
        ))
    })?;
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid symbol_id {raw:?}: expected a positive decimal integer"
        )));
    }
    let symbol_id: i64 = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid symbol_id {raw:?}: expected a positive decimal integer"
        ))
    })?;
    if symbol_id <= 0 {
        return Err(ApiError::bad_request(format!(
            "invalid symbol_id {symbol_id}: expected a positive decimal integer"
        )));
    }
    Ok(symbol_id)
}

fn parse_symbol_location_symbol_id(raw: Option<&str>) -> Result<i64, ApiError> {
    parse_symbols_positive_symbol_id(raw, "/api/v1/symbols/location")
}

fn parse_symbol_details_symbol_id(raw: Option<&str>) -> Result<i64, ApiError> {
    parse_symbols_positive_symbol_id(raw, SYMBOL_DETAILS_ENDPOINT)
}

/// Split #104 typed library errors for HTTP: unknown identity is typed 404,
/// pin mismatch is typed 409, the bounded location inspection limit has its
/// own non-200 code (never `no_readable_location`), and storage/internal
/// failures are a generic 500 that never echoes SQL, local paths or other
/// library error text.
fn symbol_location_api_error(error: SymbolLocationQueryError) -> ApiError {
    match error {
        SymbolLocationQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        SymbolLocationQueryError::UnknownSymbol {
            snapshot_id,
            symbol_id,
        } => ApiError::not_found(format!(
            "symbol {symbol_id} does not exist in snapshot {snapshot_id}"
        )),
        SymbolLocationQueryError::LocationLimitExceeded { .. } => {
            ApiError::symbol_location_limit_exceeded()
        }
        SymbolLocationQueryError::Storage { .. } => {
            ApiError::internal("symbol location query failed".to_string())
        }
        // Only the context path passes a shared SearchReadBudget hook; it
        // maps these variants to batch work/deadline errors before calling
        // symbol_location_api_error. The public GET route never observes them.
        SymbolLocationQueryError::Budget(_) => {
            ApiError::internal("symbol location query failed".to_string())
        }
    }
}

async fn v1_symbols_location(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SymbolsLocation>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_symbols_location_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_symbols_location_in(s, p)).await
}

fn symbol_identity_fields_json(identity: &xref_index::search::SymbolIdentity) -> Value {
    json!({
        "snapshot_id": &identity.snapshot_id,
        "symbol_id": identity.symbol_id,
        "name": &identity.name,
        "scheme": &identity.scheme,
        "kind": &identity.kind,
        "lang": &identity.lang,
        "container": &identity.container,
    })
}

/// Shared response renderer for the fixed-snapshot #104 identity location
/// resolution. Used verbatim by both `GET /api/v1/symbols/location` (#105)
/// and the context `symbol_location` item (#270): located (identity + status +
/// nine-field location), known no readable location (identity + status, no
/// location field), never a synthetic location or internal work counter.
fn symbol_location_resolution_json(resolution: SymbolLocationResolution) -> Value {
    match resolution {
        SymbolLocationResolution::Located {
            identity,
            location,
            work: _,
        } => {
            let mut body = symbol_identity_fields_json(&identity);
            let object = body.as_object_mut().expect("identity object");
            object.insert("status".to_string(), json!("located"));
            object.insert(
                "location".to_string(),
                json!({
                    "location_id": location.location_id,
                    "path": &location.path,
                    "role": &location.role,
                    "start_byte": location.start_byte,
                    "end_byte": location.end_byte,
                    "line": location.line,
                    "col": location.col,
                    "end_line": location.end_line,
                    "end_col": location.end_col,
                }),
            );
            body
        }
        SymbolLocationResolution::NoReadableLocation { identity, work: _ } => {
            let mut body = symbol_identity_fields_json(&identity);
            body.as_object_mut()
                .expect("identity object")
                .insert("status".to_string(), json!("no_readable_location"));
            debug_assert!(body.get("location").is_none());
            body
        }
    }
}

/// Shared thin query+render helper for #105 GET and #270 context: requires the
/// caller to have already validated the non-empty raw pin and performed snapshot
/// matching where required, then maps #104 errors with `symbol_location_api_error`
/// exactly once. No reordering, other-symbol scan, worktree read, coordinate
/// recomputation or UTF-16 conversion happens here.
fn query_symbol_location_json(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
) -> Result<Value, ApiError> {
    let resolution = searcher
        .symbol_location_by_id(snapshot_id, symbol_id)
        .map_err(symbol_location_api_error)?;
    Ok(symbol_location_resolution_json(resolution))
}

/// Read-only fixed-snapshot selected-symbol location endpoint (#105). Thin
/// adapter over #104 `Searcher::symbol_location_by_id`: it does not reorder,
/// scan other symbols, read the worktree, compute coordinates or expose
/// internal work counters. Three results remain distinct: located (200 with
/// `location`), known but no readable location (200 with explicit status and
/// no `location` field), unknown identity (404 `not_found`), while the
/// bounded location limit (500 `symbol_location_limit_exceeded`), wrong pin
/// (409) and sanitized internal failures (500 `internal`) are separate errors.
fn v1_symbols_location_in(
    searcher: &Searcher,
    p: V1SymbolsLocation,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/location and must be non-empty"
                .to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let symbol_id = parse_symbol_location_symbol_id(p.symbol_id.as_deref())?;
    query_symbol_location_json(searcher, snapshot_id, symbol_id).map(Json)
}

/// `HEAD /api/v1/symbols/details` is explicitly rejected with `405` and
/// `Allow: GET`, with zero query extraction, database work or side effects.
async fn v1_symbols_details_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1SymbolsDetails {
    snapshot_id: Option<String>,
    symbol_id: Option<String>,
    location_limit: Option<String>,
    max_output_bytes: Option<String>,
    max_source_read_bytes: Option<String>,
}

/// Strict query whitelist and once-only form/percent decoding validation for
/// `GET /api/v1/symbols/details` (#286): only `snapshot_id`, `symbol_id` and
/// the three explicit bounded options are accepted. No origin/repo/project/
/// path/cursor/session/name alternative identity or selection parameter is
/// accepted. The generic extractor performs the single form decode; this
/// validator checks raw percent escapes/UTF-8 once and never writes decoded
/// values back.
fn validate_symbols_details_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
            "snapshot_id"
                | "symbol_id"
                | "location_limit"
                | "max_output_bytes"
                | "max_source_read_bytes"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {SYMBOL_DETAILS_ENDPOINT}; only snapshot_id, symbol_id, location_limit, max_output_bytes and max_source_read_bytes are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {SYMBOL_DETAILS_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal option parser for `/api/v1/symbols/details`: omitted uses
/// the library default; ASCII decimal digits only, parsed without clamping;
/// empty/zero/sign/fraction/whitespace/overflow/out-of-range are typed 400.
fn parse_symbols_details_budget(
    raw: Option<&str>,
    name: &str,
    default: u64,
    max: u64,
) -> Result<u64, ApiError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}"
        )));
    }
    let value: u64 = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}"
        ))
    })?;
    if !(1..=max).contains(&value) {
        return Err(ApiError::bad_request(format!(
            "{name} {value} must be between 1 and {max}; values are not clamped"
        )));
    }
    Ok(value)
}

/// Split #284 typed library errors into the stable HTTP error envelope:
/// unknown identity is typed 404, pin mismatch is typed 409, invalid options
/// are typed 400, metadata that cannot fit max_output_bytes is its own typed
/// non-200 500 code (never a truncated payload), and generic storage/budget
/// failures are sanitized 500 `internal` without SQL, paths or library text.
fn symbol_details_api_error(error: SymbolDetailsQueryError) -> ApiError {
    match error {
        SymbolDetailsQueryError::SnapshotMismatch { .. } => ApiError::conflict(error.to_string()),
        SymbolDetailsQueryError::UnknownSymbol {
            snapshot_id,
            symbol_id,
        } => ApiError::not_found(format!(
            "symbol {symbol_id} does not exist in snapshot {snapshot_id}"
        )),
        SymbolDetailsQueryError::InvalidLocationLimit { value, max } => ApiError::bad_request(
            format!("symbol details location_limit {value} must be between 1 and {max}"),
        ),
        SymbolDetailsQueryError::InvalidMaxOutputBytes { value, max } => ApiError::bad_request(
            format!("symbol details max_output_bytes {value} must be between 1 and {max}"),
        ),
        SymbolDetailsQueryError::InvalidMaxSourceReadBytes { value, max } => ApiError::bad_request(
            format!("symbol details max_source_read_bytes {value} must be between 1 and {max}"),
        ),
        SymbolDetailsQueryError::OutputByteBudgetTooSmall { .. } => {
            ApiError::symbol_details_output_byte_budget_too_small()
        }
        // The public GET passes no external shared-read-budget hook; the
        // per-request max_source_read_bytes budget is handled by #284 as a
        // typed partial result, not this error. This branch is defensive.
        SymbolDetailsQueryError::Storage { .. } | SymbolDetailsQueryError::Budget(_) => {
            ApiError::internal("symbol details query failed".to_string())
        }
    }
}

fn symbol_details_location_json(location: &SymbolDetailsLocation) -> Value {
    json!({
        "location_id": location.location_id,
        "file_id": location.file_id,
        "path": &location.path,
        "role": &location.role,
        "origin": &location.origin,
        "confidence": &location.confidence,
        "start_byte": location.start_byte,
        "end_byte": location.end_byte,
        "line": location.line,
        "col": location.col,
        "end_line": location.end_line,
        "end_col": location.end_col,
    })
}

/// Thin JSON wrapper over the complete #284 `SymbolDetails` public projection.
/// All library fields, raw metadata/location evidence, status/partial/work,
/// exact compact-core `output_bytes` and effective options are preserved
/// verbatim; HTTP wrapper/diagnostic bytes are never folded into output_bytes.
fn symbol_details_json(details: &SymbolDetails) -> Value {
    let locations: Vec<Value> = details
        .locations
        .iter()
        .map(symbol_details_location_json)
        .collect();
    let partial = details.partial.as_ref().map(|partial| {
        json!({
            "reason": partial.reason.as_str(),
            "location_rows_accessed": partial.location_rows_accessed,
            "invalid_location_rows_skipped": partial.invalid_location_rows_skipped,
            "locations_returned": partial.locations_returned,
            "has_more_location_rows": partial.has_more_location_rows,
        })
    });
    json!({
        "snapshot_id": &details.snapshot_id,
        "symbol_id": details.symbol_id,
        "scheme": &details.scheme,
        "key": &details.key,
        "raw_symbol": &details.raw_symbol,
        "lang": &details.lang,
        "name": &details.name,
        "kind": &details.kind,
        "container": &details.container,
        "signature": &details.signature,
        "params": &details.params,
        "scope": &details.scope,
        "origin": &details.origin,
        "confidence": &details.confidence,
        "is_local": details.is_local,
        "internal_linkage": details.internal_linkage,
        "locations": locations,
        "locations_status": details.locations_status.as_str(),
        "partial": partial,
        "work": {
            "algorithm": details.work.algorithm,
            "symbol_rows_accessed": details.work.symbol_rows_accessed,
            "location_rows_accessed": details.work.location_rows_accessed,
            "candidate_rows_read": details.work.candidate_rows_read,
            "invalid_location_rows_skipped": details.work.invalid_location_rows_skipped,
            "locations_returned": details.work.locations_returned,
            "has_more_location_rows": details.work.has_more_location_rows,
            "line_indexes_built": details.work.line_indexes_built,
            "line_index_bytes_scanned": details.work.line_index_bytes_scanned,
            "sqlite_vm_steps": details.work.sqlite_vm_steps,
            "output_bytes": details.work.output_bytes,
        },
        "output_bytes": details.output_bytes,
        "location_limit": details.location_limit,
        "max_output_bytes": details.max_output_bytes,
        "max_source_read_bytes": details.max_source_read_bytes,
    })
}

/// Read-only fixed-snapshot selected-symbol details endpoint (#286). Thin
/// adapter over #284 `Searcher::symbol_details`: it does not search by name,
/// switch generations/CURRENT, read the worktree, recompute coordinates or
/// re-project locations. Every successful call (including partial/no-location
/// outcomes) is HTTP 200 with the complete library projection.
fn v1_symbols_details_in(
    searcher: &Searcher,
    p: V1SymbolsDetails,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(format!(
            "snapshot_id is required for {SYMBOL_DETAILS_ENDPOINT} and must be non-empty"
        )));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let symbol_id = parse_symbol_details_symbol_id(p.symbol_id.as_deref())?;
    let location_limit = parse_symbols_details_budget(
        p.location_limit.as_deref(),
        "location_limit",
        DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT as u64,
        MAX_SYMBOL_DETAILS_LOCATION_LIMIT as u64,
    )?;
    let max_output_bytes = parse_symbols_details_budget(
        p.max_output_bytes.as_deref(),
        "max_output_bytes",
        DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES as u64,
        MAX_SYMBOL_DETAILS_OUTPUT_BYTES as u64,
    )?;
    let options = SymbolDetailsOptions {
        location_limit: usize::try_from(location_limit).map_err(|_| {
            ApiError::bad_request(format!(
                "location_limit {location_limit} exceeds platform range"
            ))
        })?,
        max_output_bytes: usize::try_from(max_output_bytes).map_err(|_| {
            ApiError::bad_request(format!(
                "max_output_bytes {max_output_bytes} exceeds platform range"
            ))
        })?,
        max_source_read_bytes: parse_symbols_details_budget(
            p.max_source_read_bytes.as_deref(),
            "max_source_read_bytes",
            DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
            MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
        )?,
    };
    let details = searcher
        .symbol_details(snapshot_id, symbol_id, options)
        .map_err(symbol_details_api_error)?;
    Ok(Json(symbol_details_json(&details)))
}

async fn v1_symbols_details(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1SymbolsDetails>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_symbols_details_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_symbols_details_in(s, p)).await
}

#[derive(Deserialize)]
struct V1RelationshipNeighborhood {
    snapshot_id: Option<String>,
    symbol_id: Option<String>,
    origin: Option<String>,
    direction: Option<String>,
    depth: Option<String>,
    max_nodes: Option<String>,
    max_edges: Option<String>,
    max_output_bytes: Option<String>,
}

/// Strict query whitelist and once-only form/percent decoding validation for
/// the default read-only `GET /api/v1/symbols/relationship-neighborhood`
/// (#293): only the four required identity/selector fields and four explicit
/// bounded options are accepted. Unknown/duplicate keys and malformed
/// percent-encoding or invalid UTF-8 in raw keys or values are typed 400
/// before admission work; field/value semantics (exact pin, symbol_id, origin,
/// direction and numeric budgets) are validated inside the shared admission
/// worker with exact pin priority. The generic extractor's single form decode
/// remains authoritative and is never written back or decoded twice.
fn validate_relationship_neighborhood_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
            "snapshot_id"
                | "symbol_id"
                | "origin"
                | "direction"
                | "depth"
                | "max_nodes"
                | "max_edges"
                | "max_output_bytes"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by {RELATIONSHIP_NEIGHBORHOOD_ENDPOINT}; only snapshot_id, symbol_id, origin, direction, depth, max_nodes, max_edges and max_output_bytes are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by {RELATIONSHIP_NEIGHBORHOOD_ENDPOINT}"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal bounded-option parser for the relationship neighborhood
/// route: omitted uses the library default, ASCII digits only, parsed without
/// clamping; empty/zero/sign/fraction/whitespace/overflow/out-of-range are
/// typed 400.
fn parse_relationship_neighborhood_budget(
    raw: Option<&str>,
    name: &str,
    default: usize,
    max: usize,
) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}; values are not clamped"
        )));
    }
    let value: u64 = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid {name} {raw:?}: expected an integer between 1 and {max}; values are not clamped"
        ))
    })?;
    if value == 0 || value > max as u64 {
        return Err(ApiError::bad_request(format!(
            "{name} {value} must be between 1 and {max}; values are not clamped"
        )));
    }
    usize::try_from(value).map_err(|_| {
        ApiError::bad_request(format!("{name} {value} exceeds the platform integer range"))
    })
}

fn parse_relationship_neighborhood_direction(
    raw: Option<&str>,
) -> Result<RelationshipDirection, ApiError> {
    match raw.unwrap_or("") {
        "incoming" => Ok(RelationshipDirection::Incoming),
        "outgoing" => Ok(RelationshipDirection::Outgoing),
        _ => Err(ApiError::bad_request(
            "direction must be incoming or outgoing".to_string(),
        )),
    }
}

/// Split #282 typed library errors into the stable sanitized HTTP envelope:
/// pin mismatch 409 snapshot_mismatch, unknown handle 404 not_found, invalid
/// origin/options and root-projection-too-small budgets typed 400, missing
/// format-22 origin index 409 relationship_origin_index_missing with rebuild
/// guidance, and storage errors sanitized 500 internal (never SQL/paths).
fn relationship_neighborhood_api_error(error: RelationshipNeighborhoodError) -> ApiError {
    match error {
        RelationshipNeighborhoodError::SnapshotMismatch { .. } => ApiError::conflict(
            "snapshot pin does not match the loaded fixed snapshot".to_string(),
        ),
        RelationshipNeighborhoodError::UnknownSymbol { symbol_id, .. } => {
            ApiError::not_found(format!(
                "symbol {symbol_id} does not exist in this snapshot"
            ))
        }
        RelationshipNeighborhoodError::InvalidOrigin { message } => {
            ApiError::bad_request(format!("invalid origin: {message}"))
        }
        RelationshipNeighborhoodError::InvalidDepth { depth, max } => {
            ApiError::bad_request(format!(
                "relationship neighborhood depth {depth} must be between 1 and {max}"
            ))
        }
        RelationshipNeighborhoodError::InvalidMaxNodes { value, max } => {
            ApiError::bad_request(format!(
                "relationship neighborhood max_nodes {value} must be between 1 and {max}"
            ))
        }
        RelationshipNeighborhoodError::InvalidMaxEdges { value, max } => {
            ApiError::bad_request(format!(
                "relationship neighborhood max_edges {value} must be between 1 and {max}"
            ))
        }
        RelationshipNeighborhoodError::InvalidMaxOutputBytes { value, max } => {
            ApiError::bad_request(format!(
                "relationship neighborhood max_output_bytes {value} must be between 1 and {max}"
            ))
        }
        RelationshipNeighborhoodError::OutputByteBudgetTooSmall {
            required_bytes,
            limit,
        } => ApiError::bad_request(format!(
            "max_output_bytes {limit} is smaller than the required root projection {required_bytes} bytes"
        )),
        RelationshipNeighborhoodError::MissingOriginIndex { index } => {
            ApiError::relationship_origin_index_missing(index)
        }
        RelationshipNeighborhoodError::Storage { .. } => ApiError::internal(
            "relationship neighborhood query failed".to_string(),
        ),
    }
}

/// Thin JSON wrapper over the complete #282 `RelationshipNeighborhood`
/// public projection. Nodes preserve discovery order/minimum depth, edges are
/// unmodified raw RelationshipEdge evidence (both endpoints guaranteed in
/// `nodes`), and output_bytes measures only the canonical compact core
/// projection `{root_symbol_id,nodes,edges}` (never echo/partial/work/HTTP
/// bytes). This is a bounded raw neighborhood, never a complete call graph.
fn relationship_neighborhood_json(result: &RelationshipNeighborhood) -> Value {
    let partial = result.partial.as_ref().map(|partial| {
        json!({
            "reason": partial.reason.as_str(),
            "expanded_nodes": partial.expanded_nodes,
            "unexpanded_nodes": partial.unexpanded_nodes,
        })
    });
    json!({
        "snapshot_id": &result.snapshot_id,
        "root_symbol_id": result.root_symbol_id,
        "origin": &result.origin,
        "direction": result.direction.as_str(),
        "depth": result.depth,
        "max_nodes": result.max_nodes,
        "max_edges": result.max_edges,
        "max_output_bytes": result.max_output_bytes,
        "nodes": result.nodes.iter().map(|node| json!({
            "symbol_id": node.symbol_id,
            "depth": node.depth,
        })).collect::<Vec<_>>(),
        "edges": result.edges.iter().map(relationship_edge_json).collect::<Vec<_>>(),
        "output_bytes": result.output_bytes,
        "partial": partial,
        "work": {
            "algorithm": result.work.algorithm,
            "expanded_nodes": result.work.expanded_nodes,
            "unexpanded_nodes": result.work.unexpanded_nodes,
            "adjacency_queries": result.work.adjacency_queries,
            "candidate_rows_read": result.work.candidate_rows_read,
            "candidate_rows_evaluated": result.work.candidate_rows_evaluated,
            "sqlite_vm_steps": result.work.sqlite_vm_steps,
        },
    })
}

/// Read-only default fixed-snapshot single-origin bounded raw SCIP
/// relationship neighborhood (#293), a thin adapter over the #282
/// `Searcher::relationship_neighborhood` BFS library query. Exact snapshot pin
/// is checked first (409 before any other parameter validation), symbol_id is
/// strict positive decimal i64, origin is explicit non-empty NUL-free raw text,
/// and depth/node/edge/output-byte budgets are strict library ranges never
/// clamped. Every successful call (including partial and unknown-origin/zero-
/// edge root-only results) is HTTP 200 with the complete library projection.
fn v1_relationship_neighborhood_in(
    searcher: &Searcher,
    p: V1RelationshipNeighborhood,
) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(format!(
            "snapshot_id is required for {RELATIONSHIP_NEIGHBORHOOD_ENDPOINT} and must be non-empty"
        )));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let symbol_id = parse_symbols_positive_symbol_id(
        p.symbol_id.as_deref(),
        RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
    )?;
    let origin = p.origin.as_deref().unwrap_or("");
    if origin.is_empty() {
        return Err(ApiError::bad_request(format!(
            "origin is required for {RELATIONSHIP_NEIGHBORHOOD_ENDPOINT} and must be non-empty"
        )));
    }
    if origin.contains('\0') {
        return Err(ApiError::bad_request(
            "invalid origin: origin must not contain NUL".to_string(),
        ));
    }
    let direction = parse_relationship_neighborhood_direction(p.direction.as_deref())?;
    let options = RelationshipNeighborhoodOptions {
        depth: parse_relationship_neighborhood_budget(
            p.depth.as_deref(),
            "depth",
            DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
            MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
        )?,
        max_nodes: parse_relationship_neighborhood_budget(
            p.max_nodes.as_deref(),
            "max_nodes",
            MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
            MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
        )?,
        max_edges: parse_relationship_neighborhood_budget(
            p.max_edges.as_deref(),
            "max_edges",
            MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
            MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
        )?,
        max_output_bytes: parse_relationship_neighborhood_budget(
            p.max_output_bytes.as_deref(),
            "max_output_bytes",
            MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
            MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
        )?,
    };
    let result = searcher
        .relationship_neighborhood(snapshot_id, symbol_id, origin, direction, options)
        .map_err(relationship_neighborhood_api_error)?;
    Ok(Json(relationship_neighborhood_json(&result)))
}

async fn v1_relationship_neighborhood(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1RelationshipNeighborhood>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_relationship_neighborhood_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_relationship_neighborhood_in(s, p)).await
}

/// Unified non-GET rejection for the relationship neighborhood route: every
/// non-GET method (including HEAD) returns 405 + `Allow: GET` with an empty
/// body before query extraction, admission or database work.
async fn v1_relationship_neighborhood_any(
    State(st): State<Shared>,
    request: axum::extract::Request,
) -> Response {
    if request.method() != axum::http::Method::GET {
        return relationship_neighborhood_method_not_allowed();
    }
    v1_relationship_neighborhood.call(request, st).await
}

fn relationship_neighborhood_method_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// `HEAD /api/v1/file/find` is explicitly rejected with `405` and
/// `Allow: GET`, with zero query extraction, read work or side effects.
async fn v1_file_find_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

#[derive(Deserialize)]
struct V1FileFind {
    snapshot_id: Option<String>,
    path: Option<String>,
    needle: Option<String>,
    limit: Option<String>,
}

/// Strict query whitelist and single-decode validation for
/// `GET /api/v1/file/find`: only `snapshot_id`, `path`, `needle` and `limit`
/// are accepted; keys and values must decode once as valid UTF-8 with valid
/// percent escapes. Validation never writes decoded values back, so the
/// extractor's single form decoding remains authoritative and there is no
/// second decode. Unknown, duplicate and malformed parameters are typed 400.
fn validate_file_find_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut seen = HashSet::new();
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
        if !matches!(key.as_str(), "snapshot_id" | "path" | "needle" | "limit") {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/file/find; only snapshot_id, path, needle and limit are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/file/find"
            )));
        }
        if percent_decode_query_component(raw_value).is_none() {
            return Err(ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            )));
        }
    }
    Ok(())
}

/// Strict decimal `limit` for `/api/v1/file/find`: default 20, accepted range
/// 1..=200, never clamped. Empty, signed (`+1`), fractional, non-digit and
/// out-of-range values are typed 400.
fn parse_file_find_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_FILE_LITERAL_LIMIT);
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_FILE_LITERAL_LIMIT}"
        )));
    }
    let limit: usize = raw.parse().map_err(|_| {
        ApiError::bad_request(format!(
            "invalid limit {raw:?}: expected an integer between 1 and {MAX_FILE_LITERAL_LIMIT}"
        ))
    })?;
    if !(1..=MAX_FILE_LITERAL_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {MAX_FILE_LITERAL_LIMIT}; values are not clamped"
        )));
    }
    Ok(limit)
}

fn file_find_outcome_str(outcome: FileLiteralOutcome) -> &'static str {
    match outcome {
        FileLiteralOutcome::Complete => "complete",
        FileLiteralOutcome::Truncated => "truncated",
        FileLiteralOutcome::BudgetExhausted => "budget_exhausted",
    }
}

/// Split #154 typed library errors for HTTP: invalid inputs stay typed 400,
/// snapshot pin mismatch is typed 409 snapshot_mismatch, unknown/unavailable
/// file is typed 404 not_found, binary/non-UTF-8/missing pack content is a
/// distinct fixed typed 409 `file_content_unavailable` (never emitted with
/// source text, SQL or local paths), and storage failures are a sanitized 500
/// internal. None of the non-success errors is flattened to a 200 no-match.
fn file_literal_api_error(error: FileLiteralQueryError) -> ApiError {
    let message = error.to_string();
    match error {
        FileLiteralQueryError::InvalidLimit { .. }
        | FileLiteralQueryError::InvalidPath { .. }
        | FileLiteralQueryError::InvalidNeedle { .. } => ApiError::bad_request(message),
        FileLiteralQueryError::SnapshotMismatch { .. } => ApiError::conflict(message),
        FileLiteralQueryError::FileNotFound { .. } => ApiError::not_found(message),
        FileLiteralQueryError::BinaryContent { .. } => ApiError::file_content_unavailable(
            "file content is binary (NUL in the first 8 KiB); exact literal find coordinates cannot be produced",
        ),
        FileLiteralQueryError::UnsupportedEncoding { .. } => ApiError::file_content_unavailable(
            "file content is not valid UTF-8; exact literal find coordinates cannot be produced",
        ),
        FileLiteralQueryError::ContentMissing { .. } => ApiError::file_content_unavailable(
            "file content is unavailable in the loaded snapshot; exact literal find coordinates cannot be produced",
        ),
        FileLiteralQueryError::Storage { .. } => {
            ApiError::internal("file literal find query failed".to_string())
        }
    }
}

async fn v1_file_find(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1FileFind>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_file_find_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_file_find_in(s, p)).await
}

/// Read-only fixed-snapshot whole-file single-line literal search over the
/// pinned #154 library query. Thin adapter: no full-search/other-file/current-
/// generation fallback, no second full-file read, no coordinate recomputation/
/// re-sort/snippet, no client budget override, no total/cursor and no implicit
/// retries; the fixed 8 MiB logical source budget is the library budget.
fn v1_file_find_in(searcher: &Searcher, p: V1FileFind) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/find and must be non-empty".to_string(),
        ));
    }
    // Pin priority: wrong pin is typed 409 before limit/path/needle handling.
    check_snapshot(searcher, Some(snapshot_id))?;
    let limit = parse_file_find_limit(p.limit.as_deref())?;
    let Some(path) = p.path.as_deref() else {
        return Err(ApiError::bad_request(
            "path is required for /api/v1/file/find".to_string(),
        ));
    };
    let Some(needle) = p.needle.as_deref() else {
        return Err(ApiError::bad_request(
            "needle is required for /api/v1/file/find".to_string(),
        ));
    };
    let page = searcher
        .file_literal_find(snapshot_id, path, needle, Some(limit))
        .map_err(file_literal_api_error)?;
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "line": entry.line,
                "character": entry.character,
                "end_line": entry.end_line,
                "end_character": entry.end_character,
                "byte_start": entry.byte_start,
                "byte_end": entry.byte_end,
            })
        })
        .collect();
    let work = &page.work;
    Ok(Json(json!({
        "snapshot_id": page.snapshot_id,
        "path": page.path,
        "needle": page.needle,
        "limit": page.limit,
        "entries": entries,
        "outcome": file_find_outcome_str(page.outcome),
        "work": {
            "algorithm": work.algorithm,
            "scan_budget_bytes": work.scan_budget_bytes,
            "bytes_read": work.bytes_read,
            "bytes_scanned": work.bytes_scanned,
            "files_read": work.files_read,
            "files_scanned": work.files_scanned,
            "matches_seen": work.matches_seen,
            "entries_returned": work.entries_returned,
        },
    })))
}

#[derive(Deserialize)]
pub(crate) struct V1Refs {
    symbol_id: i64,
    pub(crate) snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    /// Opaque keyset continuation. Mutually exclusive with `offset`.
    cursor: Option<String>,
    /// Optional import context; omitted means merge all valid origins.
    origin: Option<String>,
    /// Explicit opt-in exact index-relative path filter (#143). Omitted keeps
    /// the original unfiltered refs protocol and cursor format unchanged.
    pub(crate) exact_path: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RefsCursorPayload {
    v: u32,
    snapshot_id: String,
    symbol_id: i64,
    origin: Option<String>,
    path: String,
    start_byte: u32,
    end_byte: u32,
    /// Present only for exact_path cursors (v=2); omitted for legacy v=1
    /// cursors so existing cursor bytes and protocol remain unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exact_path: Option<String>,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        out.push((nibble(bytes[i])? << 4) | nibble(bytes[i + 1])?);
    }
    Some(out)
}

fn encode_refs_cursor(payload: &RefsCursorPayload) -> String {
    let body = serde_json::to_vec(payload).expect("cursor payload serializes");
    format!("refs1:{}", hex_encode(&body))
}

fn decode_refs_cursor(raw: &str) -> Result<RefsCursorPayload, ApiError> {
    let body = raw
        .strip_prefix("refs1:")
        .and_then(hex_decode)
        .ok_or_else(|| ApiError::bad_request("invalid cursor".to_string()))?;
    let payload: RefsCursorPayload = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("invalid cursor payload".to_string()))?;
    if payload.v != 1 && payload.v != 2 {
        return Err(ApiError::bad_request(
            "unsupported cursor version".to_string(),
        ));
    }
    if payload.path.is_empty() || payload.path.len() > 4096 || payload.path.contains('\0') {
        return Err(ApiError::bad_request("invalid cursor path".to_string()));
    }
    if payload.start_byte > payload.end_byte {
        return Err(ApiError::bad_request("invalid cursor range".to_string()));
    }
    match payload.v {
        1 if payload.exact_path.is_some() => {
            return Err(ApiError::bad_request(
                "invalid cursor payload: legacy cursor must not carry exact_path".to_string(),
            ));
        }
        2 => {
            let Some(exact_path) = payload.exact_path.as_deref() else {
                return Err(ApiError::bad_request(
                    "invalid cursor payload: exact_path cursor is missing exact_path".to_string(),
                ));
            };
            if exact_path.is_empty() || exact_path.len() > 4096 || exact_path.contains('\0') {
                return Err(ApiError::bad_request(
                    "invalid cursor exact_path".to_string(),
                ));
            }
        }
        _ => {}
    }
    Ok(payload)
}

/// Build the bounded one-page refs JSON shared by `GET /api/v1/refs` and the
/// context `refs` item. `offset_for_next` is `Some(offset)` for offset/first
/// page requests and `None` when a keyset cursor was supplied. When a context
/// work budget is present, every actual source-file read used for UTF-16
/// coordinate conversion goes through the same per-item cache and shared
/// batch work/deadline budget as file/xref items.
struct RenderedRefsItems {
    references: Vec<Value>,
    response_bytes: usize,
    byte_budget_hit: bool,
    item_budget_hit: bool,
}

fn render_refs_items(
    searcher: &Searcher,
    limit: usize,
    locations: &[xref_index::store::XrefLocation],
    mut work_budget: Option<&mut ContextWorkBudget>,
) -> Result<RenderedRefsItems, SourceReadError> {
    if let Some(budget) = work_budget.as_deref() {
        budget.check_deadline()?;
    }
    let mut cache: HashMap<String, String> = HashMap::new();
    let mut references: Vec<Value> = Vec::new();
    let mut response_bytes = 0usize;
    let mut byte_budget_hit = false;
    let mut item_budget_hit = false;
    for r in locations.iter().take(limit) {
        let text = file_text_budgeted(searcher, &mut cache, &r.path, work_budget.as_deref_mut())?;
        let (sl, sc) = byte_to_utf16_position(text, r.start_byte as usize);
        let (el, ec) = byte_to_utf16_position(text, r.end_byte as usize);
        let mut value = json!({
            "path": r.path, "kind": r.kind, "status": r.status,
            "relation": r.relation,
            "target_symbol_id": r.target_symbol_id,
            "target_rank": r.target_rank,
            "origins": r.origins,
            "primary_conflict": r.primary_conflict,
            "primary_is_final": r.primary_is_final,
            "evidence": r.evidence.iter().map(|e| json!({
                "origin": e.origin,
                "target_symbol_id": e.target_symbol_id,
                "raw_target_symbol_id": e.raw_target_symbol_id,
                "rank": e.rank,
                "confidence": current_confidence(&e.confidence),
                "confidence_scope": confidence_scope(&e.confidence),
                "status": e.status,
                "relation": e.relation,
                "via_alias": e.via_alias,
            })).collect::<Vec<_>>(),
            "evidence_partial": r.evidence_partial,
            "partial_reason": r.partial_reason,
            "untargeted_origins": r.untargeted_origins,
            "candidates_truncated": r.candidates_truncated,
            "confidence": r.confidence.as_deref().map(current_confidence),
            "confidence_scope": r.confidence.as_deref().map(confidence_scope),
            "start_byte": r.start_byte, "end_byte": r.end_byte,
            "start_line": sl, "start_character": sc, "end_line": el, "end_character": ec,
        });
        // Bound every field against the item cap. Evidence has priority,
        // then evidence origins, then diagnostic untargeted origins. Dropped
        // arrays are explicitly marked; identity/path is never truncated.
        if json_size(&value) > MAX_REF_ITEM_BYTES {
            let evidence = take_json_array(&mut value, "evidence");
            let origins = take_json_array(&mut value, "origins");
            let untargeted = take_json_array(&mut value, "untargeted_origins");
            if fit_json_array(&mut value, "evidence", evidence, MAX_REF_ITEM_CONTENT_BYTES) {
                value["evidence_partial"] = json!(true);
                value["primary_is_final"] = json!(false);
                value["partial_reason"] =
                    json!("response item byte budget reached; evidence is a bounded prefix");
                item_budget_hit = true;
            }
            if fit_json_array(&mut value, "origins", origins, MAX_REF_ITEM_CONTENT_BYTES) {
                value["origins_truncated"] = json!(true);
                value["primary_is_final"] = json!(false);
                item_budget_hit = true;
            }
            if fit_json_array(
                &mut value,
                "untargeted_origins",
                untargeted,
                MAX_REF_ITEM_CONTENT_BYTES,
            ) {
                value["untargeted_origins_truncated"] = json!(true);
                item_budget_hit = true;
            }
        }
        let size = json_size(&value);
        if size > MAX_REF_ITEM_BYTES {
            return Err(SourceReadError::TooLarge(format!(
                "reference occurrence at {}:{}-{} cannot be represented within {} bytes; narrow the request or split the source",
                r.path, r.start_byte, r.end_byte, MAX_REF_ITEM_BYTES
            )));
        }
        if response_bytes.saturating_add(size) > MAX_REFS_RESPONSE_BYTES {
            if references.is_empty() {
                return Err(SourceReadError::TooLarge(format!(
                    "one reference occurrence exceeds the {} byte page budget",
                    MAX_REFS_RESPONSE_BYTES
                )));
            }
            byte_budget_hit = true;
            break;
        }
        response_bytes = response_bytes.saturating_add(size);
        references.push(value);
    }
    Ok(RenderedRefsItems {
        references,
        response_bytes,
        byte_budget_hit,
        item_budget_hit,
    })
}

fn build_refs_page_json(
    searcher: &Searcher,
    symbol_id: i64,
    origin: Option<&str>,
    limit: usize,
    page: &xref_index::store::RefsPage,
    offset_for_next: Option<usize>,
    work_budget: Option<&mut ContextWorkBudget>,
) -> Result<Value, SourceReadError> {
    let rendered = render_refs_items(searcher, limit, &page.locations, work_budget)?;
    let pagination_complete = page.locations.len() <= limit && !page.budget_reached;
    let complete = pagination_complete && !rendered.byte_budget_hit;
    let next_cursor = if !complete && !rendered.references.is_empty() {
        let last = &page.locations[rendered.references.len() - 1];
        json!(encode_refs_cursor(&RefsCursorPayload {
            v: 1,
            snapshot_id: searcher.snapshot_id().to_string(),
            symbol_id,
            origin: origin.map(str::to_string),
            path: last.path.clone(),
            start_byte: last.start_byte,
            end_byte: last.end_byte,
            exact_path: None,
        }))
    } else {
        Value::Null
    };
    let evidence_budget_reached = page.budget_reached
        || rendered.byte_budget_hit
        || rendered.item_budget_hit
        || rendered
            .references
            .iter()
            .any(|r| r["evidence_partial"] == true);
    Ok(json!({
        "snapshot_id": searcher.snapshot_id(),
        "requested_symbol_id": symbol_id,
        "references": rendered.references,
        "next_cursor": next_cursor,
        "next_offset": match offset_for_next {
            Some(offset) => next_page(offset, rendered.references.len(), !complete),
            None => Value::Null,
        },
        "complete": complete,
        "evidence_budget_reached": evidence_budget_reached,
        "evidence_complete": !rendered.references.iter().any(|r| {
            r["evidence_partial"] == true
                || r["origins_truncated"] == true
                || r["untargeted_origins_truncated"] == true
        }),
        "response_bytes": rendered.response_bytes,
        "partial_reason": if rendered.byte_budget_hit {
            json!("response byte budget reached; continue with next_cursor")
        } else if let Some(reason) = &page.budget_reason {
            json!(reason)
        } else if rendered.item_budget_hit {
            json!("response item byte budget reached; some evidence or origin arrays are truncated")
        } else {
            Value::Null
        },
        "work": {
            "ref_rows": page.ref_rows_scanned,
            "target_rows": page.target_rows_scanned,
            "evidence_rows": page.evidence_tuples_scanned,
        },
    }))
}

fn build_refs_exact_path_page_json(
    searcher: &Searcher,
    symbol_id: i64,
    origin: Option<&str>,
    exact_path: &str,
    limit: usize,
    page: &RefPathPage,
    work_budget: Option<&mut ContextWorkBudget>,
) -> Result<Value, SourceReadError> {
    let rendered = render_refs_items(searcher, limit, &page.locations, work_budget)?;
    // `terminal` describes occurrence enumeration + response byte fitting;
    // per-occurrence/evidence partial is reported separately below.
    let terminal = page.terminal && !rendered.byte_budget_hit;
    let next_cursor = if !terminal && !rendered.references.is_empty() {
        let last = &page.locations[rendered.references.len() - 1];
        json!(encode_refs_cursor(&RefsCursorPayload {
            v: 2,
            snapshot_id: searcher.snapshot_id().to_string(),
            symbol_id,
            origin: origin.map(str::to_string),
            path: last.path.clone(),
            start_byte: last.start_byte,
            end_byte: last.end_byte,
            exact_path: Some(exact_path.to_string()),
        }))
    } else {
        Value::Null
    };
    let evidence_budget_reached = page.partial
        || rendered.byte_budget_hit
        || rendered.item_budget_hit
        || rendered
            .references
            .iter()
            .any(|r| r["evidence_partial"] == true);
    Ok(json!({
        "snapshot_id": searcher.snapshot_id(),
        "requested_symbol_id": symbol_id,
        "exact_path": exact_path,
        "origin": origin,
        "limit": limit,
        "references": rendered.references,
        "next_cursor": next_cursor,
        "terminal": terminal,
        "complete": terminal,
        "evidence_budget_reached": evidence_budget_reached,
        "evidence_complete": !rendered.references.iter().any(|r| {
            r["evidence_partial"] == true
                || r["origins_truncated"] == true
                || r["untargeted_origins_truncated"] == true
        }),
        "response_bytes": rendered.response_bytes,
        "partial_reason": if rendered.byte_budget_hit {
            json!("response byte budget reached; continue with next_cursor")
        } else if let Some(reason) = &page.budget_reason {
            json!(reason)
        } else if rendered.item_budget_hit {
            json!("response item byte budget reached; some evidence or origin arrays are truncated")
        } else {
            Value::Null
        },
        "work": {
            "posting_rows": page.posting_rows_fetched,
            "ref_rows": page.ref_rows_scanned,
            "target_rows": page.target_rows_scanned,
            "evidence_rows": page.evidence_tuples_scanned,
            "sqlite_vm_steps": page.sqlite_vm_steps,
        },
    }))
}

/// Context `refs` item: first page only (no offset/cursor), same refs limit
/// clamping and page limits as `/api/v1/refs`, but source-file reads for UTF-16
/// coordinates are charged to the shared context work/deadline budget.
fn context_refs_item_json(
    searcher: &Searcher,
    symbol_id: i64,
    limit: Option<usize>,
    origin: Option<&str>,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    let limit = limit.unwrap_or(100).clamp(1, 1000);
    let exists = searcher.store().symbol_exists(symbol_id)?;
    if !exists {
        return Err(SourceReadError::Point(PointXrefError::NotFound(format!(
            "symbol {symbol_id} does not exist in this snapshot"
        ))));
    }
    let page =
        searcher
            .store()
            .refs_for_symbol_page_with_origin(symbol_id, limit + 1, 0, origin)?;
    build_refs_page_json(
        searcher,
        symbol_id,
        origin,
        limit,
        &page,
        Some(0),
        Some(budget),
    )
}

/// Shared request shape for the literal exact_path refs query used by both
/// `GET /api/v1/refs?exact_path=...` (#143) and the context `refs` item
/// (#150). Validation, cursor binding, store querying and response rendering
/// all stay in the one shared query path below.
struct RefsExactPathQuery<'a> {
    snapshot_id: &'a str,
    symbol_id: i64,
    limit: Option<usize>,
    offset_present: bool,
    cursor: Option<&'a str>,
    origin: Option<&'a str>,
    exact_path: &'a str,
}

fn refs_exact_path_page_in(
    searcher: &Searcher,
    query: RefsExactPathQuery<'_>,
    work_budget: Option<&mut ContextWorkBudget>,
) -> Result<Value, SourceReadError> {
    let RefsExactPathQuery {
        snapshot_id,
        symbol_id,
        limit,
        offset_present,
        cursor,
        origin,
        exact_path,
    } = query;
    if exact_path.is_empty() {
        return Err(SourceReadError::Api(ApiError::bad_request(
            "exact_path is required to be non-empty".to_string(),
        )));
    }
    if snapshot_id.trim().is_empty() {
        return Err(SourceReadError::Api(ApiError::bad_request(
            "snapshot_id is required for exact_path refs and must be non-empty".to_string(),
        )));
    }
    // Exact pin comparison is literal (same as legacy check_snapshot and the
    // #141 library); never trim leading/trailing whitespace to accept a pin.
    check_snapshot(searcher, Some(snapshot_id)).map_err(SourceReadError::Api)?;
    if offset_present {
        return Err(SourceReadError::Api(ApiError::bad_request(
            "offset is not supported with exact_path; use limit and the exact_path cursor"
                .to_string(),
        )));
    }
    let limit = match limit {
        None => 100,
        Some(limit) if (1..=1000).contains(&limit) => limit,
        Some(limit) => {
            return Err(SourceReadError::Api(ApiError::bad_request(format!(
                "limit {limit} must be between 1 and 1000; values are not clamped for exact_path"
            ))));
        }
    };
    let cursor_payload = cursor
        .map(decode_refs_cursor)
        .transpose()
        .map_err(SourceReadError::Api)?;
    if let Some(cursor) = &cursor_payload {
        if cursor.v != 2 || cursor.exact_path.is_none() {
            return Err(SourceReadError::Api(ApiError::bad_request(
                "cursor is not an exact_path cursor and cannot be used with exact_path".to_string(),
            )));
        }
        if cursor.exact_path.as_deref() != Some(exact_path) {
            return Err(SourceReadError::Api(ApiError::bad_request(
                "cursor exact_path does not match the requested exact_path".to_string(),
            )));
        }
        if cursor.snapshot_id != searcher.snapshot_id() {
            return Err(SourceReadError::Api(ApiError::conflict(format!(
                "cursor represents snapshot {} but loaded snapshot is {}",
                cursor.snapshot_id,
                searcher.snapshot_id()
            ))));
        }
        if cursor.symbol_id != symbol_id || cursor.origin != origin.map(str::to_string) {
            return Err(SourceReadError::Api(ApiError::bad_request(
                "cursor does not belong to this symbol/origin query".to_string(),
            )));
        }
        if cursor.path != exact_path {
            return Err(SourceReadError::Api(ApiError::bad_request(
                "cursor path does not match the requested exact_path".to_string(),
            )));
        }
    }
    if !searcher
        .store()
        .symbol_exists(symbol_id)
        .map_err(|error| SourceReadError::Api(ApiError::from(error)))?
    {
        return Err(SourceReadError::Api(ApiError::not_found(format!(
            "symbol {symbol_id} does not exist in this snapshot"
        ))));
    }
    let page = if let Some(cursor) = &cursor_payload {
        let library_cursor = RefPathCursor {
            snapshot_id: cursor.snapshot_id.clone(),
            symbol_id: cursor.symbol_id,
            origin: cursor.origin.clone(),
            path: cursor.path.clone(),
            start_byte: cursor.start_byte,
            end_byte: cursor.end_byte,
        };
        searcher.store().refs_for_symbol_page_after_with_exact_path(
            searcher.snapshot_id(),
            symbol_id,
            limit,
            origin,
            exact_path,
            &library_cursor,
        )
    } else {
        searcher.store().refs_for_symbol_page_with_exact_path(
            searcher.snapshot_id(),
            symbol_id,
            limit,
            0,
            origin,
            exact_path,
        )
    }
    .map_err(|error| SourceReadError::Api(refs_exact_path_api_error(error)))?;
    build_refs_exact_path_page_json(
        searcher,
        symbol_id,
        origin,
        exact_path,
        limit,
        &page,
        work_budget,
    )
}

struct ContextRefsExactPathItem<'a> {
    snapshot_id: &'a str,
    symbol_id: i64,
    limit_field: &'a ContextJsonField,
    origin: Option<&'a str>,
    exact_path_field: &'a ContextJsonField,
    offset_field: &'a ContextJsonField,
    cursor_field: &'a ContextJsonField,
}

/// Context `refs` item when the optional `exact_path` field is present. The
/// field's raw presence was captured before serde so explicit null/non-string
/// values are typed item errors rather than legacy fallback or request-level
/// parse failures. Validation, cursor parsing/ownership and response rendering
/// reuse the shared #143 exact-path query path with the same batch
/// work/deadline budget hook. An absent cursor keeps the first-page shape;
/// a present cursor must be a string and is passed verbatim (no trim/re-pin)
/// to the shared v2 decoder.
fn context_refs_exact_path_item_json(
    searcher: &Searcher,
    item: ContextRefsExactPathItem<'_>,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    let exact_path = match item.exact_path_field {
        ContextJsonField::Present(Value::String(path)) => path.as_str(),
        ContextJsonField::Present(_) | ContextJsonField::Absent => {
            return Err(SourceReadError::Api(ApiError::bad_request(
                "exact_path must be a string when provided; null or non-string values are not accepted"
                    .to_string(),
            )));
        }
    };
    if exact_path.is_empty() {
        return Err(SourceReadError::Api(ApiError::bad_request(
            "exact_path is required to be non-empty".to_string(),
        )));
    }
    if item.offset_field.is_present() {
        return Err(SourceReadError::Api(ApiError::bad_request(
            "offset is not supported with exact_path; use limit and the exact_path cursor"
                .to_string(),
        )));
    }
    let limit = exact_context_refs_limit(item.limit_field)
        .map_err(|message| SourceReadError::Api(ApiError::bad_request(message)))?;
    let cursor = match item.cursor_field {
        ContextJsonField::Absent => None,
        ContextJsonField::Present(Value::String(cursor)) => Some(cursor.as_str()),
        ContextJsonField::Present(_) => {
            return Err(SourceReadError::Api(ApiError::bad_request(
                "cursor must be a string when provided; null or non-string values are not accepted"
                    .to_string(),
            )));
        }
    };
    refs_exact_path_page_in(
        searcher,
        RefsExactPathQuery {
            snapshot_id: item.snapshot_id,
            symbol_id: item.symbol_id,
            limit,
            offset_present: false,
            cursor,
            origin: item.origin,
            exact_path,
        },
        Some(budget),
    )
}

/// Context `search` item (#263): bounded first page of full-text search for
/// the batch's already-validated pinned snapshot. Reuses the exact shared
/// `parse_query` / `search_with_checkpoint_and_budget` /
/// `full_search_json_with_deadline_cancel_and_budget` semantics and coordinate
/// render; both candidate verification reads and hit coordinate-render reads
/// go through the same shared batch work/deadline hook. No automatic paging;
/// continuation remains GET /api/v1/search with explicit pin/offset.
///
/// #311 explicit mount scoped branch: when `mount` is present (already
/// structurally validated as a JSON string by request parsing), the exact
/// same shared core is invoked with the #272 evaluator scope selector and the
/// #309 scope-evidence projection. This reuses `search_in_mount_with_checkpoint_
/// and_budget_and_scope` (candidate ownership filtering before ordering/read/
/// match/limit, no post-filter/global search/second evaluator), returns the
/// closed nine-field response with the evaluator-resolved canonical mount
/// literal (never the request echo), and maps #273/#309 mount selector/catalog/
/// selection errors through the existing item-local typed error path preserving
/// siblings. Absent `mount` still uses `mount=None, scope_evidence=false`
/// keeping the strict eight-field response byte-for-byte compatible.
fn context_search_item_json(
    searcher: &Searcher,
    q: &str,
    limit: Option<usize>,
    mount: Option<&str>,
    deadline: Instant,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    let limit = limit.unwrap_or(100);
    match full_search_json_with_deadline_cancel_and_budget_scoped(
        searcher,
        q,
        limit,
        0,
        Some(deadline),
        None,
        Some(budget),
        mount,
        mount.is_some(),
    ) {
        Ok(data) => Ok(data),
        Err(error) => {
            let error = match error.downcast::<SearchReadBudgetError>() {
                Ok(error) => {
                    return Err(match error {
                        SearchReadBudgetError::WorkLimit { used } => {
                            SourceReadError::WorkLimit(used)
                        }
                        SearchReadBudgetError::DeadlineExceeded => {
                            SourceReadError::DeadlineExceeded
                        }
                    });
                }
                Err(error) => error,
            };
            let error = match error.downcast::<SearchDeadlineExceeded>() {
                Ok(_) => return Err(SourceReadError::DeadlineExceeded),
                Err(error) => error,
            };
            let error = match error.downcast::<QueryError>() {
                Ok(error) => {
                    return Err(SourceReadError::Api(ApiError::bad_request(error.0)));
                }
                Err(error) => error,
            };
            match error.downcast::<ApiError>() {
                Ok(error) => Err(SourceReadError::Api(error)),
                Err(error) => Err(SourceReadError::Point(PointXrefError::from(error))),
            }
        }
    }
}

/// Context `symbol_location` item (#270): fixed-snapshot identity location
/// evidence reusing the shared #105/#104 query and JSON renderer
/// (`query_symbol_location_json`). The shared batch exact pin was already
/// checked before item work. It reads no source file from the worktree, but
/// #104 validates candidate display coordinates by scanning each candidate
/// file's pinned content into a per-lookup line-start index: those actual
/// scans are admitted before reading and charged to the shared batch source
/// work budget (unknown ids, cheaply rejected candidates, known identities
/// with no candidate rows and same-item cache reuse do not charge; charging
/// follows actual scans rather than the final status, so an invalid candidate
/// that scans and then fails validation to yield successful
/// `no_readable_location` still charges actual bytes), with deadline checks
/// on entry, between candidates and exit. Legal i64 <= 0 is an item-local typed bad_request;
/// unknown positive identity and the 4096-row limit keep their distinct typed
/// item-local errors; known no_readable_location stays a successful
/// independent status with no location field. A shared work/deadline budget
/// failure becomes the batch typed `WorkLimit`/`DeadlineExceeded` partial, not
/// a fake no_readable_location/internal/cap error.
fn context_symbol_location_item_json(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    if symbol_id <= 0 {
        return Err(SourceReadError::Api(ApiError::bad_request(format!(
            "invalid symbol_id {symbol_id}: expected a positive decimal integer"
        ))));
    }
    let result = searcher.symbol_location_by_id_with_budget(
        snapshot_id,
        symbol_id,
        Some(budget as &mut dyn SearchReadBudget),
    );
    budget.check_deadline()?;
    let resolution = match result {
        Ok(resolution) => resolution,
        Err(SymbolLocationQueryError::Budget(SearchReadBudgetError::WorkLimit { used })) => {
            return Err(SourceReadError::WorkLimit(used));
        }
        Err(SymbolLocationQueryError::Budget(SearchReadBudgetError::DeadlineExceeded)) => {
            return Err(SourceReadError::DeadlineExceeded);
        }
        Err(error) => return Err(SourceReadError::Api(symbol_location_api_error(error))),
    };
    Ok(symbol_location_resolution_json(resolution))
}

/// Context `symbol_details` item (#307): fixed-snapshot selected-symbol
/// details reusing the exact #284/#286 evaluator and 24-field JSON
/// projection. The item's own `max_source_read_bytes` is checked by #284
/// before any actual new line-index scan; the shared batch 8 MiB
/// `ContextWorkBudget` is passed as the external `SearchReadBudget` hook so
/// admission happens before scanning and actual bytes are charged after
/// scanning. Unknown ids, metadata-only/no-stored paths and cheap pre-scan
/// rejects charge zero; invalid candidates that really built a line index still
/// charge actual bytes. An external batch `WorkLimit`/deadline maps to typed
/// batch errors, while #284's internal source cap yields a successful item with
/// `partial.reason="source_read_budget"` and preserves siblings.
#[allow(clippy::too_many_arguments)]
fn context_symbol_details_item_json(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
    location_limit: Option<usize>,
    max_output_bytes: Option<usize>,
    max_source_read_bytes: Option<usize>,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    if symbol_id <= 0 {
        return Err(SourceReadError::Api(ApiError::bad_request(format!(
            "invalid symbol_id {symbol_id}: expected a positive decimal integer"
        ))));
    }
    let options = SymbolDetailsOptions {
        location_limit: location_limit.unwrap_or(DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT),
        max_output_bytes: max_output_bytes.unwrap_or(DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES),
        max_source_read_bytes: max_source_read_bytes
            .map(|value| value as u64)
            .unwrap_or(DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES),
    };
    let result = searcher.symbol_details_with_budget(
        snapshot_id,
        symbol_id,
        options,
        Some(budget as &mut dyn SearchReadBudget),
    );
    budget.check_deadline()?;
    let details = match result {
        Ok(details) => details,
        Err(SymbolDetailsQueryError::Budget(SearchReadBudgetError::WorkLimit { used })) => {
            return Err(SourceReadError::WorkLimit(used));
        }
        Err(SymbolDetailsQueryError::Budget(SearchReadBudgetError::DeadlineExceeded)) => {
            return Err(SourceReadError::DeadlineExceeded);
        }
        Err(error) => return Err(SourceReadError::Api(symbol_details_api_error(error))),
    };
    Ok(symbol_details_json(&details))
}

/// Context `relationships` item (#128): bounded one-hop stored relationship
/// evidence for the batch's already-validated pinned snapshot. It reuses the
/// exact `Searcher::relationships_one_hop` evaluator and `/api/v1/relationships`
/// response shape, charges no source-file work, and maps typed relationship
/// errors (invalid direction/limit, unknown symbol, missing composite origin
/// index) to isolated per-item errors without falling back to CURRENT or an
/// empty success.
fn context_relationships_item_json(
    searcher: &Searcher,
    symbol_id: i64,
    direction: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    let direction = parse_relationship_direction(direction).map_err(SourceReadError::Api)?;
    let page = searcher
        .relationships_one_hop(searcher.snapshot_id(), symbol_id, direction, origin, limit)
        .map_err(|error| SourceReadError::Api(relationship_query_api_error(error)))?;
    budget.check_deadline()?;
    Ok(relationship_page_json(&page))
}

/// Context `relationship_neighborhood` item (#304): bounded fixed-snapshot
/// single-origin raw SCIP relationship neighborhood for the batch's
/// already-validated pinned snapshot. Reuses the exact #282
/// `Searcher::relationship_neighborhood` evaluator (no second BFS or graph
/// traversal) and the #293 `relationship_neighborhood_json` 13-field
/// projection, so success data is field-equal to the same-pin
/// `GET /api/v1/symbols/relationship-neighborhood` response. Reads no source
/// file content (zero batch source-work bytes; only the batch deadline is
/// checked on entry/exit), maps every #293 typed error to an isolated item
/// error without origin/CURRENT fallback, and leaves response-budget accounting
/// to the shared batch loop.
#[allow(clippy::too_many_arguments)]
fn context_relationship_neighborhood_item_json(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
    origin: &str,
    direction: &str,
    depth: Option<usize>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
    max_output_bytes: Option<usize>,
    budget: &mut ContextWorkBudget,
) -> Result<Value, SourceReadError> {
    budget.check_deadline()?;
    if symbol_id <= 0 {
        return Err(SourceReadError::Api(ApiError::bad_request(format!(
            "invalid symbol_id {symbol_id}: expected a positive decimal integer"
        ))));
    }
    if origin.is_empty() {
        return Err(SourceReadError::Api(ApiError::bad_request(format!(
            "origin is required for {RELATIONSHIP_NEIGHBORHOOD_ENDPOINT} and must be non-empty"
        ))));
    }
    if origin.contains('\0') {
        return Err(SourceReadError::Api(ApiError::bad_request(
            "invalid origin: origin must not contain NUL".to_string(),
        )));
    }
    let direction =
        parse_relationship_neighborhood_direction(Some(direction)).map_err(SourceReadError::Api)?;
    let parse_option = |value: Option<usize>, name: &str, default: usize, max: usize| match value {
        None => Ok(default),
        Some(value) => {
            let raw = value.to_string();
            parse_relationship_neighborhood_budget(Some(&raw), name, default, max)
                .map_err(SourceReadError::Api)
        }
    };
    let options = RelationshipNeighborhoodOptions {
        depth: parse_option(
            depth,
            "depth",
            DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
            MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
        )?,
        max_nodes: parse_option(
            max_nodes,
            "max_nodes",
            MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
            MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
        )?,
        max_edges: parse_option(
            max_edges,
            "max_edges",
            MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
            MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
        )?,
        max_output_bytes: parse_option(
            max_output_bytes,
            "max_output_bytes",
            MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
            MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
        )?,
    };
    // The batch top-level exact pin was already checked before any item work;
    // the library still enforces its own pin check (snapshot_mismatch maps to
    // an item-local typed 409 rather than a CURRENT fallback).
    let result = searcher
        .relationship_neighborhood(snapshot_id, symbol_id, origin, direction, options)
        .map_err(|error| SourceReadError::Api(relationship_neighborhood_api_error(error)))?;
    budget.check_deadline()?;
    Ok(relationship_neighborhood_json(&result))
}

pub(crate) async fn v1_refs_head_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// Strict validation for explicit `exact_path` refs requests. Legacy requests
/// without `exact_path` keep the original permissive extractor behavior.
/// Exact-path requests accept only known parameters once, with strict UTF-8
/// percent decoding and no second decode; `exact_path` is required to be
/// non-empty and `offset` is rejected in favor of keyset cursors.
pub(crate) fn validate_refs_exact_path_query_parameters(raw: Option<&str>) -> Result<(), ApiError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut has_exact_path = false;
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, _) = pair.split_once('=').unwrap_or((pair, ""));
        if let Some(key) = percent_decode_query_component(raw_key) {
            if key == "exact_path" {
                has_exact_path = true;
                break;
            }
        }
    }
    if !has_exact_path {
        return Ok(());
    }
    let mut seen = HashSet::new();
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
        let value = percent_decode_query_component(raw_value).ok_or_else(|| {
            ApiError::bad_request(format!(
                "invalid value for query parameter {key:?}: malformed percent-encoding or invalid UTF-8"
            ))
        })?;
        if !matches!(
            key.as_str(),
            "symbol_id" | "snapshot_id" | "limit" | "offset" | "cursor" | "origin" | "exact_path"
        ) {
            return Err(ApiError::bad_request(format!(
                "query parameter {key:?} is not accepted by /api/v1/refs with exact_path; only symbol_id, snapshot_id, limit, cursor, origin and exact_path are supported"
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate query parameter {key:?} is not accepted by /api/v1/refs with exact_path"
            )));
        }
        if key == "offset" {
            return Err(ApiError::bad_request(
                "offset is not supported with exact_path; use limit and the exact_path cursor"
                    .to_string(),
            ));
        }
        if key == "exact_path" && value.is_empty() {
            return Err(ApiError::bad_request(
                "exact_path is required to be non-empty".to_string(),
            ));
        }
    }
    Ok(())
}

async fn v1_refs(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Refs>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    validate_refs_exact_path_query_parameters(raw.as_deref())?;
    run(&st, move |s| v1_refs_in(s, p)).await
}

pub(crate) fn v1_refs_in(searcher: &Searcher, p: V1Refs) -> Result<Json<Value>, ApiError> {
    if let Some(exact_path) = p.exact_path.clone() {
        return v1_refs_exact_path_in(searcher, p, &exact_path);
    }
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let limit = p.limit.unwrap_or(100).clamp(1, 1000);
    if p.cursor.is_some() && p.offset.is_some() {
        return Err(ApiError::bad_request(
            "cursor and offset are mutually exclusive".to_string(),
        ));
    }
    let cursor = p.cursor.as_deref().map(decode_refs_cursor).transpose()?;
    let offset = if cursor.is_some() {
        0
    } else {
        paged_offset(p.offset)?
    };
    if let Some(c) = &cursor {
        if c.v != 1 || c.exact_path.is_some() {
            return Err(ApiError::bad_request(
                "cursor is an exact_path cursor and cannot be used without exact_path".to_string(),
            ));
        }
        if c.snapshot_id != searcher.snapshot_id() {
            return Err(ApiError::conflict(format!(
                "cursor represents snapshot {} but loaded snapshot is {}",
                c.snapshot_id,
                searcher.snapshot_id()
            )));
        }
        if c.symbol_id != p.symbol_id || c.origin != p.origin {
            return Err(ApiError::bad_request(
                "cursor does not belong to this symbol/origin query".to_string(),
            ));
        }
    }
    if !searcher.store().symbol_exists(p.symbol_id)? {
        return Err(ApiError::not_found(format!(
            "symbol {} does not exist in this snapshot",
            p.symbol_id
        )));
    }
    // Bounded in SQL: read limit+1 rows to know whether more remain.
    let page = if let Some(c) = &cursor {
        searcher.store().refs_for_symbol_page_after(
            p.symbol_id,
            limit + 1,
            p.origin.as_deref(),
            &xref_index::store::RefOccurrenceCursor {
                path: c.path.clone(),
                start_byte: c.start_byte,
                end_byte: c.end_byte,
            },
        )?
    } else {
        searcher.store().refs_for_symbol_page_with_origin(
            p.symbol_id,
            limit + 1,
            offset,
            p.origin.as_deref(),
        )?
    };
    let response = build_refs_page_json(
        searcher,
        p.symbol_id,
        p.origin.as_deref(),
        limit,
        &page,
        if cursor.is_some() { None } else { Some(offset) },
        None,
    )
    .map_err(source_read_api_error)?;
    Ok(Json(response))
}

fn refs_exact_path_api_error(error: RefPathQueryError) -> ApiError {
    match error {
        RefPathQueryError::SnapshotMismatch { requested, loaded } => ApiError::conflict(format!(
            "snapshot {requested} is not the loaded snapshot {loaded}"
        )),
        RefPathQueryError::SnapshotUnavailable => ApiError::refs_exact_path_unavailable(
            "snapshot generation identity is unavailable for exact_path refs".to_string(),
        ),
        RefPathQueryError::InvalidPath { reason } => {
            ApiError::bad_request(format!("invalid exact_path: {reason}"))
        }
        RefPathQueryError::InvalidLimit { limit, max } => ApiError::bad_request(format!(
            "limit {limit} must be between 1 and {max}; values are not clamped for exact_path"
        )),
        RefPathQueryError::InvalidOffset { offset, max } => ApiError::bad_request(format!(
            "offset {offset} must be at most {max}"
        )),
        RefPathQueryError::CursorWithOffset { offset } => ApiError::bad_request(format!(
            "offset {offset} is not supported with exact_path cursor"
        )),
        RefPathQueryError::CursorConditionMismatch { condition, .. } => {
            ApiError::bad_request(format!(
                "cursor {condition} does not match the exact_path refs query"
            ))
        }
        RefPathQueryError::PostingsUnavailable {
            snapshot_id,
            required,
        } => ApiError::refs_exact_path_unavailable(format!(
            "snapshot {snapshot_id:?} lacks required materialized reference posting {required} for exact_path; rebuild a fresh fixed snapshot in a new output directory (no implicit rebuild, fallback scan or write is performed)"
        )),
        RefPathQueryError::MutableStoreUnavailable => ApiError::refs_exact_path_unavailable(
            "exact_path refs require an immutable read-only fixed snapshot".to_string(),
        ),
        RefPathQueryError::Storage { .. } => {
            ApiError::internal("reference exact_path query failed".to_string())
        }
    }
}

fn v1_refs_exact_path_in(
    searcher: &Searcher,
    p: V1Refs,
    exact_path: &str,
) -> Result<Json<Value>, ApiError> {
    let response = refs_exact_path_page_in(
        searcher,
        RefsExactPathQuery {
            snapshot_id: p.snapshot_id.as_deref().unwrap_or(""),
            symbol_id: p.symbol_id,
            limit: p.limit,
            offset_present: p.offset.is_some(),
            cursor: p.cursor.as_deref(),
            origin: p.origin.as_deref(),
            exact_path,
        },
        None,
    )
    .map_err(source_read_api_error)?;
    Ok(Json(response))
}

#[derive(Deserialize)]
struct V1Relationships {
    snapshot_id: Option<String>,
    symbol_id: i64,
    direction: String,
    origin: Option<String>,
    limit: Option<usize>,
}

async fn v1_relationships(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Relationships>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_relationships_in(s, p)).await
}

fn relationship_edge_json(edge: &RelationshipEdge) -> Value {
    json!({
        "relationship_id": edge.relationship_id,
        "origin": edge.origin,
        "source_symbol": edge.source_symbol,
        "target_symbol": edge.target_symbol,
        "source_symbol_id": edge.source_symbol_id,
        "target_symbol_id": edge.target_symbol_id,
        "source_file_id": edge.source_file_id,
        "source_file": edge.source_file,
        "is_reference": edge.is_reference,
        "is_implementation": edge.is_implementation,
        "is_type_definition": edge.is_type_definition,
        "is_definition": edge.is_definition,
    })
}

fn parse_relationship_direction(raw: &str) -> Result<RelationshipDirection, ApiError> {
    match raw {
        "incoming" => Ok(RelationshipDirection::Incoming),
        "outgoing" => Ok(RelationshipDirection::Outgoing),
        _ => Err(ApiError::bad_request(
            // Never echo unbounded request input into an item error: a huge
            // invalid value would otherwise serialize near/over the batch
            // response byte budget and turn a valid batch into HTTP 500.
            "direction must be incoming or outgoing".to_string(),
        )),
    }
}

fn relationship_page_json(page: &RelationshipPage) -> Value {
    json!({
        "snapshot_id": page.snapshot_id,
        "symbol_id": page.symbol_id,
        "direction": page.direction.as_str(),
        "origin": page.origin,
        "limit": page.limit,
        "edges": page.edges.iter().map(relationship_edge_json).collect::<Vec<_>>(),
        "truncated": page.truncated,
    })
}

fn relationship_query_api_error(error: RelationshipQueryError) -> ApiError {
    match error {
        RelationshipQueryError::SnapshotMismatch { requested, loaded } => ApiError::conflict(
            format!("snapshot {requested} is not the loaded snapshot {loaded}"),
        ),
        RelationshipQueryError::InvalidLimit { limit, max } => ApiError::bad_request(format!(
            "relationship limit {limit} must be between 1 and {max}"
        )),
        RelationshipQueryError::UnknownSymbol { symbol_id, .. } => ApiError::not_found(format!(
            "symbol {symbol_id} does not exist in this snapshot"
        )),
        RelationshipQueryError::MissingOriginIndex { index } => {
            ApiError::relationship_origin_index_missing(index)
        }
        RelationshipQueryError::Store(error) => ApiError::from(error),
    }
}

/// `GET /api/v1/relationships` — explicit-snapshot bridge to the bounded
/// library one-hop relationship read. It returns only stored raw relationship
/// evidence and never infers edges, spans, or locations.
fn v1_relationships_in(searcher: &Searcher, p: V1Relationships) -> Result<Json<Value>, ApiError> {
    let snapshot_id = p.snapshot_id.as_deref().map(str::trim).unwrap_or("");
    if snapshot_id.is_empty() {
        return Err(ApiError::bad_request(
            "snapshot_id is required for /api/v1/relationships and must be non-empty".to_string(),
        ));
    }
    check_snapshot(searcher, Some(snapshot_id))?;
    let direction = parse_relationship_direction(&p.direction)?;
    let page = searcher
        .relationships_one_hop(
            snapshot_id,
            p.symbol_id,
            direction,
            p.origin.as_deref(),
            p.limit,
        )
        .map_err(relationship_query_api_error)?;
    Ok(Json(relationship_page_json(&page)))
}

#[derive(Deserialize)]
struct V1Stats {
    snapshot_id: Option<String>,
}

#[derive(Deserialize)]
struct V1Workspace {
    snapshot_id: Option<String>,
}

fn literal_search_capabilities_detail() -> Value {
    json!({
        "enabled": true,
        "endpoint": LITERAL_SEARCH_ENDPOINT,
        "http_only_opt_in": true,
        "retained_router_supported": false,
        "limit_default": DEFAULT_LITERAL_SEARCH_LIMIT,
        "limit_max": MAX_LITERAL_SEARCH_LIMIT,
        "literal_max_bytes": MAX_LITERAL_SEARCH_QUERY_BYTES,
        "cursor_max_bytes": MAX_LITERAL_SEARCH_CURSOR_BYTES,
        "cursor_version": LITERAL_SEARCH_CURSOR_VERSION,
        "response_bytes_max": LITERAL_SEARCH_RESPONSE_BYTES_MAX,
        "budgets_caller_adjustable": false,
        "budget": {
            "max_candidate_metadata_files": DEFAULT_LITERAL_SEARCH_BUDGET.max_candidate_metadata_files,
            "max_candidate_metadata_bytes": DEFAULT_LITERAL_SEARCH_BUDGET.max_candidate_metadata_bytes,
            "max_content_read_bytes": DEFAULT_LITERAL_SEARCH_BUDGET.max_content_read_bytes,
            "max_regex_evaluated_bytes": DEFAULT_LITERAL_SEARCH_BUDGET.max_regex_evaluated_bytes,
            "max_matches_generated": DEFAULT_LITERAL_SEARCH_BUDGET.max_matches_generated,
            "max_position_conversions": DEFAULT_LITERAL_SEARCH_BUDGET.max_position_conversions,
            "max_line_table_bytes": DEFAULT_LITERAL_SEARCH_BUDGET.max_line_table_bytes,
        },
        "outcomes": ["exhausted", "has_more", "budget_exhausted"],
        "cursor_binding": [
            "snapshot_id",
            "literal",
            "pattern_kind",
            "case_sensitive",
            "cursor_version",
        ],
        "limitation": "Fixed-snapshot single non-empty legacy substring/phrase resumable pages over one explicit snapshot_id with ordered non-overlapping hits and raw UTF-8 byte coordinates; no regex/multi-pattern/filter/AST/mount selector/offset, no caller budget override, no total, and no retained/CLI/MCP/context/Web integration. Only a first-page (no input cursor) empty exhausted response is a global no-match; an empty continuation exhausted tail is not; budget_exhausted with next_cursor null is terminal and must not be retried with the same cursor and fixed server budgets.",
    })
}

fn symbol_name_prefix_pages_capabilities_detail() -> Value {
    json!({
        "enabled": true,
        "endpoint": SYMBOL_NAME_PREFIX_PAGES_ENDPOINT,
        "http_only_opt_in": true,
        "retained_router_supported": false,
        "limit_default": DEFAULT_SYMBOL_PREFIX_LIMIT,
        "limit_max": MAX_SYMBOL_PREFIX_LIMIT,
        "prefix_max_bytes": MAX_SYMBOL_PREFIX_BYTES,
        "cursor_max_bytes": MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES,
        "cursor_version": SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
        "response_bytes_max": SYMBOL_NAME_PREFIX_PAGES_RESPONSE_BYTES_MAX,
        "outcomes": ["exhausted", "truncated"],
        "cursor_binding": [
            "snapshot_id",
            "prefix",
            "sort_order",
            "last_key",
            "cursor_version",
        ],
        "work_fields": [
            "algorithm",
            "cursor_version",
            "limit",
            "continuation",
            "cursor_key_lookup_probes",
            "cursor_key_lookup_rows_accessed",
            "cursor_key_lookup_sqlite_vm_steps",
            "same_name_seek_probes",
            "same_name_rows_accessed",
            "same_name_sqlite_vm_steps",
            "range_seek_probes",
            "range_rows_accessed",
            "range_sqlite_vm_steps",
            "candidate_rows_accessed",
            "entries_returned",
            "sqlite_vm_steps",
        ],
        "candidate_rows_max_formula": "limit+1",
        "limitation": "Fixed-snapshot literal UTF-8 byte-prefix keyset pages over one explicit snapshot_id using existing idx_symbols_name two-segment bounded seeks (no OFFSET/LIKE/temporary sort/full scan/schema change). No total or exact-count claim; only a first-page (no input cursor) empty exhausted response is a global no-match, while an empty continuation exhausted tail is not. Cursor is an opaque bounded ASCII token bound to snapshot pin, exact prefix, sort order, last key and version; its unkeyed checksum is integrity/binding validation only, never authorization or service-issuance proof. HTTP-only normal loaded-snapshot adapter; not supported by retained routers, CLI, MCP, context or Web; old /api/v1/symbols/name-prefix Top-K remains unchanged.",
    })
}

async fn v1_capabilities(State(st): State<Shared>) -> Result<Json<Value>, ApiError> {
    let build = xref_index::build_info();
    let page_limits = st
        .file_history_pages
        .as_ref()
        .map(|store| store.limits())
        .unwrap_or_default();
    let directory_page_limits = st
        .directory_history_pages
        .as_ref()
        .map(|store| store.limits())
        .unwrap_or_default();
    let search_deadline_ms = u64::try_from(st.search_deadline.as_millis()).unwrap_or(u64::MAX);
    let mut caps = json!({
        "api_version": "v1",
        "snapshot_id": st.pool.snapshot_id(),
        "index_format": xref_index::pipeline::INDEX_FORMAT,
        "build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
        },
        "endpoints": [
            "/api/v1/capabilities",
            "/api/v1/health",
            "/api/v1/stats",
            "/api/v1/search",
            "/api/v1/search/ast",
            LITERAL_SEARCH_ENDPOINT,
            "/api/v1/file",
            FILE_FIND_ENDPOINT,
            "/api/v1/file/history",
            "/api/v1/directory/history",
            FILE_HISTORY_PAGES_ENDPOINT,
            DIRECTORY_HISTORY_PAGES_ENDPOINT,
            "/api/v1/file/blame",
            "/api/v1/file/diff",
            "/api/v1/file/symbols",
            "/api/v1/tree",
            TREE_DESCENDANT_ENDPOINT,
            "/api/v1/include",
            "/api/v1/xref",
            "/api/v1/xref/spans",
            "/api/v1/context",
            "/api/v1/symbols",
            "/api/v1/symbols/name-prefix",
            SYMBOL_NAME_PREFIX_PAGES_ENDPOINT,
            "/api/v1/symbols/location",
            SYMBOL_DETAILS_ENDPOINT,
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            SYMBOL_NAME_SUBSTRING_ENDPOINT,
            SYMBOL_NAME_QUALIFIED_ENDPOINT,
            "/api/v1/files",
            "/api/v1/files/prefix",
            "/api/v1/files/basename",
            "/api/v1/files/basename-prefix",
            "/api/v1/refs",
            "/api/v1/relationships",
            "/api/v1/workspace",
            "/api/v1/snapshots",
        ],
        "limits": {
            "search_limit_max": MAX_SEARCH_LIMIT,
            "offset_max": MAX_OFFSET,
            "search_execution_deadline_ms": search_deadline_ms,
            "file_lines_max": MAX_FILE_LINES,
            "file_find_limit_default": DEFAULT_FILE_LITERAL_LIMIT,
            "file_find_limit_max": MAX_FILE_LITERAL_LIMIT,
            "file_find_needle_max_bytes": MAX_FILE_LITERAL_NEEDLE_BYTES,
            "file_find_path_max_bytes": 4096,
            "file_find_scan_budget_bytes": MAX_FILE_LITERAL_SCAN_BYTES,
            "file_symbols_max": 2_000,
            "refs_limit_max": 1_000,
            "relationship_limit_default": xref_index::store::DEFAULT_RELATIONSHIP_LIMIT,
            "relationship_limit_max": xref_index::store::MAX_RELATIONSHIP_LIMIT,
            "relationship_neighborhood_depth_default": DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
            "relationship_neighborhood_depth_max": MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
            "relationship_neighborhood_nodes_max": MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
            "relationship_neighborhood_edges_max": MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
            "relationship_neighborhood_output_bytes_max": MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
            "history_limit_default": DEFAULT_HISTORY_LIMIT,
            "history_limit_max": MAX_HISTORY_LIMIT,
            "history_commit_scan_default": DEFAULT_MAX_COMMITS_SCANNED,
            "history_commit_scan_max": MAX_COMMITS_SCANNED,
            "history_output_bytes_default": DEFAULT_MAX_OUTPUT_BYTES,
            "history_output_bytes_max": MAX_OUTPUT_BYTES,
            "directory_history_commit_scan_default": DEFAULT_MAX_COMMITS_SCANNED,
            "directory_history_commit_scan_max": MAX_COMMITS_SCANNED,
            "directory_history_output_bytes_default": DEFAULT_MAX_OUTPUT_BYTES,
            "directory_history_output_bytes_max": MAX_OUTPUT_BYTES,
            "history_pages_page_size_default": page_limits.page_size_default,
            "history_pages_page_size_max": page_limits.page_size_max,
            "history_pages_max_active_sessions": page_limits.max_active_sessions,
            "history_pages_idle_timeout_ms": page_limits.idle_timeout_ms,
            "history_pages_max_lifetime_ms": page_limits.max_lifetime_ms,
            "history_pages_commit_scan_limit": page_limits.max_commits_scanned,
            "history_pages_output_bytes_limit": page_limits.max_output_bytes,
            "directory_history_pages_page_size_default": directory_page_limits.page_size_default,
            "directory_history_pages_page_size_max": directory_page_limits.page_size_max,
            "directory_history_pages_max_active_sessions": directory_page_limits.max_active_sessions,
            "directory_history_pages_idle_timeout_ms": directory_page_limits.idle_timeout_ms,
            "directory_history_pages_max_lifetime_ms": directory_page_limits.max_lifetime_ms,
            "directory_history_pages_commit_scan_limit": directory_page_limits.max_commits_scanned,
            "directory_history_pages_output_bytes_limit": directory_page_limits.max_output_bytes,
            "blame_max_lines": DEFAULT_BLAME_MAX_LINES,
            "blame_max_output_bytes": DEFAULT_BLAME_MAX_OUTPUT_BYTES,
            "blame_timeout_ms": DEFAULT_BLAME_TIMEOUT_MS,
            "diff_context_lines": DIFF_CONTEXT_LINES,
            "diff_max_output_bytes": DEFAULT_DIFF_MAX_OUTPUT_BYTES,
            "diff_max_lines": DEFAULT_DIFF_MAX_LINES,
            "diff_timeout_ms": DEFAULT_DIFF_TIMEOUT_MS,
            "symbols_limit_max": 500,
            "symbol_name_prefix_limit_default": DEFAULT_SYMBOL_PREFIX_LIMIT,
            "symbol_name_prefix_limit_max": MAX_SYMBOL_PREFIX_LIMIT,
            "symbol_name_substring_limit_default": DEFAULT_SYMBOL_SUBSTRING_LIMIT,
            "symbol_name_substring_limit_max": MAX_SYMBOL_SUBSTRING_LIMIT,
            "symbol_name_substring_max_bytes": MAX_SYMBOL_SUBSTRING_BYTES,
            "symbol_name_substring_scan_rows": MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
            "symbol_name_qualified_limit_default": DEFAULT_SYMBOL_QUALIFIED_LIMIT,
            "symbol_name_qualified_limit_max": MAX_SYMBOL_QUALIFIED_LIMIT,
            "symbol_name_qualified_max_bytes": MAX_SYMBOL_QUALIFIED_BYTES,
            "symbol_name_qualified_scan_rows": MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
            "files_limit_max": 500,
            "basename_limit_default": DEFAULT_BASENAME_LIMIT,
            "basename_limit_max": MAX_BASENAME_LIMIT,
            "basename_prefix_limit_default": DEFAULT_BASENAME_LIMIT,
            "basename_prefix_limit_max": MAX_BASENAME_LIMIT,
            "spans_max": MAX_SPANS,
            "tree_page_size_max": MAX_TREE_PAGE_SIZE,
            "tree_descendant_limit_default": DEFAULT_DIRECTORY_DESCENDANT_LIMIT,
            "tree_descendant_limit_max": MAX_DIRECTORY_DESCENDANT_LIMIT,
            "tree_descendant_max_bytes": MAX_DIRECTORY_DESCENDANT_PATH_BYTES,
            "context_items_max": MAX_CONTEXT_ITEMS,
            "context_request_bytes_max": MAX_CONTEXT_REQUEST_BYTES,
            "context_response_bytes_max": MAX_CONTEXT_RESPONSE_BYTES,
            "context_work_file_bytes_max": MAX_CONTEXT_WORK_FILE_BYTES,
            "context_body_read_timeout_ms": CONTEXT_BODY_READ_TIMEOUT_MS,
            "context_batch_deadline_ms": CONTEXT_BATCH_DEADLINE_MS,
        },
        "features": {
            "full_text": true,
            "query_ast_text_path": true,
            "literal_fulltext_cursor": true,
            "definition_search": true,
            "symbol_search": true,
            "symbol_name_prefix_top_k": true,
            "symbol_name_prefix_pages": true,
            "symbol_location_by_id": true,
            "symbol_name_substring_top_k": st.symbol_name_substring,
            "symbol_name_qualified_top_k": st.symbol_name_qualified,
            "file_path_search": true,
            "file_literal_find": true,
            "file_path_prefix_cursor": true,
            "file_basename_top_k": true,
            "file_basename_prefix_top_k": true,
            "references": true,
            "relationships": true,
            "relationship_neighborhood": true,
            "include_resolution": true,
            "workspace_catalog": true,
            "snapshot_catalog": true,
            "file_outline": true,
            "file_history": true,
            "directory_history": true,
            "file_history_pages": st.file_history_pages.is_some(),
            "directory_history_pages": st.directory_history_pages.is_some(),
            "file_blame": true,
            "file_diff": st.file_diff_pair.is_some(),
            "tree_direct_children_pagination": true,
            "tree_descendant_top_k": st.tree_descendants,
            "refs_keyset_cursor": true,
            "refs_exact_path": true,
            "context_batch": true,
            "context_relationships": true,
            "cors": st.cors_enabled,
        },
        "symbol_name_substring": {
            "enabled": st.symbol_name_substring,
            "loopback_only": true,
            "scan_row_budget": MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
            "covers_large_index_full_scan": false,
            "limitation": "Bounded single-cursor literal substring scan of at most 4096 symbol rows per query; outcome budget_exhausted is partial and does not prove a symbol is absent, and this is not a full-index substring search for large indexes.",
        },
        "literal_fulltext_cursor": literal_search_capabilities_detail(),
        "symbol_name_prefix_pages": symbol_name_prefix_pages_capabilities_detail(),
        "file_literal_find": {
            "enabled": true,
            "endpoint": FILE_FIND_ENDPOINT,
            "limit_default": DEFAULT_FILE_LITERAL_LIMIT,
            "limit_max": MAX_FILE_LITERAL_LIMIT,
            "needle_max_bytes": MAX_FILE_LITERAL_NEEDLE_BYTES,
            "path_max_bytes": 4096,
            "scan_budget_bytes": MAX_FILE_LITERAL_SCAN_BYTES,
            "outcomes": ["complete", "truncated", "budget_exhausted"],
            "bytes_read_note": "bytes_read is the logical byte length of the validated complete-UTF-8 content prefix (bounded by scan_budget_bytes); it is not OS physical I/O or CPU repeated-access count.",
            "limitation": "Fixed-snapshot whole-file single-line literal search over one exact normalized index-relative path; path and needle are decoded once and never trimmed, case-folded, Unicode-normalized, split or interpreted as glob/regex; overlaps are preserved and entries are ordered by raw byte_start. complete proves EOF, truncated proves a K+1th match (no total), budget_exhausted means the fixed 8 MiB logical source budget was reached before EOF/K+1 and empty entries are not a no-match; no total/cursor/pagination/snippet/full-search fallback. Missing files return 404 not_found; binary/non-UTF-8/unavailable content returns typed 409 file_content_unavailable (never a no-hit success).",
        },
        "refs_exact_path": {
            "enabled": true,
            "parameter": "exact_path",
            "cursor_version": 2,
            "offset_supported": false,
            "requires_materialized_postings": true,
            "cursor_bound_conditions": ["snapshot_id", "symbol_id", "origin", "exact_path"],
            "limitation": "Opt-in literal exact index-relative path filter on GET /api/v1/refs; no glob/prefix/suffix/case/Unicode normalization; exact_path cursor is isolated from legacy refs cursors; missing materialized postings return typed refs_exact_path_unavailable with rebuild guidance.",
        },
        "symbol_name_qualified": {
            "enabled": st.symbol_name_qualified,
            "loopback_only": true,
            "scan_row_budget": MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
            "covers_large_index_full_scan": false,
            "outcome_after_budget_exhausted": "unknown",
            "missing_qualification_metadata_is_not_no_match": true,
            "limitation": "Bounded exact stored container+name scan of at most 4096 same-name symbol rows per query over idx_symbols_name; matches after 4096 rows are unknown and outcome budget_exhausted is partial (never complete/no-match); outcome missing_qualification_metadata is not a no-match and no name-only fallback is performed; existing indexes have no (name, container) composite index, so this is not a full-index or composite-index qualified search.",
        },
        "tree_descendant": {
            "enabled": st.tree_descendants,
            "loopback_only": true,
            "query_work_note": "One bounded lower-bound binary search over the snapshot-shared sorted directory path list plus at most K+1 sequential path checks; binary-search probes and a possible one non-matching boundary check may touch unrelated paths; preprocessing (dir_paths_sorted) is built once per snapshot and is not repeated per HTTP request.",
            "limitation": "Returns canonical descendant directories only (excludes self and files), sorted by canonical path UTF-8 bytes; truncated only proves more exist (K+1 lookahead), not a total. Query work is one bounded binary search plus at most K+1 sequential path checks; probes may inspect unrelated paths and a boundary check may read one non-matching path; work reports actual query-time accesses. No pagination/cursor/total; old /api/v1/tree depth=1/recursive behavior unchanged.",
        },
        "languages": xref_index::language_capabilities(),
    });
    if let Some(pair) = &st.file_diff_pair {
        // Read-only pair identity for the Web diff panel: snapshot IDs only,
        // never local paths or credentials; omitted entirely when disabled.
        caps["file_diff_pair"] = json!({
            "old_snapshot_id": pair.old_snapshot_id,
            "new_snapshot_id": pair.new_snapshot_id,
        });
    }
    if st.mount_file_history.is_some() {
        // #279 minimal discovery for the explicit opt-in route: advertise the
        // feature flag and endpoint only when the route is actually registered.
        // Default/retained/no-opt-in capabilities stay byte-shape compatible
        // (37 endpoints / 35 features); never expose roots or authorization
        // mappings and never add limits or detail objects.
        if let Some(features) = caps.get_mut("features").and_then(Value::as_object_mut) {
            features.insert("mount_file_history".to_string(), json!(true));
        }
        if let Some(endpoints) = caps.get_mut("endpoints").and_then(Value::as_array_mut) {
            endpoints.push(json!(MOUNT_FILE_HISTORY_ENDPOINT));
        }
    }
    if st.mount_file_blame.is_some() {
        // #283/#285 minimal discovery for this independent explicit
        // embedding/CLI opt-in route: advertise the feature flag and endpoint only when registered;
        // never share mount-history configuration or expose roots/mappings/
        // limits/detail objects.
        if let Some(features) = caps.get_mut("features").and_then(Value::as_object_mut) {
            features.insert("mount_file_blame".to_string(), json!(true));
        }
        if let Some(endpoints) = caps.get_mut("endpoints").and_then(Value::as_array_mut) {
            endpoints.push(json!(MOUNT_FILE_BLAME_ENDPOINT));
        }
    }
    if let Some(diff) = &st.mount_file_diff {
        // #292 minimal discovery for this independent explicit embedder
        // opt-in route: feature + endpoint + public closed two-snapshot pair.
        // Never expose authorized roots, mappings, commits or host paths.
        if let Some(features) = caps.get_mut("features").and_then(Value::as_object_mut) {
            features.insert("mount_file_diff".to_string(), json!(true));
        }
        if let Some(endpoints) = caps.get_mut("endpoints").and_then(Value::as_array_mut) {
            endpoints.push(json!(MOUNT_FILE_DIFF_ENDPOINT));
        }
        caps["mount_file_diff_pair"] = json!({
            "old_snapshot_id": diff.old_snapshot_id,
            "new_snapshot_id": diff.new_snapshot_id,
        });
    }
    Ok(Json(caps))
}

async fn v1_workspace(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Workspace>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_workspace_in(s, p)).await
}

fn unknown_source_revision(reason: &str) -> Value {
    json!({
        "schema_version": 1,
        "kind": "unknown",
        "status": "unknown",
        "commit": null,
        "observed_head": null,
        "dirty": null,
        "reason": reason,
    })
}

const UNKNOWN_SOURCE_REVISION_KEYS: [&str; 7] = [
    "schema_version",
    "kind",
    "status",
    "commit",
    "observed_head",
    "dirty",
    "reason",
];
const CAPTURED_SOURCE_REVISION_KEYS: [&str; 8] = [
    "schema_version",
    "kind",
    "status",
    "commit",
    "observed_head",
    "dirty",
    "reason",
    "capture",
];
const FULL_CAPTURE_KEYS: [&str; 16] = [
    "captured_files",
    "matched_head_blobs",
    "modified_in_index_count",
    "modified_in_index",
    "modified_in_index_truncated",
    "untracked_in_index_count",
    "untracked_in_index",
    "untracked_in_index_truncated",
    "worktree_dirty_count",
    "worktree_dirty_sample",
    "worktree_dirty_sample_truncated",
    "head_before",
    "head_after",
    "head_changed_during_capture",
    "worktree_changed_during_capture",
    "source_fingerprint",
];
const MINIMAL_CAPTURE_KEYS: [&str; 2] = ["captured_files", "source_fingerprint"];
const REVISION_OVERRIDE_KEYS: [&str; 3] = ["source", "form", "declared_revision"];
const SELECTION_KEYS: [&str; 5] = [
    "schema_version",
    "kind",
    "mode",
    "selected_mounts",
    "captured_files",
];

fn value_has_exact_keys(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
    })
}

fn valid_git_commit_id(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_source_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn optional_commit_field(value: Option<&Value>) -> Option<Option<&str>> {
    match value {
        Some(Value::Null) => Some(None),
        Some(Value::String(text)) if valid_git_commit_id(text) => Some(Some(text.as_str())),
        _ => None,
    }
}

fn optional_bool_field(value: Option<&Value>) -> Option<Option<bool>> {
    match value {
        Some(Value::Null) => Some(None),
        Some(Value::Bool(flag)) => Some(Some(*flag)),
        _ => None,
    }
}

fn capture_sample_tuple(
    capture: &Map<String, Value>,
    sample_key: &str,
    count_key: &str,
    trunc_key: &str,
) -> Option<(usize, u64, bool)> {
    let sample = capture.get(sample_key)?.as_array()?;
    if !sample.iter().all(Value::is_string) {
        return None;
    }
    let count = capture.get(count_key)?.as_u64()?;
    let truncated = capture.get(trunc_key)?.as_bool()?;
    Some((sample.len(), count, truncated))
}

/// Production's build_source_revision sorts paths and takes min(count, 50)
/// with truncated = count > 50; samples cannot exceed the captured file count.
fn valid_index_capture_sample(
    capture: &Map<String, Value>,
    sample_key: &str,
    count_key: &str,
    trunc_key: &str,
    captured_files: u64,
) -> Option<u64> {
    let (sample_len, count, truncated) =
        capture_sample_tuple(capture, sample_key, count_key, trunc_key)?;
    if sample_len > 50 || count > captured_files {
        return None;
    }
    if truncated {
        if sample_len != 50 || count <= 50 {
            return None;
        }
    } else if count != sample_len as u64 {
        return None;
    }
    Some(count)
}

/// build_source_revision samples the *before* worktree status (first 20)
/// while count=max(before.len, after.len). Capture-time growth can therefore
/// legally produce a short/empty sample with truncated=true, but count is
/// never below the sampled length and truncated is exactly count > len.
fn valid_worktree_capture_sample(capture: &Map<String, Value>) -> Option<(usize, u64)> {
    let (sample_len, count, truncated) = capture_sample_tuple(
        capture,
        "worktree_dirty_sample",
        "worktree_dirty_count",
        "worktree_dirty_sample_truncated",
    )?;
    if sample_len > 20 || count < sample_len as u64 || truncated != (count > sample_len as u64) {
        return None;
    }
    Some((sample_len, count))
}

fn valid_full_capture(
    capture: &Value,
    expected_files: Option<u64>,
    kind: &str,
    status: &str,
    commit: Option<&str>,
    observed_head: Option<&str>,
    dirty: Option<bool>,
) -> bool {
    if !value_has_exact_keys(capture, &FULL_CAPTURE_KEYS) {
        return false;
    }
    let Some(capture) = capture.as_object() else {
        return false;
    };
    let Some(captured_files) = capture.get("captured_files").and_then(Value::as_u64) else {
        return false;
    };
    // Full build_source_revision captures are only produced for non-empty
    // captured file sets (empty mounts use unverified minimal provenance).
    if captured_files == 0 || expected_files.is_some_and(|expected| expected != captured_files) {
        return false;
    }
    let Some(matched) = capture.get("matched_head_blobs").and_then(Value::as_u64) else {
        return false;
    };
    if matched > captured_files {
        return false;
    }
    let Some(modified_count) = valid_index_capture_sample(
        capture,
        "modified_in_index",
        "modified_in_index_count",
        "modified_in_index_truncated",
        captured_files,
    ) else {
        return false;
    };
    let Some(untracked_count) = valid_index_capture_sample(
        capture,
        "untracked_in_index",
        "untracked_in_index_count",
        "untracked_in_index_truncated",
        captured_files,
    ) else {
        return false;
    };
    let Some((worktree_sample_len, worktree_count)) = valid_worktree_capture_sample(capture) else {
        return false;
    };
    let Some(head_before) = optional_commit_field(capture.get("head_before")) else {
        return false;
    };
    let Some(head_after) = optional_commit_field(capture.get("head_after")) else {
        return false;
    };
    let Some(head_changed) = capture
        .get("head_changed_during_capture")
        .and_then(Value::as_bool)
    else {
        return false;
    };
    if head_changed != (head_before != head_after) {
        return false;
    }
    let Some(worktree_changed) = capture
        .get("worktree_changed_during_capture")
        .and_then(Value::as_bool)
    else {
        return false;
    };
    // Stable before==after status gives count=len and sample=min(count,20);
    // only capture-time change can legitimately produce a shorter sample.
    if !worktree_changed && worktree_sample_len as u64 != worktree_count.min(20) {
        return false;
    }
    let Some(fingerprint) = capture.get("source_fingerprint").and_then(Value::as_str) else {
        return false;
    };
    if !valid_source_fingerprint(fingerprint) {
        return false;
    }
    let counts_match = matched
        .checked_add(modified_count)
        .and_then(|sum| sum.checked_add(untracked_count))
        == Some(captured_files);
    match (kind, status) {
        ("git", "clean") => {
            let Some(commit_id) = commit else {
                return false;
            };
            observed_head == Some(commit_id)
                && dirty == Some(false)
                && head_before == Some(commit_id)
                && head_after == Some(commit_id)
                && !head_changed
                && !worktree_changed
                && matched == captured_files
                && modified_count == 0
                && untracked_count == 0
                && worktree_count == 0
        }
        ("git", "dirty") => {
            commit.is_none()
                && observed_head.is_some_and(|observed| {
                    head_before == Some(observed) && head_after == Some(observed)
                })
                && dirty == Some(true)
                && !head_changed
                && !worktree_changed
                && counts_match
                && (worktree_count > 0
                    || modified_count > 0
                    || untracked_count > 0
                    || matched != captured_files)
        }
        ("git", "unknown") => {
            commit.is_none()
                && dirty.is_none()
                && observed_head.is_none_or(|observed| head_before == Some(observed))
                && (!worktree_changed || worktree_count >= 1)
                && (counts_match || (matched == 0 && modified_count == 0 && untracked_count == 0))
        }
        ("directory", "unknown") => {
            commit.is_none()
                && observed_head.is_none()
                && dirty.is_none()
                && head_before.is_none()
                && head_after.is_none()
                && !head_changed
                && !worktree_changed
                && matched == 0
                && modified_count == 0
                && untracked_count == 0
                && worktree_count == 0
        }
        _ => false,
    }
}

fn valid_source_revision(value: &Value, expected_files: Option<u64>) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return false;
    }
    let Some(kind) = object.get("kind").and_then(Value::as_str) else {
        return false;
    };
    let Some(status) = object.get("status").and_then(Value::as_str) else {
        return false;
    };
    // Existing constructed legacy/unsupported fallback shape (7 fields, no
    // capture). This is not a verbatim malformed pass-through.
    if value_has_exact_keys(value, &UNKNOWN_SOURCE_REVISION_KEYS) {
        return kind == "unknown"
            && status == "unknown"
            && object.get("commit").is_some_and(Value::is_null)
            && object.get("observed_head").is_some_and(Value::is_null)
            && object.get("dirty").is_some_and(Value::is_null)
            && object
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty());
    }
    if !value_has_exact_keys(value, &CAPTURED_SOURCE_REVISION_KEYS) {
        return false;
    }
    let Some(reason) = object.get("reason").and_then(Value::as_str) else {
        return false;
    };
    if reason.is_empty() {
        return false;
    }
    let Some(commit) = optional_commit_field(object.get("commit")) else {
        return false;
    };
    let Some(observed_head) = optional_commit_field(object.get("observed_head")) else {
        return false;
    };
    let Some(dirty) = optional_bool_field(object.get("dirty")) else {
        return false;
    };
    let Some(capture_value) = object.get("capture") else {
        return false;
    };
    let Some(capture) = capture_value.as_object() else {
        return false;
    };
    let Some(captured_files) = capture.get("captured_files").and_then(Value::as_u64) else {
        return false;
    };
    if expected_files.is_some_and(|expected| expected != captured_files) {
        return false;
    }
    let Some(fingerprint) = capture.get("source_fingerprint").and_then(Value::as_str) else {
        return false;
    };
    if !valid_source_fingerprint(fingerprint) {
        return false;
    }
    if value_has_exact_keys(capture_value, &MINIMAL_CAPTURE_KEYS) {
        return kind == "unknown"
            && status == "unknown"
            && commit.is_none()
            && observed_head.is_none()
            && dirty.is_none();
    }
    valid_full_capture(
        capture_value,
        expected_files,
        kind,
        status,
        commit,
        observed_head,
        dirty,
    )
}

fn normalized_source_revision(
    value: Option<&Value>,
    expected_files: Option<u64>,
    unsupported_reason: &str,
    missing_reason: &str,
) -> Value {
    match value {
        Some(value) if valid_source_revision(value, expected_files) => value.clone(),
        Some(_) => unknown_source_revision(unsupported_reason),
        None => unknown_source_revision(missing_reason),
    }
}

fn valid_workspace_repository_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_control)
}

/// Builder mount paths are normalized workspace-relative paths produced by
/// clean_project_path (no absolute/colon/backslash/`.`/`..`/empty segments).
fn valid_workspace_mount(mount: &str) -> bool {
    if mount.is_empty()
        || mount.chars().any(char::is_control)
        || mount.starts_with('/')
        || mount.contains('\\')
        || mount.contains(':')
    {
        return false;
    }
    mount
        .split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn valid_revision_override(value: &Value) -> bool {
    if !value_has_exact_keys(value, &REVISION_OVERRIDE_KEYS) {
        return false;
    }
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("source").and_then(Value::as_str) != Some("local_manifest")
        || object.get("form").and_then(Value::as_str) != Some("extend_project")
    {
        return false;
    }
    let Some(declared_revision) = object.get("declared_revision").and_then(Value::as_str) else {
        return false;
    };
    // Matches parse_extend_project: trimmed non-empty, <=1024 UTF-8 bytes
    // and no control characters.
    !declared_revision.trim().is_empty()
        && declared_revision.len() <= 1024
        && !declared_revision.chars().any(char::is_control)
}

fn legacy_workspace_repositories(
    searcher: &Searcher,
    reason: &str,
) -> Result<Vec<Value>, ApiError> {
    Ok(searcher
        .store()
        .repo_counts()?
        .into_iter()
        .map(|(name, files)| {
            json!({
                "name": name,
                // Unknown for legacy manifests: no mount/provenance captured.
                "mount": null,
                "files": files,
                "revision": "unknown",
                "revision_status": "unknown",
                "observed_head": null,
                "dirty": null,
                "reason": reason,
                "revision_override": null,
                "source_revision": unknown_source_revision(reason),
            })
        })
        .collect())
}

fn workspace_repositories_in(searcher: &Searcher) -> Result<Vec<Value>, ApiError> {
    let Some(meta) = searcher.workspace_repositories_metadata() else {
        return legacy_workspace_repositories(
            searcher,
            "legacy generation manifest has no per-repository provenance; rebuild to capture it",
        );
    };
    let valid_header = meta.get("schema_version").and_then(Value::as_u64) == Some(1)
        && meta.get("kind").and_then(Value::as_str) == Some("openxref-workspace-repositories")
        && meta.get("mode").and_then(Value::as_str) == Some("repo_manifest_mounts");
    let entries = valid_header
        .then(|| meta.get("repositories").and_then(Value::as_array))
        .flatten();
    let Some(entries) = entries else {
        return legacy_workspace_repositories(
            searcher,
            "generation manifest has an unsupported workspace_repositories block; rebuild to capture it",
        );
    };
    if entries.is_empty() {
        return legacy_workspace_repositories(
            searcher,
            "generation manifest has a malformed workspace_repositories entry; rebuild to capture it",
        );
    }
    let mut repositories = Vec::with_capacity(entries.len());
    let mut seen_mounts = HashSet::with_capacity(entries.len());
    let actual_mount_file_counts = searcher.workspace_mount_file_counts();
    for entry in entries {
        let (Some(name), Some(mount), Some(files)) = (
            entry.get("name").and_then(Value::as_str),
            entry.get("mount").and_then(Value::as_str),
            entry.get("files").and_then(Value::as_u64),
        ) else {
            return legacy_workspace_repositories(
                searcher,
                "generation manifest has a malformed workspace_repositories entry; rebuild to capture it",
            );
        };
        let actual_files = actual_mount_file_counts.get(mount).copied().unwrap_or(0);
        if !valid_workspace_repository_name(name)
            || !valid_workspace_mount(mount)
            || !seen_mounts.insert(mount.to_string())
            || files != actual_files
        {
            return legacy_workspace_repositories(
                searcher,
                "generation manifest has a malformed workspace_repositories entry; rebuild to capture it",
            );
        }
        let source = normalized_source_revision(
            entry.get("source_revision"),
            Some(actual_files),
            "repository source_revision block is unsupported",
            "repository source_revision block is missing",
        );
        let revision_override = match entry.get("revision_override") {
            None | Some(Value::Null) => Value::Null,
            Some(value) if valid_revision_override(value) => value.clone(),
            Some(_) => {
                return legacy_workspace_repositories(
                    searcher,
                    "generation manifest has an unsupported workspace_repositories revision_override block; rebuild to capture it",
                );
            }
        };
        let status = source
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let revision = if status == "clean" {
            source
                .get("commit")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        } else {
            "unknown"
        };
        repositories.push(json!({
            "name": name,
            "mount": mount,
            "files": files,
            "revision": revision,
            "revision_status": status,
            "observed_head": source.get("observed_head").cloned().unwrap_or(Value::Null),
            "dirty": source.get("dirty").cloned().unwrap_or(Value::Null),
            "reason": source.get("reason").cloned().unwrap_or(Value::Null),
            "revision_override": revision_override,
            "source_revision": source,
        }));
    }
    Ok(repositories)
}

/// Optional explicit manifest mount-subset metadata (#127). Legacy/no-selector
/// manifests have no selection block and expose `null`; malformed/unsupported
/// selection blocks, or selectors inconsistent with the normalized
/// repositories and file counts, are not treated as a selection.
fn workspace_selection_in(searcher: &Searcher, repositories: &[Value]) -> Value {
    let Some(selection) = searcher
        .workspace_repositories_metadata()
        .and_then(|meta| meta.get("selection"))
        .filter(|value| !value.is_null())
    else {
        return Value::Null;
    };
    if !value_has_exact_keys(selection, &SELECTION_KEYS) {
        return Value::Null;
    }
    let Some(object) = selection.as_object() else {
        return Value::Null;
    };
    if object.get("schema_version").and_then(Value::as_u64) != Some(1)
        || object.get("kind").and_then(Value::as_str) != Some("openxref-manifest-mount-subset")
        || object.get("mode").and_then(Value::as_str) != Some("explicit_mounts")
    {
        return Value::Null;
    }
    let Some(raw_mounts) = object.get("selected_mounts").and_then(Value::as_array) else {
        return Value::Null;
    };
    if raw_mounts.is_empty() {
        return Value::Null;
    }
    let mut selected_mounts = Vec::with_capacity(raw_mounts.len());
    for raw_mount in raw_mounts {
        let Some(mount) = raw_mount.as_str() else {
            return Value::Null;
        };
        if !valid_workspace_mount(mount) {
            return Value::Null;
        }
        selected_mounts.push(mount);
    }
    if !selected_mounts.windows(2).all(|pair| pair[0] < pair[1]) {
        return Value::Null;
    }
    let Some(captured_files) = object.get("captured_files").and_then(Value::as_u64) else {
        return Value::Null;
    };
    let mut repo_mounts = Vec::with_capacity(repositories.len());
    let mut summed_files: u64 = 0;
    for repository in repositories {
        let Some(mount) = repository.get("mount").and_then(Value::as_str) else {
            return Value::Null;
        };
        let Some(files) = repository.get("files").and_then(Value::as_u64) else {
            return Value::Null;
        };
        repo_mounts.push(mount);
        let Some(next) = summed_files.checked_add(files) else {
            return Value::Null;
        };
        summed_files = next;
    }
    if repo_mounts != selected_mounts
        || captured_files != summed_files
        || captured_files != searcher.file_count() as u64
    {
        return Value::Null;
    }
    json!({
        "schema_version": 1,
        "kind": "openxref-manifest-mount-subset",
        "mode": "explicit_mounts",
        "selected_mounts": selected_mounts,
        "captured_files": captured_files,
    })
}

fn v1_workspace_in(searcher: &Searcher, p: V1Workspace) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let repositories = workspace_repositories_in(searcher)?;
    let source_revision = normalized_source_revision(
        searcher.source_revision_metadata(),
        Some(searcher.file_count() as u64),
        "generation manifest has an unsupported source_revision block",
        "legacy generation manifest has no source_revision provenance; rebuild to capture it",
    );
    let selection = workspace_selection_in(searcher, &repositories);
    let build = xref_index::build_info();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "generation": searcher.generation(),
        "repositories": repositories,
        "selection": selection,
        // These are different identities: the builder commit is the tool, not
        // the corpus revision.
        "source_revision": source_revision,
        "runtime_build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
    })))
}

async fn v1_snapshots(State(st): State<Shared>) -> Result<Json<Value>, ApiError> {
    run(&st, v1_snapshots_in).await
}

fn v1_snapshots_in(searcher: &Searcher) -> Result<Json<Value>, ApiError> {
    let index_dir = searcher
        .index_dir()
        .ok_or_else(|| ApiError::internal("cannot resolve index directory".into()))?;
    let current = fs::read_to_string(index_dir.join("CURRENT"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut snapshots: Vec<Value> = Vec::new();
    let mut catalog_complete = true;
    match fs::read_dir(index_dir.join("generations")) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        catalog_complete = false;
                        continue;
                    }
                };
                let generation = entry.file_name().to_string_lossy().into_owned();
                let manifest_path = entry.path().join("manifest.json");
                let Ok(bytes) = fs::read(&manifest_path) else {
                    catalog_complete = false;
                    continue;
                };
                let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
                    catalog_complete = false;
                    continue;
                };
                let format = manifest["format"].as_u64();
                let manifest_generation = manifest["generation"].as_str().unwrap_or("");
                let manifest_matches = manifest_generation == generation;
                snapshots.push(json!({
                    "generation": generation,
                    "manifest_generation": manifest_generation,
                    "manifest_matches_directory": manifest_matches,
                    "status": if manifest_matches { "discovered" } else { "invalid" },
                    "created_ms": manifest["created_ms"],
                    "files": manifest["files"],
                    "symbols": manifest["symbols"],
                    "refs": manifest["refs"],
                    "format": format,
                    "format_compatible": manifest_matches
                        && format == Some(xref_index::pipeline::INDEX_FORMAT as u64),
                    "builder": manifest["builder"],
                    "current": Some(generation.clone()) == current,
                    "loaded": generation == searcher.generation(),
                }));
            }
        }
        Err(_) => catalog_complete = false,
    }
    // Newest first, then stable name order.
    snapshots.sort_by(|a, b| {
        b["created_ms"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["created_ms"].as_i64().unwrap_or(0))
            .then_with(|| {
                a["generation"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["generation"].as_str().unwrap_or(""))
            })
    });
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "loaded_generation": searcher.generation(),
        "current_generation": current,
        "current_known": current.is_some(),
        "catalog_complete": catalog_complete,
        "snapshots": snapshots,
    })))
}

/// Existence, file type, open/read and (when known) loaded-length check.
fn check_readable_file(path: &Path, expected_len: Option<u64>) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if let Some(expected) = expected_len {
        if meta.len() != expected {
            return false;
        }
    }
    if meta.len() > 0 {
        let mut byte = [0u8; 1];
        if file.read(&mut byte).is_err() {
            return false;
        }
    }
    true
}

fn disk_readiness_failed_checks(st: &AppState) -> Vec<String> {
    let files = st.pool.readiness_files();
    let mut failed = Vec::new();
    if !check_readable_file(&files.sqlite_path, Some(files.sqlite_len)) {
        failed.push("snapshot_sqlite".to_string());
    }
    for pack in &files.content_packs {
        if !check_readable_file(&pack.path, Some(pack.len)) {
            failed.push(format!("content_pack:{}", pack.id));
        }
    }
    if let Some(dir) = st.static_dir.as_ref() {
        for name in ["index.html", "build-info.json"] {
            if !check_readable_file(&dir.join(name), None) {
                failed.push(format!("static:{name}"));
            }
        }
    }
    failed
}

/// Disk checks use a short TTL so repeated health probes do not stat every
/// pack on each call; pool availability is sampled live outside this cache.
fn readiness_failed_checks(st: &AppState) -> Vec<String> {
    {
        let cache = st.readiness_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.as_ref() {
            if entry.checked_at.elapsed() < READINESS_CACHE_TTL {
                return entry.failed_checks.clone();
            }
        }
    }
    let failed = disk_readiness_failed_checks(st);
    let checked_at = Instant::now();
    let mut cache = st.readiness_cache.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some(ReadinessCache {
        checked_at,
        failed_checks: failed.clone(),
    });
    failed
}

async fn v1_health(State(st): State<Shared>) -> Json<Value> {
    let build = xref_index::build_info();
    let active = st.active_jobs.load(Ordering::Relaxed);
    let available = st.sem.available_permits();
    // Avoid the permit-acquired-before-active_jobs-increment window:
    // exhaustion is visible through either gauge.
    let overloaded = active >= st.workers || available == 0;
    let mut failed_checks = readiness_failed_checks(&st);
    if st.pool.available_connections() == 0 {
        failed_checks.push("connection_pool".to_string());
    }
    let ready = failed_checks.is_empty();
    let admission = st.admission.snapshot(active, available);
    Json(json!({
        "status": if ready { "ok" } else { "degraded" },
        "liveness": "ok",
        "readiness": if ready { "loaded_snapshot" } else { "degraded" },
        "ready": ready,
        "failed_checks": failed_checks,
        "overloaded": overloaded,
        "snapshot_id": st.pool.snapshot_id(),
        "loaded_generation": st.pool.snapshot_id(),
        "workers": st.workers,
        "active_jobs": active,
        "available_workers": available,
        "queue_timeout_ms": st.queue_timeout.as_millis(),
        "admission": admission,
        "build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
    }))
}

async fn v1_stats(
    State(st): State<Shared>,
    ApiQuery(p): ApiQuery<V1Stats>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_stats_in(s, p)).await
}

fn v1_stats_in(searcher: &Searcher, p: V1Stats) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let (files, symbols, refs) = searcher.store().counts()?;
    let coverage = searcher.store().coverage_summary()?;
    let uncovered: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM files f WHERE NOT EXISTS
             (SELECT 1 FROM document_coverage dc WHERE dc.file_id=f.id)",
            [],
            |r| r.get(0),
        )
        .map_err(anyhow::Error::from)?;
    let skipped_scip_documents = searcher
        .import_metadata()
        .and_then(|v| v["skipped"].as_u64())
        .unwrap_or(0);
    let by_origin: Vec<Value> = coverage
        .iter()
        .map(|(o, s, c)| json!({ "origin": o, "state": s, "count": c }))
        .collect();
    let mut lang_stmt = searcher
        .store()
        .conn()
        .prepare("SELECT lang, COUNT(*) FROM files GROUP BY lang ORDER BY lang")
        .map_err(anyhow::Error::from)?;
    let lang_rows = lang_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(anyhow::Error::from)?;
    let mut languages: Vec<Value> = Vec::new();
    for row in lang_rows {
        let (id, files) = row.map_err(anyhow::Error::from)?;
        languages.push(json!({ "id": id, "files": files }));
    }
    let build = xref_index::build_info();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "generation": searcher.generation(),
        "build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "indexed_files": searcher.file_count(),
        "languages": languages,
        // Separate meanings: files no SCIP document covered vs SCIP
        // documents that were skipped because they are not in the snapshot.
        "coverage": {
            "by_origin": by_origin,
            "uncovered_snapshot_files": uncovered,
            "skipped_scip_documents": skipped_scip_documents,
            // The latest import wins for a covered file; older origin rows
            // are historical, not active.
            "active_origin": searcher.import_metadata().and_then(|v| v["origin"].as_str()),
        },
    })))
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn not_found(message: String) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message,
        }
    }

    fn too_large(message: String) -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "response_too_large",
            message,
        }
    }
    fn request_too_large(message: String) -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "request_too_large",
            message,
        }
    }
    fn conflict(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "snapshot_mismatch",
            message,
        }
    }
    fn bad_request(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request",
            message,
        }
    }
    fn invalid_cursor(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_cursor",
            message,
        }
    }
    fn unsupported_cursor_version(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "unsupported_cursor_version",
            message,
        }
    }
    fn cursor_query_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "cursor_query_mismatch",
            message,
        }
    }
    fn cursor_case_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "cursor_case_mismatch",
            message,
        }
    }
    fn non_advancing_cursor(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "non_advancing_cursor",
            message,
        }
    }
    fn cursor_plan_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "cursor_plan_mismatch",
            message,
        }
    }
    fn cursor_prefix_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "cursor_prefix_mismatch",
            message,
        }
    }
    fn internal(message: String) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal",
            message,
        }
    }
    fn busy(message: String) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message,
        }
    }
    fn unsupported_media_type(message: String) -> Self {
        Self {
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
            code: "unsupported_media_type",
            message,
        }
    }
    fn refs_exact_path_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "refs_exact_path_unavailable",
            message,
        }
    }
    fn file_content_unavailable(message: &'static str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_content_unavailable",
            message: message.to_string(),
        }
    }
    fn relationship_origin_index_missing(index: &'static str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "relationship_origin_index_missing",
            message: format!(
                "snapshot lacks required relationship origin index {index}; \
                 build a fresh index in a new output directory and re-import \
                 SCIP with the original origin(s)"
            ),
        }
    }
    fn snapshot_revision_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "snapshot_revision_unavailable",
            message,
        }
    }
    fn history_repository_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "history_repository_unavailable",
            message,
        }
    }
    fn history_repository_unsupported(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "history_repository_unsupported",
            message,
        }
    }
    fn history_object_missing(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "history_object_missing",
            message,
        }
    }
    fn history_git_unsupported(message: String) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "history_git_unsupported",
            message,
        }
    }
    fn mount_file_history_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "mount_file_history_unavailable",
            message,
        }
    }
    fn mount_file_provenance_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "mount_file_provenance_unavailable",
            message,
        }
    }
    fn mount_file_authorization_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "mount_file_authorization_unavailable",
            message,
        }
    }
    fn mount_file_uncaptured(message: String) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "mount_file_uncaptured",
            message,
        }
    }
    fn file_diff_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_diff_unavailable",
            message,
        }
    }
    fn file_diff_repository_identity_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_diff_repository_identity_mismatch",
            message,
        }
    }
    fn file_diff_unsupported_change(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_diff_unsupported_change",
            message,
        }
    }
    fn file_diff_non_text_blob(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_diff_non_text_blob",
            message,
        }
    }
    fn file_diff_input_too_large(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_diff_input_too_large",
            message,
        }
    }
    fn file_history_pages_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_history_pages_unavailable",
            message,
        }
    }
    fn invalid_page_token(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_page_token",
            message,
        }
    }
    fn file_history_page_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::GONE,
            code: "file_history_page_unavailable",
            message,
        }
    }
    fn file_history_page_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_history_page_mismatch",
            message,
        }
    }
    fn file_history_page_conflict(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "file_history_page_conflict",
            message,
        }
    }
    fn file_history_pages_capacity_reached(message: String) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "file_history_pages_capacity_reached",
            message,
        }
    }
    fn directory_history_pages_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "directory_history_pages_unavailable",
            message,
        }
    }
    fn symbol_name_substring_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "symbol_name_substring_unavailable",
            message,
        }
    }
    fn symbol_name_qualified_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "symbol_name_qualified_unavailable",
            message,
        }
    }
    fn tree_descendant_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "tree_descendant_unavailable",
            message,
        }
    }
    fn directory_history_page_unavailable(message: String) -> Self {
        Self {
            status: StatusCode::GONE,
            code: "directory_history_page_unavailable",
            message,
        }
    }
    fn directory_history_page_mismatch(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "directory_history_page_mismatch",
            message,
        }
    }
    fn directory_history_page_conflict(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "directory_history_page_conflict",
            message,
        }
    }
    fn directory_history_pages_capacity_reached(message: String) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "directory_history_pages_capacity_reached",
            message,
        }
    }
    fn search_deadline_exceeded(message: String) -> Self {
        Self {
            status: StatusCode::GATEWAY_TIMEOUT,
            code: "search_deadline_exceeded",
            message,
        }
    }

    fn search_cancelled(message: String) -> Self {
        Self {
            status: StatusCode::from_u16(499).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code: "search_cancelled",
            message,
        }
    }
    fn search_cancelled_before_start(message: String) -> Self {
        Self {
            status: StatusCode::from_u16(499).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code: "search_cancelled_before_start",
            message,
        }
    }
    fn symbol_location_limit_exceeded() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "symbol_location_limit_exceeded",
            message: "symbol location query exceeded the bounded location inspection limit"
                .to_string(),
        }
    }
    fn symbol_details_output_byte_budget_too_small() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "symbol_details_output_byte_budget_too_small",
            message:
                "symbol details metadata projection cannot fit within max_output_bytes; values are never truncated"
                    .to_string(),
        }
    }
}

fn history_api_error(error: HistoryError) -> ApiError {
    let message = error.to_string();
    match error {
        HistoryError::InvalidLimit { .. }
        | HistoryError::InvalidCommitScanCap { .. }
        | HistoryError::InvalidOutputByteCap { .. }
        | HistoryError::InvalidPath { .. } => ApiError::bad_request(message),
        HistoryError::SnapshotRevisionUnavailable { .. } | HistoryError::InvalidCommitId { .. } => {
            ApiError::snapshot_revision_unavailable(message)
        }
        HistoryError::PathUnavailable { .. } => ApiError::not_found(message),
        HistoryError::NotGitRepository { .. } => ApiError::history_repository_unavailable(message),
        HistoryError::UnsupportedRepository { .. } => {
            ApiError::history_repository_unsupported(message)
        }
        HistoryError::UnsupportedGitVersion { .. } => ApiError::history_git_unsupported(message),
        HistoryError::CommitUnavailable { .. } | HistoryError::MissingObject { .. } => {
            ApiError::history_object_missing(message)
        }
        HistoryError::MalformedCommit { .. } | HistoryError::GitCommand { .. } => {
            ApiError::internal(message)
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

/// Fixed safe HTTP mapping for library [#272] mount-owned search errors (#273).
/// Selector/catalog errors never echo the request mount, host paths, manifest
/// metadata or internal reason strings; query/deadline/read-budget typed
/// errors keep their existing semantics when handled at the search boundary.
fn mount_search_http_error(error: MountOwnedSearchError) -> ApiError {
    match error {
        MountOwnedSearchError::EmptyMountSelector
        | MountOwnedSearchError::InvalidMountSelector { .. } => ApiError::bad_request(
            "mount selector must be a non-empty normalized workspace-relative mount identity"
                .to_string(),
        ),
        MountOwnedSearchError::WorkspaceMountCatalogUnavailable { .. } => ApiError {
            status: StatusCode::CONFLICT,
            code: "mount_search_catalog_unavailable",
            message: "this snapshot has no explicit workspace mount catalog; mount-scoped search is unavailable".to_string(),
        },
        MountOwnedSearchError::UnsupportedWorkspaceMountCatalog { .. } => ApiError {
            status: StatusCode::CONFLICT,
            code: "mount_search_catalog_unsupported",
            message: "this snapshot's workspace mount catalog is unsupported; mount-scoped search is unavailable".to_string(),
        },
        MountOwnedSearchError::UnknownMount { .. } => ApiError::not_found(
            "mount selector is not present in this snapshot's workspace mount catalog".to_string(),
        ),
        MountOwnedSearchError::MountNotInCapturedSelection { .. } => ApiError::not_found(
            "mount selector is not in this snapshot's captured mount selection".to_string(),
        ),
        MountOwnedSearchError::Query(error) => ApiError::bad_request(error.0),
        MountOwnedSearchError::DeadlineExceeded(error) => {
            ApiError::search_deadline_exceeded(error.to_string())
        }
        MountOwnedSearchError::ReadBudget(_) => {
            ApiError::internal("mount-scoped full-text search read budget failed".to_string())
        }
        MountOwnedSearchError::Search { .. } => {
            ApiError::internal("mount-scoped full-text search failed".to_string())
        }
    }
}

/// Map mount-owned search errors inside the shared HTTP search core, keeping
/// typed deadline->cancel/deadline precedence and query/budget downcasts.
fn map_mount_search_checkpoint_error(
    stop_cause: Option<SearchStopCause>,
    error: MountOwnedSearchError,
) -> anyhow::Error {
    match error {
        MountOwnedSearchError::Query(error) => anyhow::Error::new(error),
        MountOwnedSearchError::DeadlineExceeded(error) => {
            map_search_checkpoint_error(stop_cause, anyhow::Error::new(error))
        }
        MountOwnedSearchError::ReadBudget(error) => anyhow::Error::new(error),
        other => anyhow::Error::new(mount_search_http_error(other)),
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        let e = match e.downcast::<ApiError>() {
            Ok(api) => return api,
            Err(error) => error,
        };
        // Typed errors first: never guess the status from message text.
        if let Some(q) = e.downcast_ref::<QueryError>() {
            return ApiError::bad_request(q.0.clone());
        }
        if let Some(_cancelled) = e.downcast_ref::<SearchCancelledBeforeStart>() {
            return ApiError::search_cancelled_before_start(e.to_string());
        }
        if let Some(_cancelled) = e.downcast_ref::<SearchCancelled>() {
            return ApiError::search_cancelled(e.to_string());
        }
        if let Some(deadline) = e.downcast_ref::<SearchDeadlineExceeded>() {
            return ApiError::search_deadline_exceeded(deadline.to_string());
        }
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            if io.kind() == std::io::ErrorKind::NotFound {
                return ApiError::not_found(format!("{:#}", e));
            }
        }
        ApiError::internal(format!("{:#}", e))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let retryable = self.status == StatusCode::SERVICE_UNAVAILABLE;
        let mut res = (
            self.status,
            Json(json!({
                "error": self.message,
                "code": self.code,
                "retryable": retryable,
            })),
        )
            .into_response();
        if retryable {
            res.headers_mut()
                .insert("retry-after", axum::http::HeaderValue::from_static("1"));
        }
        res
    }
}

/// Convenience for the CLI: resolve the index root from a manifest.
pub fn manifest_root(index_dir: &Path) -> Option<PathBuf> {
    manifest_root_for(index_dir, None)
}

/// Resolve the source root recorded by CURRENT or by one explicitly selected
/// retained generation. Read-only; never modifies CURRENT.
pub fn manifest_root_for(index_dir: &Path, snapshot: Option<&str>) -> Option<PathBuf> {
    let generation = match snapshot {
        Some(generation) => generation.to_string(),
        None => {
            let current = std::fs::read_to_string(index_dir.join("CURRENT")).ok()?;
            let generation = current.trim().to_string();
            if generation.is_empty() {
                return None;
            }
            generation
        }
    };
    if !xref_index::segments::is_safe_component(&generation) {
        return None;
    }
    let gen_dir = index_dir.join("generations").join(generation);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(gen_dir.join("manifest.json")).ok()?).ok()?;
    manifest["root"].as_str().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_line_index_handles_emoji_crlf_and_empty_lines() {
        let text = "a😀\r\nb\n";
        let index = Utf16LineIndex::new(text);
        assert_eq!(index.position(0), (0, 0));
        assert_eq!(index.position(1), (0, 1));
        assert_eq!(index.position(5), (0, 3));
        assert_eq!(index.position(6), (0, 4));
        assert_eq!(index.position(7), (1, 0));
        assert_eq!(index.position(9), (2, 0));
        // Non-boundary offsets round down.
        assert_eq!(index.position(3), (0, 1));
        assert_eq!(index.position(999), (2, 0));
    }

    #[test]
    fn import_time_exact_is_not_exposed_as_current_exact() {
        assert_eq!(current_confidence("exact"), "heuristic");
        assert_eq!(confidence_scope("exact"), "import");
        assert_eq!(current_confidence("heuristic"), "heuristic");
        assert_eq!(confidence_scope("heuristic"), "current");
    }

    #[test]
    fn worker_count_is_bounded() {
        assert_eq!(effective_workers(0, 8), 1);
        assert_eq!(effective_workers(1, 8), 1);
        assert_eq!(effective_workers(4, 8), 4);
        // Never exceed the hard cap or the available connections.
        assert_eq!(effective_workers(10_000, 8), 8);
        assert_eq!(effective_workers(10_000, 10_000), MAX_WORKERS);
        assert_eq!(effective_workers(4, 0), 1);
    }

    #[tokio::test]
    async fn queue_deadline_returns_busy_and_recovers_the_active_gauge() {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int x(void) { return 0; }\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let st = AppState::with_timeout(pool, 1, Duration::from_millis(30));

        // Deterministic gate: the worker announces entry, then waits for an
        // explicit release. No sleeps decide whether it is occupied.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.expect("first worker entered");

        let busy_work_ran = Arc::new(AtomicUsize::new(0));
        let busy_counter = Arc::clone(&busy_work_ran);
        let busy = run(&st, move |_| {
            busy_counter.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(busy.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(busy.code, "busy");
        assert_eq!(
            busy_work_ran.load(Ordering::Relaxed),
            0,
            "queue timeout must never start blocking work"
        );
        let stats = st.admission_stats();
        assert_eq!(stats.queue_entries_total, 2);
        assert_eq!(stats.queue_acquired_total, 1);
        assert_eq!(stats.queue_timeouts_total, 1);
        assert_eq!(stats.queue_cancelled_total, 0);
        assert_eq!(stats.queue_closed_total, 0);
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(stats.executing_now, 1);
        assert_eq!(stats.in_flight_now, 1);
        assert_eq!(stats.available_permits, 0);
        assert_eq!(stats.executions_started_total, 1);
        assert_eq!(stats.executions_finished_total, 0);
        assert_eq!(stats.executions_succeeded_total, 0);
        assert_eq!(stats.executions_errored_total, 0);
        assert_eq!(stats.executions_panicked_total, 0);
        assert_eq!(stats.executions_never_started_total, 0);
        assert!(
            stats.queue_timeout_wait_ms_total >= 1,
            "timeout wait duration should be recorded: {stats:?}"
        );
        let response = ApiError::busy("busy".into()).into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get("retry-after").unwrap(),
            "1",
            "busy responses carry Retry-After"
        );
        // Health does not need a worker permit while the queue is occupied,
        // but with the only connection in use it must report degraded
        // readiness rather than a contradictory ok/ready pair.
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["status"], "degraded");
        assert_eq!(health["liveness"], "ok");
        assert_eq!(health["readiness"], "degraded");
        assert_eq!(health["ready"], false);
        assert_eq!(health["failed_checks"], json!(["connection_pool"]));
        assert_eq!(health["overloaded"], true);
        assert_eq!(health["available_workers"], 0);
        assert!(health["active_jobs"].as_u64().unwrap() >= 1);
        assert_eq!(health["admission"]["in_flight_now"], 1);
        assert_eq!(health["admission"]["executing_now"], 1);

        release_tx.send(()).unwrap();
        first.await.unwrap().unwrap();
        // After the gate releases, a normal query works and the gauge is clean.
        run(&st, |_| Ok(())).await.unwrap();
        assert_eq!(st.active_jobs.load(Ordering::Relaxed), 0);
        let stats = st.admission_stats();
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.in_flight_now, 0);
        assert_eq!(stats.queue_entries_total, 3);
        assert_eq!(stats.queue_acquired_total, 2);
        assert_eq!(stats.queue_timeouts_total, 1);
        assert_eq!(stats.queue_cancelled_total, 0);
        assert_eq!(stats.executions_started_total, 2);
        assert_eq!(stats.executions_finished_total, 2);
        assert_eq!(stats.executions_succeeded_total, 2);
        assert_eq!(stats.executions_errored_total, 0);
        assert_eq!(stats.executions_panicked_total, 0);
        assert_eq!(stats.executions_never_started_total, 0);
    }

    #[tokio::test]
    async fn cancelled_while_queued_never_starts_blocking_work_and_cleans_gauges() {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int x(void) { return 0; }\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let st = AppState::with_timeout(pool, 1, Duration::from_secs(5));

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.expect("first worker entered");

        let cancelled_work_ran = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&cancelled_work_ran);
        let second = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                })
                .await
            }
        });
        let mut observed_waiting = false;
        for _ in 0..200 {
            if st.admission_stats().waiting_now == 1 {
                observed_waiting = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(observed_waiting, "second call must be visibly queued");
        second.abort();
        assert!(second.await.unwrap_err().is_cancelled());
        assert_eq!(
            cancelled_work_ran.load(Ordering::Relaxed),
            0,
            "cancellation while queued must not start blocking work"
        );
        let stats = st.admission_stats();
        assert_eq!(stats.queue_entries_total, 2);
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(stats.queue_cancelled_total, 1);
        assert_eq!(stats.queue_timeouts_total, 0);
        assert_eq!(stats.queue_acquired_total, 1);
        assert_eq!(stats.in_flight_now, 1);
        assert_eq!(stats.available_permits, 0);
        assert_eq!(stats.executions_started_total, 1);
        assert_eq!(stats.executions_finished_total, 0);
        assert_eq!(stats.executing_now, 1);
        assert_eq!(st.active_jobs.load(Ordering::Relaxed), 1);

        release_tx.send(()).unwrap();
        first.await.unwrap().unwrap();
        run(&st, |_| Ok(())).await.unwrap();
        let stats = st.admission_stats();
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.queue_entries_total, 3);
        assert_eq!(stats.queue_acquired_total, 2);
        assert_eq!(stats.queue_cancelled_total, 1);
        assert_eq!(stats.executions_started_total, 2);
        assert_eq!(stats.executions_finished_total, 2);
        assert_eq!(st.active_jobs.load(Ordering::Relaxed), 0);
        assert_eq!(cancelled_work_ran.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn admission_stats_separate_queue_wait_from_execution_time_and_end_states() {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int x(void) { return 0; }\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let st = AppState::with_timeout(pool, 1, Duration::from_secs(5));

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let first = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    std::thread::sleep(Duration::from_millis(60));
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.expect("first worker entered");
        let second = tokio::spawn({
            let st = Arc::clone(&st);
            async move { run(&st, |_| Ok(())).await }
        });
        let mut observed_waiting = false;
        for _ in 0..200 {
            if st.admission_stats().waiting_now == 1 {
                observed_waiting = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(observed_waiting, "second call must wait behind the first");
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        let stats = st.admission_stats();
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.queue_acquired_total, 2);
        assert_eq!(stats.executions_started_total, 2);
        assert_eq!(stats.executions_finished_total, 2);
        assert!(
            stats.queue_wait_ms_total >= 20 && stats.queue_wait_ms_max >= 20,
            "queued wait must be accounted separately: {stats:?}"
        );
        assert!(
            stats.execution_ms_total >= 20 && stats.execution_ms_max >= 20,
            "blocking execution time must be accounted: {stats:?}"
        );

        // A closure returning an error still reaches execution_finished and
        // releases the active gauge.
        let error = run(&st, |_| Err::<(), _>(ApiError::bad_request("boom".into()))).await;
        assert!(error.is_err());
        let stats = st.admission_stats();
        assert_eq!(stats.executions_started_total, 3);
        assert_eq!(stats.executions_finished_total, 3);
        assert_eq!(stats.executions_succeeded_total, 2);
        assert_eq!(stats.executions_errored_total, 1);
        assert_eq!(stats.executions_panicked_total, 0);
        assert_eq!(stats.executions_never_started_total, 0);
        assert_eq!(stats.in_flight_now, 0);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(st.active_jobs.load(Ordering::Relaxed), 0);
    }

    fn build_search_fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        for index in 0..5 {
            std::fs::write(
                root.path().join(format!("f{index}.c")),
                format!("int needle_{index}(void) {{ return 0; }}\n"),
            )
            .unwrap();
        }
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let snapshot = pool.snapshot_id().to_string();
        (root, idx, snapshot)
    }

    #[tokio::test]
    async fn search_deadline_checkpoint_stops_worker_recovers_slot_and_preserves_normal_result() {
        use xref_index::search::{Searcher, SearcherPool};

        let (root, idx, snapshot) = build_search_fixture();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let st = AppState::with_limits(pool, 1, Duration::from_secs(5), Duration::from_secs(5));

        // Controlled slow fixture: deterministic checkpoint predicate stops
        // the actual search worker after file0 completed and while scanning
        // file1, without relying on wall-clock sleeps or outer cancellation.
        let stopped = run(&st, move |s| {
            let query = xref_search::parse_query("needle");
            let mut checks = 0usize;
            let error = s
                .search_with_checkpoint(&query, 10, &mut || {
                    checks += 1;
                    checks == 5
                })
                .expect_err("checkpoint deadline must stop search");
            assert_eq!(checks, 5);
            let deadline = error
                .downcast_ref::<SearchDeadlineExceeded>()
                .expect("typed SearchDeadlineExceeded");
            assert_eq!(deadline.scanned_files, 2);
            assert_eq!(deadline.candidate_files, 5);
            Err::<(), _>(ApiError::from(error))
        })
        .await
        .unwrap_err();
        assert_eq!(stopped.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(stopped.code, "search_deadline_exceeded");
        assert!(stopped.message.contains("deadline exceeded"));

        // Started worker ended cooperatively and released every slot/gauge.
        let stats = st.admission_stats();
        assert_eq!(stats.executions_started_total, 1);
        assert_eq!(stats.executions_finished_total, 1);
        assert_eq!(stats.executions_succeeded_total, 0);
        assert_eq!(stats.executions_errored_total, 1);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.in_flight_now, 0);
        assert_eq!(stats.available_permits, 1);
        assert_eq!(st.active_jobs.load(Ordering::Relaxed), 0);

        // The recovered worker slot serves a light request, then the actual
        // HTTP search handler with an already-exhausted deadline maps typed.
        let Json(light) = v1_file(
            State(Arc::clone(&st)),
            ApiQuery(V1File {
                path: "f0.c".into(),
                snapshot_id: Some(snapshot.clone()),
                start_line: None,
                end_line: None,
            }),
        )
        .await
        .unwrap();
        assert!(light["lines"][0].as_str().unwrap().contains("needle_0"));
        let handler_error = v1_search_in_with_deadline(
            &Searcher::open(root.path(), idx.path()).unwrap(),
            V1Search {
                q: "needle".into(),
                snapshot_id: Some(snapshot.clone()),
                limit: None,
                offset: None,
                mount: None,
                scope_evidence: None,
            },
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(handler_error.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(handler_error.code, "search_deadline_exceeded");

        // A normal search with the default deadline returns the unchanged
        // structured result.
        let normal_pool = SearcherPool::open(idx.path(), 1).unwrap();
        let normal = AppState::with_limits(
            normal_pool,
            1,
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        let Json(normal_response) = v1_search(
            State(normal),
            RawQuery(None),
            ApiQuery(V1Search {
                q: "needle".into(),
                snapshot_id: Some(snapshot),
                limit: None,
                offset: None,
                mount: None,
                scope_evidence: None,
            }),
            OptionalH2SearchCancel(None),
        )
        .await
        .unwrap();
        let baseline = full_search_json(
            &Searcher::open(root.path(), idx.path()).unwrap(),
            "needle",
            100,
            0,
        )
        .unwrap();
        assert_eq!(normal_response, baseline);
        assert_eq!(normal_response["hits"].as_array().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn search_queued_request_times_out_before_start_and_slot_recovers() {
        use xref_index::search::SearcherPool;

        let (_root, idx, snapshot) = build_search_fixture();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        // Distinct queue deadline and execution deadline: this test proves
        // the not-started search times out in admission without starting.
        let st = AppState::with_limits(pool, 1, Duration::from_millis(150), Duration::from_secs(5));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.expect("gate worker entered");
        let queued = tokio::spawn({
            let st = Arc::clone(&st);
            let snapshot = snapshot.clone();
            async move {
                v1_search(
                    State(st),
                    RawQuery(None),
                    ApiQuery(V1Search {
                        q: "needle".into(),
                        snapshot_id: Some(snapshot),
                        limit: None,
                        offset: None,
                        mount: None,
                        scope_evidence: None,
                    }),
                    OptionalH2SearchCancel(None),
                )
                .await
            }
        });
        let mut observed_waiting = false;
        for _ in 0..500 {
            if st.admission_stats().waiting_now == 1 {
                observed_waiting = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(
            observed_waiting,
            "search request must queue behind occupied worker"
        );
        let busy = queued.await.unwrap().unwrap_err();
        assert_eq!(busy.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(busy.code, "busy");
        let stats = st.admission_stats();
        assert_eq!(stats.queue_entries_total, 2);
        assert_eq!(stats.queue_acquired_total, 1);
        assert_eq!(stats.queue_timeouts_total, 1);
        assert_eq!(stats.queue_cancelled_total, 0);
        assert_eq!(stats.executions_started_total, 1);
        assert_eq!(stats.executions_finished_total, 0);
        assert_eq!(stats.executions_never_started_total, 0);
        assert_eq!(stats.executing_now, 1);
        assert_eq!(stats.waiting_now, 0);
        release_tx.send(()).unwrap();
        gate.await.unwrap().unwrap();
        let stats = st.admission_stats();
        assert_eq!(stats.executions_finished_total, 1);
        assert_eq!(stats.executions_succeeded_total, 1);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.in_flight_now, 0);
        assert_eq!(stats.available_permits, 1);
        let Json(light) = v1_file(
            State(Arc::clone(&st)),
            ApiQuery(V1File {
                path: "f0.c".into(),
                snapshot_id: Some(snapshot.clone()),
                start_line: None,
                end_line: None,
            }),
        )
        .await
        .unwrap();
        assert!(light["lines"][0].as_str().unwrap().contains("needle_0"));
        let Json(search) = v1_search(
            State(Arc::clone(&st)),
            RawQuery(Some("q=needle".to_string())),
            ApiQuery(V1Search {
                q: "needle".into(),
                snapshot_id: Some(snapshot),
                limit: None,
                offset: None,
                mount: None,
                scope_evidence: None,
            }),
            OptionalH2SearchCancel(None),
        )
        .await
        .unwrap();
        assert_eq!(search["hits"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn search_ast_scan_limit_and_deadline_never_report_complete() {
        use xref_index::search::Searcher;

        let (root, idx, snapshot) = build_search_fixture();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let query = || V1SearchAst {
            q: "needle".into(),
            snapshot_id: Some(snapshot.clone()),
            limit: None,
            cursor: None,
        };

        // Hard scan cap reached before all candidates: return only what was
        // actually evaluated, explicitly incomplete.
        let Json(limited) = v1_search_ast_in_with_scan_limit(
            &searcher,
            query(),
            AstPlannerBudget::default(),
            Duration::from_secs(5),
            2,
        )
        .unwrap();
        assert_eq!(limited["files"].as_array().unwrap().len(), 2);
        assert_eq!(limited["candidate_files"], 5);
        assert_eq!(limited["scanned_files"], 2);
        assert_eq!(limited["full_scan"], false);
        assert_eq!(limited["complete"], false);
        assert_eq!(limited["truncated"], true);
        assert_eq!(limited["partial_reason"], "ast_scan_file_limit_reached");

        // Same query/corpus without hitting the cap reports all files.
        let Json(full) = v1_search_ast_in_with_scan_limit(
            &searcher,
            query(),
            AstPlannerBudget::default(),
            Duration::from_secs(5),
            5,
        )
        .unwrap();
        assert_eq!(full["files"].as_array().unwrap().len(), 5);
        assert_eq!(full["scanned_files"], 5);
        assert_eq!(full["complete"], true);
        assert_eq!(full["truncated"], false);
        assert!(full["partial_reason"].is_null());

        // The shared HTTP search deadline maps to typed 504 on this route too.
        let expired = v1_search_ast_in_with_scan_limit(
            &searcher,
            query(),
            AstPlannerBudget::default(),
            Duration::ZERO,
            5,
        )
        .unwrap_err();
        assert_eq!(expired.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(expired.code, "search_deadline_exceeded");
        assert!(expired.message.contains("deadline exceeded"));

        // Deadline is checked before parse/compile/planning: an otherwise
        // invalid query must return typed 504, not a parser error, once the
        // already-expired deadline is in force.
        let expired_before_parse = v1_search_ast_in_with_deadline(
            &searcher,
            V1SearchAst {
                q: "lang:c".into(),
                snapshot_id: Some(snapshot.clone()),
                limit: None,
                cursor: None,
            },
            AstPlannerBudget::default(),
            Some(Instant::now() - Duration::from_secs(1)),
            5,
        )
        .unwrap_err();
        assert_eq!(expired_before_parse.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(expired_before_parse.code, "search_deadline_exceeded");
    }

    #[test]
    fn search_ast_full_scan_pages_are_sorted_and_scan_cap_is_exact() {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::Searcher;

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        for index in 0..300 {
            std::fs::write(
                root.path().join(format!("f{index:03}.c")),
                format!("int a{index}(void) {{ return 0; }}\n"),
            )
            .unwrap();
        }
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let snapshot = pool.snapshot_id().to_string();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let query = || V1SearchAst {
            q: "a".into(),
            snapshot_id: Some(snapshot.clone()),
            limit: None,
            cursor: None,
        };

        // Short literal => conservative full scan over snapshot metadata pages.
        let Json(full) = v1_search_ast_in_with_deadline(
            &searcher,
            query(),
            AstPlannerBudget::default(),
            Instant::now().checked_add(Duration::from_secs(5)),
            300,
        )
        .unwrap();
        assert_eq!(full["full_scan"], true);
        assert_eq!(full["candidate_files"], 300);
        assert_eq!(full["scanned_files"], 300);
        assert_eq!(full["complete"], true);
        assert_eq!(full["truncated"], false);
        let paths: Vec<&str> = full["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths.len(), 300);
        assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(paths[0], "f000.c");
        assert_eq!(paths[299], "f299.c");

        // Cap below total: exactly cap files scanned, incomplete explicitly.
        let Json(capped) = v1_search_ast_in_with_deadline(
            &searcher,
            query(),
            AstPlannerBudget::default(),
            Instant::now().checked_add(Duration::from_secs(5)),
            260,
        )
        .unwrap();
        assert_eq!(capped["candidate_files"], 300);
        assert_eq!(capped["scanned_files"], 260);
        assert_eq!(capped["complete"], false);
        assert_eq!(capped["truncated"], true);
        assert_eq!(capped["partial_reason"], "ast_scan_file_limit_reached");
        assert_eq!(capped["files"].as_array().unwrap().len(), 260);
    }

    #[test]
    fn search_ast_scan_cap_cursor_resumes_without_loss_or_duplicate() {
        let (root, idx, snapshot) = build_search_fixture();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let mut cursor: Option<String> = None;
        let mut collected: Vec<String> = Vec::new();
        let mut pages = 0usize;
        let mut page_summaries = Vec::new();
        loop {
            let Json(page) = v1_search_ast_in_with_deadline(
                &searcher,
                V1SearchAst {
                    q: "needle".into(),
                    snapshot_id: Some(snapshot.clone()),
                    limit: Some(10),
                    cursor: cursor.clone(),
                },
                AstPlannerBudget::default(),
                Instant::now().checked_add(Duration::from_secs(5)),
                2,
            )
            .unwrap();
            pages += 1;
            let paths: Vec<String> = page["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|file| file["path"].as_str().unwrap().to_string())
                .collect();
            collected.extend(paths);
            page_summaries.push((
                page["scanned_files"].as_u64().unwrap(),
                page["partial"].as_bool().unwrap(),
                page["truncated"].as_bool().unwrap(),
                page["complete"].as_bool().unwrap(),
                page["partial_reason"].clone(),
                page["next_cursor"].is_string(),
            ));
            cursor = page["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
            assert!(pages < 10, "scan-cap cursor did not terminate");
        }
        assert_eq!(pages, 3);
        assert_eq!(
            collected,
            vec!["f0.c", "f1.c", "f2.c", "f3.c", "f4.c"],
            "scan-cap pages must cover each candidate exactly once"
        );
        assert_eq!(page_summaries[0].0, 2);
        assert!(page_summaries[0].1 && page_summaries[0].2 && !page_summaries[0].3);
        assert_eq!(page_summaries[0].4, json!("ast_scan_file_limit_reached"));
        assert!(page_summaries[0].5);
        assert_eq!(page_summaries[1].0, 2);
        assert_eq!(page_summaries[1].4, json!("ast_scan_file_limit_reached"));
        assert!(page_summaries[1].5);
        assert_eq!(page_summaries[2].0, 1);
        assert!(!page_summaries[2].1 && !page_summaries[2].2 && page_summaries[2].3);
        assert!(page_summaries[2].4.is_null());
        assert!(!page_summaries[2].5);
    }

    #[test]
    fn search_ast_deep_cursor_pages_keep_per_page_work_constant() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        for index in 0..300 {
            std::fs::write(
                root.path().join(format!("f{index:03}.c")),
                format!("int needle_{index:03}(void) {{ return 0; }}\n"),
            )
            .unwrap();
        }
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let snapshot = searcher.snapshot_id().to_string();

        // Finite candidates: 300 files with one needle hit each, limit=10.
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        let mut per_page_scanned = Vec::new();
        let mut collected: HashSet<(String, u64)> = HashSet::new();
        loop {
            let Json(page) = v1_search_ast_in_with_deadline(
                &searcher,
                V1SearchAst {
                    q: "needle".into(),
                    snapshot_id: Some(snapshot.clone()),
                    limit: Some(10),
                    cursor: cursor.clone(),
                },
                AstPlannerBudget::default(),
                Instant::now().checked_add(Duration::from_secs(5)),
                MAX_AST_SCAN_FILES,
            )
            .unwrap();
            assert_eq!(page["candidate_files"], 300);
            assert_eq!(page["full_scan"], false);
            pages += 1;
            per_page_scanned.push(page["scanned_files"].as_u64().unwrap());
            for file in page["files"].as_array().unwrap() {
                let path = file["path"].as_str().unwrap().to_string();
                for hit in file["hits"].as_array().unwrap() {
                    let key = (path.clone(), hit["start_byte"].as_u64().unwrap());
                    assert!(collected.insert(key), "duplicate hit {path} {hit}");
                }
            }
            cursor = page["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
            assert!(pages < 100, "deep cursor did not terminate");
        }
        assert_eq!(pages, 30);
        assert_eq!(collected.len(), 300);
        assert!(per_page_scanned[..29].iter().all(|&count| count == 11));
        assert_eq!(per_page_scanned[29], 10);
        assert_eq!(per_page_scanned[0], per_page_scanned[10]);

        // Full-scan path: query "t" is a short literal forcing full scan;
        // each file has 2 "t" hits, so limit=10 scans 5 files + 1 lookahead.
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        let mut per_page_scanned = Vec::new();
        let mut collected: HashSet<(String, u64, u64)> = HashSet::new();
        loop {
            let Json(page) = v1_search_ast_in_with_deadline(
                &searcher,
                V1SearchAst {
                    q: "t".into(),
                    snapshot_id: Some(snapshot.clone()),
                    limit: Some(10),
                    cursor: cursor.clone(),
                },
                AstPlannerBudget::default(),
                Instant::now().checked_add(Duration::from_secs(5)),
                MAX_AST_SCAN_FILES,
            )
            .unwrap();
            assert_eq!(page["candidate_files"], 300);
            assert_eq!(page["full_scan"], true);
            pages += 1;
            per_page_scanned.push(page["scanned_files"].as_u64().unwrap());
            for file in page["files"].as_array().unwrap() {
                let path = file["path"].as_str().unwrap().to_string();
                for hit in file["hits"].as_array().unwrap() {
                    let key = (
                        path.clone(),
                        hit["start_byte"].as_u64().unwrap(),
                        hit["end_byte"].as_u64().unwrap(),
                    );
                    assert!(collected.insert(key), "duplicate hit {path} {hit}");
                }
            }
            cursor = page["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
            assert!(pages < 100, "deep full-scan cursor did not terminate");
        }
        assert_eq!(pages, 60);
        assert_eq!(collected.len(), 600);
        assert!(per_page_scanned[..59].iter().all(|&count| count == 6));
        assert_eq!(per_page_scanned[59], 5);
        assert_eq!(per_page_scanned[0], per_page_scanned[10]);
    }

    fn ast_test_page_items(page: &Value) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        for file in page["files"].as_array().unwrap() {
            let path = file["path"].as_str().unwrap().to_string();
            let hits = file["hits"].as_array().unwrap();
            if hits.is_empty() {
                out.push((path, Value::Null));
            } else {
                for hit in hits {
                    out.push((path.clone(), hit.clone()));
                }
            }
        }
        out
    }

    fn collect_ast_pages(
        searcher: &Searcher,
        snapshot: &str,
        q: &str,
        limit: usize,
    ) -> Vec<(String, Value)> {
        let mut cursor: Option<String> = None;
        let mut out = Vec::new();
        let mut pages = 0usize;
        loop {
            let Json(page) = v1_search_ast_in_with_deadline(
                searcher,
                V1SearchAst {
                    q: q.to_string(),
                    snapshot_id: Some(snapshot.to_string()),
                    limit: Some(limit),
                    cursor: cursor.clone(),
                },
                AstPlannerBudget::default(),
                Instant::now().checked_add(Duration::from_secs(10)),
                MAX_AST_SCAN_FILES,
            )
            .unwrap();
            out.extend(ast_test_page_items(&page));
            cursor = page["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
            pages += 1;
            assert!(pages < 10_000, "paginated AST cursor did not terminate");
        }
        out
    }

    #[test]
    fn search_ast_cursor_pages_match_oneshot_for_chain_overlap_and_compound_cases() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("chain.c"), "ababa\nababa\n").unwrap();
        std::fs::write(root.path().join("aaaa.c"), "aaaa\n").unwrap();
        std::fs::write(root.path().join("pos.c"), "gate aba bab\n").unwrap();
        std::fs::write(root.path().join("neg_veto.c"), "gate bab veto\n").unwrap();
        std::fs::write(root.path().join("neg_nogate.c"), "aba bab\n").unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let snapshot = searcher.snapshot_id().to_string();

        for (query, limits) in [
            ("aba OR bab", vec![1usize, 2, 3]),
            ("aa OR a", vec![3]),
            ("gate AND (aba OR bab) AND NOT veto", vec![1, 2, 3]),
        ] {
            let one_shot = collect_ast_pages(&searcher, &snapshot, query, 500);
            assert!(!one_shot.is_empty(), "{query}");
            for limit in limits {
                let paged = collect_ast_pages(&searcher, &snapshot, query, limit);
                assert_eq!(
                    paged, one_shot,
                    "page order/content mismatch for {query:?} limit={limit}"
                );
                let unique: HashSet<String> = paged
                    .iter()
                    .map(|(path, item)| format!("{path}:{item}"))
                    .collect();
                assert_eq!(
                    unique.len(),
                    paged.len(),
                    "duplicate item for {query:?} limit={limit}"
                );
            }
        }
        // Negative samples never appear for the compound query.
        let compound = collect_ast_pages(
            &searcher,
            &snapshot,
            "gate AND (aba OR bab) AND NOT veto",
            1,
        );
        assert!(compound.iter().all(|(path, _)| path == "pos.c"));
    }

    #[test]
    fn search_ast_random_ast_and_corpus_pages_match_oneshot_oracle() {
        use xref_index::pipeline::{build_index, IndexOptions};

        fn lcg(state: &mut u64) -> u64 {
            *state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *state
        }
        fn random_term(state: &mut u64) -> String {
            const TOKENS: &[&str] = &[
                "a", "aa", "ab", "ba", "aba", "bab", "cat", "dog", "gate", "veto",
            ];
            const PATHS: &[&str] = &["f0", "f1", "f2", "nomatch"];
            if lcg(state).is_multiple_of(5) {
                format!("file:{}", PATHS[(lcg(state) as usize) % PATHS.len()])
            } else {
                TOKENS[(lcg(state) as usize) % TOKENS.len()].to_string()
            }
        }
        fn random_expr(state: &mut u64, depth: u32) -> String {
            if depth == 0 || lcg(state).is_multiple_of(3) {
                let term = random_term(state);
                return if lcg(state).is_multiple_of(4) {
                    format!("NOT {term}")
                } else {
                    term
                };
            }
            let left = random_expr(state, depth - 1);
            let op = if lcg(state).is_multiple_of(3) {
                "OR"
            } else {
                "AND"
            };
            let right = random_expr(state, depth - 1);
            format!("({left} {op} {right})")
        }

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let mut state = 0x5eed_1234_abcd_9876u64;
        const TOKENS: &[&str] = &[
            "a", "aa", "ab", "ba", "aba", "bab", "cat", "dog", "gate", "veto",
        ];
        for file_index in 0..12 {
            let mut content = String::new();
            for _ in 0..60 {
                let token = TOKENS[(lcg(&mut state) as usize) % TOKENS.len()];
                content.push_str(token);
                content.push(if lcg(&mut state).is_multiple_of(4) {
                    '\n'
                } else {
                    ' '
                });
            }
            std::fs::write(root.path().join(format!("f{file_index:02}.c")), content).unwrap();
        }
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let snapshot = searcher.snapshot_id().to_string();

        for query_index in 0..12 {
            let query = format!(
                "({}) AND ({})",
                random_expr(&mut state, 2),
                random_expr(&mut state, 1)
            );
            // Parser errors would indicate a bug in the deterministic generator.
            let one_shot = collect_ast_pages(&searcher, &snapshot, &query, 500);
            for limit in [1usize, 2, 5] {
                let paged = collect_ast_pages(&searcher, &snapshot, &query, limit);
                assert_eq!(
                    paged, one_shot,
                    "random AST page mismatch query#{query_index} {query:?} limit={limit}"
                );
            }
        }
    }

    fn run_ast_with_work(searcher: &Searcher, p: V1SearchAst) -> (Value, AstWorkMetrics) {
        let mut work = AstWorkMetrics::default();
        let mut now = || Instant::now();
        let Json(value) = v1_search_ast_in_with_clock_work(
            searcher,
            p,
            AstPlannerBudget::default(),
            Instant::now().checked_add(Duration::from_secs(5)),
            MAX_AST_SCAN_FILES,
            &mut now,
            &mut work,
        )
        .unwrap();
        (value, work)
    }

    #[test]
    fn search_ast_mid_file_cursor_slices_evaluator_and_bounds_utf16_work() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let mut text = String::new();
        let mut expected = Vec::new();
        const HITS: usize = 1_200;
        for line_index in 0..HITS {
            let line = format!("int tok_{line_index:04}(void) {{ return 0; }}\n");
            let tok_offset = line.find("tok").unwrap();
            let line_len = line.len();
            let start = text.len() + tok_offset;
            expected.push((
                start,
                start + 3,
                line_index as u32,
                tok_offset as u32,
                tok_offset as u32 + 3,
            ));
            text.push_str(&line);
            assert_eq!(line.len(), line_len);
        }
        let line_len = text.len() / HITS;
        std::fs::write(root.path().join("big.c"), &text).unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let snapshot = searcher.snapshot_id().to_string();

        let mut cursor: Option<String> = None;
        let mut collected = Vec::new();
        let mut works = Vec::new();
        let mut pages = 0usize;
        loop {
            let (page, work) = run_ast_with_work(
                &searcher,
                V1SearchAst {
                    q: "tok".into(),
                    snapshot_id: Some(snapshot.clone()),
                    limit: Some(10),
                    cursor: cursor.clone(),
                },
            );
            pages += 1;
            works.push(work);
            let files = page["files"].as_array().unwrap();
            for file in files {
                assert_eq!(file["path"], "big.c");
                for hit in file["hits"].as_array().unwrap() {
                    collected.push((
                        hit["start_byte"].as_u64().unwrap() as usize,
                        hit["end_byte"].as_u64().unwrap() as usize,
                        hit["start_line"].as_u64().unwrap() as u32,
                        hit["start_character"].as_u64().unwrap() as u32,
                        hit["end_character"].as_u64().unwrap() as u32,
                    ));
                }
            }
            cursor = page["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
            assert!(pages < 200, "mid-file cursor did not terminate");
        }
        assert_eq!(pages, HITS / 10);
        assert_eq!(collected, expected);

        // Page 1 evaluates the full file once plus its initial chain probes;
        // every resumed page reuses probed next states, consumes only page
        // hits, and scans a bounded UTF-16 span instead of the file prefix.
        assert!(works[0].evaluator_bytes >= text.len());
        assert!(works[0].evaluator_bytes <= text.len() + line_len * 12);
        assert_eq!(works[0].generated_hits, HITS);
        for pair in works.windows(2) {
            assert!(
                pair[1].evaluator_bytes <= pair[0].evaluator_bytes,
                "evaluator bytes must not grow with page order: {:?}",
                works
                    .iter()
                    .map(|work| work.evaluator_bytes)
                    .collect::<Vec<_>>()
            );
        }
        let resumed = &works[1..];
        assert!(!resumed.is_empty());
        // Each continuation resumes every contributor chain from its own
        // offset on the full text; per-page scanned bytes stay bounded by
        // (limit + lookahead) line spans instead of growing with page index.
        assert!(resumed
            .iter()
            .all(|work| work.evaluator_bytes <= line_len * 12));
        assert!(resumed
            .windows(2)
            .all(|pair| pair[1].evaluator_bytes <= pair[0].evaluator_bytes + line_len));
        assert!(resumed[resumed.len() - 1].evaluator_bytes < works[0].evaluator_bytes / 2);
        let max_generated = resumed
            .iter()
            .map(|work| work.generated_hits)
            .max()
            .unwrap();
        assert!(
            (10..=11).contains(&max_generated),
            "limit=10 => at most 10 emitted + 1 lookahead generated, got {max_generated}"
        );
        let utf16_bound = line_len * 10 + 3 * 10 + line_len;
        let first_resumed_utf16 = resumed[0].utf16_prefix_bytes;
        assert!(first_resumed_utf16 <= utf16_bound);
        assert!(resumed
            .iter()
            .all(|work| work.utf16_prefix_bytes <= utf16_bound));
        assert!(resumed
            .windows(2)
            .all(|pair| pair[1].utf16_prefix_bytes <= pair[0].utf16_prefix_bytes + 3));
    }

    #[test]
    fn search_ast_sparse_contributor_state_does_not_rescan_tail_each_page() {
        use xref_index::pipeline::{build_index, IndexOptions};

        const HOT_LINE: &str = "hot filler filling filler\n";
        const RARE_LINE: &str = "rare\n";
        for (line_count, rare_at_head) in
            [(257usize, true), (257, false), (2570, true), (2570, false)]
        {
            let root = tempfile::tempdir().unwrap();
            let idx = tempfile::tempdir().unwrap();
            let mut text = String::new();
            let mut expected = Vec::new();
            let mut line_index = 0u32;
            let mut add_line = |line: &str, needle_len: usize| {
                let start = text.len();
                expected.push((
                    start,
                    start + needle_len,
                    line_index,
                    0u32,
                    needle_len as u32,
                ));
                text.push_str(line);
                line_index += 1;
            };
            if rare_at_head {
                add_line(RARE_LINE, 4);
            }
            for _ in 0..line_count {
                add_line(HOT_LINE, 3);
            }
            if !rare_at_head {
                add_line(RARE_LINE, 4);
            }
            std::fs::write(root.path().join("sparse.txt"), &text).unwrap();
            build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
            let searcher = Searcher::open(root.path(), idx.path()).unwrap();
            let snapshot = searcher.snapshot_id().to_string();

            let mut cursor: Option<String> = None;
            let mut collected = Vec::new();
            let mut works = Vec::new();
            let mut pages = 0usize;
            loop {
                let (page, work) = run_ast_with_work(
                    &searcher,
                    V1SearchAst {
                        q: "hot OR rare".into(),
                        snapshot_id: Some(snapshot.clone()),
                        limit: Some(31),
                        cursor: cursor.clone(),
                    },
                );
                pages += 1;
                works.push(work);
                for file in page["files"].as_array().unwrap() {
                    for hit in file["hits"].as_array().unwrap() {
                        collected.push((
                            hit["start_byte"].as_u64().unwrap() as usize,
                            hit["end_byte"].as_u64().unwrap() as usize,
                            hit["start_line"].as_u64().unwrap() as u32,
                            hit["start_character"].as_u64().unwrap() as u32,
                            hit["end_character"].as_u64().unwrap() as u32,
                        ));
                    }
                }
                cursor = page["next_cursor"].as_str().map(str::to_string);
                if cursor.is_none() {
                    break;
                }
                assert!(pages < 200, "sparse cursor did not terminate");
            }
            let expected_pages = (line_count + 1).div_ceil(31);
            assert_eq!(
                pages, expected_pages,
                "lines={line_count} head={rare_at_head}"
            );
            assert_eq!(
                collected, expected,
                "lines={line_count} head={rare_at_head}"
            );

            // After the first page's full evaluation + one-time probes, sparse
            // `rare` is stored as Next/Exhausted in contributor_states and is
            // never rescanned across the remaining pages; each resumed page
            // only scans the chain occurrences it consumes.
            let line_len = HOT_LINE.len();
            let resumed = &works[1..];
            assert!(!resumed.is_empty());
            assert!(
                resumed
                    .iter()
                    .all(|work| work.evaluator_bytes <= 40 * line_len),
                "lines={line_count} head={rare_at_head} resumed evaluator bytes: {:?}",
                resumed
                    .iter()
                    .map(|work| work.evaluator_bytes)
                    .collect::<Vec<_>>()
            );
            assert!(works[0].evaluator_bytes >= text.len());
            assert!(
                resumed[resumed.len() - 1].evaluator_bytes < works[0].evaluator_bytes / 2,
                "deep page must not pay the first-probe cost"
            );
            assert!(resumed.iter().all(|work| work.generated_hits <= 32));
        }
    }

    #[test]
    fn search_ast_mid_file_resume_preserves_overlaps_multiline_and_compound_truth() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        // same-start different-end: aa hits (0,2),(2,4); aaa hit (0,3).
        std::fs::write(root.path().join("overlap.c"), "aaaaa\n").unwrap();
        // Multi-line literal phrase spans a line break.
        std::fs::write(root.path().join("multi.c"), "aa\nbeta aa\nbeta\n").unwrap();
        // alpha occurs before the page cursor, beta after it: suffix-only AST
        // evaluation would lose beta, so cursor context must preserve truth.
        std::fs::write(
            root.path().join("compound.c"),
            "alpha beta\nbeta alpha\nbeta\n",
        )
        .unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let snapshot = searcher.snapshot_id().to_string();

        let collect_pages = |q: &str, limit: usize, cursor: &mut Option<String>| {
            let mut collected = Vec::new();
            let mut pages = 0usize;
            loop {
                let (page, _) = run_ast_with_work(
                    &searcher,
                    V1SearchAst {
                        q: q.to_string(),
                        snapshot_id: Some(snapshot.clone()),
                        limit: Some(limit),
                        cursor: cursor.clone(),
                    },
                );
                pages += 1;
                for file in page["files"].as_array().unwrap() {
                    let path = file["path"].as_str().unwrap().to_string();
                    for hit in file["hits"].as_array().unwrap() {
                        collected.push((
                            path.clone(),
                            hit["start_byte"].as_u64().unwrap(),
                            hit["end_byte"].as_u64().unwrap(),
                            hit["start_line"].as_u64().unwrap(),
                            hit["start_character"].as_u64().unwrap(),
                            hit["end_line"].as_u64().unwrap(),
                            hit["end_character"].as_u64().unwrap(),
                        ));
                    }
                }
                *cursor = page["next_cursor"].as_str().map(str::to_string);
                if cursor.is_none() {
                    break;
                }
                assert!(pages < 20, "cursor did not terminate");
            }
            collected
        };

        let mut cursor = None;
        let overlap: Vec<_> = collect_pages("aa OR aaa", 1, &mut cursor)
            .into_iter()
            .filter(|item| item.0 == "overlap.c")
            .collect();
        assert_eq!(
            overlap,
            vec![
                ("overlap.c".to_string(), 0, 2, 0, 0, 0, 2),
                ("overlap.c".to_string(), 0, 3, 0, 0, 0, 3),
                ("overlap.c".to_string(), 2, 4, 0, 2, 0, 4),
            ]
        );

        let mut cursor = None;
        let multiline = collect_pages("\"aa\nbeta\"", 1, &mut cursor);
        assert_eq!(
            multiline,
            vec![
                ("multi.c".to_string(), 0, 7, 0, 0, 1, 4),
                ("multi.c".to_string(), 8, 15, 1, 5, 2, 4),
            ]
        );

        let mut cursor = None;
        let compound = collect_pages("alpha AND beta", 2, &mut cursor);
        assert_eq!(
            compound,
            vec![
                ("compound.c".to_string(), 0, 5, 0, 0, 0, 5),
                ("compound.c".to_string(), 6, 10, 0, 6, 0, 10),
                ("compound.c".to_string(), 11, 15, 1, 0, 1, 4),
                ("compound.c".to_string(), 16, 21, 1, 5, 1, 10),
                ("compound.c".to_string(), 22, 26, 2, 0, 2, 4),
            ]
        );
    }

    #[test]
    fn search_ast_oversized_or_empty_file_context_falls_back_without_400() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let mut expected = Vec::new();
        let mut text = String::new();
        for line_index in 0..30u32 {
            let line = "tok line\n";
            let start = text.len();
            expected.push((start, start + 3, line_index, 0u32, 3u32));
            text.push_str(line);
        }
        std::fs::write(root.path().join("tok.c"), &text).unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let snapshot = searcher.snapshot_id().to_string();

        let run = |cursor: Option<String>| {
            let mut work = AstWorkMetrics::default();
            let mut now = || Instant::now();
            v1_search_ast_in_with_clock_work(
                &searcher,
                V1SearchAst {
                    q: "tok".into(),
                    snapshot_id: Some(snapshot.clone()),
                    limit: Some(5),
                    cursor,
                },
                AstPlannerBudget::default(),
                Instant::now().checked_add(Duration::from_secs(5)),
                MAX_AST_SCAN_FILES,
                &mut now,
                &mut work,
            )
            .unwrap_or_else(|error| {
                panic!(
                    "cursor continuation must not be rejected: {} {}",
                    error.code, error.message
                )
            })
        };
        let flatten = |page: &Value, out: &mut Vec<(usize, usize, u32, u32, u32)>| {
            for file in page["files"].as_array().unwrap() {
                for hit in file["hits"].as_array().unwrap() {
                    out.push((
                        hit["start_byte"].as_u64().unwrap() as usize,
                        hit["end_byte"].as_u64().unwrap() as usize,
                        hit["start_line"].as_u64().unwrap() as u32,
                        hit["start_character"].as_u64().unwrap() as u32,
                        hit["end_character"].as_u64().unwrap() as u32,
                    ));
                }
            }
        };

        let Json(first) = run(None);
        let mut first_hits = Vec::new();
        flatten(&first, &mut first_hits);
        let cursor = first["next_cursor"].as_str().unwrap().to_string();
        let mut cursor_value: Value =
            serde_json::from_slice(&ast_hex_decode(&cursor).unwrap()).unwrap();
        assert!(cursor_value["file_context"].is_object(), "{cursor_value}");
        assert_eq!(
            cursor_value["file_context"]["contributing_values"],
            json!(["tok"])
        );

        // Over-limit contributor values (>64 KiB raw): decode must ignore the
        // optimization context and fall back to full-file evaluation.
        cursor_value["file_context"]["contributing_values"] =
            json!(["a".repeat(AST_CURSOR_MAX_CONTRIBUTOR_BYTES + 1024)]);
        let oversized = ast_hex_encode(&serde_json::to_vec(&cursor_value).unwrap());
        assert!(oversized.len() <= AST_CURSOR_MAX_ENCODED_BYTES);
        let mut collected = first_hits.clone();
        let mut next = Some(oversized);
        let mut pages = 1usize;
        while let Some(cursor) = next {
            let Json(page) = run(Some(cursor));
            flatten(&page, &mut collected);
            next = page["next_cursor"].as_str().map(str::to_string);
            pages += 1;
            assert!(pages < 20, "oversized-context cursor did not terminate");
        }
        assert_eq!(pages, 6);
        assert_eq!(collected, expected);

        // Empty contributors are likewise tolerated and fall back safely.
        cursor_value["file_context"]["contributing_values"] = json!([]);
        let empty_context = ast_hex_encode(&serde_json::to_vec(&cursor_value).unwrap());
        let mut collected = first_hits.clone();
        let mut next = Some(empty_context);
        let mut pages = 1usize;
        while let Some(cursor) = next {
            let Json(page) = run(Some(cursor));
            flatten(&page, &mut collected);
            next = page["next_cursor"].as_str().map(str::to_string);
            pages += 1;
            assert!(pages < 20, "empty-context cursor did not terminate");
        }
        assert_eq!(pages, 6);
        assert_eq!(collected, expected);

        // Encoding-side guard: a context that would be ignored on decode is
        // never minted into a cursor.
        let last_item = Some(AstCursorItem::Hit {
            path: "tok.c".into(),
            start_byte: 0,
            end_byte: 3,
        });
        let oversized_context = AstCursorFileContext {
            path: "tok.c".into(),
            contributing_values: vec!["a".repeat(AST_CURSOR_MAX_CONTRIBUTOR_BYTES + 1024)],
            contributor_states: vec![AstContributorState::Exhausted],
            contributor_offsets: Vec::new(),
            resume_start_byte: 0,
            start_line: 0,
            start_character: 0,
        };
        let encoded = build_ast_cursor_with_context(
            &snapshot,
            &"0".repeat(64),
            AST_PLAN_MODE_EXACT,
            &last_item,
            AstCursorResume::At {
                path: "tok.c".into(),
            },
            Some(oversized_context),
        )
        .unwrap();
        let decoded = decode_ast_cursor(&encoded).unwrap();
        assert!(decoded.file_context.is_none());
    }

    fn run_ast_with_ticking_clock(
        searcher: &Searcher,
        snapshot: &str,
        q: &str,
        max_scan_files: usize,
        deadline_offset: Duration,
    ) -> Result<Json<Value>, ApiError> {
        let base = Instant::now();
        let deadline = base.checked_add(deadline_offset);
        let mut tick = 0u64;
        let mut now = || {
            let value = base + Duration::from_secs(tick);
            tick += 1;
            value
        };
        v1_search_ast_in_with_clock(
            searcher,
            V1SearchAst {
                q: q.to_string(),
                snapshot_id: Some(snapshot.to_string()),
                limit: None,
                cursor: None,
            },
            AstPlannerBudget::default(),
            deadline,
            max_scan_files,
            &mut now,
        )
    }

    #[test]
    fn search_ast_deadline_expiring_during_last_evaluation_returns_504_on_both_paths() {
        let (root, idx, snapshot) = build_search_fixture();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();

        // Finite candidates: 5 files. Fake clock ticks once per deadline check:
        // 0 snapshot, 1 compile, 2 plan, 3 chunk, 4..8 each file, 9 final.
        // Deadline at 8.5s passes the last file check (8s) and fails only at
        // the common final check (9s): must be typed 504, not 200 complete.
        let crossing = run_ast_with_ticking_clock(
            &searcher,
            &snapshot,
            "needle",
            10,
            Duration::from_millis(8_500),
        )
        .unwrap_err();
        assert_eq!(crossing.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(crossing.code, "search_deadline_exceeded");
        assert!(crossing.message.contains("deadline exceeded"));

        let Json(ok) = run_ast_with_ticking_clock(
            &searcher,
            &snapshot,
            "needle",
            10,
            Duration::from_secs(100),
        )
        .unwrap();
        assert_eq!(ok["complete"], true);
        assert_eq!(ok["truncated"], false);
        assert_eq!(ok["full_scan"], false);
        assert_eq!(ok["candidate_files"], 5);
        assert_eq!(ok["scanned_files"], 5);
        assert_eq!(ok["files"].as_array().unwrap().len(), 5);

        // Full-scan cap branch: query "a" forces full scan, max_scan=2 stops
        // after 2 of 5 files. Ticks: 0 snapshot, 1 compile, 2 plan, 3 page,
        // 4 file0, 5 file1, 6 final. Deadline at 5.5s passes file1 (5s) and
        // fails the final check (6s): typed 504 instead of a capped 200.
        let cap_crossing =
            run_ast_with_ticking_clock(&searcher, &snapshot, "a", 2, Duration::from_millis(5_500))
                .unwrap_err();
        assert_eq!(cap_crossing.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(cap_crossing.code, "search_deadline_exceeded");

        let Json(cap_ok) =
            run_ast_with_ticking_clock(&searcher, &snapshot, "a", 2, Duration::from_secs(100))
                .unwrap();
        assert_eq!(cap_ok["complete"], false);
        assert_eq!(cap_ok["truncated"], true);
        assert_eq!(cap_ok["partial_reason"], "ast_scan_file_limit_reached");
        assert_eq!(cap_ok["candidate_files"], 5);
        assert_eq!(cap_ok["scanned_files"], 2);
        assert_eq!(cap_ok["full_scan"], true);
    }

    fn test_state_with_static(
        idx: &Path,
        static_dir: Option<PathBuf>,
        workers: usize,
    ) -> Arc<AppState> {
        let pool = xref_index::search::SearcherPool::open(idx, workers).unwrap();
        AppState::with_options(
            pool,
            workers,
            Some(Duration::from_secs(5)),
            false,
            static_dir,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            false,
            false,
            None,
            None,
            None,
        )
    }

    fn build_test_index() -> (tempfile::TempDir, tempfile::TempDir) {
        use xref_index::pipeline::{build_index, IndexOptions};
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int x(void) { return 0; }\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        (root, idx)
    }

    #[tokio::test]
    async fn health_pool_exhaustion_and_overloaded_permit_window_are_honest() {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);

        // Healthy baseline has one idle connection and a free permit.
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["status"], "ok");
        assert_eq!(health["ready"], true);
        assert_eq!(health["failed_checks"], json!([]));
        assert_eq!(health["overloaded"], false);

        // Take the last connection without starting a blocking execution.
        let held = st.pool.clone().acquire().expect("idle connection");
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["status"], "degraded");
        assert_eq!(health["liveness"], "ok");
        assert_eq!(health["readiness"], "degraded");
        assert_eq!(health["ready"], false);
        assert_eq!(health["failed_checks"], json!(["connection_pool"]));
        drop(held);
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["ready"], true);

        // Take the last permit while active_jobs is still zero: overloaded
        // must be true via available_workers == 0.
        let permit = st.sem.clone().acquire_owned().await.unwrap();
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["active_jobs"], 0);
        assert_eq!(health["available_workers"], 0);
        assert_eq!(health["overloaded"], true);
        assert_eq!(health["admission"]["available_permits"], 0);
        drop(permit);
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["overloaded"], false);
        assert_eq!(health["available_workers"], 1);
    }

    #[tokio::test]
    async fn admission_records_never_started_without_execution_duration_samples() {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);
        let held = st.pool.clone().acquire().expect("idle connection");
        let error = run(&st, |_| Ok(())).await.unwrap_err();
        assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
        let stats = st.admission_stats();
        assert_eq!(stats.queue_entries_total, 1);
        assert_eq!(stats.queue_acquired_total, 1);
        assert_eq!(stats.executions_never_started_total, 1);
        assert_eq!(stats.executions_started_total, 0);
        assert_eq!(stats.executions_finished_total, 0);
        assert_eq!(stats.executions_succeeded_total, 0);
        assert_eq!(stats.executions_errored_total, 0);
        assert_eq!(stats.executions_panicked_total, 0);
        assert_eq!(stats.execution_ms_total, 0);
        assert_eq!(stats.execution_ms_max, 0);
        assert_eq!(stats.in_flight_now, 0);
        assert_eq!(stats.available_permits, 1);
        drop(held);
    }

    #[tokio::test]
    async fn admission_records_panic_without_double_counting_and_cleans_gauges() {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);
        let error = run(&st, |_| -> Result<(), ApiError> {
            panic!("intentional worker panic");
        })
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
        let stats = st.admission_stats();
        assert_eq!(stats.executions_started_total, 1);
        assert_eq!(stats.executions_finished_total, 1);
        assert_eq!(stats.executions_succeeded_total, 0);
        assert_eq!(stats.executions_errored_total, 0);
        assert_eq!(stats.executions_panicked_total, 1);
        assert_eq!(stats.executions_never_started_total, 0);
        assert_eq!(stats.executing_now, 0);
        assert_eq!(stats.in_flight_now, 0);
        assert_eq!(stats.available_permits, 1);
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["ready"], true);
        assert_eq!(health["admission"]["executions_panicked_total"], 1);
    }

    async fn assert_store_returned_before_permit_for(outcome: &'static str) {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);
        let (hook_entered_tx, hook_entered_rx) = tokio::sync::oneshot::channel();
        let (release_hook_tx, release_hook_rx) = std::sync::mpsc::channel::<()>();
        let hook_st = Arc::clone(&st);
        let first = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| -> Result<&'static str, ApiError> {
                    let hook_st = Arc::clone(&hook_st);
                    lease_test_hook::install(Box::new(move || {
                        let stats = hook_st.admission_stats();
                        let _ = hook_entered_tx.send((
                            hook_st.pool.available_connections(),
                            stats.available_permits,
                            stats.in_flight_now,
                            stats.executing_now,
                            stats.executions_finished_total,
                        ));
                        let _ = release_hook_rx.recv();
                    }));
                    match outcome {
                        "success" => Ok("first-ok"),
                        "error" => {
                            Err(ApiError::bad_request("intentional typed error".to_string()))
                        }
                        "panic" => panic!("intentional lease panic"),
                        _ => unreachable!("unknown test outcome"),
                    }
                })
                .await
            }
        });

        // At the test hook the pooled store must already be back in the pool
        // while the admission permit and in_flight gauge are still held.
        let observed = tokio::time::timeout(Duration::from_secs(5), hook_entered_rx)
            .await
            .unwrap_or_else(|_| panic!("{outcome}: lease hook timed out"))
            .unwrap_or_else(|_| panic!("{outcome}: lease hook sender dropped"));
        assert_eq!(
            observed,
            (1, 0, 1, 0, 1),
            "{outcome}: expected (idle_store, available_permits, in_flight, executing, finished) \
             after store return and before permit release"
        );

        let second = tokio::spawn({
            let st = Arc::clone(&st);
            async move { run(&st, |_| Ok("second-ok")).await }
        });
        let mut observed_waiting = false;
        for _ in 0..200 {
            if st.admission_stats().waiting_now == 1 {
                observed_waiting = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            observed_waiting,
            "{outcome}: second request must queue until permit release"
        );
        let during = st.admission_stats();
        assert_eq!(during.queue_entries_total, 2, "{outcome}");
        assert_eq!(during.queue_acquired_total, 1, "{outcome}");
        assert_eq!(during.in_flight_now, 1, "{outcome}");
        assert_eq!(during.available_permits, 0, "{outcome}");
        assert_eq!(st.pool.available_connections(), 1, "{outcome}");
        assert!(
            !second.is_finished(),
            "{outcome}: second request was admitted before the permit was released"
        );

        release_hook_tx.send(()).unwrap();
        let first_result = first.await.unwrap();
        match outcome {
            "success" => assert_eq!(first_result.unwrap(), "first-ok"),
            "error" => assert_eq!(first_result.unwrap_err().code, "bad_request"),
            "panic" => {
                let error = first_result.unwrap_err();
                assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
                assert!(error.message.contains("worker failed"), "{error:?}");
            }
            _ => unreachable!("unknown test outcome"),
        }
        assert_eq!(second.await.unwrap().unwrap(), "second-ok");

        let stats = st.admission_stats();
        assert_eq!(stats.queue_entries_total, 2, "{outcome}");
        assert_eq!(stats.queue_acquired_total, 2, "{outcome}");
        assert_eq!(stats.queue_timeouts_total, 0, "{outcome}");
        assert_eq!(stats.executions_started_total, 2, "{outcome}");
        assert_eq!(stats.executions_finished_total, 2, "{outcome}");
        assert_eq!(stats.executions_never_started_total, 0, "{outcome}");
        assert_eq!(stats.executing_now, 0, "{outcome}");
        assert_eq!(stats.in_flight_now, 0, "{outcome}");
        assert_eq!(stats.available_permits, 1, "{outcome}");
        assert_eq!(st.active_jobs.load(Ordering::Relaxed), 0, "{outcome}");
        assert_eq!(st.pool.available_connections(), 1, "{outcome}");
        match outcome {
            "success" => {
                assert_eq!(stats.executions_succeeded_total, 2, "{outcome}");
                assert_eq!(stats.executions_errored_total, 0, "{outcome}");
                assert_eq!(stats.executions_panicked_total, 0, "{outcome}");
            }
            "error" => {
                assert_eq!(stats.executions_succeeded_total, 1, "{outcome}");
                assert_eq!(stats.executions_errored_total, 1, "{outcome}");
                assert_eq!(stats.executions_panicked_total, 0, "{outcome}");
            }
            "panic" => {
                assert_eq!(stats.executions_succeeded_total, 1, "{outcome}");
                assert_eq!(stats.executions_errored_total, 0, "{outcome}");
                assert_eq!(stats.executions_panicked_total, 1, "{outcome}");
            }
            _ => unreachable!("unknown test outcome"),
        }
    }

    #[tokio::test]
    async fn pooled_store_is_returned_before_permit_release_for_success_error_and_panic() {
        for outcome in ["success", "error", "panic"] {
            assert_store_returned_before_permit_for(outcome).await;
        }
    }

    #[tokio::test]
    async fn legacy_permit_before_store_order_deterministically_exposes_no_idle_connection() {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);
        // Reproduce the old ordering at the primitive level: a permit is
        // released while the only pooled store is still held by the previous
        // request. The next admitted request can acquire a permit but gets
        // `None` from the pool, which is the `no idle connection` 500 bug.
        let held_store = st.pool.clone().acquire().expect("idle connection");
        let permit = st.sem.clone().acquire_owned().await.unwrap();
        drop(permit);
        let next_permit = st.sem.clone().acquire_owned().await.unwrap();
        assert!(
            st.pool.clone().acquire().is_none(),
            "legacy permit-before-store ordering must deterministically expose an empty pool"
        );
        drop(held_store);
        let recovered = st.pool.clone().acquire().expect("store returned");
        drop(recovered);
        drop(next_permit);
        assert_eq!(st.admission_stats().available_permits, 1);
    }

    #[tokio::test]
    async fn admission_records_closed_wait_duration_and_cleans_waiting_gauge() {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.unwrap();
        let second = tokio::spawn({
            let st = Arc::clone(&st);
            async move { run(&st, |_| Ok(())).await }
        });
        let mut observed_waiting = false;
        for _ in 0..200 {
            if st.admission_stats().waiting_now == 1 {
                observed_waiting = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(observed_waiting, "second call must be visibly queued");
        tokio::time::sleep(Duration::from_millis(15)).await;
        st.sem.close();
        let closed = second.await.unwrap().unwrap_err();
        assert_eq!(closed.code, "internal");
        let stats = st.admission_stats();
        assert_eq!(stats.queue_closed_total, 1);
        assert!(stats.queue_closed_wait_ms_total >= 1, "{stats:?}");
        assert!(stats.queue_closed_wait_ms_max >= 1, "{stats:?}");
        assert_eq!(stats.waiting_now, 0);
        assert_eq!(stats.in_flight_now, 1);
        release_tx.send(()).unwrap();
        first.await.unwrap().unwrap();
        let stats = st.admission_stats();
        assert_eq!(stats.executions_succeeded_total, 1);
        assert_eq!(stats.in_flight_now, 0);
    }

    #[tokio::test]
    async fn admission_client_disconnect_does_not_cancel_blocking_execution() {
        let (_root, idx) = build_test_index();
        let st = test_state_with_static(idx.path(), None, 1);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let task = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.unwrap();
        task.abort();
        let _ = task.await;
        let stats = st.admission_stats();
        assert_eq!(stats.executing_now, 1);
        assert_eq!(stats.in_flight_now, 1);
        release_tx.send(()).unwrap();
        let mut finished = false;
        for _ in 0..200 {
            let stats = st.admission_stats();
            if stats.executions_finished_total == 1 && stats.in_flight_now == 0 {
                finished = true;
                assert_eq!(stats.executions_succeeded_total, 1);
                assert_eq!(stats.executing_now, 0);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            finished,
            "blocking closure must finish after disconnect: {:?}",
            st.admission_stats()
        );
    }

    #[tokio::test]
    async fn health_readiness_checks_files_and_honors_short_ttl_cache() {
        let (_root, idx) = build_test_index();
        let static_dir = tempfile::tempdir().unwrap();
        std::fs::write(static_dir.path().join("index.html"), "<html></html>").unwrap();
        std::fs::write(static_dir.path().join("build-info.json"), "{}").unwrap();
        let st = test_state_with_static(idx.path(), Some(static_dir.path().to_path_buf()), 2);

        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["status"], "ok", "{health}");
        assert_eq!(health["ready"], true);
        assert_eq!(health["failed_checks"], json!([]));

        // Delete the whole static directory: within TTL the cached disk result
        // stays ready (no repeated stat); after TTL it becomes degraded with
        // both missing static checks listed.
        std::fs::remove_dir_all(static_dir.path()).unwrap();
        let cached = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(
            cached["ready"], true,
            "TTL cache must avoid immediate stat: {cached}"
        );
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let degraded = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(degraded["status"], "degraded");
        assert_eq!(degraded["readiness"], "degraded");
        assert_eq!(degraded["ready"], false);
        assert_eq!(degraded["liveness"], "ok");
        assert_eq!(
            degraded["failed_checks"],
            json!(["static:index.html", "static:build-info.json"])
        );

        // Restore static files and delete a content pack; expiry must reflect
        // the missing pack by id, and restoring it must recover.
        std::fs::create_dir_all(static_dir.path()).unwrap();
        std::fs::write(static_dir.path().join("index.html"), "<html></html>").unwrap();
        std::fs::write(static_dir.path().join("build-info.json"), "{}").unwrap();
        let generation = std::fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let gen_dir = idx.path().join("generations").join(&generation);
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
        let pack = &manifest["content"]["packs"][0];
        let pack_id = pack["id"].as_str().unwrap().to_string();
        let pack_file = pack["file"].as_str().unwrap();
        let pack_gen = pack["generation"].as_str().unwrap_or(&generation);
        let pack_path = idx
            .path()
            .join("generations")
            .join(pack_gen)
            .join(pack_file);
        let pack_bytes = std::fs::read(&pack_path).unwrap();
        std::fs::remove_file(&pack_path).unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let pack_degraded = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(pack_degraded["ready"], false, "{pack_degraded}");
        assert_eq!(
            pack_degraded["failed_checks"],
            json!([format!("content_pack:{pack_id}")])
        );
        // Touch/restore pack with the exact original bytes; after TTL ready.
        std::fs::write(&pack_path, pack_bytes).unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let recovered = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(recovered["ready"], true, "{recovered}");
    }

    #[test]
    fn context_content_type_accepts_json_case_and_parameters_only() {
        assert!(!context_content_type_supported(None));
        assert!(!context_content_type_supported(Some("")));
        assert!(!context_content_type_supported(Some("text/plain")));
        assert!(!context_content_type_supported(Some(
            "application/json-patch+json"
        )));
        assert!(context_content_type_supported(Some("application/json")));
        assert!(context_content_type_supported(Some(
            "Application/JSON; charset=UTF-8"
        )));
        assert!(context_content_type_supported(Some(
            "application/json;charset=utf-8"
        )));
    }

    #[tokio::test]
    async fn context_body_reader_enforces_timeout_and_byte_cap() {
        let slow = axum::body::Body::from_stream(futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok::<Vec<u8>, std::io::Error>(vec![b'{'])
        }));
        let started = Instant::now();
        let err = read_context_body(slow, 1024, Duration::from_millis(30))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, "bad_request");
        assert!(err.message.contains("timed out"));
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "body timeout must not hang the connection"
        );

        let ok = axum::body::Body::from(vec![b'a'; 16]);
        assert_eq!(
            read_context_body(ok, 16, Duration::from_secs(1))
                .await
                .unwrap()
                .len(),
            16
        );
        let too_big = axum::body::Body::from(vec![b'a'; 17]);
        let err = read_context_body(too_big, 16, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(err.code, "request_too_large");
    }

    #[tokio::test]
    async fn context_deadline_returns_typed_partial_and_checks_read_boundaries() {
        let (_root, idx) = build_test_index();
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();
        let p = V1ContextRequest {
            snapshot_id: searcher.snapshot_id().to_string(),
            items: vec![
                ContextItem::File {
                    path: "a.c".into(),
                    start_line: None,
                    end_line: None,
                },
                ContextItem::Xref {
                    path: "a.c".into(),
                    line: 0,
                    character: 0,
                    origin: None,
                },
            ],
        };
        let Json(v) =
            v1_context_in_with_deadline(&searcher, p, Instant::now() - Duration::from_millis(1))
                .unwrap();
        assert_eq!(v["complete"], false);
        assert_eq!(v["limit_status"]["hit"], true);
        assert_eq!(v["limit_status"]["kind"], "deadline");
        assert_eq!(v["limit_status"]["limit"], CONTEXT_BATCH_DEADLINE_MS);
        assert_eq!(v["work"]["items_requested"], 2);
        assert_eq!(v["work"]["successful_items"], 0);
        assert_eq!(v["work"]["failed_items"], 0);
        assert_eq!(v["work"]["skipped_items"], 2);
        assert_eq!(v["work"]["items_processed"], 0);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        for (index, item) in items.iter().enumerate() {
            assert_eq!(item["index"], index);
            assert_eq!(item["ok"], false);
            assert_eq!(item["error"]["code"], "batch_deadline_exceeded");
            assert_eq!(item["error"]["retryable"], true);
            assert_eq!(item["error"]["limit"]["kind"], "deadline");
            assert_eq!(item["error"]["limit"]["limit"], CONTEXT_BATCH_DEADLINE_MS);
        }
        assert_eq!(
            v["response_bytes"].as_u64().unwrap() as usize,
            json_size(&v),
            "response_bytes must equal the serialized response length"
        );

        // Cooperative read-boundary checks return DeadlineExceeded.
        let mut budget = ContextWorkBudget {
            used: 0,
            deadline: Some(Instant::now() - Duration::from_millis(1)),
        };
        let err =
            point_xref_json_budgeted(&searcher, "a.c", 0, 0, None, Some(&mut budget)).unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        let mut budget = ContextWorkBudget {
            used: 0,
            deadline: Some(Instant::now() - Duration::from_millis(1)),
        };
        let err =
            file_window_json_budgeted(&searcher, "a.c", None, None, Some(&mut budget)).unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
    }

    #[test]
    fn context_refs_exact_path_cursor_does_not_bypass_expired_deadline() {
        let (_root, idx) = build_test_index();
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();
        let expired = Instant::now() - Duration::from_millis(1);
        let p = V1ContextRequest {
            snapshot_id: searcher.snapshot_id().to_string(),
            items: vec![ContextItem::Refs {
                symbol_id: 1,
                limit: ContextJsonField::Absent,
                origin: None,
                exact_path: ContextJsonField::Present(Value::String("a.c".into())),
                offset: ContextJsonField::Absent,
                cursor: ContextJsonField::Present(Value::String("refs1:00".into())),
            }],
        };
        let Json(v) = v1_context_in_with_deadline(&searcher, p, expired).unwrap();
        assert_eq!(v["complete"], false, "{v}");
        assert_eq!(v["limit_status"]["hit"], true, "{v}");
        assert_eq!(v["limit_status"]["kind"], "deadline", "{v}");
        assert_eq!(v["work"]["items_processed"], 0, "{v}");
        assert_eq!(v["work"]["skipped_items"], 1, "{v}");
        assert_eq!(v["work"]["file_bytes_read"], 0, "{v}");
        assert_eq!(
            v["items"][0]["error"]["code"], "batch_deadline_exceeded",
            "{v}"
        );
        assert!(v["items"][0].get("data").is_none(), "{v}");

        let absent = ContextJsonField::Absent;
        let exact_path = ContextJsonField::Present(Value::String("a.c".into()));
        let cursor = ContextJsonField::Present(Value::String("refs1:00".into()));
        let mut budget = ContextWorkBudget::with_deadline(expired);
        let err = context_refs_exact_path_item_json(
            &searcher,
            ContextRefsExactPathItem {
                snapshot_id: searcher.snapshot_id(),
                symbol_id: 1,
                limit_field: &absent,
                origin: None,
                exact_path_field: &exact_path,
                offset_field: &absent,
                cursor_field: &cursor,
            },
            &mut budget,
        )
        .unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        assert_eq!(budget.used, 0, "expired cursor item must read no source");
    }

    #[test]
    fn context_search_deadline_and_work_admission_fail_before_any_read() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "needle content\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();

        // An already-expired batch deadline skips the search item without
        // starting any search/render read or charging work bytes.
        let p = V1ContextRequest {
            snapshot_id: searcher.snapshot_id().to_string(),
            items: vec![ContextItem::Search {
                q: "needle".into(),
                limit: None,
                mount: None,
            }],
        };
        let Json(v) =
            v1_context_in_with_deadline(&searcher, p, Instant::now() - Duration::from_millis(1))
                .unwrap();
        assert_eq!(v["complete"], false);
        assert_eq!(v["limit_status"]["kind"], "deadline");
        assert_eq!(v["work"]["search_items_ok"], 0);
        assert_eq!(v["work"]["file_bytes_read"], 0);
        assert_eq!(v["items"][0]["error"]["code"], "batch_deadline_exceeded");
        assert_eq!(v["items"][0]["error"]["retryable"], true);

        // The existing batch deadline entry check precedes even #311
        // item-local strict limit/mount/q validation (zero reads).
        let expired = Instant::now() - Duration::from_millis(1);
        let p_mount = V1ContextRequest {
            snapshot_id: searcher.snapshot_id().to_string(),
            items: vec![ContextItem::Search {
                q: String::new(),
                limit: Some(0),
                mount: Some(String::new()),
            }],
        };
        let Json(expired_mount) = v1_context_in_with_deadline(&searcher, p_mount, expired).unwrap();
        assert_eq!(
            expired_mount["items"][0]["error"]["code"],
            "batch_deadline_exceeded"
        );
        assert_eq!(expired_mount["work"]["file_bytes_read"], 0);

        // Direct expired budget: the search content-read hook rejects before
        // any candidate read and leaves the shared byte count unchanged.
        let mut budget = ContextWorkBudget::with_deadline(expired);
        let err = context_search_item_json(&searcher, "needle", None, None, expired, &mut budget)
            .unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        assert_eq!(budget.used, 0);
        let mut budget = ContextWorkBudget::with_deadline(expired);
        let err = context_search_item_json(&searcher, "", Some(0), Some(""), expired, &mut budget)
            .unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        assert_eq!(budget.used, 0);

        // Exhausted shared work budget: admission rejects before reading even
        // the first candidate file; no bytes are added and no partial data is
        // returned.
        let future = Instant::now() + Duration::from_secs(60);
        let mut budget = ContextWorkBudget::with_deadline(future);
        budget.used = MAX_CONTEXT_WORK_FILE_BYTES;
        let err = context_search_item_json(&searcher, "needle", None, None, future, &mut budget)
            .unwrap_err();
        match err {
            SourceReadError::WorkLimit(used) => {
                assert_eq!(used, MAX_CONTEXT_WORK_FILE_BYTES);
            }
            other => panic!("expected WorkLimit, got {other:?}"),
        }
        assert_eq!(budget.used, MAX_CONTEXT_WORK_FILE_BYTES);

        // Strict limit errors are item-local typed bad_request and perform no
        // source reads.
        let mut budget = ContextWorkBudget::with_deadline(future);
        let err =
            context_search_item_json(&searcher, "needle", Some(201), None, future, &mut budget)
                .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "bad_request");
                assert!(error.message.contains("limit"));
                assert_eq!(budget.used, 0);
            }
            other => panic!("expected Api bad_request, got {other:?}"),
        }
    }

    #[test]
    fn context_search_explicit_mount_parse_and_plain_catalog_error_priority() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "needle content\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();
        let snap = searcher.snapshot_id().to_string();

        let parse = |item: Value| {
            serde_json::from_value::<V1ContextRequest>(json!({
                "snapshot_id": snap,
                "items": [item],
            }))
        };
        // Omitted mount keeps the legacy shape; a present literal string is
        // accepted verbatim (including empty/Unicode/space/+/%) for item-local
        // validation, while null/wrong JSON types and extra fields are
        // request-level parse errors before any item work.
        let V1ContextRequest { items, .. } =
            parse(json!({"kind": "search", "q": "needle"})).unwrap();
        assert!(matches!(&items[0], ContextItem::Search { mount: None, .. }));
        for raw in ["", " z target+100% 中文 空格 ", "a/", "missing"] {
            let V1ContextRequest { items, .. } =
                parse(json!({"kind": "search", "q": "needle", "mount": raw})).unwrap();
            match &items[0] {
                ContextItem::Search { mount, .. } => {
                    assert_eq!(mount.as_deref(), Some(raw));
                }
                _ => panic!("expected search item"),
            }
        }
        for bad in [
            Value::Null,
            json!(1),
            json!(true),
            json!(["a"]),
            json!({"mount": "a"}),
        ] {
            assert!(
                parse(json!({"kind": "search", "q": "needle", "mount": bad})).is_err(),
                "mount {bad} must be request-level rejected"
            );
        }
        for extra in [
            json!({"kind": "search", "q": "needle", "mount": "a", "offset": 1}),
            json!({"kind": "search", "q": "needle", "mount": "a", "cursor": "x"}),
            json!({"kind": "search", "q": "needle", "mount": "a", "snapshot_id": snap}),
            json!({"kind": "search", "q": "needle", "mount": "a", "root": "/tmp"}),
        ] {
            assert!(
                parse(extra.clone()).is_err(),
                "extra field must be request-level rejected: {extra}"
            );
        }

        let future = Instant::now() + Duration::from_secs(60);
        // Explicit scope errors map through the #273/#309 ApiError mapping as
        // item-local typed errors and consume no source reads.
        for (mount, expected_code, expected_fragment) in [
            ("", "bad_request", "mount selector must be a non-empty"),
            ("a/", "bad_request", "mount selector must be a non-empty"),
            (
                "missing",
                "mount_search_catalog_unavailable",
                "no explicit workspace mount catalog",
            ),
        ] {
            let mut budget = ContextWorkBudget::with_deadline(future);
            let err = context_search_item_json(
                &searcher,
                "needle",
                None,
                Some(mount),
                future,
                &mut budget,
            )
            .unwrap_err();
            match err {
                SourceReadError::Api(error) => {
                    assert_eq!(error.code, expected_code, "mount {mount:?}");
                    assert!(error.message.contains(expected_fragment), "{error:?}");
                    assert_eq!(budget.used, 0, "scope errors must read no source");
                }
                other => panic!("expected Api {expected_code} for {mount:?}, got {other:?}"),
            }
        }
        // Actual item-local order: strict limit validation precedes explicit
        // mount selector semantics, which precede query business validation.
        let mut budget = ContextWorkBudget::with_deadline(future);
        let err =
            context_search_item_json(&searcher, "needle", Some(0), Some(""), future, &mut budget)
                .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "bad_request");
                assert!(error.message.contains("limit"), "{error:?}");
                assert!(!error.message.contains("mount"), "{error:?}");
            }
            other => panic!("expected limit bad_request, got {other:?}"),
        }
        let mut budget = ContextWorkBudget::with_deadline(future);
        let err =
            context_search_item_json(&searcher, "", None, Some("missing"), future, &mut budget)
                .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "mount_search_catalog_unavailable");
            }
            other => panic!("expected catalog unavailable, got {other:?}"),
        }
        // Absent mount keeps the legacy eight-field success unchanged.
        let mut budget = ContextWorkBudget::with_deadline(future);
        let data =
            context_search_item_json(&searcher, "needle", None, None, future, &mut budget).unwrap();
        let object = data.as_object().unwrap();
        assert!(!object.contains_key("mount"));
        assert_eq!(object.len(), 8, "{data}");
        assert!(budget.used > 0);
    }

    #[test]
    fn context_symbol_location_deadline_and_real_scan_budget_charge() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let content = "int loc_symbol(void) { return 1; }\n";
        let file_len = content.len() as u64;
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), content).unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();
        let symbol_id: i64 = searcher
            .store()
            .conn()
            .query_row(
                "SELECT id FROM symbols WHERE name='loc_symbol' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();

        // An already-expired batch deadline skips the item without any query
        // or source-byte charge.
        let p = V1ContextRequest {
            snapshot_id: searcher.snapshot_id().to_string(),
            items: vec![ContextItem::SymbolLocation { symbol_id }],
        };
        let Json(v) =
            v1_context_in_with_deadline(&searcher, p, Instant::now() - Duration::from_millis(1))
                .unwrap();
        assert_eq!(v["complete"], false, "{v}");
        assert_eq!(v["limit_status"]["kind"], "deadline", "{v}");
        assert_eq!(v["work"]["symbol_location_items_ok"], 0, "{v}");
        assert_eq!(v["work"]["file_bytes_read"], 0, "{v}");
        assert_eq!(v["work"]["items_processed"], 0, "{v}");
        assert_eq!(v["work"]["skipped_items"], 1, "{v}");
        assert_eq!(
            v["items"][0]["error"]["code"], "batch_deadline_exceeded",
            "{v}"
        );
        assert_eq!(v["items"][0]["error"]["retryable"], true, "{v}");
        assert!(v["items"][0].get("data").is_none(), "{v}");
        assert_eq!(
            v["response_bytes"].as_u64().unwrap() as usize,
            json_size(&v),
            "{v}"
        );

        // Direct expired budget check rejects on entry even for 0/unknown.
        let expired = Instant::now() - Duration::from_millis(1);
        let mut budget = ContextWorkBudget::with_deadline(expired);
        let err =
            context_symbol_location_item_json(&searcher, searcher.snapshot_id(), 0, &mut budget)
                .unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        assert_eq!(budget.used, 0);

        let future = Instant::now() + Duration::from_secs(60);
        // A located lookup really scans the pinned file to build its line
        // index: it is rejected before scanning when the shared work budget
        // is already exhausted, and a fresh budget is charged the actual
        // scanned bytes (not a fabricated metadata-only zero).
        let mut budget = ContextWorkBudget::with_deadline(future);
        budget.used = MAX_CONTEXT_WORK_FILE_BYTES;
        let err = context_symbol_location_item_json(
            &searcher,
            searcher.snapshot_id(),
            symbol_id,
            &mut budget,
        )
        .unwrap_err();
        match err {
            SourceReadError::WorkLimit(used) => {
                assert_eq!(used, MAX_CONTEXT_WORK_FILE_BYTES);
            }
            other => panic!("expected pre-scan WorkLimit, got {other:?}"),
        }
        assert_eq!(budget.used, MAX_CONTEXT_WORK_FILE_BYTES);

        let mut budget = ContextWorkBudget::with_deadline(future);
        let data = context_symbol_location_item_json(
            &searcher,
            searcher.snapshot_id(),
            symbol_id,
            &mut budget,
        )
        .unwrap();
        assert_eq!(data["status"], "located", "{data}");
        assert_eq!(data["symbol_id"], symbol_id, "{data}");
        assert_eq!(
            budget.used, file_len,
            "located symbol_location must charge the real line-index scan bytes"
        );
        assert_eq!(
            data,
            query_symbol_location_json(&searcher, searcher.snapshot_id(), symbol_id).unwrap()
        );

        // Legal i64 <= 0 is item-local bad_request; unknown positive is 404.
        for (bad_id, expected_code) in [
            (0i64, "bad_request"),
            (-1, "bad_request"),
            (i64::MIN, "bad_request"),
        ] {
            let mut budget = ContextWorkBudget::with_deadline(future);
            budget.used = MAX_CONTEXT_WORK_FILE_BYTES;
            let err = context_symbol_location_item_json(
                &searcher,
                searcher.snapshot_id(),
                bad_id,
                &mut budget,
            )
            .unwrap_err();
            match err {
                SourceReadError::Api(error) => {
                    assert_eq!(error.code, expected_code, "{bad_id}: {error:?}");
                    assert_eq!(budget.used, MAX_CONTEXT_WORK_FILE_BYTES);
                }
                other => panic!("expected Api error for {bad_id}, got {other:?}"),
            }
        }
        let mut budget = ContextWorkBudget::with_deadline(future);
        budget.used = MAX_CONTEXT_WORK_FILE_BYTES;
        let err = context_symbol_location_item_json(
            &searcher,
            searcher.snapshot_id(),
            i64::MAX,
            &mut budget,
        )
        .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "not_found", "{error:?}");
                assert_eq!(error.status, StatusCode::NOT_FOUND);
                assert_eq!(budget.used, MAX_CONTEXT_WORK_FILE_BYTES);
            }
            other => panic!("expected not_found, got {other:?}"),
        }
    }

    #[test]
    fn context_relationship_neighborhood_deadline_options_and_zero_source_work() {
        use xref_index::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        // A large source file proves raw neighborhood metadata never charges
        // source read bytes or opens the worktree content.
        std::fs::write(
            root.path().join("a.c"),
            format!("int a(void) {{ return 1; }}\n{}", "// pad\n".repeat(1024)),
        )
        .unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();

        // Expired batch deadline skips the item before any metadata query or
        // source read and never fabricates data/bytes.
        let p = V1ContextRequest {
            snapshot_id: searcher.snapshot_id().to_string(),
            items: vec![ContextItem::RelationshipNeighborhood {
                symbol_id: 1,
                origin: "origin-a".into(),
                direction: "outgoing".into(),
                depth: None,
                max_nodes: None,
                max_edges: None,
                max_output_bytes: None,
            }],
        };
        let Json(v) =
            v1_context_in_with_deadline(&searcher, p, Instant::now() - Duration::from_millis(1))
                .unwrap();
        assert_eq!(v["complete"], false, "{v}");
        assert_eq!(v["limit_status"]["kind"], "deadline", "{v}");
        assert_eq!(v["work"]["relationship_neighborhood_items_ok"], 0, "{v}");
        assert_eq!(v["work"]["file_bytes_read"], 0, "{v}");
        assert_eq!(v["work"]["items_processed"], 0, "{v}");
        assert_eq!(v["work"]["skipped_items"], 1, "{v}");
        assert_eq!(
            v["items"][0]["error"]["code"], "batch_deadline_exceeded",
            "{v}"
        );
        assert_eq!(v["items"][0]["error"]["retryable"], true, "{v}");
        assert!(v["items"][0].get("data").is_none(), "{v}");
        assert_eq!(
            v["response_bytes"].as_u64().unwrap() as usize,
            json_size(&v),
            "{v}"
        );

        // Direct item entry checks deadline before validation/library work.
        let expired = Instant::now() - Duration::from_millis(1);
        let mut budget = ContextWorkBudget::with_deadline(expired);
        let err = context_relationship_neighborhood_item_json(
            &searcher,
            searcher.snapshot_id(),
            1,
            "origin-a",
            "outgoing",
            None,
            None,
            None,
            None,
            &mut budget,
        )
        .unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        assert_eq!(budget.used, 0);

        let future = Instant::now() + Duration::from_secs(60);
        // Item-local typed semantic validation errors never charge source work.
        for (symbol, origin, direction, depth, max_nodes, max_edges, max_output, code) in [
            (
                0i64,
                "origin-a",
                "outgoing",
                None,
                None,
                None,
                None,
                "bad_request",
            ),
            (
                -1,
                "origin-a",
                "outgoing",
                None,
                None,
                None,
                None,
                "bad_request",
            ),
            (1, "", "outgoing", None, None, None, None, "bad_request"),
            (
                1,
                "origin\0a",
                "outgoing",
                None,
                None,
                None,
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "sideways",
                None,
                None,
                None,
                None,
                "bad_request",
            ),
            (1, "origin-a", "", None, None, None, None, "bad_request"),
            (
                1,
                "origin-a",
                "outgoing",
                Some(0),
                None,
                None,
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                Some(3),
                None,
                None,
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                None,
                Some(0),
                None,
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                None,
                Some(65),
                None,
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                None,
                None,
                Some(0),
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                None,
                None,
                Some(101),
                None,
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                None,
                None,
                None,
                Some(0),
                "bad_request",
            ),
            (
                1,
                "origin-a",
                "outgoing",
                None,
                None,
                None,
                Some(262_145),
                "bad_request",
            ),
        ] {
            let mut budget = ContextWorkBudget::with_deadline(future);
            let err = context_relationship_neighborhood_item_json(
                &searcher,
                searcher.snapshot_id(),
                symbol,
                origin,
                direction,
                depth,
                max_nodes,
                max_edges,
                max_output,
                &mut budget,
            )
            .unwrap_err();
            match err {
                SourceReadError::Api(error) => {
                    assert_eq!(
                        error.code, code,
                        "{symbol} {origin:?} {direction:?}: {error:?}"
                    );
                    assert_eq!(budget.used, 0);
                }
                other => panic!("expected typed Api error, got {other:?}"),
            }
        }
        // Unknown positive identity is item-local 404 and also charges no
        // source-file work (metadata-only query).
        let mut budget = ContextWorkBudget::with_deadline(future);
        let err = context_relationship_neighborhood_item_json(
            &searcher,
            searcher.snapshot_id(),
            i64::MAX,
            "origin-a",
            "outgoing",
            None,
            None,
            None,
            None,
            &mut budget,
        )
        .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "not_found", "{error:?}");
                assert_eq!(error.status, StatusCode::NOT_FOUND);
                assert_eq!(budget.used, 0);
            }
            other => panic!("expected not_found, got {other:?}"),
        }

        // Structural parsing: omitted options default to None; explicit null,
        // negative, float, string, out-of-usize and unknown item fields are
        // request-level parse errors (more than 64 bits not representable as
        // u64, and unknown pin/root controls included).
        let parse = |item: Value| -> Result<V1ContextRequest, serde_json::Error> {
            serde_json::from_value(json!({
                "snapshot_id": "gen-a",
                "items": [item]
            }))
        };
        let ok = parse(json!({
            "kind": "relationship_neighborhood",
            "symbol_id": 9223372036854775807i64,
            "origin": " origin raw ",
            "direction": "sideways",
            "depth": 0,
            "max_nodes": 18446744073709551615u64,
            "max_edges": 18446744073709551615u64,
            "max_output_bytes": 18446744073709551615u64
        }))
        .unwrap();
        match &ok.items[0] {
            ContextItem::RelationshipNeighborhood {
                symbol_id,
                origin,
                direction,
                depth,
                max_nodes,
                max_edges,
                max_output_bytes,
            } => {
                assert_eq!(*symbol_id, i64::MAX);
                assert_eq!(origin, " origin raw ");
                assert_eq!(direction, "sideways");
                assert_eq!(*depth, Some(0));
                assert_eq!(*max_nodes, Some(usize::MAX));
                assert_eq!(*max_edges, Some(usize::MAX));
                assert_eq!(*max_output_bytes, Some(usize::MAX));
            }
            _ => panic!("unexpected item"),
        }
        let omitted = parse(json!({
            "kind": "relationship_neighborhood",
            "symbol_id": 1,
            "origin": "o",
            "direction": "outgoing"
        }))
        .unwrap();
        match &omitted.items[0] {
            ContextItem::RelationshipNeighborhood {
                depth,
                max_nodes,
                max_edges,
                max_output_bytes,
                ..
            } => {
                assert_eq!(*depth, None);
                assert_eq!(*max_nodes, None);
                assert_eq!(*max_edges, None);
                assert_eq!(*max_output_bytes, None);
            }
            _ => panic!("unexpected item"),
        }
        for field in ["depth", "max_nodes", "max_edges", "max_output_bytes"] {
            for bad in [
                json!(null),
                json!(-1),
                json!(1.5),
                json!("1"),
                json!(true),
                json!([1]),
                json!({"v": 1}),
            ] {
                let mut item = json!({
                    "kind": "relationship_neighborhood",
                    "symbol_id": 1,
                    "origin": "o",
                    "direction": "outgoing"
                });
                item[field] = bad.clone();
                assert!(parse(item).is_err(), "{field}={bad}");
            }
        }
        for bad in [
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": 1, "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": null, "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": 1}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1.0, "origin": "o", "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": "1", "origin": "o", "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": null, "origin": "o", "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 9223372036854775808u64, "origin": "o", "direction": "outgoing"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": "outgoing", "snapshot_id": "gen-a"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": "outgoing", "root": "/tmp"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": "outgoing", "cursor": "x"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": "outgoing", "pin": "gen-a"}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": "outgoing", "graph": {}}),
            json!({"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "o", "direction": "outgoing", "extra": 1}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn context_symbol_details_deadline_budget_scans_and_zero_source_paths() {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::store::Store;

        let content = "int loc_symbol(void) { return 1; }\n";
        let file_len = content.len() as u64;
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), content).unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let generation = std::fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let db = idx
            .path()
            .join("generations")
            .join(&generation)
            .join("index.sqlite");
        let (symbol_id, invalid_id, no_stored_id) = {
            let store = Store::open_rw(&db).unwrap();
            let conn = store.conn();
            let symbol_id: i64 = conn
                .query_row(
                    "SELECT id FROM symbols WHERE name='loc_symbol' ORDER BY id LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let (file_id, start_byte, end_byte, line, col, end_line, end_col): (
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
            ) = conn
                .query_row(
                    "SELECT file_id,start_byte,end_byte,line,col,end_line,end_col
                     FROM symbol_locations WHERE symbol_id=?1 ORDER BY id LIMIT 1",
                    rusqlite::params![symbol_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .unwrap();
            // Same-item duplicate location row in the same file: one line-index
            // build/charge serves both rows.
            conn.execute(
                "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'declaration','l1','heuristic')",
                rusqlite::params![
                    symbol_id,
                    file_id,
                    start_byte,
                    end_byte,
                    line,
                    col,
                    end_line,
                    end_col
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence,is_local,internal_linkage)
                 VALUES('scip','fixture::invalid_scan',NULL,'c','invalid_scan','function','fixture','heuristic',0,0)",
                [],
            )
            .unwrap();
            let invalid_id = conn.last_insert_rowid();
            // Valid file ownership and byte range, but contradictory stored
            // line/col: line-index scanning happens, then the candidate is
            // invalid and skipped while actual scan bytes remain charged.
            conn.execute(
                "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
                 VALUES(?1,?2,?3,?4,999,999,1000,1,'definition','fixture','exact')",
                rusqlite::params![invalid_id, file_id, start_byte, end_byte],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence,is_local,internal_linkage)
                 VALUES('l1','fixture::no_stored',NULL,'c','no_stored','function','tree-sitter','heuristic',0,0)",
                [],
            )
            .unwrap();
            let no_stored_id = conn.last_insert_rowid();
            (symbol_id, invalid_id, no_stored_id)
        };
        let searcher = Searcher::open(Path::new(""), idx.path()).unwrap();
        let pin = searcher.snapshot_id().to_string();
        let future = Instant::now() + Duration::from_secs(60);

        // Expired batch deadline skips before any query/read and charges zero.
        let expired_request = V1ContextRequest {
            snapshot_id: pin.clone(),
            items: vec![ContextItem::SymbolDetails {
                symbol_id,
                location_limit: None,
                max_output_bytes: None,
                max_source_read_bytes: None,
            }],
        };
        let Json(expired) = v1_context_in_with_deadline(
            &searcher,
            expired_request,
            Instant::now() - Duration::from_millis(1),
        )
        .unwrap();
        assert_eq!(expired["complete"], false, "{expired}");
        assert_eq!(expired["limit_status"]["kind"], "deadline", "{expired}");
        assert_eq!(expired["work"]["symbol_details_items_ok"], 0, "{expired}");
        assert_eq!(expired["work"]["file_bytes_read"], 0, "{expired}");
        assert_eq!(expired["work"]["items_processed"], 0, "{expired}");
        assert_eq!(expired["work"]["skipped_items"], 1, "{expired}");
        assert_eq!(
            expired["items"][0]["error"]["code"], "batch_deadline_exceeded",
            "{expired}"
        );
        let mut expired_budget =
            ContextWorkBudget::with_deadline(Instant::now() - Duration::from_millis(1));
        let err = context_symbol_details_item_json(
            &searcher,
            &pin,
            symbol_id,
            None,
            None,
            None,
            &mut expired_budget,
        )
        .unwrap_err();
        assert!(matches!(err, SourceReadError::DeadlineExceeded));
        assert_eq!(expired_budget.used, 0);

        // Valid item scans the shared-line-index file once (duplicate row in
        // the same item reuses it), charges actual file bytes, and matches GET.
        let mut budget = ContextWorkBudget::with_deadline(future);
        let data = context_symbol_details_item_json(
            &searcher,
            &pin,
            symbol_id,
            None,
            None,
            None,
            &mut budget,
        )
        .unwrap();
        let get_parity = symbol_details_json(
            &searcher
                .symbol_details(&pin, symbol_id, SymbolDetailsOptions::default())
                .unwrap(),
        );
        assert_eq!(data, get_parity);
        assert_eq!(data["locations"].as_array().unwrap().len(), 2, "{data}");
        assert_eq!(data["work"]["line_indexes_built"], 1, "{data}");
        assert_eq!(
            data["work"]["line_index_bytes_scanned"].as_u64().unwrap(),
            file_len,
            "{data}"
        );
        assert_eq!(budget.used, file_len);

        // Cross-item calls do not share line-index cache: the second item
        // re-scans and charges the same file again.
        let second = context_symbol_details_item_json(
            &searcher,
            &pin,
            symbol_id,
            None,
            None,
            None,
            &mut budget,
        )
        .unwrap();
        assert_eq!(second, get_parity);
        assert_eq!(budget.used, 2 * file_len);

        // Invalid candidate that actually built a line index still charges the
        // real scan bytes; the item remains a successful partial result.
        let mut invalid_budget = ContextWorkBudget::with_deadline(future);
        let invalid = context_symbol_details_item_json(
            &searcher,
            &pin,
            invalid_id,
            None,
            None,
            None,
            &mut invalid_budget,
        )
        .unwrap();
        assert_eq!(invalid["locations_status"], "no_readable_location");
        assert!(invalid["locations"].as_array().unwrap().is_empty());
        assert_eq!(invalid["partial"]["reason"], "invalid_location_rows");
        assert_eq!(invalid["work"]["line_indexes_built"], 1, "{invalid}");
        assert_eq!(
            invalid["work"]["line_index_bytes_scanned"]
                .as_u64()
                .unwrap(),
            file_len,
            "{invalid}"
        );
        assert_eq!(invalid_budget.used, file_len);

        // Known no-stored and unknown paths do not scan/charge.
        let mut zero_budget = ContextWorkBudget::with_deadline(future);
        let no_stored = context_symbol_details_item_json(
            &searcher,
            &pin,
            no_stored_id,
            None,
            None,
            None,
            &mut zero_budget,
        )
        .unwrap();
        assert_eq!(no_stored["locations_status"], "no_stored_locations");
        assert_eq!(zero_budget.used, 0);
        let err = context_symbol_details_item_json(
            &searcher,
            &pin,
            i64::MAX,
            None,
            None,
            None,
            &mut zero_budget,
        )
        .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "not_found", "{error:?}");
                assert_eq!(zero_budget.used, 0);
            }
            other => panic!("expected not_found, got {other:?}"),
        }

        // Legal signed i64 <=0 is item-local bad_request with no scan; illegal
        // business option values are item-local bad_request and metadata fit
        // failure keeps its GET error code. None read source.
        for bad_symbol in [0i64, -1, i64::MIN] {
            let mut budget = ContextWorkBudget::with_deadline(future);
            let err = context_symbol_details_item_json(
                &searcher,
                &pin,
                bad_symbol,
                None,
                None,
                None,
                &mut budget,
            )
            .unwrap_err();
            match err {
                SourceReadError::Api(error) => {
                    assert_eq!(error.code, "bad_request");
                    assert_eq!(budget.used, 0);
                }
                other => panic!("expected bad_request for {bad_symbol}, got {other:?}"),
            }
        }
        for (location_limit, max_output, max_source, code) in [
            (Some(0), None, None, "bad_request"),
            (Some(101), None, None, "bad_request"),
            (None, Some(0), None, "bad_request"),
            (None, Some(262_145), None, "bad_request"),
            (None, None, Some(0), "bad_request"),
            (None, None, Some(67_108_865), "bad_request"),
        ] {
            let mut budget = ContextWorkBudget::with_deadline(future);
            let err = context_symbol_details_item_json(
                &searcher,
                &pin,
                symbol_id,
                location_limit,
                max_output,
                max_source,
                &mut budget,
            )
            .unwrap_err();
            match err {
                SourceReadError::Api(error) => {
                    assert_eq!(error.code, code);
                    assert_eq!(budget.used, 0);
                }
                other => panic!("expected {code}, got {other:?}"),
            }
        }
        let mut meta_budget = ContextWorkBudget::with_deadline(future);
        let err = context_symbol_details_item_json(
            &searcher,
            &pin,
            no_stored_id,
            None,
            Some(1),
            None,
            &mut meta_budget,
        )
        .unwrap_err();
        match err {
            SourceReadError::Api(error) => {
                assert_eq!(error.code, "symbol_details_output_byte_budget_too_small");
                assert_eq!(meta_budget.used, 0);
            }
            other => panic!("expected output budget error, got {other:?}"),
        }

        // Internal item source cap yields a successful partial (not a batch
        // error) and rejects before external batch admission/charging.
        let mut partial_budget = ContextWorkBudget::with_deadline(future);
        let partial = context_symbol_details_item_json(
            &searcher,
            &pin,
            symbol_id,
            None,
            None,
            Some(1),
            &mut partial_budget,
        )
        .unwrap();
        assert_eq!(partial["partial"]["reason"], "source_read_budget");
        assert!(partial["locations"].as_array().unwrap().is_empty());
        assert_eq!(partial_budget.used, 0);

        // A 64 MiB item cap can never bypass the outer batch 8 MiB admission.
        let mut exhausted_budget = ContextWorkBudget::with_deadline(future);
        exhausted_budget.used = MAX_CONTEXT_WORK_FILE_BYTES - 1;
        let err = context_symbol_details_item_json(
            &searcher,
            &pin,
            symbol_id,
            None,
            None,
            Some(MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES as usize),
            &mut exhausted_budget,
        )
        .unwrap_err();
        match err {
            SourceReadError::WorkLimit(used) => {
                assert_eq!(used, MAX_CONTEXT_WORK_FILE_BYTES - 1);
                assert_eq!(exhausted_budget.used, MAX_CONTEXT_WORK_FILE_BYTES - 1);
            }
            other => panic!("expected WorkLimit, got {other:?}"),
        }

        // Structural request parsing: omitted options -> None; wire range
        // values including >2^53 and semantically out-of-range business values
        // parse so HTTP can return item-local errors; null/negative/float/
        // string/unknown fields/pin/root/cursor are request-level parse errors.
        let parse = |item: Value| -> Result<V1ContextRequest, serde_json::Error> {
            serde_json::from_value(json!({
                "snapshot_id": "gen-a",
                "items": [item]
            }))
        };
        let ok = parse(json!({
            "kind": "symbol_details",
            "symbol_id": 9_007_199_254_740_995i64,
            "location_limit": 0,
            "max_output_bytes": 18446744073709551615u64,
            "max_source_read_bytes": 18446744073709551615u64
        }))
        .unwrap();
        match &ok.items[0] {
            ContextItem::SymbolDetails {
                symbol_id,
                location_limit,
                max_output_bytes,
                max_source_read_bytes,
            } => {
                assert_eq!(*symbol_id, 9_007_199_254_740_995i64);
                assert_eq!(*location_limit, Some(0));
                assert_eq!(*max_output_bytes, Some(usize::MAX));
                assert_eq!(*max_source_read_bytes, Some(usize::MAX));
            }
            _ => panic!("unexpected item"),
        }
        let omitted = parse(json!({"kind": "symbol_details", "symbol_id": 1})).unwrap();
        match &omitted.items[0] {
            ContextItem::SymbolDetails {
                location_limit,
                max_output_bytes,
                max_source_read_bytes,
                ..
            } => {
                assert_eq!(*location_limit, None);
                assert_eq!(*max_output_bytes, None);
                assert_eq!(*max_source_read_bytes, None);
            }
            _ => panic!("unexpected item"),
        }
        let huge = serde_json::from_str::<Value>("18446744073709551616").unwrap();
        for field in [
            "location_limit",
            "max_output_bytes",
            "max_source_read_bytes",
        ] {
            for bad in [
                json!(null),
                json!(-1),
                json!(1.5),
                json!("1"),
                json!(true),
                json!([1]),
                json!({"v": 1}),
                huge.clone(),
            ] {
                let mut item = json!({"kind": "symbol_details", "symbol_id": 1});
                item[field] = bad.clone();
                assert!(parse(item).is_err(), "{field}={bad}");
            }
        }
        for bad in [
            json!({"kind": "symbol_details"}),
            json!({"kind": "symbol_details", "symbol_id": null}),
            json!({"kind": "symbol_details", "symbol_id": 1.0}),
            json!({"kind": "symbol_details", "symbol_id": "1"}),
            json!({"kind": "symbol_details", "symbol_id": true}),
            json!({"kind": "symbol_details", "symbol_id": 9223372036854775808u64}),
            json!({"kind": "symbol_details", "symbol_id": 1, "snapshot_id": "gen-a"}),
            json!({"kind": "symbol_details", "symbol_id": 1, "root": "/tmp"}),
            json!({"kind": "symbol_details", "symbol_id": 1, "cursor": "x"}),
            json!({"kind": "symbol_details", "symbol_id": 1, "pin": "gen-a"}),
            json!({"kind": "symbol_details", "symbol_id": 1, "path": "a.c"}),
            json!({"kind": "symbol_details", "symbol_id": 1, "extra": 1}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn paged_offset_rejects_values_past_the_limit() {
        assert_eq!(paged_offset(None).ok(), Some(0));
        assert_eq!(paged_offset(Some(0)).ok(), Some(0));
        assert_eq!(paged_offset(Some(MAX_OFFSET)).ok(), Some(MAX_OFFSET));
        // Clamping would silently repeat the last page: reject instead.
        assert!(paged_offset(Some(MAX_OFFSET + 1)).is_err());
    }

    #[test]
    fn next_page_never_exceeds_the_offset_limit() {
        // Normal pages.
        assert_eq!(next_page(0, 100, true), json!(100));
        // The last page that still starts within the limit.
        assert_eq!(next_page(MAX_OFFSET - 100, 100, true), json!(MAX_OFFSET));
        // More data exists, but the next token would be clamped back to the
        // same page: never hand it out.
        assert_eq!(next_page(MAX_OFFSET - 50, 100, true), Value::Null);
        // Empty pages can never make progress.
        assert_eq!(next_page(0, 0, true), Value::Null);
        assert_eq!(next_page(0, 10, false), Value::Null);
    }

    #[tokio::test]
    async fn basename_prefix_error_mapping_splits_400_409_and_500() {
        let invalid_limit = basename_prefix_api_error(BasenamePrefixQueryError::InvalidLimit {
            limit: 0,
            max: MAX_BASENAME_LIMIT,
        });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_prefix = basename_prefix_api_error(BasenamePrefixQueryError::InvalidPrefix {
            message: "bad prefix".to_string(),
        });
        assert_eq!(invalid_prefix.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_prefix.code, "bad_request");
        let mismatch = basename_prefix_api_error(BasenamePrefixQueryError::SnapshotMismatch {
            requested: "pin-A".to_string(),
            loaded: "pin-B".to_string(),
        });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let missing =
            basename_prefix_api_error(BasenamePrefixQueryError::MissingMetadata { file_id: 42 });
        assert_eq!(missing.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(missing.code, "internal");
        assert!(missing.message.contains("missing"));
        let response = missing.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("files").is_none());
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("snapshot metadata is missing"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn symbol_name_prefix_error_mapping_splits_400_409_and_sanitized_500() {
        let invalid_limit = symbol_name_prefix_api_error(SymbolPrefixQueryError::InvalidLimit {
            limit: 0,
            max: 100,
        });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_prefix = symbol_name_prefix_api_error(SymbolPrefixQueryError::InvalidPrefix {
            message: "empty".to_string(),
        });
        assert_eq!(invalid_prefix.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_prefix.code, "bad_request");
        let mismatch = symbol_name_prefix_api_error(SymbolPrefixQueryError::SnapshotMismatch {
            requested: "pin-A".to_string(),
            loaded: "pin-B".to_string(),
        });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let storage = symbol_name_prefix_api_error(SymbolPrefixQueryError::Storage {
            message: "SELECT name FROM symbols failed near /private/index.sqlite secret-token"
                .to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert!(!storage.message.contains("SELECT"));
        assert!(!storage.message.contains("private"));
        assert!(!storage.message.contains("secret-token"));
        let response = storage.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
        assert!(body.get("work").is_none());
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("SELECT"), "{body}");
        assert!(!error.contains("private"), "{body}");
        assert!(!error.contains("secret-token"), "{body}");
    }

    #[tokio::test]
    async fn symbol_name_prefix_pages_error_mapping_invariants_and_sanitized_cap() {
        use xref_index::search::{
            SymbolPrefixEntry, SymbolPrefixPageWork, SYMBOL_PREFIX_PAGE_ALGORITHM,
        };

        let invalid_limit =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::InvalidLimit {
                limit: 0,
                max: 100,
            });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_prefix =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::InvalidPrefix {
                message: "empty".to_string(),
            });
        assert_eq!(invalid_prefix.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_prefix.code, "bad_request");
        let mismatch =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::SnapshotMismatch {
                requested: "pin-A".to_string(),
                loaded: "pin-B".to_string(),
            });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let invalid_cursor =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::InvalidCursor {
                reason: "bad".to_string(),
            });
        assert_eq!(invalid_cursor.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_cursor.code, "invalid_cursor");
        let invalid_key =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::InvalidCursorKey {
                reason: "unknown id".to_string(),
            });
        assert_eq!(invalid_key.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_key.code, "invalid_cursor");
        let too_large_cursor =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::CursorTooLarge {
                length: 4097,
                max: 4096,
            });
        assert_eq!(too_large_cursor.status, StatusCode::BAD_REQUEST);
        assert_eq!(too_large_cursor.code, "invalid_cursor");
        let wrong_version =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::UnsupportedCursorVersion {
                version: "spp2".to_string(),
            });
        assert_eq!(wrong_version.status, StatusCode::BAD_REQUEST);
        assert_eq!(wrong_version.code, "unsupported_cursor_version");
        let cursor_pin =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::CursorSnapshotMismatch {
                requested: "pin-A".to_string(),
                loaded: "pin-B".to_string(),
            });
        assert_eq!(cursor_pin.status, StatusCode::CONFLICT);
        assert_eq!(cursor_pin.code, "snapshot_mismatch");
        assert!(cursor_pin.message.contains("cursor"));
        let cursor_prefix =
            symbol_name_prefix_pages_api_error(SymbolPrefixPageError::CursorPrefixMismatch);
        assert_eq!(cursor_prefix.status, StatusCode::CONFLICT);
        assert_eq!(cursor_prefix.code, "cursor_prefix_mismatch");
        let storage = symbol_name_prefix_pages_api_error(SymbolPrefixPageError::Storage {
            message: "SELECT name FROM symbols failed near /private/index.sqlite secret-token"
                .to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert!(!storage.message.contains("SELECT"));
        assert!(!storage.message.contains("private"));
        assert!(!storage.message.contains("secret-token"));
        let response = storage.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
        assert!(body.get("next_cursor").is_none());
        assert!(body.get("work").is_none());
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("SELECT"), "{body}");
        assert!(!error.contains("private"), "{body}");
        assert!(!error.contains("secret-token"), "{body}");

        // Cursor echo guard compares bytes only; equal input/next is internal,
        // any different/null transition is legal.
        for (input, next) in [
            (Some("spp1.a"), Some("spp1.a")),
            (None, Some("spp1.a")),
            (Some("spp1.a"), Some("spp1.b")),
        ] {
            let result = symbol_name_prefix_pages_ensure_advancing_cursor(input, next);
            if input == next {
                let error = result.unwrap_err();
                assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
                assert_eq!(error.code, "internal");
            } else {
                assert!(result.is_ok(), "{input:?} -> {next:?}");
            }
        }
        assert!(symbol_name_prefix_pages_ensure_advancing_cursor(Some("spp1.a"), None).is_ok());

        fn work(
            limit: usize,
            entries: usize,
            candidates: usize,
            continuation: bool,
        ) -> SymbolPrefixPageWork {
            SymbolPrefixPageWork {
                algorithm: SYMBOL_PREFIX_PAGE_ALGORITHM,
                cursor_version: SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
                limit,
                continuation,
                cursor_key_lookup_probes: usize::from(continuation),
                cursor_key_lookup_rows_accessed: usize::from(continuation),
                cursor_key_lookup_sqlite_vm_steps: usize::from(continuation),
                same_name_seek_probes: usize::from(continuation),
                same_name_rows_accessed: if continuation {
                    entries + usize::from(candidates > entries)
                } else {
                    0
                },
                same_name_sqlite_vm_steps: usize::from(continuation),
                range_seek_probes: usize::from(
                    !continuation || candidates > entries && candidates > 0,
                ),
                range_rows_accessed: if continuation {
                    usize::from(candidates > entries)
                } else {
                    entries
                },
                range_sqlite_vm_steps: 1,
                candidate_rows_accessed: candidates,
                entries_returned: entries,
                sqlite_vm_steps: 2,
            }
        }
        fn entry(id: i64, name: &str) -> SymbolPrefixEntry {
            SymbolPrefixEntry {
                symbol_id: id,
                name: name.to_string(),
                scheme: "l1".to_string(),
                kind: "function".to_string(),
                lang: "c".to_string(),
                container: None,
            }
        }
        let valid_truncated = SymbolPrefixPage {
            snapshot_id: "gen-x".to_string(),
            prefix: "a".to_string(),
            limit: 1,
            entries: vec![entry(1, "a")],
            outcome: SymbolPrefixPageOutcome::Truncated,
            next_cursor: Some("spp1.next".to_string()),
            work: work(1, 1, 2, false),
        };
        let bytes = symbol_name_prefix_pages_response_bytes(&valid_truncated, false, None).unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(payload.as_object().unwrap().len(), 9);
        assert_eq!(payload["outcome"], "truncated");
        assert_eq!(payload["global_no_match"], false);
        assert_eq!(payload["work"].as_object().unwrap().len(), 16);
        assert_eq!(payload["entries"][0]["symbol_id"], 1);

        let valid_exhausted = SymbolPrefixPage {
            snapshot_id: "gen-x".to_string(),
            prefix: "a".to_string(),
            limit: 7,
            entries: vec![],
            outcome: SymbolPrefixPageOutcome::Exhausted,
            next_cursor: None,
            work: work(7, 0, 0, false),
        };
        let bytes = symbol_name_prefix_pages_response_bytes(&valid_exhausted, false, None).unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(payload["global_no_match"], true);
        let valid_tail = SymbolPrefixPage {
            work: work(7, 0, 0, true),
            ..valid_exhausted.clone()
        };
        let bytes =
            symbol_name_prefix_pages_response_bytes(&valid_tail, true, Some("spp1.in")).unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(payload["global_no_match"], false);
        assert_eq!(payload["continuation"], true);

        // Fail-closed adapter invariants: next_cursor <-> truncated, truncated
        // requires exactly limit entries, candidate rows K+1 only truncated,
        // work counters echo the page; inconsistencies are internal 500.
        let invalid_pages: Vec<(&str, SymbolPrefixPage, bool, Option<&str>)> = vec![
            (
                "exhausted with cursor",
                SymbolPrefixPage {
                    outcome: SymbolPrefixPageOutcome::Exhausted,
                    next_cursor: Some("spp1.x".to_string()),
                    ..valid_truncated.clone()
                },
                false,
                None,
            ),
            (
                "truncated without cursor",
                SymbolPrefixPage {
                    next_cursor: None,
                    ..valid_truncated.clone()
                },
                false,
                None,
            ),
            (
                "truncated fewer than limit entries",
                SymbolPrefixPage {
                    limit: 2,
                    entries: vec![entry(1, "a")],
                    work: work(2, 1, 3, false),
                    ..valid_truncated.clone()
                },
                false,
                None,
            ),
            (
                "truncated candidate rows not K+1",
                SymbolPrefixPage {
                    work: SymbolPrefixPageWork {
                        candidate_rows_accessed: 1,
                        entries_returned: 1,
                        ..work(1, 1, 2, false)
                    },
                    ..valid_truncated.clone()
                },
                false,
                None,
            ),
            (
                "work entries mismatch",
                SymbolPrefixPage {
                    work: SymbolPrefixPageWork {
                        entries_returned: 0,
                        ..work(1, 1, 2, false)
                    },
                    ..valid_truncated.clone()
                },
                false,
                None,
            ),
            (
                "work continuation mismatch",
                SymbolPrefixPage {
                    work: SymbolPrefixPageWork {
                        continuation: true,
                        ..work(1, 1, 2, false)
                    },
                    ..valid_truncated.clone()
                },
                false,
                None,
            ),
        ];
        for (label, page, continuation, input) in invalid_pages {
            let error = symbol_name_prefix_pages_response_bytes(&page, continuation, input)
                .expect_err(label);
            assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR, "{label}");
            assert_eq!(error.code, "internal", "{label}");
        }
        let echo =
            symbol_name_prefix_pages_response_bytes(&valid_truncated, true, Some("spp1.next"))
                .unwrap_err();
        assert_eq!(echo.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(echo.code, "internal");

        // Fixed 2 MiB serialized response cap: 413 response_too_large with a
        // closed sanitized error envelope (no entries/work/next_cursor, no
        // partial page).
        let huge = SymbolPrefixPage {
            snapshot_id: "gen-x".to_string(),
            prefix: "a".to_string(),
            limit: 1,
            entries: vec![entry(1, &format!("a{}", "x".repeat(2_200_000)))],
            outcome: SymbolPrefixPageOutcome::Exhausted,
            next_cursor: None,
            work: work(1, 1, 1, false),
        };
        let error = symbol_name_prefix_pages_response_bytes(&huge, false, None).unwrap_err();
        assert_eq!(error.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(error.code, "response_too_large");
        assert!(error
            .message
            .contains("symbol name prefix page response exceeds the fixed limit of 2097152 bytes"));
        let response = error.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body.as_object().unwrap().len(), 3);
        assert_eq!(body["code"], "response_too_large");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
        assert!(body.get("next_cursor").is_none());
        assert!(body.get("work").is_none());
    }

    #[tokio::test]
    async fn symbol_name_substring_error_mapping_splits_400_409_and_sanitized_500() {
        let invalid_limit =
            symbol_name_substring_api_error(SymbolSubstringQueryError::InvalidLimit {
                limit: 0,
                max: 100,
            });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_substring =
            symbol_name_substring_api_error(SymbolSubstringQueryError::InvalidSubstring {
                message: "empty".to_string(),
            });
        assert_eq!(invalid_substring.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_substring.code, "bad_request");
        let mismatch =
            symbol_name_substring_api_error(SymbolSubstringQueryError::SnapshotMismatch {
                requested: "pin-A".to_string(),
                loaded: "pin-B".to_string(),
            });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let storage = symbol_name_substring_api_error(SymbolSubstringQueryError::Storage {
            message: "SELECT name FROM symbols failed near /private/index.sqlite secret-token"
                .to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert!(!storage.message.contains("SELECT"));
        assert!(!storage.message.contains("private"));
        assert!(!storage.message.contains("secret-token"));
        let response = storage.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
        assert!(body.get("outcome").is_none());
        assert!(body.get("work").is_none());
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("SELECT"), "{body}");
        assert!(!error.contains("private"), "{body}");
        assert!(!error.contains("secret-token"), "{body}");
        assert_eq!(
            symbol_name_substring_outcome_str(SymbolSubstringOutcome::Complete),
            "complete"
        );
        assert_eq!(
            symbol_name_substring_outcome_str(SymbolSubstringOutcome::Truncated),
            "truncated"
        );
        assert_eq!(
            symbol_name_substring_outcome_str(SymbolSubstringOutcome::BudgetExhausted),
            "budget_exhausted"
        );
    }

    #[tokio::test]
    async fn symbol_name_qualified_error_mapping_splits_400_409_and_sanitized_500() {
        let invalid_limit =
            symbol_name_qualified_api_error(SymbolQualifiedQueryError::InvalidLimit {
                limit: 0,
                max: 100,
            });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_container =
            symbol_name_qualified_api_error(SymbolQualifiedQueryError::InvalidContainer {
                message: "empty".to_string(),
            });
        assert_eq!(invalid_container.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_container.code, "bad_request");
        let invalid_name =
            symbol_name_qualified_api_error(SymbolQualifiedQueryError::InvalidSymbolName {
                message: "empty".to_string(),
            });
        assert_eq!(invalid_name.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_name.code, "bad_request");
        let mismatch =
            symbol_name_qualified_api_error(SymbolQualifiedQueryError::SnapshotMismatch {
                requested: "pin-A".to_string(),
                loaded: "pin-B".to_string(),
            });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let storage = symbol_name_qualified_api_error(SymbolQualifiedQueryError::Storage {
            message: "SELECT name FROM symbols failed near /private/index.sqlite secret-token"
                .to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert!(!storage.message.contains("SELECT"));
        assert!(!storage.message.contains("private"));
        assert!(!storage.message.contains("secret-token"));
        let response = storage.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
        assert!(body.get("outcome").is_none());
        assert!(body.get("work").is_none());
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("SELECT"), "{body}");
        assert!(!error.contains("private"), "{body}");
        assert!(!error.contains("secret-token"), "{body}");
        assert_eq!(
            symbol_name_qualified_outcome_str(SymbolQualifiedOutcome::Complete),
            "complete"
        );
        assert_eq!(
            symbol_name_qualified_outcome_str(SymbolQualifiedOutcome::Truncated),
            "truncated"
        );
        assert_eq!(
            symbol_name_qualified_outcome_str(SymbolQualifiedOutcome::BudgetExhausted),
            "budget_exhausted"
        );
        assert_eq!(
            symbol_name_qualified_outcome_str(SymbolQualifiedOutcome::MissingQualificationMetadata),
            "missing_qualification_metadata"
        );
    }

    #[tokio::test]
    async fn tree_descendants_error_mapping_splits_400_and_409() {
        let invalid_limit =
            tree_descendants_api_error(DirectoryDescendantQueryError::InvalidLimit {
                limit: 0,
                max: 100,
            });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_dir =
            tree_descendants_api_error(DirectoryDescendantQueryError::InvalidDirectory {
                message: "bad".to_string(),
            });
        assert_eq!(invalid_dir.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_dir.code, "bad_request");
        let mismatch =
            tree_descendants_api_error(DirectoryDescendantQueryError::SnapshotMismatch {
                requested: "pin-A".to_string(),
                loaded: "pin-B".to_string(),
            });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
    }

    #[tokio::test]
    async fn symbol_details_error_mapping_splits_400_404_409_metadata_and_sanitized_500() {
        let unknown = symbol_details_api_error(SymbolDetailsQueryError::UnknownSymbol {
            snapshot_id: "pin-A".to_string(),
            symbol_id: 42,
        });
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);
        assert_eq!(unknown.code, "not_found");
        assert!(unknown.message.contains("42"));
        let mismatch = symbol_details_api_error(SymbolDetailsQueryError::SnapshotMismatch {
            requested: "pin-A".to_string(),
            loaded: "pin-B".to_string(),
        });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        for error in [
            SymbolDetailsQueryError::InvalidLocationLimit { value: 0, max: 100 },
            SymbolDetailsQueryError::InvalidMaxOutputBytes {
                value: 0,
                max: 262144,
            },
            SymbolDetailsQueryError::InvalidMaxSourceReadBytes {
                value: 0,
                max: 67_108_864,
            },
        ] {
            let mapped = symbol_details_api_error(error);
            assert_eq!(mapped.status, StatusCode::BAD_REQUEST);
            assert_eq!(mapped.code, "bad_request");
        }
        let metadata =
            symbol_details_api_error(SymbolDetailsQueryError::OutputByteBudgetTooSmall {
                required_bytes: 300_000,
                limit: 262_144,
            });
        assert_eq!(metadata.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(metadata.code, "symbol_details_output_byte_budget_too_small");
        assert!(!metadata.message.contains("300000"));
        assert!(!metadata.message.contains("SELECT"));
        let metadata_response = metadata.into_response();
        let metadata_bytes = axum::body::to_bytes(metadata_response.into_body(), 4096)
            .await
            .unwrap();
        let metadata_body: Value = serde_json::from_slice(&metadata_bytes).unwrap();
        assert_eq!(
            metadata_body["code"],
            "symbol_details_output_byte_budget_too_small"
        );
        assert_eq!(metadata_body["retryable"], false);
        assert!(metadata_body.get("symbol_id").is_none());
        assert!(metadata_body.get("locations").is_none());
        assert!(metadata_body.get("work").is_none());
        let storage = symbol_details_api_error(SymbolDetailsQueryError::Storage {
            message: "SELECT name FROM symbols failed at /private/index.sqlite token-xyz"
                .to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        for forbidden in ["SELECT", "private", "token-xyz", "index.sqlite"] {
            assert!(!storage.message.contains(forbidden));
        }
        let response = storage.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("status").is_none());
        assert!(body.get("locations").is_none());
        assert!(body.get("work").is_none());
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("SELECT"), "{body}");
        assert!(!error.contains("private"), "{body}");
        assert!(!error.contains("token-xyz"), "{body}");
    }

    #[tokio::test]
    async fn symbol_details_uses_shared_admission_queue_timeout_and_recovers() {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int x(void) { return 0; }\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let snapshot = pool.snapshot_id().to_string();
        let st = AppState::with_timeout(pool, 1, Duration::from_millis(30));
        let app = Router::new()
            .route(
                SYMBOL_DETAILS_ENDPOINT,
                get(v1_symbols_details).head(v1_symbols_details_head_not_allowed),
            )
            .with_state(Arc::clone(&st));

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.expect("holder entered worker");

        let uri = format!("{SYMBOL_DETAILS_ENDPOINT}?snapshot_id={snapshot}&symbol_id=1");
        let (status, body) = router_response(&app, &uri).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["code"], "busy");
        assert_eq!(body["retryable"], true);
        assert_eq!(st.admission_stats().queue_timeouts_total, 1);
        assert_eq!(st.admission_stats().executions_started_total, 1);
        assert_eq!(st.admission_stats().queue_entries_total, 2);

        // Invalid strict-query requests are rejected before admission and
        // therefore remain 400 even while the sole worker is occupied.
        let (status, body) = router_response(
            &app,
            &format!("{SYMBOL_DETAILS_ENDPOINT}?snapshot_id={snapshot}&symbol_id=1&limit=1"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], "bad_request");
        assert_eq!(st.admission_stats().queue_entries_total, 2);

        release_tx.send(()).unwrap();
        holder.await.unwrap().unwrap();
        let (status, body) = router_response(&app, &uri).await;
        assert!(
            matches!(status, StatusCode::OK | StatusCode::NOT_FOUND),
            "{status}: {body}"
        );
        assert_eq!(st.admission_stats().waiting_now, 0);
        assert_eq!(st.admission_stats().executing_now, 0);
        assert_eq!(st.admission_stats().in_flight_now, 0);
        assert_eq!(st.admission_stats().queue_entries_total, 3);
    }

    #[tokio::test]
    async fn relationship_neighborhood_uses_shared_admission_queue_timeout_and_recovers() {
        use tower::ServiceExt;
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int x() { return 0; }\n").unwrap();
        let idx = tempfile::tempdir().unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let pool_handle = std::sync::Arc::clone(&pool);
        let snapshot = pool.snapshot_id().to_string();
        let st = AppState::with_timeout(pool, 1, Duration::from_millis(30));
        let app = Router::new()
            .route(
                RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
                any(v1_relationship_neighborhood_any),
            )
            .with_state(Arc::clone(&st));

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = tokio::spawn({
            let st = Arc::clone(&st);
            async move {
                run(&st, move |_| {
                    let _ = entered_tx.send(());
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
            }
        });
        entered_rx.await.expect("holder entered worker");

        let uri = format!(
            "{RELATIONSHIP_NEIGHBORHOOD_ENDPOINT}?snapshot_id={snapshot}&symbol_id=1&origin=l1&direction=outgoing"
        );
        let (status, body) = router_response(&app, &uri).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["code"], "busy");
        assert_eq!(body["retryable"], true);
        assert_eq!(st.admission_stats().queue_timeouts_total, 1);
        assert_eq!(st.admission_stats().executions_started_total, 1);
        assert_eq!(st.admission_stats().queue_entries_total, 2);

        // Structural query errors and every non-GET method are rejected
        // before admission even while the sole worker is occupied.
        for bad_uri in [
            format!("{uri}&limit=1"),
            format!("{uri}&%ZZ=1"),
            format!("{uri}&snapshot_id=again"),
            format!("{uri}&depth=%ZZ"),
        ] {
            let (status, body) = router_response(&app, &bad_uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["code"], "bad_request");
            assert_eq!(st.admission_stats().queue_entries_total, 2);
        }
        for method in ["HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(format!("{uri}&%ZZ"))
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method}"
            );
            assert_eq!(response.headers().get(header::ALLOW).unwrap(), "GET");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(bytes.is_empty(), "{method}");
            assert_eq!(st.admission_stats().queue_entries_total, 2);
        }
        assert_eq!(st.admission_stats().queue_timeouts_total, 1);

        release_tx.send(()).unwrap();
        holder.await.unwrap().unwrap();
        assert_eq!(pool_handle.available_connections(), 1);
        let (status, body) = router_response(&app, &uri).await;
        assert!(
            matches!(status, StatusCode::OK | StatusCode::NOT_FOUND),
            "{status}: {body}"
        );
        assert_eq!(pool_handle.available_connections(), 1);
        assert_eq!(st.admission_stats().waiting_now, 0);
        assert_eq!(st.admission_stats().executing_now, 0);
        assert_eq!(st.admission_stats().in_flight_now, 0);
        assert_eq!(st.admission_stats().queue_entries_total, 3);

        // Worker-side value validation consumes one admission queue entry for
        // each ordinary request; non-empty wrong pin still wins 409 over
        // malformed selector/origin/direction/budget fields.
        let mut expected_queue = st.admission_stats().queue_entries_total;
        for bad_extra in [
            "&depth=",
            "&depth=abc",
            "&depth=0",
            "&depth=999999999999999999999999",
            "&max_nodes=0",
            "&max_edges=1.5",
            "&max_output_bytes=262145",
        ] {
            let (status, body) = router_response(&app, &format!("{uri}{bad_extra}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_extra}: {body}");
            assert_eq!(body["code"], "bad_request", "{bad_extra}: {body}");
            expected_queue += 1;
            assert_eq!(st.admission_stats().queue_entries_total, expected_queue);
        }
        let wrong_pin_uri = format!(
            "{RELATIONSHIP_NEIGHBORHOOD_ENDPOINT}?snapshot_id=wrong&symbol_id=0&origin=&direction=both&depth=9"
        );
        let (status, body) = router_response(&app, &wrong_pin_uri).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "snapshot_mismatch", "{body}");
        expected_queue += 1;
        assert_eq!(st.admission_stats().queue_entries_total, expected_queue);
    }

    #[test]
    fn relationship_neighborhood_error_mapping_is_typed_and_redacted() {
        let cases = vec![
            (
                RelationshipNeighborhoodError::SnapshotMismatch {
                    requested: "secret-requested-pin".to_string(),
                    loaded: "secret-loaded-pin".to_string(),
                },
                409,
                "snapshot_mismatch",
            ),
            (
                RelationshipNeighborhoodError::UnknownSymbol {
                    snapshot_id: "secret-pin".to_string(),
                    symbol_id: 42,
                },
                404,
                "not_found",
            ),
            (
                RelationshipNeighborhoodError::InvalidOrigin {
                    message: "origin must be a non-empty explicit string",
                },
                400,
                "bad_request",
            ),
            (
                RelationshipNeighborhoodError::InvalidDepth { depth: 0, max: 2 },
                400,
                "bad_request",
            ),
            (
                RelationshipNeighborhoodError::InvalidMaxNodes { value: 65, max: 64 },
                400,
                "bad_request",
            ),
            (
                RelationshipNeighborhoodError::InvalidMaxEdges {
                    value: 101,
                    max: 100,
                },
                400,
                "bad_request",
            ),
            (
                RelationshipNeighborhoodError::InvalidMaxOutputBytes {
                    value: 0,
                    max: 262144,
                },
                400,
                "bad_request",
            ),
            (
                RelationshipNeighborhoodError::OutputByteBudgetTooSmall {
                    required_bytes: 70,
                    limit: 1,
                },
                400,
                "bad_request",
            ),
        ];
        for (error, expected_status, expected_code) in cases {
            let api = relationship_neighborhood_api_error(error);
            assert_eq!(api.status.as_u16(), expected_status, "{expected_code}");
            assert_eq!(api.code, expected_code);
            for forbidden in [
                "secret-requested-pin",
                "secret-loaded-pin",
                "secret-pin",
                "C:\\Users\\alice",
            ] {
                assert!(!api.message.contains(forbidden), "{}", api.message);
            }
            assert!(!(api.status == StatusCode::SERVICE_UNAVAILABLE));
        }
        let missing = relationship_neighborhood_api_error(
            RelationshipNeighborhoodError::MissingOriginIndex {
                index: "idx_relationships_source_origin",
            },
        );
        assert_eq!(missing.status, StatusCode::CONFLICT);
        assert_eq!(missing.code, "relationship_origin_index_missing");
        assert!(missing.message.contains("idx_relationships_source_origin"));
        assert!(missing.message.contains("build a fresh index"));
        assert!(missing.message.contains("re-import SCIP"));

        let storage = relationship_neighborhood_api_error(RelationshipNeighborhoodError::Storage {
            message: "SELECT * FROM symbols -- C:\\Users\\alice\\secret index.sqlite".to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert_eq!(storage.message, "relationship neighborhood query failed");
        for forbidden in ["SELECT", "alice", "secret", "index.sqlite"] {
            assert!(!storage.message.contains(forbidden), "{}", storage.message);
        }
    }

    #[tokio::test]
    async fn symbol_location_error_mapping_splits_404_409_limit_and_sanitized_500() {
        let unknown = symbol_location_api_error(SymbolLocationQueryError::UnknownSymbol {
            snapshot_id: "pin-A".to_string(),
            symbol_id: 42,
        });
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);
        assert_eq!(unknown.code, "not_found");
        assert!(unknown.message.contains("42"));
        let mismatch = symbol_location_api_error(SymbolLocationQueryError::SnapshotMismatch {
            requested: "pin-A".to_string(),
            loaded: "pin-B".to_string(),
        });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let limit = symbol_location_api_error(SymbolLocationQueryError::LocationLimitExceeded {
            snapshot_id: "pin-A".to_string(),
            symbol_id: 42,
            limit: 4096,
        });
        assert_eq!(limit.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(limit.code, "symbol_location_limit_exceeded");
        assert_ne!(limit.code, "not_found");
        assert!(!limit.message.contains("4096"));
        let limit_response = limit.into_response();
        let limit_bytes = axum::body::to_bytes(limit_response.into_body(), 4096)
            .await
            .unwrap();
        let limit_body: Value = serde_json::from_slice(&limit_bytes).unwrap();
        assert_eq!(limit_body["code"], "symbol_location_limit_exceeded");
        assert_eq!(limit_body["retryable"], false);
        assert!(limit_body.get("status").is_none());
        assert!(limit_body.get("location").is_none());
        assert!(limit_body.get("work").is_none());
        let storage = symbol_location_api_error(SymbolLocationQueryError::Storage {
            message: "SELECT path FROM /private/secret/index.sqlite token-xyz".to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert!(!storage.message.contains("SELECT"));
        assert!(!storage.message.contains("private"));
        assert!(!storage.message.contains("token-xyz"));
        let response = storage.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("status").is_none());
        assert!(body.get("location").is_none());
        assert!(body.get("work").is_none());
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("SELECT"), "{body}");
        assert!(!error.contains("private"), "{body}");
        assert!(!error.contains("token-xyz"), "{body}");
    }

    #[tokio::test]
    async fn file_literal_error_mapping_splits_typed_errors_and_sanitizes_content_storage() {
        let invalid_limit = file_literal_api_error(FileLiteralQueryError::InvalidLimit {
            limit: 0,
            max: MAX_FILE_LITERAL_LIMIT,
        });
        assert_eq!(invalid_limit.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_limit.code, "bad_request");
        let invalid_path = file_literal_api_error(FileLiteralQueryError::InvalidPath {
            message: "bad path".to_string(),
        });
        assert_eq!(invalid_path.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_path.code, "bad_request");
        let invalid_needle = file_literal_api_error(FileLiteralQueryError::InvalidNeedle {
            message: "bad needle".to_string(),
        });
        assert_eq!(invalid_needle.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid_needle.code, "bad_request");
        let mismatch = file_literal_api_error(FileLiteralQueryError::SnapshotMismatch {
            requested: "pin-A".to_string(),
            loaded: "pin-B".to_string(),
        });
        assert_eq!(mismatch.status, StatusCode::CONFLICT);
        assert_eq!(mismatch.code, "snapshot_mismatch");
        let missing = file_literal_api_error(FileLiteralQueryError::FileNotFound {
            path: "src/missing.txt".to_string(),
        });
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        assert_eq!(missing.code, "not_found");
        // Content errors stay distinct from no-hit, share one fixed code/status
        // and never echo source bytes, SQL, local paths or internal tokens.
        for (error, needle) in [
            (
                FileLiteralQueryError::BinaryContent {
                    path: "src/secret-source.bin".to_string(),
                },
                "binary",
            ),
            (
                FileLiteralQueryError::UnsupportedEncoding {
                    path: "src/secret-source.txt".to_string(),
                },
                "UTF-8",
            ),
            (
                FileLiteralQueryError::ContentMissing {
                    path: "src/secret-source.txt".to_string(),
                },
                "unavailable",
            ),
        ] {
            let mapped = file_literal_api_error(error);
            assert_eq!(mapped.status, StatusCode::CONFLICT);
            assert_eq!(mapped.code, "file_content_unavailable");
            assert!(mapped.message.contains(needle), "{}", mapped.message);
            assert!(!mapped.message.contains("secret-source"));
            assert!(!mapped.message.contains("SELECT"));
            assert!(!mapped.message.contains("/private"));
            let response = mapped.into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "file_content_unavailable");
            assert_eq!(body["retryable"], false);
            assert!(body.get("entries").is_none());
            assert!(body.get("work").is_none());
            assert!(body.get("outcome").is_none());
        }
        let storage = file_literal_api_error(FileLiteralQueryError::Storage {
            message: "SELECT path FROM /private/secret/index.sqlite token-xyz".to_string(),
        });
        assert_eq!(storage.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(storage.code, "internal");
        assert!(!storage.message.contains("SELECT"));
        assert!(!storage.message.contains("private"));
        assert!(!storage.message.contains("token-xyz"));
        let response = storage.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
        assert!(body.get("work").is_none());
        assert!(body.get("outcome").is_none());
    }

    #[tokio::test]
    async fn directory_history_error_mapping_splits_400_404_409_and_5xx() {
        let invalid = directory_history_api_error(DirectoryHistoryError::History(
            HistoryError::InvalidPath {
                path: ".".to_string(),
                reason: "bad path",
            },
        ));
        assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid.code, "bad_request");
        let unavailable =
            directory_history_api_error(DirectoryHistoryError::DirectoryUnavailable {
                commit: "a".repeat(40),
                path: "dir".to_string(),
                reason: "path exists but is not a tree",
            });
        assert_eq!(unavailable.status, StatusCode::NOT_FOUND);
        assert_eq!(unavailable.code, "not_found");
        assert!(unavailable.message.contains("not a tree"));
        let revision = directory_history_api_error(DirectoryHistoryError::History(
            HistoryError::SnapshotRevisionUnavailable {
                kind: "unknown".to_string(),
                status: "dirty".to_string(),
                reason: "worktree is dirty".to_string(),
            },
        ));
        assert_eq!(revision.status, StatusCode::CONFLICT);
        assert_eq!(revision.code, "snapshot_revision_unavailable");
        let missing = directory_history_api_error(DirectoryHistoryError::History(
            HistoryError::MissingObject {
                object: "b".repeat(40),
                reason: "missing".to_string(),
            },
        ));
        assert_eq!(missing.status, StatusCode::CONFLICT);
        assert_eq!(missing.code, "history_object_missing");
        let internal =
            directory_history_api_error(DirectoryHistoryError::History(HistoryError::GitCommand {
                operation: "cat-file -t",
                message: "inner invariant".to_string(),
            }));
        assert_eq!(internal.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(internal.code, "internal");
        let response = internal.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "internal");
        assert_eq!(body["retryable"], false);
        assert!(body.get("entries").is_none());
    }

    async fn router_response(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
        use tower::ServiceExt;
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn wait_for_health<F>(app: &axum::Router, predicate: F) -> Value
    where
        F: Fn(&Value) -> bool,
    {
        let mut last = Value::Null;
        for _ in 0..200 {
            let (status, health) = router_response(app, "/api/v1/health").await;
            assert_eq!(status, StatusCode::OK, "{health}");
            last = health;
            if predicate(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("health condition timed out; last={last}");
    }

    async fn tcp_send_get(stream: &mut tokio::net::TcpStream, addr: SocketAddr, uri: &str) {
        use tokio::io::AsyncWriteExt;
        let request = format!("GET {uri} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
    }

    async fn tcp_read_json(stream: &mut tokio::net::TcpStream) -> (StatusCode, Value) {
        use tokio::io::AsyncReadExt;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text
            .split_once("\r\n\r\n")
            .expect("HTTP response must contain header/body separator");
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .expect("HTTP response must contain status")
            .parse()
            .expect("HTTP status must be numeric");
        let decoded = if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            let mut out = String::new();
            let mut rest = body;
            loop {
                let (size_hex, after) = rest
                    .split_once("\r\n")
                    .expect("chunk size line must be complete");
                let size =
                    usize::from_str_radix(size_hex.trim(), 16).expect("chunk size must be hex");
                if size == 0 {
                    break;
                }
                out.push_str(&after[..size]);
                rest = &after[size + 2..];
            }
            out
        } else {
            body.to_string()
        };
        (
            StatusCode::from_u16(status).unwrap(),
            serde_json::from_str(&decoded).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn search_handler_future_drop_cancels_at_next_checkpoint_metrics_and_recovers_slot() {
        use tower::ServiceExt;
        let (root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let query = "__openxref_cancel_gate_router_drop__";
        let (entered_rx, release_tx) = search_disconnect_test_hook::install(query);
        let uri = format!("/api/v1/test/search-cancel?q={query}&snapshot_id={snapshot}");
        let request = axum::http::Request::builder()
            .uri(&uri)
            .body(axum::body::Body::empty())
            .unwrap();
        let mut fut = Box::pin(app.clone().oneshot(request));
        let entered_task = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker must enter the controlled checkpoint")
        });
        tokio::pin!(entered_task);
        let (checkpoint, cancel_flag) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut fut => panic!("search completed before checkpoint: {result:?}"),
                result = &mut entered_task => result.unwrap(),
            }
        })
        .await
        .expect("worker checkpoint timeout");
        assert_eq!(checkpoint, 1);
        let cancel_flag = cancel_flag.expect("test route arms cancel ownership");
        assert!(!cancel_flag.is_cancelled());
        // Deterministic router test: dropping the handler future (as a
        // disconnect-aware transport would) flips ownership; this is NOT the
        // real TCP transport proof (see the real TCP tests below).
        drop(fut);
        assert!(cancel_flag.is_cancelled());
        release_tx.send(()).unwrap();
        let health = wait_for_health(&app, |h| {
            h["admission"]["search_cancelled_executions_total"] == 1
                && h["admission"]["executing_now"] == 0
                && h["admission"]["in_flight_now"] == 0
                && h["admission"]["available_permits"] == 1
        })
        .await;
        assert_eq!(health["admission"]["queue_entries_total"], 1);
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 0);
        assert_eq!(health["admission"]["executions_succeeded_total"], 0);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["executions_panicked_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 1);
        assert_eq!(health["admission"]["available_permits"], 1);
        assert_eq!(health["admission"]["waiting_now"], 0);

        let (status, light) = router_response(
            &app,
            &format!("/api/v1/file?path=f0.c&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{light}");
        assert!(light["lines"][0].as_str().unwrap().contains("needle_0"));
        let baseline = full_search_json(
            &Searcher::open(root.path(), idx.path()).unwrap(),
            "needle",
            100,
            0,
        )
        .unwrap();
        let (status, normal) = router_response(
            &app,
            &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{normal}");
        assert_eq!(normal, baseline);
    }

    #[tokio::test]
    async fn search_future_drop_while_queued_counts_only_queue_cancel_and_first_still_succeeds() {
        use tower::ServiceExt;
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let query = "__openxref_cancel_gate_router_queued__";
        let (entered_rx, release_tx) = search_disconnect_test_hook::install(query);
        let request1 = axum::http::Request::builder()
            .uri(format!(
                "/api/v1/test/search-cancel?q={query}&snapshot_id={snapshot}"
            ))
            .body(axum::body::Body::empty())
            .unwrap();
        let mut fut1 = Box::pin(app.clone().oneshot(request1));
        let entered_task = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("first worker must enter checkpoint")
        });
        tokio::pin!(entered_task);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut fut1 => panic!("first search completed early: {result:?}"),
                result = &mut entered_task => result.unwrap(),
            }
        })
        .await
        .expect("first checkpoint timeout");

        let request2 = axum::http::Request::builder()
            .uri(format!("/api/v1/search?q=needle&snapshot_id={snapshot}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let mut fut2 = Box::pin(app.clone().oneshot(request2));
        let mut observed_waiting = false;
        for _ in 0..100 {
            tokio::select! {
                result = &mut fut2 => panic!("queued search completed before slot release: {result:?}"),
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            let (status, health) = router_response(&app, "/api/v1/health").await;
            assert_eq!(status, StatusCode::OK, "{health}");
            if health["admission"]["waiting_now"] == 1 {
                observed_waiting = true;
                break;
            }
        }
        assert!(observed_waiting, "second search must visibly wait in queue");
        drop(fut2);
        let health = wait_for_health(&app, |h| {
            h["admission"]["waiting_now"] == 0 && h["admission"]["queue_cancelled_total"] == 1
        })
        .await;
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(health["admission"]["in_flight_now"], 1);
        assert_eq!(health["admission"]["available_permits"], 0);

        release_tx.send(()).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), &mut fut1)
            .await
            .expect("first search must complete after release")
            .expect("first handler");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["snapshot_id"], snapshot);
        assert_eq!(body["hits"], json!([]));
        let health = wait_for_health(&app, |h| {
            h["admission"]["executing_now"] == 0
                && h["admission"]["in_flight_now"] == 0
                && h["admission"]["executions_finished_total"] == 1
                && h["admission"]["available_permits"] == 1
        })
        .await;
        assert_eq!(health["admission"]["queue_cancelled_total"], 1);
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(health["admission"]["available_permits"], 1);
    }

    #[tokio::test]
    async fn parallel_searches_cancel_only_dropped_one_and_other_succeeds() {
        use tower::ServiceExt;
        let (root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 2).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            2,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let query = "__openxref_cancel_gate_router_parallel__";
        let (entered_rx, release_tx) = search_disconnect_test_hook::install(query);
        let request_drop = axum::http::Request::builder()
            .uri(format!(
                "/api/v1/test/search-cancel?q={query}&snapshot_id={snapshot}"
            ))
            .body(axum::body::Body::empty())
            .unwrap();
        let mut fut_drop = Box::pin(app.clone().oneshot(request_drop));
        let entered_task = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("gated worker must enter checkpoint")
        });
        tokio::pin!(entered_task);
        let (checkpoint, cancel_flag) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut fut_drop => panic!("gated search completed early: {result:?}"),
                result = &mut entered_task => result.unwrap(),
            }
        })
        .await
        .expect("checkpoint timeout");
        assert_eq!(checkpoint, 1);
        let cancel_flag = cancel_flag.expect("test route arms cancel ownership");

        let baseline = full_search_json(
            &Searcher::open(root.path(), idx.path()).unwrap(),
            "needle",
            100,
            0,
        )
        .unwrap();
        let (status, normal) = router_response(
            &app,
            &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{normal}");
        assert_eq!(normal, baseline);
        drop(fut_drop);
        assert!(cancel_flag.is_cancelled());
        release_tx.send(()).unwrap();
        let health = wait_for_health(&app, |h| {
            h["admission"]["search_cancelled_executions_total"] == 1
                && h["admission"]["executions_succeeded_total"] == 1
                && h["admission"]["executing_now"] == 0
                && h["admission"]["in_flight_now"] == 0
                && h["admission"]["available_permits"] == 2
        })
        .await;
        assert_eq!(health["admission"]["executions_started_total"], 2);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["executions_panicked_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 1);
        assert_eq!(health["admission"]["available_permits"], 2);
    }

    #[tokio::test]
    async fn search_deadline_and_wrong_pin_keep_existing_metrics_and_cancel_flag_is_idempotent() {
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let expired_app =
            router_with_workers_and_limits(pool, None, 1, Vec::new(), None, Some(Duration::ZERO));
        let (status, error) = router_response(
            &expired_app,
            &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{error}");
        assert_eq!(error["code"], "search_deadline_exceeded");
        let (_, health) = router_response(&expired_app, "/api/v1/health").await;
        assert_eq!(health["admission"]["executions_errored_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);

        let normal_pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let normal_app = router_with_workers_and_limits(
            normal_pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let (status, error) =
            router_response(&normal_app, "/api/v1/search?q=needle&snapshot_id=wrong-pin").await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "snapshot_mismatch");
        let (_, health) = router_response(&normal_app, "/api/v1/health").await;
        assert_eq!(health["admission"]["executions_errored_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);

        let flag = SearchCancelFlag::new();
        let guard = SearchCancelOnDrop::new(flag.clone());
        flag.cancel();
        flag.cancel();
        assert!(flag.is_cancelled());
        drop(guard);
        assert!(flag.is_cancelled());

        // Cancel/success race: when the worker completes before any drop
        // occurs, the post-completion guard drop cannot retroactively turn
        // the already-recorded success into a cancellation.
        let race_pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let race_st =
            AppState::with_limits(race_pool, 1, Duration::from_secs(5), Duration::from_secs(5));
        let Json(race) = v1_search_test_with_cancel_ownership(
            &race_st,
            V1Search {
                q: "needle".into(),
                snapshot_id: Some(snapshot.clone()),
                limit: None,
                offset: None,
                mount: None,
                scope_evidence: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(race["hits"].as_array().unwrap().len(), 5);
        let health = v1_health(State(Arc::clone(&race_st))).await.0;
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
    }

    #[tokio::test]
    async fn real_tcp_production_full_close_is_not_counted_cancelled_and_recovers() {
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let query = "__openxref_cancel_gate_real_tcp_close__";
        let (entered_rx, release_tx) = search_disconnect_test_hook::install(query);
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        tcp_send_get(
            &mut client,
            addr,
            &format!("/api/v1/search?q={query}&snapshot_id={snapshot}"),
        )
        .await;
        let (_checkpoint, ownership) = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("real TCP worker must enter checkpoint")
        })
        .await
        .unwrap();
        // Production /api/v1/search is intentionally not armed with the
        // handler-drop guard while current HTTP/1 transport cannot distinguish
        // full close from half-close.
        assert!(ownership.is_none());
        // Full TCP close: client sends FIN and is no longer waiting for any
        // response. Current transport drops the handler future but the
        // production route does not bind that ambiguous signal to cancellation;
        // blocking work finishes normally and metrics stay in existing buckets.
        drop(client);
        tokio::time::sleep(Duration::from_millis(150)).await;
        release_tx.send(()).unwrap();

        let mut health = Value::Null;
        let mut status = StatusCode::INTERNAL_SERVER_ERROR;
        for _ in 0..200 {
            let mut hclient = tokio::net::TcpStream::connect(addr).await.unwrap();
            tcp_send_get(&mut hclient, addr, "/api/v1/health").await;
            let (s, h) = tcp_read_json(&mut hclient).await;
            status = s;
            health = h;
            if health["admission"]["executing_now"] == 0
                && health["admission"]["in_flight_now"] == 0
                && health["admission"]["available_permits"] == 1
                && health["admission"]["executions_finished_total"] == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(status, StatusCode::OK, "{health}");
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(health["admission"]["in_flight_now"], 0);
        assert_eq!(health["admission"]["available_permits"], 1);

        let mut next = tokio::net::TcpStream::connect(addr).await.unwrap();
        tcp_send_get(
            &mut next,
            addr,
            &format!("/api/v1/file?path=f0.c&snapshot_id={snapshot}"),
        )
        .await;
        let (status, light) = tcp_read_json(&mut next).await;
        assert_eq!(status, StatusCode::OK, "{light}");
        assert!(light["lines"][0].as_str().unwrap().contains("needle_0"));
        server.abort();
    }

    #[tokio::test]
    async fn real_tcp_transport_diagnostic_drops_handler_future_on_full_close_and_half_close() {
        use tokio::io::AsyncWriteExt;
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut health = Value::Null;

        // Diagnostic test-only route arms the drop guard to observe what the
        // real axum::serve/hyper transport does on peer FIN: it drops the
        // handler future on BOTH full close and half-close. That is why
        // production /api/v1/search must not arm cancellation from that
        // ambiguous signal.
        for (index, half_close) in [(0usize, false), (1usize, true)] {
            let query = if half_close {
                "__openxref_cancel_gate_diag_half__"
            } else {
                "__openxref_cancel_gate_diag_close__"
            };
            let (entered_rx, release_tx) = search_disconnect_test_hook::install(query);
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            tcp_send_get(
                &mut client,
                addr,
                &format!("/api/v1/test/search-cancel?q={query}&snapshot_id={snapshot}"),
            )
            .await;
            let (_checkpoint, ownership) = tokio::task::spawn_blocking(move || {
                entered_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("worker must enter checkpoint")
            })
            .await
            .unwrap();
            let ownership = ownership.expect("test route arms ownership guard");
            if half_close {
                // Half-close: client still waits to read a response; transport
                // FIN handling drops the handler future nonetheless.
                client.shutdown().await.unwrap();
            } else {
                drop(client);
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(
                ownership.is_cancelled(),
                "current transport is expected to drop handler future on peer FIN (index={index}, half_close={half_close})"
            );
            release_tx.send(()).unwrap();
            for _ in 0..200 {
                let mut hclient = tokio::net::TcpStream::connect(addr).await.unwrap();
                tcp_send_get(&mut hclient, addr, "/api/v1/health").await;
                let (status, h) = tcp_read_json(&mut hclient).await;
                assert_eq!(status, StatusCode::OK, "{h}");
                health = h;
                if health["admission"]["executing_now"] == 0
                    && health["admission"]["in_flight_now"] == 0
                    && health["admission"]["available_permits"] == 1
                    && health["admission"]["search_cancelled_executions_total"] == index + 1
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                health["admission"]["search_cancelled_executions_total"],
                index + 1,
                "{health}"
            );
            assert_eq!(health["admission"]["in_flight_now"], 0);
            assert_eq!(health["admission"]["available_permits"], 1);
            assert_eq!(health["admission"]["executions_finished_total"], 0);
            assert_eq!(health["admission"]["executions_succeeded_total"], 0);
            assert_eq!(health["admission"]["executions_errored_total"], 0);
            assert_eq!(health["admission"]["executions_panicked_total"], 0);
        }
        server.abort();
    }

    #[tokio::test]
    async fn real_tcp_half_close_production_route_is_not_counted_cancelled() {
        use tokio::io::AsyncWriteExt;
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let query = "__openxref_cancel_gate_real_tcp_half_close__";
        let (entered_rx, release_tx) = search_disconnect_test_hook::install(query);
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        tcp_send_get(
            &mut client,
            addr,
            &format!("/api/v1/search?q={query}&snapshot_id={snapshot}"),
        )
        .await;
        let (_checkpoint, ownership) = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("real TCP worker must enter checkpoint")
        })
        .await
        .unwrap();
        assert!(ownership.is_none());
        client.shutdown().await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        release_tx.send(()).unwrap();

        let mut health = Value::Null;
        for _ in 0..200 {
            let mut health_client = tokio::net::TcpStream::connect(addr).await.unwrap();
            tcp_send_get(&mut health_client, addr, "/api/v1/health").await;
            let (status, h) = tcp_read_json(&mut health_client).await;
            assert_eq!(status, StatusCode::OK, "{h}");
            health = h;
            if health["admission"]["executing_now"] == 0
                && health["admission"]["in_flight_now"] == 0
                && health["admission"]["available_permits"] == 1
                && health["admission"]["executions_finished_total"] == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(health["admission"]["in_flight_now"], 0);
        assert_eq!(health["admission"]["available_permits"], 1);
        server.abort();
    }

    #[tokio::test]
    async fn real_tcp_normal_search_positive_control_matches_local_oracle() {
        let (root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(5)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let baseline = full_search_json(
            &Searcher::open(root.path(), idx.path()).unwrap(),
            "needle",
            100,
            0,
        )
        .unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        tcp_send_get(
            &mut client,
            addr,
            &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
        )
        .await;
        let (status, body) = tcp_read_json(&mut client).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, baseline);
        assert_eq!(body["hits"].as_array().unwrap().len(), 5);
        assert_eq!(body["complete"], true);
        assert_eq!(body["truncated"], false);
        assert_eq!(body["scanned_files"], 5);
        let mut health_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        tcp_send_get(&mut health_client, addr, "/api/v1/health").await;
        let (status, health) = tcp_read_json(&mut health_client).await;
        assert_eq!(status, StatusCode::OK, "{health}");
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        server.abort();
    }

    fn raw_git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00+0000")
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00+0000")
            .output()
            .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn raw_git_text(root: &Path, args: &[&str]) -> String {
        String::from_utf8(raw_git_bytes(root, args))
            .unwrap()
            .trim()
            .to_string()
    }

    fn write_repo_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    /// Raw committed blob bytes read with `git show <commit>:<path>`, never
    /// from the worktree and never through OpenXref.
    fn raw_git_blobs(root: &Path, commit: &str) -> Vec<(String, Vec<u8>)> {
        let ls = raw_git_bytes(root, &["ls-tree", "-r", "-z", commit]);
        let mut paths = Vec::new();
        for record in ls.split(|b| *b == 0) {
            if record.is_empty() {
                continue;
            }
            let tab = record
                .iter()
                .position(|b| *b == b'\t')
                .expect("ls-tree tab");
            let meta = std::str::from_utf8(&record[..tab]).unwrap();
            let kind = meta.split_whitespace().nth(1).unwrap();
            if kind == "blob" {
                paths.push(String::from_utf8(record[tab + 1..].to_vec()).unwrap());
            }
        }
        paths.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        paths
            .into_iter()
            .map(|path| {
                let bytes = raw_git_bytes(root, &["show", &format!("{commit}:{path}")]);
                (path, bytes)
            })
            .collect()
    }

    fn raw_utf16_position(text: &str, byte: usize) -> (u32, u32) {
        let before = &text[..byte];
        let line = before.matches('\n').count() as u32;
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let character = text[line_start..byte]
            .chars()
            .map(|c| c.len_utf16() as u32)
            .sum();
        (line, character)
    }

    /// Independent raw-blob literal/case-sensitive oracle for the real Git
    /// fixture. Only `\n` starts a new line; never calls production search or
    /// coordinate helpers.
    fn raw_blob_needle_hits(blobs: &[(String, Vec<u8>)], needle: &str) -> Vec<Value> {
        let mut ordered: Vec<(String, u32, u32, Value)> = Vec::new();
        for (path, bytes) in blobs {
            let text = String::from_utf8_lossy(bytes);
            let mut line_starts = vec![0usize];
            for (offset, byte) in bytes.iter().enumerate() {
                if *byte == b'\n' {
                    line_starts.push(offset + 1);
                }
            }
            let mut cursor = 0usize;
            while let Some(found) = text[cursor..].find(needle) {
                let start = cursor + found;
                let end = start + needle.len();
                let line_idx = line_starts.partition_point(|&offset| offset <= start) - 1;
                let line_start = line_starts[line_idx];
                let line_end = line_starts.get(line_idx + 1).copied().unwrap_or(text.len());
                let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
                let col = (start - line_start) as u32 + 1;
                let line_no = line_idx as u32 + 1;
                let (start_line, start_character) = raw_utf16_position(&text, start);
                let (end_line, end_character) = raw_utf16_position(&text, end);
                let relative_start = start - line_start;
                let relative_end = (end - line_start).min(line_text.len());
                let highlight_start = line_text[..relative_start].encode_utf16().count() as u32;
                let highlight_end = line_text[..relative_end].encode_utf16().count() as u32;
                let (hl_start, hl_end) = if highlight_start < highlight_end {
                    (Some(highlight_start), Some(highlight_end))
                } else {
                    (None, None)
                };
                let hit = json!({
                    "path": path,
                    "kind": "match",
                    "text": line_text,
                    "start_byte": start as u32,
                    "end_byte": end as u32,
                    "start_line": start_line,
                    "start_character": start_character,
                    "end_line": end_line,
                    "end_character": end_character,
                    "highlight_start": hl_start,
                    "highlight_end": hl_end,
                });
                ordered.push((path.clone(), line_no, col, hit));
                cursor = end;
            }
        }
        ordered.sort_by(|a, b| {
            a.0.as_bytes()
                .cmp(b.0.as_bytes())
                .then(a.1.cmp(&b.1))
                .then(a.2.cmp(&b.2))
        });
        ordered.into_iter().map(|(_, _, _, hit)| hit).collect()
    }

    fn raw_blob_lines(blobs: &[(String, Vec<u8>)], path: &str) -> Vec<Value> {
        let (_, bytes) = blobs
            .iter()
            .find(|(candidate, _)| candidate == path)
            .expect("raw fixture path");
        String::from_utf8_lossy(bytes)
            .split('\n')
            .map(|line| json!(line))
            .collect()
    }

    struct RealGitAbFixture {
        root: tempfile::TempDir,
        idx: tempfile::TempDir,
        gen_a: String,
        gen_b: String,
        commit_a: String,
        commit_b: String,
        blobs_a: Vec<(String, Vec<u8>)>,
        blobs_b: Vec<(String, Vec<u8>)>,
    }

    /// Public synthetic real Git A/B fixture: commit A, index generation A,
    /// commit B, index generation B (CURRENT), then dirty worktree + future
    /// untracked file. Expectations come from raw committed blobs only.
    fn build_real_git_ab_fixture() -> RealGitAbFixture {
        use xref_index::pipeline::{build_index, IndexOptions};
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        raw_git_bytes(root.path(), &["init", "-q"]);
        raw_git_bytes(
            root.path(),
            &["config", "user.email", "search-cancel@example.invalid"],
        );
        raw_git_bytes(root.path(), &["config", "user.name", "Search Cancel Test"]);
        raw_git_bytes(root.path(), &["config", "core.autocrlf", "false"]);
        raw_git_bytes(root.path(), &["config", "commit.gpgsign", "false"]);

        write_repo_file(
            root.path(),
            "src/000_a.c",
            "int order_needle_a(void) { return 1; }\nint order_needle_b(void) { return 2; }\n",
        );
        write_repo_file(
            root.path(),
            "src/010_unicode.c",
            "// café order_needle_one\nint order_needle_two(void) { return 0; } // é\n",
        );
        write_repo_file(
            root.path(),
            "src/020_plain.c",
            "int no_match_here(void) { return 0; }\n",
        );
        raw_git_bytes(root.path(), &["add", "-A"]);
        raw_git_bytes(root.path(), &["commit", "-q", "-m", "A"]);
        let commit_a = raw_git_text(root.path(), &["rev-parse", "HEAD"]);
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let blobs_a = raw_git_blobs(root.path(), &commit_a);

        write_repo_file(
            root.path(),
            "src/000_a.c",
            "int order_needle_a(void) { return 1; }\nint order_needle_b(void) { return 3; }\n// B ONLY order_needle_b_changed\n",
        );
        write_repo_file(
            root.path(),
            "src/005_b_only.c",
            "int order_needle_b_only(void) { return 5; }\n",
        );
        raw_git_bytes(root.path(), &["add", "-A"]);
        raw_git_bytes(root.path(), &["commit", "-q", "-m", "B"]);
        let commit_b = raw_git_text(root.path(), &["rev-parse", "HEAD"]);
        assert_ne!(commit_a, commit_b);
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(gen_a, gen_b);
        let blobs_b = raw_git_blobs(root.path(), &commit_b);

        // Dirty worktree and future untracked file must never leak from the
        // immutable generations indexed above.
        write_repo_file(
            root.path(),
            "src/000_a.c",
            "int dirty_worktree(void) { return 999; } // order_needle_dirty\n",
        );
        write_repo_file(
            root.path(),
            "src/999_future.c",
            "int order_needle_future(void) { return 999; }\n",
        );
        RealGitAbFixture {
            root,
            idx,
            gen_a,
            gen_b,
            commit_a,
            commit_b,
            blobs_a,
            blobs_b,
        }
    }

    #[tokio::test]
    async fn real_git_a_b_raw_blob_oracle_midscan_cancel_and_recovery() {
        use tower::ServiceExt;
        let fx = build_real_git_ab_fixture();
        let oracle_a = raw_blob_needle_hits(&fx.blobs_a, "order_needle");
        let oracle_b = raw_blob_needle_hits(&fx.blobs_b, "order_needle");
        assert!(!oracle_a.is_empty(), "A oracle needs non-empty hits");
        assert!(!oracle_b.is_empty(), "B oracle needs non-empty hits");
        assert_ne!(oracle_a, oracle_b, "A/B raw blob hits must diverge");
        assert!(
            oracle_b.iter().any(|hit| hit["path"] == "src/005_b_only.c"),
            "B oracle must contain B-only hit"
        );
        assert!(
            !oracle_a.iter().any(|hit| hit["path"] == "src/005_b_only.c"),
            "A oracle must not contain B-only hit"
        );
        let unicode_hit = oracle_b
            .iter()
            .find(|hit| hit["path"] == "src/010_unicode.c")
            .expect("unicode raw blob hit");
        assert_ne!(
            unicode_hit["start_byte"].as_u64(),
            unicode_hit["start_character"].as_u64(),
            "oracle must exercise byte vs UTF-16 coordinate conversion"
        );

        // Generation A fixed snapshot: raw blob oracle ordered hits/coords.
        let pool_a =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_a, 1).unwrap();
        let app_a = router_with_workers_and_limits(
            pool_a,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let (status, body_a) = router_response(
            &app_a,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_a),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body_a}");
        assert_eq!(body_a["snapshot_id"], fx.gen_a);
        assert_eq!(body_a["hits"], json!(oracle_a));
        assert_eq!(body_a["complete"], true);
        assert_eq!(body_a["truncated"], false);
        let (status, dirty) = router_response(
            &app_a,
            &format!(
                "/api/v1/search?q=order_needle_dirty&snapshot_id={}",
                fx.gen_a
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{dirty}");
        assert_eq!(dirty["hits"], json!([]));

        // Generation B (current) fixed snapshot: raw blob oracle parity.
        let pool_b =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app_b = router_with_workers_and_limits(
            pool_b,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let (status, body_b) = router_response(
            &app_b,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body_b}");
        assert_eq!(body_b["snapshot_id"], fx.gen_b);
        assert_eq!(body_b["hits"], json!(oracle_b));
        for marker in ["order_needle_dirty", "order_needle_future"] {
            let (status, hidden) = router_response(
                &app_b,
                &format!("/api/v1/search?q={marker}&snapshot_id={}", fx.gen_b),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{hidden}");
            assert_eq!(hidden["hits"], json!([]), "{marker} leaked");
        }

        let (status, baseline_health) = router_response(&app_b, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{baseline_health}");
        let base_entries = baseline_health["admission"]["queue_entries_total"]
            .as_u64()
            .unwrap();
        let base_acquired = baseline_health["admission"]["queue_acquired_total"]
            .as_u64()
            .unwrap();
        let base_started = baseline_health["admission"]["executions_started_total"]
            .as_u64()
            .unwrap();
        let base_finished = baseline_health["admission"]["executions_finished_total"]
            .as_u64()
            .unwrap();
        let base_succeeded = baseline_health["admission"]["executions_succeeded_total"]
            .as_u64()
            .unwrap();
        let base_errored = baseline_health["admission"]["executions_errored_total"]
            .as_u64()
            .unwrap();

        // Deterministic mid-scan cancellation on a non-empty candidate set:
        // checkpoint #1 is post-planning, #2 is before the first candidate
        // file, #3 is inside the first verified file before match 1, and #4 is
        // before match 2 after that file was actually scanned/read and match 1
        // was collected. Gate at #4 (skip=3), drop the handler future, then
        // release: the worker stops at this next checkpoint with a running
        // cancellation, not at a nonexistent-marker first hook.
        // Unique gate key (same literal query semantics via trailing whitespace)
        // so concurrent tests using the plain "order_needle" production/recovery
        // queries can never consume this test-only gate.
        let query = format!("order_needle{}", " ".repeat(150));
        let encoded_query = query.replace(' ', "%20");
        let (entered_rx, release_tx) = search_disconnect_test_hook::install_after(&query, 3);
        let request = axum::http::Request::builder()
            .uri(format!(
                "/api/v1/test/search-cancel?q={encoded_query}&snapshot_id={}",
                fx.gen_b
            ))
            .body(axum::body::Body::empty())
            .unwrap();
        let mut fut = Box::pin(app_b.clone().oneshot(request));
        let entered_task = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker must reach mid-scan checkpoint")
        });
        tokio::pin!(entered_task);
        let (checkpoint, cancel_flag) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut fut => panic!("mid-scan search completed before gate: {result:?}"),
                result = &mut entered_task => result.unwrap(),
            }
        })
        .await
        .expect("mid-scan checkpoint timeout");
        assert_eq!(
            checkpoint, 4,
            "must gate after a real candidate was scanned"
        );
        let cancel_flag = cancel_flag.expect("armed test route owns cancel flag");
        assert!(!cancel_flag.is_cancelled());
        drop(fut);
        assert!(cancel_flag.is_cancelled());
        release_tx.send(()).unwrap();

        let health = wait_for_health(&app_b, |h| {
            h["admission"]["search_cancelled_executions_total"] == 1
                && h["admission"]["executing_now"] == 0
                && h["admission"]["in_flight_now"] == 0
                && h["admission"]["available_permits"] == 1
        })
        .await;
        assert_eq!(health["admission"]["queue_entries_total"], base_entries + 1);
        assert_eq!(
            health["admission"]["queue_acquired_total"],
            base_acquired + 1
        );
        assert_eq!(
            health["admission"]["executions_started_total"],
            base_started + 1
        );
        assert_eq!(
            health["admission"]["executions_finished_total"],
            base_finished
        );
        assert_eq!(
            health["admission"]["executions_succeeded_total"],
            base_succeeded
        );
        assert_eq!(
            health["admission"]["executions_errored_total"],
            base_errored
        );
        assert_eq!(health["admission"]["executions_panicked_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["available_permits"], 1);
        assert_eq!(health["admission"]["waiting_now"], 0);

        // Subsequent file + search requests recover and match the raw blob
        // oracle for the same fixed B generation.
        let (status, file) = router_response(
            &app_b,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{file}");
        assert_eq!(file["snapshot_id"], fx.gen_b);
        assert_eq!(
            file["lines"],
            json!(raw_blob_lines(&fx.blobs_b, "src/000_a.c"))
        );
        let (status, recovered) = router_response(
            &app_b,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{recovered}");
        assert_eq!(recovered["hits"], json!(oracle_b));
        let health = wait_for_health(&app_b, |h| {
            h["admission"]["executions_started_total"] == base_started + 3
                && h["admission"]["executions_finished_total"] == base_finished + 2
                && h["admission"]["executions_succeeded_total"] == base_succeeded + 2
                && h["admission"]["in_flight_now"] == 0
                && h["admission"]["available_permits"] == 1
        })
        .await;
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["available_permits"], 1);
        // Commits are real and the dirty/future files remain hidden.
        assert_eq!(fx.commit_a.len(), 40);
        assert_eq!(fx.commit_b.len(), 40);
        assert_eq!(
            fs::read_to_string(fx.idx.path().join("CURRENT"))
                .unwrap()
                .trim(),
            fx.gen_b
        );
        let status_git = raw_git_text(fx.root.path(), &["status", "--porcelain"]);
        assert!(status_git.contains("src/000_a.c"));
        assert!(status_git.contains("src/999_future.c"));
    }

    #[tokio::test]
    async fn granted_but_not_started_cancel_uses_independent_metric_and_recovers() {
        use tower::ServiceExt;
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = xref_index::search::SearcherPool::open(idx.path(), 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let query = "needle__openxref_prestart_gate__";
        let (entered_rx, release_tx) = search_disconnect_test_hook::install_prestart(query);
        let request = axum::http::Request::builder()
            .uri(format!(
                "/api/v1/test/search-cancel?q={query}&snapshot_id={snapshot}"
            ))
            .body(axum::body::Body::empty())
            .unwrap();
        let mut fut = Box::pin(app.clone().oneshot(request));
        let entered_task = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker must reach prestart gate after permit granted")
        });
        tokio::pin!(entered_task);
        let cancel_flag = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut fut => panic!("prestart search completed before gate: {result:?}"),
                result = &mut entered_task => result.unwrap(),
            }
        })
        .await
        .expect("prestart gate timeout");
        let cancel_flag = cancel_flag.expect("armed test route owns cancel flag");
        assert!(!cancel_flag.is_cancelled());

        // Granted (permit/lease admitted) but execution has not started.
        let (status, health) = router_response(&app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{health}");
        assert_eq!(health["admission"]["queue_entries_total"], 1);
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["in_flight_now"], 1);
        assert_eq!(health["admission"]["available_permits"], 0);
        assert_eq!(health["admission"]["waiting_now"], 0);
        assert_eq!(health["admission"]["executing_now"], 0);
        assert_eq!(health["admission"]["executions_started_total"], 0);
        assert_eq!(health["admission"]["executions_finished_total"], 0);

        drop(fut);
        assert!(cancel_flag.is_cancelled());
        release_tx.send(()).unwrap();
        let health = wait_for_health(&app, |h| {
            h["admission"]["search_cancelled_before_start_total"] == 1
                && h["admission"]["in_flight_now"] == 0
                && h["admission"]["available_permits"] == 1
        })
        .await;
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_never_started_total"], 0);
        assert_eq!(health["admission"]["executions_started_total"], 0);
        assert_eq!(health["admission"]["executions_finished_total"], 0);
        assert_eq!(health["admission"]["executions_succeeded_total"], 0);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["executions_panicked_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            1
        );
        assert_eq!(health["admission"]["executing_now"], 0);
        assert_eq!(health["admission"]["in_flight_now"], 0);
        assert_eq!(health["admission"]["available_permits"], 1);
        assert_eq!(health["active_jobs"], 0);

        // The released lease/store and worker slot serve a file + search.
        let (status, file) = router_response(
            &app,
            &format!("/api/v1/file?path=f0.c&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{file}");
        assert!(file["lines"][0].as_str().unwrap().contains("needle_0"));
        let (status, recovered) = router_response(
            &app,
            &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{recovered}");
        assert_eq!(recovered["hits"].as_array().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn search_cancel_attribution_preserves_validation_deadline_and_running_metrics() {
        let (root, idx, snapshot) = build_search_fixture();
        let st = AppState::with_limits(
            xref_index::search::SearcherPool::open(idx.path(), 1).unwrap(),
            1,
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        let search = |q: &str, snapshot_id: Option<String>, cancel: SearchCancelFlag| {
            let st = Arc::clone(&st);
            let p = V1Search {
                q: q.to_string(),
                snapshot_id,
                limit: None,
                offset: None,
                mount: None,
                scope_evidence: None,
            };
            async move { v1_search_test_with_cancel_flag(&st, p, cancel).await }
        };

        // Valid request, already-cancelled flag: admitted/not-started typed error
        // and independent metric; no execution started/finished/errored.
        let cancelled = SearchCancelFlag::new();
        cancelled.cancel();
        let error = search("needle", Some(snapshot.clone()), cancelled.clone())
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::from_u16(499).unwrap());
        assert_eq!(error.code, "search_cancelled_before_start");
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 0);
        assert_eq!(health["admission"]["executions_finished_total"], 0);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            1
        );
        assert_eq!(health["admission"]["in_flight_now"], 0);

        // Independent structural errors must never be rewritten by the flag.
        let mut expected_errors = 0u64;
        for (q, expected_status, expected_code, needle) in [
            ("sym:needle", 400u16, "bad_request", "sym:"),
            ("/[/", 400, "bad_request", "unsupported regex"),
            (
                "path:a(b needle",
                400,
                "bad_request",
                "invalid path filter regex",
            ),
        ] {
            let error = search(q, Some(snapshot.clone()), cancelled.clone())
                .await
                .unwrap_err();
            expected_errors += 1;
            assert_eq!(
                error.status.as_u16(),
                expected_status,
                "{q}: {}",
                error.message
            );
            assert_eq!(error.code, expected_code, "{q}");
            assert!(error.message.contains(needle), "{q}: {}", error.message);
            let health = v1_health(State(Arc::clone(&st))).await.0;
            assert_eq!(
                health["admission"]["executions_started_total"],
                expected_errors
            );
            assert_eq!(
                health["admission"]["executions_finished_total"],
                expected_errors
            );
            assert_eq!(
                health["admission"]["executions_errored_total"],
                expected_errors
            );
            assert_eq!(
                health["admission"]["search_cancelled_before_start_total"],
                1
            );
            assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        }
        // Wrong pin still wins over cancellation and keeps existing error metrics.
        let error = search("needle", Some("wrong-pin".into()), cancelled.clone())
            .await
            .unwrap_err();
        expected_errors += 1;
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "snapshot_mismatch");
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(
            health["admission"]["executions_started_total"],
            expected_errors
        );
        assert_eq!(
            health["admission"]["executions_finished_total"],
            expected_errors
        );
        assert_eq!(
            health["admission"]["executions_errored_total"],
            expected_errors
        );
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            1
        );
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);

        // Already-expired deadline wins over cancellation at the same check and
        // keeps the existing started/errored 504 contract.
        let zero_st = AppState::with_limits(
            xref_index::search::SearcherPool::open(idx.path(), 1).unwrap(),
            1,
            Duration::from_secs(5),
            Duration::ZERO,
        );
        let p = V1Search {
            q: "needle".into(),
            snapshot_id: Some(snapshot.clone()),
            limit: None,
            offset: None,
            mount: None,
            scope_evidence: None,
        };
        let error = v1_search_test_with_cancel_flag(&zero_st, p, cancelled.clone())
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(error.code, "search_deadline_exceeded");
        let health = v1_health(State(Arc::clone(&zero_st))).await.0;
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_errored_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );

        // Direct core checks: independent QueryError is preserved; expired
        // deadline (even with flag already true) is never rewritten; a valid
        // running cancel at a checkpoint maps to the separate running marker.
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let direct_flag = SearchCancelFlag::new();
        direct_flag.cancel();
        let error = full_search_json_with_deadline_and_cancel(
            &searcher,
            "sym:needle",
            100,
            0,
            None,
            Some(&direct_flag),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<QueryError>().is_some());
        assert!(error.downcast_ref::<SearchCancelled>().is_none());
        assert_eq!(ApiError::from(error).status, StatusCode::BAD_REQUEST);

        let error = full_search_json_with_deadline_and_cancel(
            &searcher,
            "needle",
            100,
            0,
            Some(Instant::now()),
            Some(&direct_flag),
        )
        .unwrap_err();
        let deadline = error
            .downcast_ref::<SearchDeadlineExceeded>()
            .expect("deadline-priority stop must stay SearchDeadlineExceeded");
        assert_eq!(deadline.candidate_files, 5);
        assert!(error.downcast_ref::<SearchCancelled>().is_none());
        let mapped = ApiError::from(error);
        assert_eq!(mapped.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(mapped.code, "search_deadline_exceeded");

        let error = full_search_json_with_deadline_and_cancel(
            &searcher,
            "needle",
            100,
            0,
            None,
            Some(&direct_flag),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<SearchCancelled>().is_some());
        let mapped = ApiError::from(error);
        assert_eq!(mapped.status, StatusCode::from_u16(499).unwrap());
        assert_eq!(mapped.code, "search_cancelled");
    }

    fn build_mount_search_fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
        use xref_index::pipeline::{build_index, IndexOptions};
        use xref_index::search::SearcherPool;
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write_repo_file(
            root.path(),
            ".repo/manifest.xml",
            "<manifest>\n  <project name=\"p/x\" path=\"a\" revision=\"declared/a\"/>\n</manifest>\n",
        );
        let mount = root.path().join("a");
        fs::create_dir_all(&mount).unwrap();
        raw_git_bytes(&mount, &["init", "-q"]);
        raw_git_bytes(&mount, &["config", "user.email", "mount@example.invalid"]);
        raw_git_bytes(&mount, &["config", "user.name", "Mount Test"]);
        raw_git_bytes(&mount, &["config", "core.autocrlf", "false"]);
        raw_git_bytes(&mount, &["config", "commit.gpgsign", "false"]);
        write_repo_file(&mount, "src/f.c", "int mount_needle(void) { return 1; }\n");
        raw_git_bytes(&mount, &["add", "-A"]);
        raw_git_bytes(&mount, &["commit", "-q", "-m", "mount A"]);
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let snapshot = pool.snapshot_id().to_string();
        (root, idx, snapshot)
    }

    #[tokio::test]
    async fn mount_scope_early_cancel_precheck_preserves_pin_selector_and_deadline_priority() {
        let (root, idx, snapshot) = build_mount_search_fixture();
        let st = AppState::with_limits(
            xref_index::search::SearcherPool::open(idx.path(), 1).unwrap(),
            1,
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        let cancelled = SearchCancelFlag::new();
        cancelled.cancel();
        let p = |snapshot_id: Option<&str>, mount: Option<&str>, q: &str| V1Search {
            q: q.to_string(),
            snapshot_id: snapshot_id.map(str::to_string),
            limit: None,
            offset: None,
            mount: mount.map(str::to_string),
            scope_evidence: None,
        };

        // Valid scoped request with an already-cancelled flag: admitted but not
        // started, independent metric, no execution started.
        let error = v1_search_test_with_cancel_flag(
            &st,
            p(Some(&snapshot), Some("a"), "mount_needle"),
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status.as_u16(), 499);
        assert_eq!(error.code, "search_cancelled_before_start");
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["admission"]["executions_started_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            1
        );

        // Wrong pin keeps 409 snapshot_mismatch priority over mount semantics
        // and cancellation (including invalid/unknown/empty mounts).
        for mount in [Some("missing"), Some("a/"), Some("")] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some("wrong-pin"), mount, "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::CONFLICT, "{mount:?}");
            assert_eq!(error.code, "snapshot_mismatch", "{mount:?}");
        }

        // Explicit non-empty pin requirement: missing/empty pin is malformed
        // 400 before mount semantics or cancellation.
        for snapshot_id in [None, Some("")] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(snapshot_id, Some("missing"), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{snapshot_id:?}");
            assert_eq!(error.code, "bad_request", "{snapshot_id:?}");
            assert!(!error.message.contains("missing"));
        }

        // Malformed/invalid selector -> fixed safe 400; unknown -> fixed safe
        // 404; both win over cancellation and are rejected before candidates.
        for mount in ["", "a/", "./a", "a//b", "/a", "a\\b", "a:b"] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some(&snapshot), Some(mount), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{mount:?}");
            assert_eq!(error.code, "bad_request", "{mount:?}");
            assert_eq!(
                error.message,
                "mount selector must be a non-empty normalized workspace-relative mount identity"
            );
        }
        for mount in ["missing", "A", "a ", "p/x"] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some(&snapshot), Some(mount), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::NOT_FOUND, "{mount:?}");
            assert_eq!(error.code, "not_found", "{mount:?}");
            assert_eq!(
                error.message,
                "mount selector is not present in this snapshot's workspace mount catalog"
            );
        }

        // Mount validation precedes query semantics in the pre-start
        // structural order (same as normal execution); a valid selector then
        // reaches query validation.
        let error = v1_search_test_with_cancel_flag(
            &st,
            p(Some(&snapshot), Some("missing"), "sym:needle"),
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code, "not_found");
        let error = v1_search_test_with_cancel_flag(
            &st,
            p(Some(&snapshot), Some("a"), "sym:needle"),
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(error.message.contains("sym:"));

        // Expired deadline still wins over cancellation and returns the
        // existing typed 504 contract on a started worker.
        let zero_st = AppState::with_limits(
            xref_index::search::SearcherPool::open(idx.path(), 1).unwrap(),
            1,
            Duration::from_secs(5),
            Duration::ZERO,
        );
        let error = v1_search_test_with_cancel_flag(
            &zero_st,
            p(Some(&snapshot), Some("a"), "mount_needle"),
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(error.code, "search_deadline_exceeded");
        let health = v1_health(State(Arc::clone(&zero_st))).await.0;
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);

        // Direct mount-scoped shared core error mapping: deadline stays typed
        // SearchDeadlineExceeded/504, running cancel maps to SearchCancelled,
        // query errors stay QueryError/400, selector errors stay safe ApiError.
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let direct_flag = SearchCancelFlag::new();
        direct_flag.cancel();
        let error = full_search_json_with_deadline_cancel_and_budget(
            &searcher,
            "mount_needle",
            100,
            0,
            Some(Instant::now()),
            Some(&direct_flag),
            None,
            Some("a"),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<SearchDeadlineExceeded>().is_some());
        assert!(error.downcast_ref::<SearchCancelled>().is_none());
        let mapped = ApiError::from(error);
        assert_eq!(mapped.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(mapped.code, "search_deadline_exceeded");

        let error = full_search_json_with_deadline_cancel_and_budget(
            &searcher,
            "mount_needle",
            100,
            0,
            None,
            Some(&direct_flag),
            None,
            Some("a"),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<SearchCancelled>().is_some());
        let mapped = ApiError::from(error);
        assert_eq!(mapped.status, StatusCode::from_u16(499).unwrap());
        assert_eq!(mapped.code, "search_cancelled");

        let error = full_search_json_with_deadline_cancel_and_budget(
            &searcher,
            "sym:needle",
            100,
            0,
            None,
            Some(&direct_flag),
            None,
            Some("a"),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<QueryError>().is_some());
        assert!(error.downcast_ref::<SearchCancelled>().is_none());
        assert_eq!(ApiError::from(error).status, StatusCode::BAD_REQUEST);

        let error = full_search_json_with_deadline_cancel_and_budget(
            &searcher,
            "mount_needle",
            100,
            0,
            None,
            Some(&direct_flag),
            None,
            Some("missing"),
        )
        .unwrap_err();
        let mapped = ApiError::from(error);
        assert_eq!(mapped.status, StatusCode::NOT_FOUND);
        assert_eq!(mapped.code, "not_found");
        assert!(!mapped.message.contains("missing"));
    }

    #[test]
    fn search_scope_evidence_raw_query_validation_is_closed_once_decoded_and_opt_in_only() {
        for raw in [
            "q=x&snapshot_id=s&mount=m&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&%73cope_evidence=%31",
            "q=x&snapshot_id=s&mount=z+target%2B100%25+%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&limit=0&offset=10000&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1",
        ] {
            validate_search_mount_query_parameters(Some(raw), true, true)
                .unwrap_or_else(|error| panic!("{raw}: {}: {}", error.code, error.message));
            validate_search_mount_query_parameters(Some(raw), true, false)
                .unwrap_or_else(|error| panic!("{raw}: {}: {}", error.code, error.message));
        }
        assert!(validate_search_mount_query_parameters(None, false, false).is_ok());

        for raw in [
            "q=x&snapshot_id=s&mount=m&scope_evidence=",
            "q=x&snapshot_id=s&mount=m&scope_evidence=0",
            "q=x&snapshot_id=s&mount=m&scope_evidence=true",
            "q=x&snapshot_id=s&mount=m&scope_evidence=null",
            "q=x&snapshot_id=s&mount=m&scope_evidence=01",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1+",
            "q=x&snapshot_id=s&mount=m&scope_evidence=%31%20",
            "q=x&snapshot_id=s&mount=m&scope_evidence=%ZZ",
            "q=x&snapshot_id=s&mount=m&scope_evidence=%FF",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1&%73cope_evidence=1",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1&foo=bar",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1&%66oo=bar",
            "q=x&q=x&snapshot_id=s&mount=m&scope_evidence=1",
            "q=x&%71=x&snapshot_id=s&mount=m&scope_evidence=1",
            "q=x&snapshot_id=s&snapshot_id=s&mount=m&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&mount=m&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&limit=1&limit=2&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&offset=0&offset=1&scope_evidence=1",
            "q=%ZZ&snapshot_id=s&mount=m&scope_evidence=1",
            "q=%FF&snapshot_id=s&mount=m&scope_evidence=1",
            "q=x&snapshot_id=%ZZ&mount=m&scope_evidence=1",
            "q=x&snapshot_id=%FF&mount=m&scope_evidence=1",
            "q=x&snapshot_id=s&mount=%ZZ&scope_evidence=1",
            "q=x&snapshot_id=s&mount=%FF&scope_evidence=1",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1&%ZZ=1",
            "q=x&snapshot_id=s&mount=m&scope_evidence=1&%FF=1",
            "q=x&snapshot_id=s&mount=m&scope_evidence=%ZZ",
        ] {
            for present in [true, false] {
                let error =
                    validate_search_mount_query_parameters(Some(raw), true, present).unwrap_err();
                assert_eq!(error.status, StatusCode::BAD_REQUEST, "{raw}");
                assert_eq!(error.code, "bad_request", "{raw}");
                assert!(raw.is_empty() || !error.message.contains(&raw.to_string()));
            }
        }

        // Old unscoped requests (including malformed unknown parameters) keep
        // their exact permissive policy; #273 mount-only requests keep their
        // existing selector validation (which also validates every pair's
        // percent/UTF-8 decoding) and ignore well-formed unknown parameters.
        for raw in ["q=x&future=%ZZ&future=%FF", "q=x&%ZZ=1", "q=x"] {
            validate_search_mount_query_parameters(Some(raw), false, false)
                .unwrap_or_else(|error| panic!("{raw}: {}: {}", error.code, error.message));
        }
        for raw in [
            "q=x&mount=m&snapshot_id=s&foo=bar",
            "q=x&mount=m&snapshot_id=s&future=ok",
        ] {
            validate_search_mount_query_parameters(Some(raw), true, false)
                .unwrap_or_else(|error| panic!("{raw}: {}: {}", error.code, error.message));
        }
        for raw in [
            "q=x&mount=m&snapshot_id=s&future=%ZZ",
            "q=x&mount=m&mount=m&snapshot_id=s",
            "q=x&mount=m&m%6Funt=m&snapshot_id=s",
            "q=x&mount=%ZZ&snapshot_id=s",
            "q=x&mount=m&snapshot_id=%FF",
        ] {
            let error = validate_search_mount_query_parameters(Some(raw), true, false).unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{raw}");
            assert_eq!(error.code, "bad_request", "{raw}");
        }
    }

    #[tokio::test]
    async fn search_scope_evidence_precheck_priority_core_projection_and_deadline() {
        let (root, idx, snapshot) = build_mount_search_fixture();
        let st = AppState::with_limits(
            xref_index::search::SearcherPool::open(idx.path(), 1).unwrap(),
            1,
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        let cancelled = SearchCancelFlag::new();
        cancelled.cancel();
        let p = |snapshot_id: Option<&str>,
                 mount: Option<&str>,
                 scope_evidence: Option<&str>,
                 q: &str| V1Search {
            q: q.to_string(),
            snapshot_id: snapshot_id.map(str::to_string),
            limit: None,
            offset: None,
            mount: mount.map(str::to_string),
            scope_evidence: scope_evidence.map(str::to_string),
        };

        // Valid opt-in with an already-cancelled flag is admitted but never
        // started; independent metric and no execution started.
        let error = v1_search_test_with_cancel_flag(
            &st,
            p(Some(&snapshot), Some("a"), Some("1"), "mount_needle"),
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status.as_u16(), 499);
        assert_eq!(error.code, "search_cancelled_before_start");
        let health = v1_health(State(Arc::clone(&st))).await.0;
        assert_eq!(health["admission"]["executions_started_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            1
        );

        // Pin priority: wrong pin 409 before missing/invalid mount or opt-in
        // value; missing/empty pin 400.
        for mount in [Some("missing"), Some("a/"), Some(""), None] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some("wrong-pin"), mount, Some("1"), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::CONFLICT, "{mount:?}");
            assert_eq!(error.code, "snapshot_mismatch", "{mount:?}");
        }
        for snapshot_id in [None, Some("")] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(snapshot_id, Some("a"), Some("1"), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{snapshot_id:?}");
            assert_eq!(error.code, "bad_request", "{snapshot_id:?}");
        }

        // Opt-in literal and mandatory mount validation before selector/query.
        for scope in [Some("0"), Some("true"), Some(""), Some("01")] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some(&snapshot), Some("a"), scope, "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{scope:?}");
            assert_eq!(error.code, "bad_request", "{scope:?}");
            assert_eq!(error.message, "scope_evidence must be exactly 1");
        }
        for mount in [None, Some("")] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some(&snapshot), mount, Some("1"), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{mount:?}");
            assert_eq!(error.code, "bad_request", "{mount:?}");
            assert_eq!(
                error.message,
                "scope_evidence=1 requires an explicit non-empty mount selector"
            );
        }
        for mount in ["a/", "missing"] {
            let error = v1_search_test_with_cancel_flag(
                &st,
                p(Some(&snapshot), Some(mount), Some("1"), "mount_needle"),
                cancelled.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.status,
                if mount == "a/" {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::NOT_FOUND
                }
            );
            assert_eq!(
                error.code,
                if mount == "a/" {
                    "bad_request"
                } else {
                    "not_found"
                }
            );
        }

        // Early-cancel precheck keeps the exact structural order: pin 409
        // before opt-in mount/offset, opt-in mount 400 before offset, and
        // offset>10000 400 before selector validation (limit only clamps).
        for (pin, mount, scope, offset, expected_status, expected_code, message) in [
            (
                "wrong-pin",
                "missing",
                "1",
                10001usize,
                StatusCode::CONFLICT,
                "snapshot_mismatch",
                "snapshot",
            ),
            (
                snapshot.as_str(),
                "",
                "1",
                10001,
                StatusCode::BAD_REQUEST,
                "bad_request",
                "scope_evidence=1 requires an explicit non-empty mount selector",
            ),
            (
                snapshot.as_str(),
                "missing",
                "1",
                10001,
                StatusCode::BAD_REQUEST,
                "bad_request",
                "offset 10001 exceeds the server limit of 10000",
            ),
            (
                snapshot.as_str(),
                "missing",
                "1",
                100,
                StatusCode::NOT_FOUND,
                "not_found",
                "mount selector is not present in this snapshot's workspace mount catalog",
            ),
        ] {
            let p = V1Search {
                q: "mount_needle".to_string(),
                snapshot_id: Some(pin.to_string()),
                limit: None,
                offset: Some(offset),
                mount: Some(mount.to_string()),
                scope_evidence: Some(scope.to_string()),
            };
            let error = v1_search_test_with_cancel_flag(&st, p, cancelled.clone())
                .await
                .unwrap_err();
            assert_eq!(error.status, expected_status, "{mount}: {}", error.message);
            assert_eq!(error.code, expected_code, "{mount}: {}", error.message);
            assert!(
                error.message.contains(message),
                "{mount}: {}",
                error.message
            );
        }

        // Direct shared core: opt-in adds only the evaluator-resolved mount
        // over the exact old eight-field projection; explicit opt-in without
        // a mount is a typed query error; expired deadline keeps 504.
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let old = full_search_json_with_deadline_cancel_and_budget(
            &searcher,
            "mount_needle",
            100,
            0,
            None,
            None,
            None,
            Some("a"),
        )
        .unwrap();
        assert!(old.get("mount").is_none());
        let scoped = full_search_json_with_deadline_cancel_and_budget_scoped(
            &searcher,
            "mount_needle",
            100,
            0,
            None,
            None,
            None,
            Some("a"),
            true,
        )
        .unwrap();
        assert_eq!(scoped["mount"], "a");
        let mut old_eight = scoped.as_object().unwrap().clone();
        old_eight.remove("mount");
        assert_eq!(Value::Object(old_eight), old);
        let scoped_off = full_search_json_with_deadline_cancel_and_budget_scoped(
            &searcher,
            "mount_needle",
            100,
            0,
            None,
            None,
            None,
            Some("a"),
            false,
        )
        .unwrap();
        assert_eq!(scoped_off, old);
        let error = full_search_json_with_deadline_cancel_and_budget_scoped(
            &searcher,
            "mount_needle",
            100,
            0,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap_err();
        assert!(error.downcast_ref::<QueryError>().is_some());
        assert_eq!(ApiError::from(error).status, StatusCode::BAD_REQUEST);

        let zero_st = AppState::with_limits(
            xref_index::search::SearcherPool::open(idx.path(), 1).unwrap(),
            1,
            Duration::from_secs(5),
            Duration::ZERO,
        );
        let error = v1_search_test_with_cancel_flag(
            &zero_st,
            p(Some(&snapshot), Some("a"), Some("1"), "mount_needle"),
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(error.code, "search_deadline_exceeded");
    }

    // -----------------------------------------------------------------------
    // #181 HTTP/1 full-text search disconnect-signal isolated diagnostic matrix
    // -----------------------------------------------------------------------

    use std::pin::Pin;

    #[derive(Default)]
    struct DiagIoObservation {
        read_bytes: AtomicU64,
        write_bytes: AtomicU64,
        read_terminal: Mutex<Option<String>>,
        write_error: Mutex<Option<String>>,
    }

    impl DiagIoObservation {
        fn set_read_terminal(&self, value: String) {
            let mut slot = self.read_terminal.lock().unwrap();
            if slot.is_none() {
                *slot = Some(value);
            }
        }

        fn read_terminal(&self) -> Option<String> {
            self.read_terminal.lock().unwrap().clone()
        }

        fn set_write_error(&self, value: String) {
            let mut slot = self.write_error.lock().unwrap();
            if slot.is_none() {
                *slot = Some(value);
            }
        }

        fn write_error(&self) -> Option<String> {
            self.write_error.lock().unwrap().clone()
        }
    }

    struct DiagObservedIo<S> {
        inner: S,
        observation: Arc<DiagIoObservation>,
    }

    impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for DiagObservedIo<S> {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            use std::task::Poll;
            let this = self.get_mut();
            let remaining = buf.remaining();
            let before = buf.filled().len();
            match Pin::new(&mut this.inner).poll_read(cx, buf) {
                Poll::Ready(Ok(())) => {
                    let after = buf.filled().len();
                    if after > before {
                        this.observation
                            .read_bytes
                            .fetch_add((after - before) as u64, Ordering::Relaxed);
                    } else if remaining > 0 {
                        this.observation.set_read_terminal("eof".to_string());
                    }
                    Poll::Ready(Ok(()))
                }
                Poll::Ready(Err(error)) => {
                    this.observation
                        .set_read_terminal(format!("error:{:?}", error.kind()));
                    Poll::Ready(Err(error))
                }
                Poll::Pending => Poll::Pending,
            }
        }
    }

    impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for DiagObservedIo<S> {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            use std::task::Poll;
            let this = self.get_mut();
            match Pin::new(&mut this.inner).poll_write(cx, buf) {
                Poll::Ready(Ok(written)) => {
                    this.observation
                        .write_bytes
                        .fetch_add(written as u64, Ordering::Relaxed);
                    Poll::Ready(Ok(written))
                }
                Poll::Ready(Err(error)) => {
                    this.observation
                        .set_write_error(format!("error:{:?}", error.kind()));
                    Poll::Ready(Err(error))
                }
                Poll::Pending => Poll::Pending,
            }
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            use std::task::Poll;
            let this = self.get_mut();
            match Pin::new(&mut this.inner).poll_flush(cx) {
                Poll::Ready(Err(error)) => {
                    this.observation
                        .set_write_error(format!("flush:{:?}", error.kind()));
                    Poll::Ready(Err(error))
                }
                other => other,
            }
        }

        fn poll_shutdown(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            use std::task::Poll;
            let this = self.get_mut();
            match Pin::new(&mut this.inner).poll_shutdown(cx) {
                Poll::Ready(Err(error)) => {
                    this.observation
                        .set_write_error(format!("shutdown:{:?}", error.kind()));
                    Poll::Ready(Err(error))
                }
                other => other,
            }
        }

        fn poll_write_vectored(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            bufs: &[std::io::IoSlice<'_>],
        ) -> std::task::Poll<std::io::Result<usize>> {
            use std::task::Poll;
            let this = self.get_mut();
            match Pin::new(&mut this.inner).poll_write_vectored(cx, bufs) {
                Poll::Ready(Ok(written)) => {
                    this.observation
                        .write_bytes
                        .fetch_add(written as u64, Ordering::Relaxed);
                    Poll::Ready(Ok(written))
                }
                Poll::Ready(Err(error)) => {
                    this.observation
                        .set_write_error(format!("vectored:{:?}", error.kind()));
                    Poll::Ready(Err(error))
                }
                Poll::Pending => Poll::Pending,
            }
        }

        fn is_write_vectored(&self) -> bool {
            self.inner.is_write_vectored()
        }
    }

    struct DiagObservedListener {
        inner: tokio::net::TcpListener,
        observations: Arc<Mutex<Vec<Arc<DiagIoObservation>>>>,
    }

    impl axum::serve::Listener for DiagObservedListener {
        type Io = DiagObservedIo<tokio::net::TcpStream>;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            let (stream, addr) = self.inner.accept().await.unwrap();
            let observation = Arc::new(DiagIoObservation::default());
            self.observations
                .lock()
                .unwrap()
                .push(Arc::clone(&observation));
            (
                DiagObservedIo {
                    inner: stream,
                    observation,
                },
                addr,
            )
        }

        fn local_addr(&self) -> std::io::Result<Self::Addr> {
            self.inner.local_addr()
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DiagTransport {
        AxumServeDefault,
        HyperHttp1HalfCloseFalse,
        HyperHttp1HalfCloseTrue,
    }

    impl DiagTransport {
        fn label(self) -> &'static str {
            match self {
                Self::AxumServeDefault => "axum_serve_default_http1",
                Self::HyperHttp1HalfCloseFalse => "hyper_http1_half_close_false",
                Self::HyperHttp1HalfCloseTrue => "hyper_http1_half_close_true",
            }
        }
    }

    struct DiagServer {
        transport: DiagTransport,
        addr: SocketAddr,
        handle: tokio::task::JoinHandle<()>,
        observations: Arc<Mutex<Vec<Arc<DiagIoObservation>>>>,
    }

    impl Drop for DiagServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn start_diag_server(transport: DiagTransport, app: axum::Router) -> DiagServer {
        use hyper_util::rt::TokioIo;
        use hyper_util::service::TowerToHyperService;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let observations = Arc::new(Mutex::new(Vec::new()));
        let handle = match transport {
            DiagTransport::AxumServeDefault => {
                let listener = DiagObservedListener {
                    inner: listener,
                    observations: Arc::clone(&observations),
                };
                tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                })
            }
            DiagTransport::HyperHttp1HalfCloseFalse | DiagTransport::HyperHttp1HalfCloseTrue => {
                let obs_for_accept = Arc::clone(&observations);
                tokio::spawn(async move {
                    loop {
                        let Ok((stream, _)) = listener.accept().await else {
                            break;
                        };
                        let observation = Arc::new(DiagIoObservation::default());
                        obs_for_accept
                            .lock()
                            .unwrap()
                            .push(Arc::clone(&observation));
                        let app = app.clone();
                        let half_close = transport == DiagTransport::HyperHttp1HalfCloseTrue;
                        tokio::spawn(async move {
                            let io = TokioIo::new(DiagObservedIo {
                                inner: stream,
                                observation,
                            });
                            let service = TowerToHyperService::new(app);
                            let mut builder = hyper::server::conn::http1::Builder::new();
                            builder.half_close(half_close);
                            let _ = builder.serve_connection(io, service).await;
                        });
                    }
                })
            }
        };
        DiagServer {
            transport,
            addr,
            handle,
            observations,
        }
    }

    #[derive(Debug)]
    enum DiagClientRead {
        Full { status: u16, body: Vec<u8> },
        EofZero,
        Partial(String),
        IoError(String),
        Timeout,
    }

    fn diag_decode_chunked(mut rest: &str) -> Option<String> {
        let mut out = String::new();
        loop {
            let (size_hex, after) = rest.split_once("\r\n")?;
            let size = usize::from_str_radix(size_hex.trim(), 16).ok()?;
            if size == 0 {
                return Some(out);
            }
            if after.len() < size + 2 {
                return None;
            }
            out.push_str(&after[..size]);
            rest = &after[size + 2..];
        }
    }

    async fn diag_read_http_response(
        stream: &mut tokio::net::TcpStream,
        timeout: Duration,
    ) -> DiagClientRead {
        use tokio::io::AsyncReadExt;
        let mut raw = Vec::new();
        match tokio::time::timeout(timeout, stream.read_to_end(&mut raw)).await {
            Err(_) => DiagClientRead::Timeout,
            Ok(Err(error)) => DiagClientRead::IoError(format!("{:?}", error.kind())),
            Ok(Ok(_)) => {
                if raw.is_empty() {
                    return DiagClientRead::EofZero;
                }
                let text = String::from_utf8_lossy(&raw);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    return DiagClientRead::Partial(format!(
                        "missing_header_separator_bytes_{}",
                        raw.len()
                    ));
                };
                let Some(status) = head
                    .split_whitespace()
                    .nth(1)
                    .and_then(|value| value.parse::<u16>().ok())
                else {
                    return DiagClientRead::Partial("bad_status_line".to_string());
                };
                let decoded = if head
                    .to_ascii_lowercase()
                    .contains("transfer-encoding: chunked")
                {
                    match diag_decode_chunked(body) {
                        Some(decoded) => decoded,
                        None => return DiagClientRead::Partial("bad_chunked_body".to_string()),
                    }
                } else {
                    body.to_string()
                };
                DiagClientRead::Full {
                    status,
                    body: decoded.into_bytes(),
                }
            }
        }
    }

    fn diag_summarize_client_read(
        read: &DiagClientRead,
    ) -> (String, Option<u16>, Option<Value>, bool) {
        match read {
            DiagClientRead::Full { status, body } => match serde_json::from_slice::<Value>(body) {
                Ok(json) => (
                    format!("http_{}_json_bytes_{}", status, body.len()),
                    Some(*status),
                    Some(json),
                    true,
                ),
                Err(error) => (
                    format!("http_{}_non_json_{error}", status),
                    Some(*status),
                    None,
                    true,
                ),
            },
            DiagClientRead::EofZero => ("eof_zero_bytes".to_string(), None, None, false),
            DiagClientRead::Partial(reason) => (format!("partial:{reason}"), None, None, false),
            DiagClientRead::IoError(kind) => (format!("io_error:{kind}"), None, None, false),
            DiagClientRead::Timeout => ("timeout".to_string(), None, None, false),
        }
    }

    async fn diag_tcp_get_json(addr: SocketAddr, uri: &str) -> Result<(u16, Value), String> {
        let mut stream =
            tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
                .await
                .map_err(|_| "connect_timeout".to_string())?
                .map_err(|error| format!("connect:{:?}", error.kind()))?;
        tcp_send_get(&mut stream, addr, uri).await;
        match diag_read_http_response(&mut stream, Duration::from_secs(5)).await {
            DiagClientRead::Full { status, body } => {
                let json = serde_json::from_slice(&body)
                    .map_err(|error| format!("json_decode:{error}"))?;
                Ok((status, json))
            }
            other => Err(format!("{other:?}")),
        }
    }

    async fn diag_wait_until<F: FnMut() -> bool>(timeout: Duration, mut condition: F) -> bool {
        let started = Instant::now();
        loop {
            if condition() {
                return true;
            }
            if started.elapsed() >= timeout {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Wait for the server-side transport read terminal signal or handler drop
    /// (prompt for default/FIN-drop transports), then allow a bounded settle
    /// window for handler drop after a terminal event. A transport that keeps
    /// the handler alive (hyper half_close=true) simply times out this bounded
    /// observation window; the actual response delivery is checked separately.
    async fn diag_wait_terminal_or_drop(
        observation: &DiagIoObservation,
        cancel_flag: &SearchCancelFlag,
    ) -> bool {
        let observed = diag_wait_until(Duration::from_secs(1), || {
            observation.read_terminal().is_some() || cancel_flag.is_cancelled()
        })
        .await;
        if observed && !cancel_flag.is_cancelled() {
            let _ =
                diag_wait_until(Duration::from_millis(150), || cancel_flag.is_cancelled()).await;
        }
        cancel_flag.is_cancelled()
    }

    async fn diag_connect_observed(
        addr: SocketAddr,
        observations: &Arc<Mutex<Vec<Arc<DiagIoObservation>>>>,
        before_len: usize,
    ) -> (tokio::net::TcpStream, Arc<DiagIoObservation>) {
        let stream =
            tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
                .await
                .expect("connect timeout")
                .unwrap();
        let observation = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(observation) = observations.lock().unwrap().get(before_len).cloned() {
                    break observation;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("server must accept connection");
        (stream, observation)
    }

    async fn diag_await_gate(
        rx: std::sync::mpsc::Receiver<(usize, Option<SearchCancelFlag>)>,
    ) -> (usize, SearchCancelFlag) {
        let entered = tokio::time::timeout(
            Duration::from_secs(6),
            tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(5))),
        )
        .await
        .expect("checkpoint gate timeout")
        .expect("checkpoint gate join")
        .expect("worker must enter cooperative checkpoint");
        let (checkpoint, flag) = entered;
        (
            checkpoint,
            flag.expect("armed test route owns cancel ownership flag"),
        )
    }

    struct DiagCounters {
        queue_entries: u64,
        queue_acquired: u64,
        started: u64,
        finished: u64,
        succeeded: u64,
        errored: u64,
        panicked: u64,
        cancelled: u64,
        cancelled_before_start: u64,
        never_started: u64,
    }

    impl DiagCounters {
        fn from_health(health: &Value) -> Self {
            let admission = &health["admission"];
            let field = |name: &str| admission[name].as_u64().unwrap();
            Self {
                queue_entries: field("queue_entries_total"),
                queue_acquired: field("queue_acquired_total"),
                started: field("executions_started_total"),
                finished: field("executions_finished_total"),
                succeeded: field("executions_succeeded_total"),
                errored: field("executions_errored_total"),
                panicked: field("executions_panicked_total"),
                cancelled: field("search_cancelled_executions_total"),
                cancelled_before_start: field("search_cancelled_before_start_total"),
                never_started: field("executions_never_started_total"),
            }
        }

        fn delta(&self, health: &Value) -> Value {
            let admission = &health["admission"];
            let field = |name: &str| admission[name].as_u64().unwrap();
            json!({
                "queue_entries_total": field("queue_entries_total").saturating_sub(self.queue_entries),
                "queue_acquired_total": field("queue_acquired_total").saturating_sub(self.queue_acquired),
                "executions_started_total": field("executions_started_total").saturating_sub(self.started),
                "executions_finished_total": field("executions_finished_total").saturating_sub(self.finished),
                "executions_succeeded_total": field("executions_succeeded_total").saturating_sub(self.succeeded),
                "executions_errored_total": field("executions_errored_total").saturating_sub(self.errored),
                "executions_panicked_total": field("executions_panicked_total").saturating_sub(self.panicked),
                "search_cancelled_executions_total": field("search_cancelled_executions_total").saturating_sub(self.cancelled),
                "search_cancelled_before_start_total": field("search_cancelled_before_start_total").saturating_sub(self.cancelled_before_start),
                "executions_never_started_total": field("executions_never_started_total").saturating_sub(self.never_started),
            })
        }
    }

    fn diag_gauges(health: &Value) -> Value {
        json!({
            "executing_now": health["admission"]["executing_now"],
            "in_flight_now": health["admission"]["in_flight_now"],
            "available_permits": health["admission"]["available_permits"],
            "waiting_now": health["admission"]["waiting_now"],
            "active_jobs": health["active_jobs"],
        })
    }

    async fn diag_wait_terminal_health(
        app: &axum::Router,
        base: &DiagCounters,
        expected_requests: usize,
        workers: usize,
    ) -> Value {
        let mut last = Value::Null;
        for _ in 0..500 {
            let (status, health) = router_response(app, "/api/v1/health").await;
            assert_eq!(status, StatusCode::OK, "{health}");
            last = health;
            let started = last["admission"]["executions_started_total"]
                .as_u64()
                .unwrap()
                .saturating_sub(base.started);
            let finished = last["admission"]["executions_finished_total"]
                .as_u64()
                .unwrap()
                .saturating_sub(base.finished);
            let cancelled = last["admission"]["search_cancelled_executions_total"]
                .as_u64()
                .unwrap()
                .saturating_sub(base.cancelled);
            let gauges_clean = last["admission"]["executing_now"] == 0
                && last["admission"]["in_flight_now"] == 0
                && last["admission"]["available_permits"].as_u64() == Some(workers as u64)
                && last["admission"]["waiting_now"] == 0;
            if started == expected_requests as u64
                && finished + cancelled == expected_requests as u64
                && gauges_clean
            {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("worker terminal health timeout; last={last}");
    }

    fn diag_single_worker_end(delta: &Value) -> &'static str {
        if delta["search_cancelled_executions_total"]
            .as_u64()
            .unwrap_or(0)
            > 0
        {
            "cancelled"
        } else if delta["executions_succeeded_total"].as_u64().unwrap_or(0) > 0 {
            "succeeded"
        } else if delta["executions_errored_total"].as_u64().unwrap_or(0) > 0 {
            "errored"
        } else if delta["executions_panicked_total"].as_u64().unwrap_or(0) > 0 {
            "panicked"
        } else {
            "unknown"
        }
    }

    fn diag_search_response_matches_oracle(
        body: &Value,
        snapshot: &str,
        oracle_hits: &[Value],
        limit: usize,
    ) -> bool {
        let body_hits = body["hits"].as_array();
        let expected_hits = json!(oracle_hits);
        let expected_complete = oracle_hits.len() <= limit;
        body["snapshot_id"] == snapshot
            && body_hits.is_some_and(|hits| json!(hits) == expected_hits)
            && body["complete"] == expected_complete
            && body["truncated"] == false
            && body["next_offset"].is_null()
    }

    async fn diag_recovery(
        addr: SocketAddr,
        app: &axum::Router,
        fx: &RealGitAbFixture,
        oracle_b: &[Value],
    ) -> (bool, bool, Value) {
        let (status, file_body) = diag_tcp_get_json(
            addr,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap_or_else(|error| panic!("recovery file request failed: {error}"));
        let file_ok = status == 200
            && file_body["snapshot_id"] == fx.gen_b
            && file_body["lines"] == json!(raw_blob_lines(&fx.blobs_b, "src/000_a.c"));
        let (status, search_body) = diag_tcp_get_json(
            addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap_or_else(|error| panic!("recovery search request failed: {error}"));
        let search_ok = status == 200
            && diag_search_response_matches_oracle(&search_body, &fx.gen_b, oracle_b, 100);
        if !file_ok || !search_ok {
            println!(
                "HTTP1_DISCONNECT_RECOVERY_MISMATCH file_ok={file_ok} search_ok={search_ok} file={file_body} search={search_body}"
            );
        }
        let (status, health) = router_response(app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{health}");
        (file_ok, search_ok, diag_gauges(&health))
    }

    fn diag_next_query(seq: &mut usize) -> String {
        let query = format!("order_needle{}", " ".repeat(*seq));
        *seq += 1;
        query
    }

    fn diag_test_uri(query: &str, snapshot: &str) -> String {
        format!(
            "/api/v1/test/search-cancel?q={}&snapshot_id={snapshot}",
            query.replace(' ', "%20")
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn diag_run_single_scenario(
        server: &DiagServer,
        app: &axum::Router,
        fx: &RealGitAbFixture,
        oracle_b: &[Value],
        scenario: &'static str,
        repeat: usize,
        seq: &mut usize,
    ) -> Value {
        use tokio::io::AsyncWriteExt;
        const WORKERS: usize = 2;
        let (status, base_health) = router_response(app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{base_health}");
        let base = DiagCounters::from_health(&base_health);

        let query = diag_next_query(seq);
        let uri = diag_test_uri(&query, &fx.gen_b);
        let (entered_rx, release_tx) = search_disconnect_test_hook::install_after(&query, 3);
        let obs_before = server.observations.lock().unwrap().len();
        let (mut client, observation) =
            diag_connect_observed(server.addr, &server.observations, obs_before).await;
        tcp_send_get(&mut client, server.addr, &uri).await;
        let (checkpoint, cancel_flag) = diag_await_gate(entered_rx).await;
        assert_eq!(checkpoint, 4);
        assert!(!cancel_flag.is_cancelled());
        let (status, gate_health) = router_response(app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{gate_health}");
        let gate_gauges = diag_gauges(&gate_health);

        let close_method;
        let handler_drop_before_release;
        let client_read_outcome;
        let mut response_status = None;
        let mut response_json: Option<Value> = None;
        let mut response_delivered = false;
        match scenario {
            "normal_full_get" => {
                close_method = "none_client_reads_full_get_response";
                handler_drop_before_release = cancel_flag.is_cancelled();
                release_tx.send(()).unwrap();
                let read = diag_read_http_response(&mut client, Duration::from_secs(5)).await;
                let (summary, status_code, json, delivered) = diag_summarize_client_read(&read);
                client_read_outcome = summary;
                response_status = status_code;
                response_json = json;
                response_delivered = delivered;
                drop(client);
            }
            "client_full_fin_close" => {
                close_method = "client_full_drop_FIN";
                drop(client);
                handler_drop_before_release =
                    diag_wait_terminal_or_drop(&observation, &cancel_flag).await;
                release_tx.send(()).unwrap();
                client_read_outcome = "client_socket_dropped_no_read".to_string();
            }
            "half_close_shutdown_write_and_read" => {
                close_method = "client_shutdown_SHUT_WR_read_side_open";
                client.shutdown().await.unwrap();
                let read_task = tokio::spawn(async move {
                    diag_read_http_response(&mut client, Duration::from_secs(5)).await
                });
                handler_drop_before_release =
                    diag_wait_terminal_or_drop(&observation, &cancel_flag).await;
                release_tx.send(()).unwrap();
                let read = tokio::time::timeout(Duration::from_secs(6), read_task)
                    .await
                    .map(|joined| joined.expect("half-close client read task join"))
                    .unwrap_or(DiagClientRead::Timeout);
                let (summary, status_code, json, delivered) = diag_summarize_client_read(&read);
                client_read_outcome = summary;
                response_status = status_code;
                response_json = json;
                response_delivered = delivered;
            }
            "abortive_rst_close" => {
                close_method = "client_set_zero_linger_drop_RST";
                client.set_zero_linger().unwrap();
                drop(client);
                handler_drop_before_release =
                    diag_wait_terminal_or_drop(&observation, &cancel_flag).await;
                release_tx.send(()).unwrap();
                client_read_outcome = "client_socket_rst_no_read".to_string();
            }
            _ => unreachable!("unknown diagnostic scenario"),
        }
        let final_health = diag_wait_terminal_health(app, &base, 1, WORKERS).await;
        let metrics_delta = base.delta(&final_health);
        let worker_end = diag_single_worker_end(&metrics_delta);
        let response_oracle_match = response_json
            .as_ref()
            .map(|body| diag_search_response_matches_oracle(body, &fx.gen_b, oracle_b, 100));
        let (recovery_file_ok, recovery_search_ok, recovery_gauges) =
            diag_recovery(server.addr, app, fx, oracle_b).await;
        let row = json!({
            "transport": server.transport.label(),
            "transport_detail": match server.transport {
                DiagTransport::AxumServeDefault => {
                    "axum::serve(listener, router) + hyper-util auto HTTP/1 (transparent ObservedIo wrapper)"
                }
                DiagTransport::HyperHttp1HalfCloseFalse => {
                    "isolated hyper http1::Builder::half_close(false) (transparent ObservedIo wrapper)"
                }
                DiagTransport::HyperHttp1HalfCloseTrue => {
                    "isolated hyper http1::Builder::half_close(true) (transparent ObservedIo wrapper)"
                }
            },
            "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            "scenario": scenario,
            "repeat": repeat,
            "request_fully_sent_and_parsed": true,
            "checkpoint": checkpoint,
            "close_method": close_method,
            "handler_drop_before_release": handler_drop_before_release,
            "cancel_flag_after_terminal": cancel_flag.is_cancelled(),
            "server_read_bytes": observation.read_bytes.load(Ordering::Relaxed),
            "server_read_terminal": observation.read_terminal(),
            "server_write_bytes": observation.write_bytes.load(Ordering::Relaxed),
            "server_write_error": observation.write_error(),
            "client_read_outcome": client_read_outcome,
            "response_delivered": response_delivered,
            "response_status": response_status,
            "response_oracle_match": response_oracle_match,
            "worker_end": worker_end,
            "gate_gauges": gate_gauges,
            "metrics_delta": metrics_delta,
            "final_gauges": diag_gauges(&final_health),
            "recovery_file_ok": recovery_file_ok,
            "recovery_search_ok": recovery_search_ok,
            "recovery_gauges": recovery_gauges,
        });
        println!("HTTP1_DISCONNECT_CELL {}", row);
        row
    }

    async fn diag_run_parallel_scenario(
        server: &DiagServer,
        app: &axum::Router,
        fx: &RealGitAbFixture,
        oracle_b: &[Value],
        repeat: usize,
        seq: &mut usize,
    ) -> Value {
        const WORKERS: usize = 2;
        let (status, base_health) = router_response(app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{base_health}");
        let base = DiagCounters::from_health(&base_health);

        let normal_query = diag_next_query(seq);
        let disconnect_query = diag_next_query(seq);
        let (normal_rx, normal_release) =
            search_disconnect_test_hook::install_after(&normal_query, 3);
        let (disconnect_rx, disconnect_release) =
            search_disconnect_test_hook::install_after(&disconnect_query, 3);
        let before_normal = server.observations.lock().unwrap().len();
        let (mut normal_client, normal_obs) =
            diag_connect_observed(server.addr, &server.observations, before_normal).await;
        let before_disconnect = server.observations.lock().unwrap().len();
        let (mut disconnect_client, disconnect_obs) =
            diag_connect_observed(server.addr, &server.observations, before_disconnect).await;
        tcp_send_get(
            &mut normal_client,
            server.addr,
            &diag_test_uri(&normal_query, &fx.gen_b),
        )
        .await;
        tcp_send_get(
            &mut disconnect_client,
            server.addr,
            &diag_test_uri(&disconnect_query, &fx.gen_b),
        )
        .await;
        let (normal_checkpoint, normal_flag) = diag_await_gate(normal_rx).await;
        let (disconnect_checkpoint, disconnect_flag) = diag_await_gate(disconnect_rx).await;
        assert_eq!(normal_checkpoint, 4);
        assert_eq!(disconnect_checkpoint, 4);
        assert!(!normal_flag.is_cancelled());
        assert!(!disconnect_flag.is_cancelled());
        let (status, gate_health) = router_response(app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{gate_health}");
        let gate_gauges = diag_gauges(&gate_health);

        drop(disconnect_client);
        let disconnect_drop_before_release =
            diag_wait_terminal_or_drop(&disconnect_obs, &disconnect_flag).await;
        let normal_flag_before_release = normal_flag.is_cancelled();
        normal_release.send(()).unwrap();
        disconnect_release.send(()).unwrap();

        let read = diag_read_http_response(&mut normal_client, Duration::from_secs(5)).await;
        let (summary, status_code, json, delivered) = diag_summarize_client_read(&read);
        let normal_oracle_match = json
            .as_ref()
            .map(|body| diag_search_response_matches_oracle(body, &fx.gen_b, oracle_b, 100));
        let normal_response_ok =
            delivered && status_code == Some(200) && normal_oracle_match == Some(true);
        drop(normal_client);
        let final_health = diag_wait_terminal_health(app, &base, 2, WORKERS).await;
        let metrics_delta = base.delta(&final_health);
        let cancelled_delta = metrics_delta["search_cancelled_executions_total"]
            .as_u64()
            .unwrap_or(0);
        let finished_delta = metrics_delta["executions_finished_total"]
            .as_u64()
            .unwrap_or(0);
        let worker_end_normal = if normal_response_ok {
            "succeeded"
        } else {
            "unknown"
        };
        let worker_end_disconnect = if cancelled_delta >= 1 {
            "cancelled"
        } else if finished_delta >= 2 {
            "succeeded"
        } else {
            "unknown"
        };
        // `normal_flag.is_cancelled()` after terminal is expected because the
        // normal-completion guard drops after success; only a flag already set
        // while the normal worker was gated would prove signal cross-talk.
        let signal_crossed = normal_flag_before_release || !normal_response_ok;
        let (recovery_file_ok, recovery_search_ok, recovery_gauges) =
            diag_recovery(server.addr, app, fx, oracle_b).await;
        let row = json!({
            "transport": server.transport.label(),
            "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            "scenario": "parallel_normal_get_and_peer_fin_close",
            "repeat": repeat,
            "request_fully_sent_and_parsed": true,
            "normal_checkpoint": normal_checkpoint,
            "disconnect_checkpoint": disconnect_checkpoint,
            "close_method": "disconnect_client_full_drop_FIN_normal_client_reads_response",
            "normal_handler_drop_before_release": normal_flag_before_release,
            "disconnect_handler_drop_before_release": disconnect_drop_before_release,
            "normal_cancel_flag_after_terminal": normal_flag.is_cancelled(),
            "disconnect_cancel_flag_after_terminal": disconnect_flag.is_cancelled(),
            "normal_server_read_terminal": normal_obs.read_terminal(),
            "normal_server_write_bytes": normal_obs.write_bytes.load(Ordering::Relaxed),
            "disconnect_server_read_terminal": disconnect_obs.read_terminal(),
            "disconnect_server_write_bytes": disconnect_obs.write_bytes.load(Ordering::Relaxed),
            "disconnect_server_write_error": disconnect_obs.write_error(),
            "normal_client_read_outcome": summary,
            "normal_response_delivered": delivered,
            "normal_response_status": status_code,
            "normal_response_oracle_match": normal_oracle_match,
            "worker_end_normal": worker_end_normal,
            "worker_end_disconnect": worker_end_disconnect,
            "signal_crossed": signal_crossed,
            "gate_gauges": gate_gauges,
            "metrics_delta": metrics_delta,
            "final_gauges": diag_gauges(&final_health),
            "recovery_file_ok": recovery_file_ok,
            "recovery_search_ok": recovery_search_ok,
            "recovery_gauges": recovery_gauges,
        });
        println!("HTTP1_DISCONNECT_CELL {}", row);
        row
    }

    #[tokio::test]
    async fn http1_disconnect_signal_transport_matrix_diagnostic() {
        let fx = build_real_git_ab_fixture();
        let oracle_b = raw_blob_needle_hits(&fx.blobs_b, "order_needle");
        assert!(oracle_b.len() >= 2, "diagnostic search must be non-empty");
        let mut seq = 1usize;
        let mut rows = Vec::new();
        for transport in [
            DiagTransport::AxumServeDefault,
            DiagTransport::HyperHttp1HalfCloseFalse,
            DiagTransport::HyperHttp1HalfCloseTrue,
        ] {
            let pool =
                xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 2)
                    .unwrap();
            let app = router_with_workers_and_limits(
                pool,
                None,
                2,
                Vec::new(),
                None,
                Some(Duration::from_secs(30)),
            );
            let server = start_diag_server(transport, app.clone()).await;
            for repeat in 0..3usize {
                for scenario in [
                    "normal_full_get",
                    "client_full_fin_close",
                    "half_close_shutdown_write_and_read",
                    "abortive_rst_close",
                ] {
                    rows.push(
                        diag_run_single_scenario(
                            &server, &app, &fx, &oracle_b, scenario, repeat, &mut seq,
                        )
                        .await,
                    );
                }
                rows.push(
                    diag_run_parallel_scenario(&server, &app, &fx, &oracle_b, repeat, &mut seq)
                        .await,
                );
            }
        }
        assert_eq!(rows.len(), 45);
        for row in &rows {
            assert_eq!(row["request_fully_sent_and_parsed"], true, "{row}");
            assert_eq!(row["recovery_file_ok"], true, "{row}");
            assert_eq!(row["recovery_search_ok"], true, "{row}");
            assert_eq!(row["final_gauges"]["executing_now"], 0, "{row}");
            assert_eq!(row["final_gauges"]["in_flight_now"], 0, "{row}");
            assert_eq!(row["final_gauges"]["available_permits"], 2, "{row}");
            assert_eq!(row["recovery_gauges"]["executing_now"], 0, "{row}");
            assert_eq!(row["recovery_gauges"]["in_flight_now"], 0, "{row}");
            assert_eq!(row["recovery_gauges"]["available_permits"], 2, "{row}");
            assert_eq!(
                row["metrics_delta"]["search_cancelled_before_start_total"], 0,
                "{row}"
            );
            let scenario = row["scenario"].as_str().unwrap();
            if scenario == "normal_full_get" {
                assert_eq!(row["checkpoint"], 4, "{row}");
                assert_eq!(row["handler_drop_before_release"], false, "{row}");
                assert_eq!(row["response_delivered"], true, "{row}");
                assert_eq!(row["response_status"], 200, "{row}");
                assert_eq!(row["response_oracle_match"], true, "{row}");
                assert_eq!(row["worker_end"], "succeeded", "{row}");
            } else if scenario == "parallel_normal_get_and_peer_fin_close" {
                assert_eq!(row["normal_checkpoint"], 4, "{row}");
                assert_eq!(row["disconnect_checkpoint"], 4, "{row}");
                assert_eq!(row["normal_handler_drop_before_release"], false, "{row}");
                assert_eq!(row["normal_response_delivered"], true, "{row}");
                assert_eq!(row["normal_response_status"], 200, "{row}");
                assert_eq!(row["normal_response_oracle_match"], true, "{row}");
                assert_eq!(row["worker_end_normal"], "succeeded", "{row}");
                assert_eq!(row["signal_crossed"], false, "{row}");
                assert_eq!(row["metrics_delta"]["executions_started_total"], 2, "{row}");
            } else {
                assert_eq!(row["checkpoint"], 4, "{row}");
                if scenario != "half_close_shutdown_write_and_read" {
                    assert_eq!(row["response_delivered"], false, "{row}");
                }
                assert!(matches!(
                    row["worker_end"].as_str(),
                    Some("cancelled") | Some("succeeded") | Some("errored")
                ));
            }
        }
        // Half-close semantics split: half_close(true) preserves the real
        // response while the current default transport drops the handler on
        // the same client SHUT_WR (which is why FIN cannot be trusted as cancel).
        for row in rows
            .iter()
            .filter(|row| row["scenario"] == "half_close_shutdown_write_and_read")
        {
            match row["transport"].as_str().unwrap() {
                "hyper_http1_half_close_true" => {
                    assert_eq!(row["handler_drop_before_release"], false, "{row}");
                    assert_eq!(row["response_delivered"], true, "{row}");
                    assert_eq!(row["response_status"], 200, "{row}");
                    assert_eq!(row["response_oracle_match"], true, "{row}");
                    assert_eq!(row["worker_end"], "succeeded", "{row}");
                }
                "axum_serve_default_http1" | "hyper_http1_half_close_false" => {
                    assert_eq!(row["handler_drop_before_release"], true, "{row}");
                    assert_eq!(row["worker_end"], "cancelled", "{row}");
                }
                other => panic!("unexpected transport {other}"),
            }
        }
        println!(
            "HTTP1_DISCONNECT_MATRIX_COMPLETE rows={} os={} deps=axum-0.8.9+hyper-1.13.1+hyper-util-0.1.21+tokio-1.54.1",
            rows.len(),
            std::env::consts::OS
        );
    }

    // -----------------------------------------------------------------------
    // #182 explicit opt-in loopback h2c HTTP/2 per-stream search cancellation
    // -----------------------------------------------------------------------

    use axum::body::Bytes as H2Bytes;
    use axum::http::{Request as HttpRequest, Response as HttpResponse};

    struct H2TestServer {
        addr: SocketAddr,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for H2TestServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn h2_start_test_server(app: axum::Router) -> H2TestServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = h2c_search_cancel::serve_h2c(listener, app).await;
        });
        H2TestServer { addr, handle }
    }

    struct H2TestClient {
        send: h2::client::SendRequest<H2Bytes>,
        control: std::net::TcpStream,
        conn_task: Option<tokio::task::JoinHandle<Result<(), h2::Error>>>,
    }

    impl H2TestClient {
        async fn connect(addr: SocketAddr) -> Self {
            Self::connect_with_initial_window(addr, None).await
        }

        async fn connect_with_initial_window(
            addr: SocketAddr,
            initial_window_size: Option<u32>,
        ) -> Self {
            let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            let std_tcp = tcp.into_std().unwrap();
            let control = std_tcp.try_clone().unwrap();
            let tcp = tokio::net::TcpStream::from_std(std_tcp).unwrap();
            let mut builder = h2::client::Builder::new();
            if let Some(window) = initial_window_size {
                builder.initial_window_size(window);
            }
            let (send, connection) = builder.handshake::<_, H2Bytes>(tcp).await.unwrap();
            let conn_task = Some(tokio::spawn(connection));
            Self {
                send,
                control,
                conn_task,
            }
        }

        async fn get(
            &mut self,
            addr: SocketAddr,
            path_query: &str,
        ) -> (h2::client::ResponseFuture, h2::SendStream<H2Bytes>) {
            std::future::poll_fn(|cx| self.send.poll_ready(cx))
                .await
                .unwrap();
            let request = HttpRequest::builder()
                .method("GET")
                .uri(format!("http://{addr}{path_query}"))
                .body(())
                .unwrap();
            self.send.send_request(request, true).unwrap()
        }

        fn shutdown_write(&self) {
            let _ = self.control.shutdown(std::net::Shutdown::Write);
        }

        fn shutdown_both(&self) {
            let _ = self.control.shutdown(std::net::Shutdown::Both);
        }

        async fn close(mut self) {
            let _ = self.control.shutdown(std::net::Shutdown::Both);
            if let Some(task) = self.conn_task.take() {
                let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
            }
        }
    }

    struct H2RawInjectProxy {
        addr: SocketAddr,
        inject_tx: tokio::sync::mpsc::UnboundedSender<(Vec<u8>, tokio::sync::oneshot::Sender<()>)>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for H2RawInjectProxy {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    impl H2RawInjectProxy {
        async fn inject(&self, bytes: Vec<u8>) {
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            self.inject_tx.send((bytes, ack_tx)).unwrap();
            tokio::time::timeout(Duration::from_secs(2), ack_rx)
                .await
                .expect("raw inject write ack timeout")
                .expect("raw inject channel closed");
        }
    }

    async fn h2_start_raw_inject_proxy(upstream: SocketAddr) -> H2RawInjectProxy {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (inject_tx, mut inject_rx) =
            tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, tokio::sync::oneshot::Sender<()>)>();
        let handle = tokio::spawn(async move {
            let Ok((client, _)) = listener.accept().await else {
                return;
            };
            let Ok(upstream_stream) = tokio::net::TcpStream::connect(upstream).await else {
                return;
            };
            let (mut client_read, mut client_write) = tokio::io::split(client);
            let (mut upstream_read, mut upstream_write) = tokio::io::split(upstream_stream);
            // Join the directional futures directly (not detached child tasks)
            // so aborting/dropping this proxy handle closes both sockets.
            let client_to_server = async move {
                let mut buffer = [0u8; 8192];
                let mut inject_open = true;
                loop {
                    tokio::select! {
                        read = client_read.read(&mut buffer) => {
                            match read {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if upstream_write.write_all(&buffer[..n]).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        injected = inject_rx.recv(), if inject_open => {
                            match injected {
                                Some((bytes, ack)) => {
                                    if upstream_write.write_all(&bytes).await.is_err() {
                                        break;
                                    }
                                    let _ = ack.send(());
                                }
                                None => {
                                    inject_open = false;
                                }
                            }
                        }
                    }
                }
            };
            let server_to_client = async move {
                let mut buffer = [0u8; 8192];
                loop {
                    match upstream_read.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if client_write.write_all(&buffer[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            };
            tokio::join!(client_to_server, server_to_client);
        });
        H2RawInjectProxy {
            addr,
            inject_tx,
            handle,
        }
    }

    fn h2_goaway_frame() -> Vec<u8> {
        // Frame header: length=8, type=GOAWAY(7), flags=0, stream=0;
        // payload: last_stream_id=0, error_code=NO_ERROR(0).
        vec![0, 0, 8, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    }

    fn h2_rst_stream_cancel_frame(stream_id: u32) -> Vec<u8> {
        let id = stream_id.to_be_bytes();
        // Frame header: length=4, type=RST_STREAM(3), flags=0, stream id;
        // payload: error_code=CANCEL(8).
        vec![0, 0, 4, 3, 0, id[0], id[1], id[2], id[3], 0, 0, 0, 8]
    }

    async fn h2_read_response(
        response: HttpResponse<h2::RecvStream>,
    ) -> Result<(u16, H2Bytes), String> {
        let status = response.status().as_u16();
        let mut body = response.into_body();
        let mut out = Vec::new();
        loop {
            match body.data().await {
                Some(Ok(chunk)) => {
                    let len = chunk.len();
                    body.flow_control()
                        .release_capacity(len)
                        .map_err(|error| error.to_string())?;
                    out.extend_from_slice(&chunk);
                }
                Some(Err(error)) => return Err(error.to_string()),
                None => break,
            }
        }
        Ok((status, H2Bytes::from(out)))
    }

    async fn h2_get_json(
        client: &mut H2TestClient,
        addr: SocketAddr,
        path_query: &str,
    ) -> Result<(u16, Value), String> {
        let (response_future, _send) = client.get(addr, path_query).await;
        let response = response_future
            .await
            .map_err(|error| format!("response:{error}"))?;
        let (status, body) = h2_read_response(response).await?;
        let json =
            serde_json::from_slice::<Value>(&body).map_err(|error| format!("json:{error}"))?;
        Ok((status, json))
    }

    async fn h2_health(app: &axum::Router) -> Value {
        let (status, health) = router_response(app, "/api/v1/health").await;
        assert_eq!(status, StatusCode::OK, "{health}");
        health
    }

    fn h2_gauges_clean(health: &Value, permits: u64) -> bool {
        health["admission"]["executing_now"] == 0
            && health["admission"]["in_flight_now"] == 0
            && health["admission"]["waiting_now"] == 0
            && health["admission"]["available_permits"].as_u64() == Some(permits)
            && health["active_jobs"] == 0
    }

    async fn h2_wait_health<F: Fn(&Value) -> bool>(app: &axum::Router, predicate: F) -> Value {
        for _ in 0..500 {
            let health = h2_health(app).await;
            if predicate(&health) {
                return health;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "h2 health condition timed out; last={}",
            h2_health(app).await
        );
    }

    async fn h2_wait_slots<F: Fn() -> bool>(label: &str, predicate: F) {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if predicate() {
                return;
            }
            if Instant::now() >= deadline {
                panic!(
                    "{label} timed out; active connections={} active streams={} conn_rejections={} stream_rejections={} write_timeouts={}",
                    h2c_search_cancel::test_observation::active_connection_slots(),
                    h2c_search_cancel::test_observation::active_stream_slots(),
                    h2c_search_cancel::test_observation::connection_rejections(),
                    h2c_search_cancel::test_observation::stream_rejections(),
                    h2c_search_cancel::test_observation::write_idle_timeouts(),
                );
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn h2_read_initial_settings(addr: SocketAddr) -> Vec<(u16, u32)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        tcp.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
            .await
            .unwrap();
        // Empty HTTP/2 client SETTINGS frame (length 0, type 4, flags 0).
        tcp.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.unwrap();
        loop {
            let mut header = [0u8; 9];
            tokio::time::timeout(Duration::from_secs(3), tcp.read_exact(&mut header))
                .await
                .expect("server initial SETTINGS header timeout")
                .unwrap();
            let len =
                ((header[0] as usize) << 16) | ((header[1] as usize) << 8) | header[2] as usize;
            let frame_type = header[3];
            let flags = header[4];
            let mut payload = vec![0u8; len];
            if len > 0 {
                tokio::time::timeout(Duration::from_secs(3), tcp.read_exact(&mut payload))
                    .await
                    .expect("server initial SETTINGS payload timeout")
                    .unwrap();
            }
            if frame_type == 4 && flags & 0x1 == 0 {
                return payload
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .map(|chunk| {
                        (
                            u16::from_be_bytes([chunk[0], chunk[1]]),
                            u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]),
                        )
                    })
                    .collect();
            }
        }
    }

    async fn h2_wait_event<F: Fn(&h2c_search_cancel::test_observation::StreamEvent) -> bool>(
        predicate: F,
    ) -> Option<h2c_search_cancel::test_observation::StreamEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(event) = h2c_search_cancel::events_snapshot()
                .into_iter()
                .find(&predicate)
            {
                return Some(event);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    fn h2_next_query(seq: &mut usize) -> String {
        let query = format!("order_needle{}", " ".repeat(*seq));
        *seq += 1;
        query
    }

    fn h2_search_path(query: &str, snapshot: &str) -> String {
        format!(
            "/api/v1/search?q={}&snapshot_id={snapshot}",
            query.replace(' ', "%20")
        )
    }

    async fn h2_await_prestart_flag(
        rx: std::sync::mpsc::Receiver<Option<SearchCancelFlag>>,
    ) -> SearchCancelFlag {
        let entered = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(5))),
        )
        .await
        .expect("prestart gate timeout")
        .expect("prestart gate join")
        .expect("worker must enter prestart gate");
        entered.expect("h2 search route owns explicit cancel flag")
    }

    #[tokio::test]
    async fn h2c_search_stream_cancel_selective_matrix_and_recovery() {
        let fx = build_real_git_ab_fixture();
        let oracle_b = raw_blob_needle_hits(&fx.blobs_b, "order_needle");
        let mut seq = 200usize;

        // Phase 1: same real h2c connection, two gated running searches.
        // Only stream 2 receives a real client RST_STREAM(CANCEL); stream 1
        // must still return the exact raw-blob-oracle HTTP 200 response.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 2).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            2,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let q1 = h2_next_query(&mut seq);
        let q2 = h2_next_query(&mut seq);
        let (gate1_rx, gate1_release) = search_disconnect_test_hook::install_after(&q1, 3);
        let (gate2_rx, gate2_release) = search_disconnect_test_hook::install_after(&q2, 3);
        let (resp1_fut, mut send1) = client
            .get(server.addr, &h2_search_path(&q1, &fx.gen_b))
            .await;
        let id1 = resp1_fut.stream_id().as_u32();
        let (resp2_fut, mut send2) = client
            .get(server.addr, &h2_search_path(&q2, &fx.gen_b))
            .await;
        let id2 = resp2_fut.stream_id().as_u32();
        assert_ne!(id1, id2);
        let gate1 = tokio::spawn(async move { diag_await_gate(gate1_rx).await });
        let gate2 = tokio::spawn(async move { diag_await_gate(gate2_rx).await });
        let (cp1, flag1) = gate1.await.unwrap();
        let (cp2, flag2) = gate2.await.unwrap();
        assert_eq!(cp1, 4);
        assert_eq!(cp2, 4);
        assert!(!flag1.is_cancelled());
        assert!(!flag2.is_cancelled());
        let health = h2_health(&app).await;
        assert_eq!(health["admission"]["executing_now"], 2);
        assert_eq!(health["admission"]["in_flight_now"], 2);
        assert_eq!(health["admission"]["available_permits"], 0);
        assert!(
            h2_wait_event(|event| event.kind == "search_accepted" && event.stream_id == id1)
                .await
                .is_some()
        );
        assert!(
            h2_wait_event(|event| event.kind == "search_accepted" && event.stream_id == id2)
                .await
                .is_some()
        );

        // Real client RST_STREAM(CANCEL) on stream 2 only.
        send2.send_reset(h2::Reason::CANCEL);
        let event =
            h2_wait_event(|event| event.kind == "stream_reset_cancel" && event.stream_id == id2)
                .await
                .expect("server must observe stream2 RST_STREAM(CANCEL) while gated");
        assert_eq!(event.detail.as_deref(), Some("CANCEL"));
        assert!(!h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "stream_reset_cancel" && event.stream_id == id1));
        gate1_release.send(()).unwrap();
        gate2_release.send(()).unwrap();

        let response1 = tokio::time::timeout(Duration::from_secs(5), resp1_fut)
            .await
            .expect("stream1 response timeout")
            .expect("stream1 must succeed");
        let (status1, body1) = h2_read_response(response1).await.unwrap();
        assert_eq!(status1, 200);
        let json1: Value = serde_json::from_slice(&body1).unwrap();
        assert!(diag_search_response_matches_oracle(
            &json1, &fx.gen_b, &oracle_b, 100
        ));
        // Stream 2 receives a reset error, never a partial 200 success body.
        let response2 = tokio::time::timeout(Duration::from_secs(5), resp2_fut)
            .await
            .expect("stream2 response timeout");
        let response2 = response2.expect_err("reset stream2 must not deliver 200");
        assert!(
            response2.reason().is_some() || response2.is_reset() || response2.is_io(),
            "unexpected stream2 client error: {response2:?}"
        );
        let health = h2_wait_health(&app, |h| {
            h["admission"]["search_cancelled_executions_total"] == 1
                && h["admission"]["executions_finished_total"] == 1
                && h2_gauges_clean(h, 2)
        })
        .await;
        assert_eq!(health["admission"]["executions_started_total"], 2);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["executions_panicked_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["queue_cancelled_total"], 0);
        assert_eq!(pool.available_connections(), 2);
        assert!(h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "search_completed" && event.stream_id == id1));
        // Subsequent real file/search recovery over the same live h2c connection.
        let (status, file) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{file}");
        assert_eq!(
            file["lines"],
            json!(raw_blob_lines(&fx.blobs_b, "src/000_a.c"))
        );
        let (status, recovered) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovered}");
        assert!(diag_search_response_matches_oracle(
            &recovered, &fx.gen_b, &oracle_b, 100
        ));

        // Late reset after stream1 already completed must not rewrite success.
        let health_before_late = h2_health(&app).await;
        assert_eq!(
            health_before_late["admission"]["search_cancelled_executions_total"],
            1
        );
        assert!(
            health_before_late["admission"]["executions_succeeded_total"]
                .as_u64()
                .unwrap()
                >= 3
        );
        send1.send_reset(h2::Reason::CANCEL);
        let health_after_late = h2_health(&app).await;
        assert_eq!(
            health_after_late["admission"],
            health_before_late["admission"]
        );
        assert!(!h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "stream_reset_cancel" && event.stream_id == id1));

        // Non-CANCEL reset reason on another running stream: never arm cancel;
        // handler completes with normal success metrics, client sees reset error.
        let q3 = h2_next_query(&mut seq);
        let (gate3_rx, gate3_release) = search_disconnect_test_hook::install_after(&q3, 3);
        let (resp3_fut, mut send3) = client
            .get(server.addr, &h2_search_path(&q3, &fx.gen_b))
            .await;
        let id3 = resp3_fut.stream_id().as_u32();
        let gate3 = tokio::spawn(async move { diag_await_gate(gate3_rx).await });
        let (cp3, flag3) = gate3.await.unwrap();
        assert_eq!(cp3, 4);
        assert!(!flag3.is_cancelled());
        send3.send_reset(h2::Reason::INTERNAL_ERROR);
        let event = h2_wait_event(|event| {
            event.kind == "stream_reset_other_not_cancelled" && event.stream_id == id3
        })
        .await
        .expect("server must observe non-CANCEL stream reset");
        assert_eq!(event.detail.as_deref(), Some("INTERNAL_ERROR"));
        gate3_release.send(()).unwrap();
        let resp3 = tokio::time::timeout(Duration::from_secs(5), resp3_fut)
            .await
            .expect("stream3 response timeout")
            .expect_err("non-CANCEL reset stream must not deliver fabricated 200");
        assert!(resp3.is_reset() || resp3.reason().is_some() || resp3.is_io());
        let base_started = health_before_late["admission"]["executions_started_total"]
            .as_u64()
            .unwrap();
        let base_finished = health_before_late["admission"]["executions_finished_total"]
            .as_u64()
            .unwrap();
        let base_succeeded = health_before_late["admission"]["executions_succeeded_total"]
            .as_u64()
            .unwrap();
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_started_total"] == base_started + 1
                && h["admission"]["executions_finished_total"] == base_finished + 1
                && h["admission"]["executions_succeeded_total"] == base_succeeded + 1
                && h2_gauges_clean(h, 2)
        })
        .await;
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(pool.available_connections(), 2);
        client.close().await;
        drop(server);

        // Phase 2: real queued cancellation (1 worker blocked at checkpoint #4).
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let q_hold = h2_next_query(&mut seq);
        let q_queued = h2_next_query(&mut seq);
        let (hold_rx, hold_release) = search_disconnect_test_hook::install_after(&q_hold, 3);
        let (hold_fut, _hold_send) = client
            .get(server.addr, &h2_search_path(&q_hold, &fx.gen_b))
            .await;
        let hold_gate = tokio::spawn(async move { diag_await_gate(hold_rx).await });
        let (cp_hold, hold_flag) = hold_gate.await.unwrap();
        assert_eq!(cp_hold, 4);
        assert!(!hold_flag.is_cancelled());
        let (queued_fut, mut queued_send) = client
            .get(server.addr, &h2_search_path(&q_queued, &fx.gen_b))
            .await;
        let queued_id = queued_fut.stream_id().as_u32();
        let health = h2_wait_health(&app, |h| h["admission"]["waiting_now"] == 1).await;
        assert_eq!(health["admission"]["queue_entries_total"], 2);
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 1);
        queued_send.send_reset(h2::Reason::CANCEL);
        let event = h2_wait_event(|event| {
            event.kind == "stream_reset_cancel" && event.stream_id == queued_id
        })
        .await
        .expect("server must observe queued stream RST_STREAM(CANCEL)");
        assert_eq!(event.detail.as_deref(), Some("CANCEL"));
        let health = h2_wait_health(&app, |h| {
            h["admission"]["queue_cancelled_total"] == 1 && h["admission"]["waiting_now"] == 0
        })
        .await;
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        hold_release.send(()).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), hold_fut)
            .await
            .expect("held search response timeout")
            .expect("held search must succeed");
        let (status, body) = h2_read_response(response).await.unwrap();
        assert_eq!(status, 200);
        let held_json: Value = serde_json::from_slice(&body).unwrap();
        assert!(diag_search_response_matches_oracle(
            &held_json, &fx.gen_b, &oracle_b, 100
        ));
        let queued_resp = tokio::time::timeout(Duration::from_secs(5), queued_fut)
            .await
            .expect("queued response timeout")
            .expect_err("queued reset stream must not return success");
        assert!(queued_resp.is_reset() || queued_resp.reason().is_some() || queued_resp.is_io());
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_finished_total"] == 1
                && h["admission"]["executions_succeeded_total"] == 1
                && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["queue_entries_total"], 2);
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["queue_cancelled_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 1);
        assert_eq!(health["admission"]["executions_finished_total"], 1);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(pool.available_connections(), 1);
        let (status, recovery_file) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_file}");
        client.close().await;
        drop(server);

        // Phase 3: admitted (permit+lease acquired) but execution not started;
        // real RST_STREAM(CANCEL) while worker is in prestart gate counts only
        // search_cancelled_before_start_total, never started/finished/cancelled.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let q_pre = h2_next_query(&mut seq);
        let (pre_rx, pre_release) = search_disconnect_test_hook::install_prestart(&q_pre);
        let (pre_fut, mut pre_send) = client
            .get(server.addr, &h2_search_path(&q_pre, &fx.gen_b))
            .await;
        let pre_id = pre_fut.stream_id().as_u32();
        let pre_flag = h2_await_prestart_flag(pre_rx).await;
        assert!(!pre_flag.is_cancelled());
        let health = h2_health(&app).await;
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["in_flight_now"], 1);
        assert_eq!(health["admission"]["available_permits"], 0);
        assert_eq!(health["admission"]["executing_now"], 0);
        assert_eq!(health["admission"]["executions_started_total"], 0);
        pre_send.send_reset(h2::Reason::CANCEL);
        let event =
            h2_wait_event(|event| event.kind == "stream_reset_cancel" && event.stream_id == pre_id)
                .await
                .expect("server must observe prestart stream RST_STREAM(CANCEL)");
        assert_eq!(event.detail.as_deref(), Some("CANCEL"));
        assert!(pre_flag.is_cancelled());
        pre_release.send(()).unwrap();
        let _pre_resp = tokio::time::timeout(Duration::from_secs(5), pre_fut)
            .await
            .expect("prestart response timeout")
            .expect_err("prestart reset stream must not deliver 200");
        let health = h2_wait_health(&app, |h| {
            h["admission"]["search_cancelled_before_start_total"] == 1
                && h["admission"]["in_flight_now"] == 0
                && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["queue_acquired_total"], 1);
        assert_eq!(health["admission"]["executions_started_total"], 0);
        assert_eq!(health["admission"]["executions_finished_total"], 0);
        assert_eq!(health["admission"]["executions_succeeded_total"], 0);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            1
        );
        let (status, recovery_file) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_file}");
        let (status, recovery_search) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_search}");
        assert!(diag_search_response_matches_oracle(
            &recovery_search,
            &fx.gen_b,
            &oracle_b,
            100
        ));
        client.close().await;
        drop(server);

        // Phase 4: wrong pin / invalid query / deadline rules remain over
        // real h2c, plus reset-at-prestart wrong-pin/deadline priority.
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let (status, wrong_pin) = h2_get_json(
            &mut client,
            server.addr,
            "/api/v1/search?q=order_needle&snapshot_id=wrong-pin",
        )
        .await
        .unwrap();
        assert_eq!(status, 409, "{wrong_pin}");
        assert_eq!(wrong_pin["code"], "snapshot_mismatch");
        let (status, invalid_query) = h2_get_json(
            &mut client,
            server.addr,
            &h2_search_path("sym:needle", &fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 400, "{invalid_query}");
        assert_eq!(invalid_query["code"], "bad_request");
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_finished_total"] == 2 && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_errored_total"], 2);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);

        // Wrong pin priority while an explicit CANCEL reset arrives at prestart.
        let q_wrong = h2_next_query(&mut seq);
        let (wrong_rx, wrong_release) = search_disconnect_test_hook::install_prestart(&q_wrong);
        let (wrong_fut, mut wrong_send) = client
            .get(
                server.addr,
                &format!(
                    "/api/v1/search?q={}&snapshot_id=wrong-pin",
                    q_wrong.replace(' ', "%20")
                ),
            )
            .await;
        let _wrong_flag = h2_await_prestart_flag(wrong_rx).await;
        wrong_send.send_reset(h2::Reason::CANCEL);
        assert!(h2_wait_event(|event| event.kind == "stream_reset_cancel")
            .await
            .is_some());
        wrong_release.send(()).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), wrong_fut)
            .await
            .expect("wrong pin reset response timeout");
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_finished_total"] == 3 && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_errored_total"], 3);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        client.close().await;
        drop(server);

        // Expired deadline: normal h2c 504; reset-at-prestart still returns
        // deadline-priority errored metrics (never running/before-start cancel).
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app =
            router_with_workers_and_limits(pool, None, 1, Vec::new(), None, Some(Duration::ZERO));
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let (status, deadline_err) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 504, "{deadline_err}");
        assert_eq!(deadline_err["code"], "search_deadline_exceeded");
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_finished_total"] == 1 && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_errored_total"], 1);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);

        let q_dead = h2_next_query(&mut seq);
        let (dead_rx, dead_release) = search_disconnect_test_hook::install_prestart(&q_dead);
        let (dead_fut, mut dead_send) = client
            .get(server.addr, &h2_search_path(&q_dead, &fx.gen_b))
            .await;
        let _dead_flag = h2_await_prestart_flag(dead_rx).await;
        dead_send.send_reset(h2::Reason::CANCEL);
        assert!(h2_wait_event(|event| event.kind == "stream_reset_cancel")
            .await
            .is_some());
        dead_release.send(()).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), dead_fut)
            .await
            .expect("deadline reset response timeout");
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_finished_total"] == 2 && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_errored_total"], 2);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        client.close().await;
        drop(server);

        // Phase 5a: connection-level full FIN/EOF close is not stream CANCEL.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let q_fin = h2_next_query(&mut seq);
        let (fin_rx, fin_release) = search_disconnect_test_hook::install_after(&q_fin, 3);
        let (fin_fut, _fin_send) = client
            .get(server.addr, &h2_search_path(&q_fin, &fx.gen_b))
            .await;
        let fin_id = fin_fut.stream_id().as_u32();
        let fin_gate = tokio::spawn(async move { diag_await_gate(fin_rx).await });
        let (cp_fin, flag_fin) = fin_gate.await.unwrap();
        assert_eq!(cp_fin, 4);
        assert!(!flag_fin.is_cancelled());
        client.shutdown_both();
        let fin_event = h2_wait_event(|event| {
            event.stream_id == fin_id
                && (event.kind == "connection_error_not_cancelled"
                    || event.kind == "connection_goaway_not_cancelled")
        })
        .await
        .expect("server should observe connection EOF as non-cancel");
        assert!(!h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "stream_reset_cancel"));
        fin_release.send(()).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), fin_fut).await;
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_started_total"] == 1
                && h["admission"]["executions_finished_total"] == 1
                && h["admission"]["search_cancelled_executions_total"] == 0
                && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(pool.available_connections(), 1);
        println!("H2C_CONNECTION_EVENT fin={:?}", fin_event.kind);
        client.close().await;
        let mut recovery_client = H2TestClient::connect(server.addr).await;
        let (status, recovery_file) = h2_get_json(
            &mut recovery_client,
            server.addr,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_file}");
        recovery_client.close().await;
        drop(server);

        // Phase 5b: client TCP SHUT_WR (half-close write side) is not stream CANCEL.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let q_shut = h2_next_query(&mut seq);
        let (shut_rx, shut_release) = search_disconnect_test_hook::install_after(&q_shut, 3);
        let (shut_fut, _shut_send) = client
            .get(server.addr, &h2_search_path(&q_shut, &fx.gen_b))
            .await;
        let shut_id = shut_fut.stream_id().as_u32();
        let shut_gate = tokio::spawn(async move { diag_await_gate(shut_rx).await });
        let (cp_shut, flag_shut) = shut_gate.await.unwrap();
        assert_eq!(cp_shut, 4);
        assert!(!flag_shut.is_cancelled());
        client.shutdown_write();
        let shut_event = h2_wait_event(|event| {
            event.stream_id == shut_id
                && (event.kind == "connection_error_not_cancelled"
                    || event.kind == "connection_goaway_not_cancelled")
        })
        .await
        .expect("server should observe SHUT_WR connection event as non-cancel");
        assert!(!h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "stream_reset_cancel"));
        shut_release.send(()).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), shut_fut).await;
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_started_total"] == 1
                && h["admission"]["executions_finished_total"] == 1
                && h["admission"]["search_cancelled_executions_total"] == 0
                && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        println!("H2C_CONNECTION_EVENT shut_wr={:?}", shut_event.kind);
        client.close().await;
        let mut recovery_client = H2TestClient::connect(server.addr).await;
        let (status, recovery_search) = h2_get_json(
            &mut recovery_client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_search}");
        assert!(diag_search_response_matches_oracle(
            &recovery_search,
            &fx.gen_b,
            &oracle_b,
            100
        ));
        recovery_client.close().await;
        drop(server);

        // Phase 5c: real wire GOAWAY from client via loopback proxy is not stream CANCEL.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let proxy = h2_start_raw_inject_proxy(server.addr).await;
        let mut client = H2TestClient::connect(proxy.addr).await;
        let q_go = h2_next_query(&mut seq);
        let (go_rx, go_release) = search_disconnect_test_hook::install_after(&q_go, 3);
        let (go_fut, _go_send) = client
            .get(server.addr, &h2_search_path(&q_go, &fx.gen_b))
            .await;
        let go_id = go_fut.stream_id().as_u32();
        let go_gate = tokio::spawn(async move { diag_await_gate(go_rx).await });
        let (cp_go, flag_go) = go_gate.await.unwrap();
        assert_eq!(cp_go, 4);
        assert!(!flag_go.is_cancelled());
        proxy.inject(h2_goaway_frame()).await;
        let go_event = h2_wait_event(|event| {
            event.stream_id == go_id
                && (event.kind == "connection_goaway_not_cancelled"
                    || event.kind == "connection_error_not_cancelled")
        })
        .await;
        assert!(!h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "stream_reset_cancel"));
        go_release.send(()).unwrap();
        let go_response = tokio::time::timeout(Duration::from_secs(5), go_fut)
            .await
            .expect("GOAWAY response timeout");
        let go_actual = match go_response {
            Ok(response) => match h2_read_response(response).await {
                Ok((status, body)) => {
                    let json: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(status, 200);
                    assert!(diag_search_response_matches_oracle(
                        &json, &fx.gen_b, &oracle_b, 100
                    ));
                    "response_200_oracle".to_string()
                }
                Err(error) => format!("body_error:{error}"),
            },
            Err(error) => format!("client_error:{error}"),
        };
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_started_total"] == 1
                && h["admission"]["executions_finished_total"] == 1
                && h["admission"]["search_cancelled_executions_total"] == 0
                && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        println!(
            "H2C_CONNECTION_EVENT goaway={:?} outcome={go_actual}",
            go_event.as_ref().map(|event| event.kind)
        );
        client.close().await;
        drop(proxy);
        let mut recovery_client = H2TestClient::connect(server.addr).await;
        let (status, recovery_file) = h2_get_json(
            &mut recovery_client,
            server.addr,
            &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_file}");
        recovery_client.close().await;
        drop(server);

        // Phase 5d: duplicate real RST_STREAM(CANCEL) frames on the same
        // stream are not double counted and do not start work twice.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let proxy = h2_start_raw_inject_proxy(server.addr).await;
        let mut client = H2TestClient::connect(proxy.addr).await;
        let q_dup = h2_next_query(&mut seq);
        let (dup_rx, dup_release) = search_disconnect_test_hook::install_after(&q_dup, 3);
        let (dup_fut, _dup_send) = client
            .get(server.addr, &h2_search_path(&q_dup, &fx.gen_b))
            .await;
        let dup_id = dup_fut.stream_id().as_u32();
        let dup_gate = tokio::spawn(async move { diag_await_gate(dup_rx).await });
        let (cp_dup, flag_dup) = dup_gate.await.unwrap();
        assert_eq!(cp_dup, 4);
        assert!(!flag_dup.is_cancelled());
        let frame = h2_rst_stream_cancel_frame(dup_id);
        proxy.inject(frame.clone()).await;
        assert!(h2_wait_event(|event| {
            event.kind == "stream_reset_cancel" && event.stream_id == dup_id
        })
        .await
        .is_some());
        proxy.inject(frame).await;
        dup_release.send(()).unwrap();
        let health = h2_wait_health(&app, |h| {
            h["admission"]["executions_started_total"] == 1
                && h["admission"]["search_cancelled_executions_total"] == 1
                && h2_gauges_clean(h, 1)
        })
        .await;
        assert_eq!(health["admission"]["executions_finished_total"], 0);
        assert_eq!(health["admission"]["executions_succeeded_total"], 0);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(pool.available_connections(), 1);
        assert_eq!(
            h2c_search_cancel::events_snapshot()
                .iter()
                .filter(|event| event.kind == "stream_reset_cancel" && event.stream_id == dup_id)
                .count(),
            1
        );
        drop(dup_fut);
        client.close().await;
        drop(proxy);
        // Recovery on a clean new connection proves duplicate reset did not
        // corrupt shared server state.
        let mut recovery_client = H2TestClient::connect(server.addr).await;
        let (status, recovery_search) = h2_get_json(
            &mut recovery_client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_search}");
        assert!(diag_search_response_matches_oracle(
            &recovery_search,
            &fx.gen_b,
            &oracle_b,
            100
        ));
        recovery_client.close().await;
        drop(server);

        // Phase 6: #182 opt-in h2c transport resource bounds (P1 narrow fix).
        // Finite SETTINGS, bounded unfinished handshake, finite active
        // connection/stream tasks, zero-window response idle timeout releasing
        // slots without CANCEL or worker abort, plus normal file/search recovery.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        h2_wait_slots("pre-phase-6 h2c cleanup", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;

        // 6a: explicit finite server SETTINGS MAX_CONCURRENT_STREAMS.
        let settings = h2_read_initial_settings(server.addr).await;
        let advertised_max_streams = settings
            .iter()
            .find(|(identifier, _)| *identifier == 3)
            .map(|(_, value)| *value);
        assert_eq!(
            advertised_max_streams,
            Some(h2c_search_cancel::MAX_STREAMS_PER_CONNECTION),
            "server initial SETTINGS must advertise finite MAX_CONCURRENT_STREAMS"
        );
        h2_wait_slots("raw settings connection cleanup", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
        })
        .await;

        // 6b: real unfinished h2c handshake is bounded and releases its slot.
        let mut partial = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        partial.write_all(b"PRI * HTTP/2.0\r\n\r\n").await.unwrap();
        let handshake_timeout_event =
            h2_wait_event(|event| event.kind == "connection_handshake_timeout")
                .await
                .expect("unfinished handshake must hit bounded timeout");
        assert_eq!(handshake_timeout_event.stream_id, 0);
        h2_wait_slots("unfinished handshake slot release", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;
        let mut one_byte = [0u8; 1];
        let partial_close_deadline = Instant::now() + Duration::from_secs(2);
        let mut partial_closed = false;
        loop {
            let remaining = partial_close_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, partial.read(&mut one_byte)).await {
                Ok(Ok(0)) | Ok(Err(_)) => {
                    partial_closed = true;
                    break;
                }
                Ok(Ok(_)) => continue,
                Err(_) => break,
            }
        }
        assert!(
            partial_closed,
            "timed-out handshake socket should be closed promptly"
        );

        // 6c: active connection cap rejects excess connection before handshake.
        let mut raw_connections = Vec::new();
        for _ in 0..h2c_search_cancel::MAX_ACTIVE_CONNECTIONS {
            raw_connections.push(tokio::net::TcpStream::connect(server.addr).await.unwrap());
        }
        h2_wait_slots("connection cap reached", || {
            h2c_search_cancel::test_observation::active_connection_slots()
                == h2c_search_cancel::MAX_ACTIVE_CONNECTIONS
        })
        .await;
        let rejections_before = h2c_search_cancel::test_observation::connection_rejections();
        let mut over_limit = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        h2_wait_slots("over-limit connection rejected", || {
            h2c_search_cancel::test_observation::connection_rejections() == rejections_before + 1
        })
        .await;
        assert!(h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "connection_rejected_limit"));
        let over_read =
            tokio::time::timeout(Duration::from_secs(2), over_limit.read(&mut one_byte))
                .await
                .expect("over-limit connection must be dropped promptly");
        assert!(
            matches!(over_read, Ok(0) | Err(_)),
            "over-limit connection must be closed before handshake, got {over_read:?}"
        );
        assert_eq!(
            h2c_search_cancel::test_observation::active_connection_slots(),
            h2c_search_cancel::MAX_ACTIVE_CONNECTIONS
        );
        drop(raw_connections);
        h2_wait_slots("connection slots fully released", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;

        // 6d: real zero-window clients retain 16 response bodies each (the
        // advertised per-connection stream cap); two connections fill the
        // global 32 stream-task slots. A third connection's request must be
        // rejected before any app handler starts.
        let file_path = format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b);
        let mut zero_clients = Vec::new();
        let mut retained_responses = Vec::new();
        let mut zero_sends = Vec::new();
        for _ in 0..2 {
            let mut client = H2TestClient::connect_with_initial_window(server.addr, Some(0)).await;
            let mut futures = Vec::new();
            for _ in 0..h2c_search_cancel::MAX_STREAMS_PER_CONNECTION {
                let (future, send) = client.get(server.addr, &file_path).await;
                futures.push(future);
                zero_sends.push(send);
            }
            for future in futures {
                let response = tokio::time::timeout(Duration::from_secs(5), future)
                    .await
                    .expect("zero-window response headers timeout")
                    .expect("zero-window response headers");
                assert_eq!(response.status(), 200);
                retained_responses.push(response);
            }
            zero_clients.push(client);
        }
        h2_wait_slots("global stream cap reached", || {
            h2c_search_cancel::test_observation::active_stream_slots()
                == h2c_search_cancel::MAX_ACTIVE_STREAM_TASKS
        })
        .await;
        assert_eq!(
            h2c_search_cancel::events_snapshot()
                .iter()
                .filter(|event| event.kind == "stream_slot_acquired")
                .count(),
            32
        );
        assert_eq!(
            h2c_search_cancel::events_snapshot()
                .iter()
                .filter(|event| event.kind == "stream_slot_released")
                .count(),
            0
        );

        let stream_rejections_before = h2c_search_cancel::test_observation::stream_rejections();
        let mut over_stream_client =
            H2TestClient::connect_with_initial_window(server.addr, Some(0)).await;
        let (over_stream_future, _over_stream_send) =
            over_stream_client.get(server.addr, &file_path).await;
        let over_stream_response = tokio::time::timeout(Duration::from_secs(5), over_stream_future)
            .await
            .expect("over-limit stream response timeout");
        assert!(
            over_stream_response.is_err(),
            "global stream cap must reject excess stream with REFUSED_STREAM before handler"
        );
        h2_wait_slots("over-limit stream rejected", || {
            h2c_search_cancel::test_observation::stream_rejections() == stream_rejections_before + 1
        })
        .await;
        assert!(h2c_search_cancel::events_snapshot()
            .iter()
            .any(|event| event.kind == "stream_rejected_limit"));
        assert_eq!(
            h2c_search_cancel::test_observation::active_stream_slots(),
            h2c_search_cancel::MAX_ACTIVE_STREAM_TASKS
        );
        assert_eq!(
            h2c_search_cancel::events_snapshot()
                .iter()
                .filter(|event| event.kind == "stream_slot_acquired")
                .count(),
            32,
            "rejected over-limit stream must not be admitted to app handler"
        );

        // 6e: with client window still 0, all retained responses must be closed
        // by the bounded response-write idle deadline and release their slots;
        // this is not a search CANCEL and does not abort running workers.
        let timeouts_before = h2c_search_cancel::test_observation::write_idle_timeouts();
        h2_wait_slots("zero-window response idle timeout release", || {
            h2c_search_cancel::test_observation::active_stream_slots() == 0
                && h2c_search_cancel::test_observation::write_idle_timeouts()
                    >= timeouts_before + 32
        })
        .await;
        assert_eq!(
            h2c_search_cancel::events_snapshot()
                .iter()
                .filter(|event| event.kind == "stream_slot_released")
                .count(),
            32
        );
        let timeout_event = h2c_search_cancel::events_snapshot()
            .into_iter()
            .find(|event| event.kind == "response_write_idle_timeout")
            .expect("write idle timeout observation");
        let expected_timeout_detail = format!(
            "idle_ms={}",
            h2c_search_cancel::RESPONSE_WRITE_IDLE_TIMEOUT.as_millis()
        );
        assert_eq!(
            timeout_event.detail.as_deref(),
            Some(expected_timeout_detail.as_str())
        );
        let health = h2_wait_health(&app, |health| {
            h2_gauges_clean(health, 1) && health["admission"]["executions_finished_total"] == 32
        })
        .await;
        // Worker admission handlers finished (lease released); only the new
        // transport stream slots were retained by zero-window responses.
        assert_eq!(health["admission"]["executions_started_total"], 32);
        assert_eq!(health["admission"]["executions_succeeded_total"], 32);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["queue_cancelled_total"], 0);
        assert_eq!(health["active_jobs"], 0);
        let recovery_baseline_finished = health["admission"]["executions_finished_total"]
            .as_u64()
            .unwrap();
        let mut stuck_body = retained_responses.remove(0).into_body();
        let body_after_timeout = tokio::time::timeout(Duration::from_secs(3), stuck_body.data())
            .await
            .expect("stuck response reset observation timeout");
        assert!(
            !matches!(body_after_timeout, Some(Ok(_))),
            "timed-out zero-window response must not deliver body data"
        );

        for client in zero_clients {
            client.close().await;
        }
        over_stream_client.close().await;
        drop(retained_responses);
        drop(zero_sends);
        h2_wait_slots("zero-window connections released", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;

        // 6f: real file/search recovery after timeout, no false cancellation.
        let mut recovery_client = H2TestClient::connect(server.addr).await;
        let (status, recovery_file) = h2_get_json(&mut recovery_client, server.addr, &file_path)
            .await
            .unwrap();
        assert_eq!(status, 200, "{recovery_file}");
        let (status, recovery_search) = h2_get_json(
            &mut recovery_client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{recovery_search}");
        assert!(diag_search_response_matches_oracle(
            &recovery_search,
            &fx.gen_b,
            &oracle_b,
            100
        ));
        let health = h2_wait_health(&app, |health| {
            h2_gauges_clean(health, 1)
                && health["admission"]["executions_finished_total"].as_u64()
                    == Some(recovery_baseline_finished + 2)
        })
        .await;
        assert_eq!(
            health["admission"]["executions_succeeded_total"].as_u64(),
            Some(recovery_baseline_finished + 2)
        );
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["queue_cancelled_total"], 0);
        assert_eq!(pool.available_connections(), 1);
        recovery_client.close().await;
        drop(server);
        h2_wait_slots("post-phase-6 h2c cleanup", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;

        // Phase 7: two real connections with the same numeric stream id (1).
        // Resetting one connection's search must not cancel the other; per-
        // stream flags are per request, never keyed globally by stream id.
        h2c_search_cancel::clear_events();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 2).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            2,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client_a = H2TestClient::connect(server.addr).await;
        let mut client_b = H2TestClient::connect(server.addr).await;
        let q_a = h2_next_query(&mut seq);
        let q_b = h2_next_query(&mut seq);
        let (gate_a_rx, gate_a_release) = search_disconnect_test_hook::install_after(&q_a, 3);
        let (gate_b_rx, gate_b_release) = search_disconnect_test_hook::install_after(&q_b, 3);
        let (fut_a, mut send_a) = client_a
            .get(server.addr, &h2_search_path(&q_a, &fx.gen_b))
            .await;
        let (fut_b, _send_b) = client_b
            .get(server.addr, &h2_search_path(&q_b, &fx.gen_b))
            .await;
        let id_a = fut_a.stream_id().as_u32();
        let id_b = fut_b.stream_id().as_u32();
        assert_eq!(id_a, 1);
        assert_eq!(id_b, 1, "both real connections use stream id 1");
        let gate_a = tokio::spawn(async move { diag_await_gate(gate_a_rx).await });
        let gate_b = tokio::spawn(async move { diag_await_gate(gate_b_rx).await });
        let (cp_a, flag_a) = gate_a.await.unwrap();
        let (cp_b, flag_b) = gate_b.await.unwrap();
        assert_eq!(cp_a, 4);
        assert_eq!(cp_b, 4);
        assert!(!flag_a.is_cancelled());
        assert!(!flag_b.is_cancelled());
        let health = h2_wait_health(&app, |health| {
            health["admission"]["executing_now"] == 2
                && health["admission"]["available_permits"] == 0
        })
        .await;
        assert_eq!(health["admission"]["in_flight_now"], 2);
        send_a.send_reset(h2::Reason::CANCEL);
        assert!(h2_wait_event(|event| {
            event.kind == "stream_reset_cancel" && event.stream_id == id_a
        })
        .await
        .is_some());
        assert_eq!(
            h2c_search_cancel::events_snapshot()
                .iter()
                .filter(|event| event.kind == "stream_reset_cancel")
                .count(),
            1
        );
        assert!(!flag_b.is_cancelled());
        gate_a_release.send(()).unwrap();
        gate_b_release.send(()).unwrap();
        let response_a = tokio::time::timeout(Duration::from_secs(5), fut_a)
            .await
            .expect("connection A reset response timeout")
            .expect_err("reset connection A search must not deliver 200");
        assert!(
            response_a.reason().is_some() || response_a.is_reset() || response_a.is_io(),
            "unexpected connection A client error: {response_a:?}"
        );
        let response_b = tokio::time::timeout(Duration::from_secs(5), fut_b)
            .await
            .expect("connection B response timeout")
            .expect("connection B search must succeed despite same numeric stream id");
        let (status_b, body_b) = h2_read_response(response_b).await.unwrap();
        assert_eq!(status_b, 200);
        let json_b: Value = serde_json::from_slice(&body_b).unwrap();
        assert!(diag_search_response_matches_oracle(
            &json_b, &fx.gen_b, &oracle_b, 100
        ));
        let health = h2_wait_health(&app, |health| {
            health["admission"]["search_cancelled_executions_total"] == 1
                && health["admission"]["executions_finished_total"] == 1
                && h2_gauges_clean(health, 2)
        })
        .await;
        assert_eq!(health["admission"]["executions_started_total"], 2);
        assert_eq!(health["admission"]["executions_succeeded_total"], 1);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["queue_cancelled_total"], 0);
        assert_eq!(pool.available_connections(), 2);
        client_a.close().await;
        client_b.close().await;
        drop(server);
        h2_wait_slots("post-phase-7 h2c cleanup", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;

        // Phase 8: one live h2c connection issuing 160 sequential real
        // requests. Completed stream tasks must be reaped while the connection
        // stays healthy/idle; retained JoinSet handles must not grow with
        // request history, and a later real search on the same connection works.
        h2c_search_cancel::clear_events();
        h2_wait_slots("pre-phase-8 h2c cleanup", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
        })
        .await;
        h2c_search_cancel::test_observation::reset_stream_task_set_metrics();
        let pool =
            xref_index::search::SearcherPool::open_generation(fx.idx.path(), &fx.gen_b, 1).unwrap();
        let app = router_with_workers_and_limits(
            Arc::clone(&pool),
            None,
            1,
            Vec::new(),
            None,
            Some(Duration::from_secs(30)),
        );
        let server = h2_start_test_server(app.clone()).await;
        let mut client = H2TestClient::connect(server.addr).await;
        let expected_file_lines = json!(raw_blob_lines(&fx.blobs_b, "src/000_a.c"));
        for request_index in 0..160u32 {
            let (status, file) = h2_get_json(
                &mut client,
                server.addr,
                &format!("/api/v1/file?path=src/000_a.c&snapshot_id={}", fx.gen_b),
            )
            .await
            .unwrap();
            assert_eq!(status, 200, "sequential request {request_index}: {file}");
            assert_eq!(
                file["lines"], expected_file_lines,
                "sequential request {request_index} oracle mismatch"
            );
            let retained = h2c_search_cancel::test_observation::stream_task_set_len();
            assert!(
                retained <= 4,
                "retained stream task handles grew to {retained} after request {request_index}"
            );
        }
        let retained_peak = h2c_search_cancel::test_observation::stream_task_set_peak();
        assert!(
            retained_peak > 0 && retained_peak <= 4,
            "retained stream task peak {retained_peak} must stay bounded by prompt reaping"
        );
        let reaped_before_search = h2c_search_cancel::events_snapshot()
            .iter()
            .filter(|event| event.kind == "stream_task_reaped")
            .count();
        assert!(
            reaped_before_search >= 160,
            "expected at least 160 reaped stream tasks, got {reaped_before_search}"
        );
        h2_wait_slots("live connection idle reap", || {
            h2c_search_cancel::test_observation::stream_task_set_len() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
                && h2c_search_cancel::test_observation::active_connection_slots() == 1
        })
        .await;
        // Same still-live connection: real search still succeeds and metrics
        // remain conservation-clean (160 file handlers + 1 search).
        let (status, search) = h2_get_json(
            &mut client,
            server.addr,
            &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.gen_b),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{search}");
        assert!(diag_search_response_matches_oracle(
            &search, &fx.gen_b, &oracle_b, 100
        ));
        let health = h2_wait_health(&app, |health| {
            h2_gauges_clean(health, 1) && health["admission"]["executions_finished_total"] == 161
        })
        .await;
        assert_eq!(health["admission"]["executions_started_total"], 161);
        assert_eq!(health["admission"]["executions_succeeded_total"], 161);
        assert_eq!(health["admission"]["executions_errored_total"], 0);
        assert_eq!(health["admission"]["search_cancelled_executions_total"], 0);
        assert_eq!(
            health["admission"]["search_cancelled_before_start_total"],
            0
        );
        assert_eq!(health["admission"]["queue_cancelled_total"], 0);
        assert_eq!(health["active_jobs"], 0);
        assert_eq!(pool.available_connections(), 1);
        client.close().await;
        drop(server);
        h2_wait_slots("post-phase-8 h2c cleanup", || {
            h2c_search_cancel::test_observation::active_connection_slots() == 0
                && h2c_search_cancel::test_observation::active_stream_slots() == 0
                && h2c_search_cancel::test_observation::stream_task_set_len() == 0
        })
        .await;
    }
    #[test]
    fn mount_file_diff_error_mapping_is_typed_and_redacted() {
        let sensitive = [
            "secret-mount-a",
            "secret-mount-b",
            "secret/project",
            "C:\\Users\\alice\\private-root",
            "fatal: git stderr secret",
            "workspace-secret-path",
            "old-requested-pin",
            "new-loaded-pin",
            "secret-object-or-reason",
        ];
        let cases: Vec<(MountFileDiffError, u16, &str)> = vec![
            (
                MountFileDiffError::SnapshotMismatch {
                    side: "old",
                    requested: "old-requested-pin".to_string(),
                    loaded: "new-loaded-pin".to_string(),
                },
                409,
                "snapshot_mismatch",
            ),
            (
                MountFileDiffError::WorkspaceRepositoriesUnavailable {
                    reason: "secret-object-or-reason".to_string(),
                },
                409,
                "mount_file_provenance_unavailable",
            ),
            (
                MountFileDiffError::InvalidWorkspaceRepositories {
                    reason: "secret-object-or-reason".to_string(),
                },
                409,
                "mount_file_provenance_unavailable",
            ),
            (
                MountFileDiffError::AmbiguousMount {
                    path: "workspace-secret-path".to_string(),
                    mounts: vec!["secret-mount-a".to_string()],
                },
                409,
                "mount_file_provenance_unavailable",
            ),
            (
                MountFileDiffError::MountProvenanceUnavailable {
                    mount: "secret-mount-a".to_string(),
                    kind: "git".to_string(),
                    status: "dirty".to_string(),
                    reason: "fatal: git stderr secret".to_string(),
                },
                409,
                "mount_file_provenance_unavailable",
            ),
            (
                MountFileDiffError::CapturedBlobMismatch {
                    side: "old",
                    commit: "new-loaded-pin".to_string(),
                    path: "workspace-secret-path".to_string(),
                    reason: "secret-object-or-reason".to_string(),
                },
                409,
                "mount_file_provenance_unavailable",
            ),
            (
                MountFileDiffError::InvalidMountAuthorization {
                    reason: "C:\\Users\\alice\\private-root".to_string(),
                },
                409,
                "mount_file_authorization_unavailable",
            ),
            (
                MountFileDiffError::MountNotAuthorized {
                    mount: "secret-mount-a".to_string(),
                },
                409,
                "mount_file_authorization_unavailable",
            ),
            (
                MountFileDiffError::MountRootMismatch {
                    mount: "secret-mount-a".to_string(),
                    reason: "fatal: git stderr secret".to_string(),
                },
                409,
                "mount_file_authorization_unavailable",
            ),
            (
                MountFileDiffError::MountNotFound {
                    path: "workspace-secret-path".to_string(),
                },
                404,
                "not_found",
            ),
            (
                MountFileDiffError::UncapturedFile {
                    path: "workspace-secret-path".to_string(),
                },
                404,
                "mount_file_uncaptured",
            ),
            (
                MountFileDiffError::MountMismatch {
                    old_mount: "secret-mount-a".to_string(),
                    new_mount: "secret-mount-b".to_string(),
                },
                409,
                "file_diff_repository_identity_mismatch",
            ),
            (
                MountFileDiffError::ProjectMismatch {
                    old_project: "secret/project".to_string(),
                    new_project: "secret/other-project".to_string(),
                },
                409,
                "file_diff_repository_identity_mismatch",
            ),
            (
                MountFileDiffError::RepositoryRootMismatch {
                    reason: "C:\\Users\\alice\\private-root".to_string(),
                },
                409,
                "file_diff_repository_identity_mismatch",
            ),
            (
                MountFileDiffError::SnapshotStore {
                    reason: "secret-object-or-reason".to_string(),
                },
                500,
                "internal",
            ),
        ];
        for (error, expected_status, expected_code) in cases {
            let api = mount_file_diff_api_error(error);
            assert_eq!(api.status.as_u16(), expected_status, "{expected_code}");
            assert_eq!(api.code, expected_code);
            for needle in sensitive {
                assert!(
                    !api.message.contains(needle),
                    "mapped message leaked {needle:?}: {}",
                    api.message
                );
            }
            assert_eq!(
                api.status == StatusCode::SERVICE_UNAVAILABLE,
                expected_status == 503
            );
        }
        let uncaptured = mount_file_diff_api_error(MountFileDiffError::UncapturedFile {
            path: "workspace-secret-path".to_string(),
        });
        assert!(uncaptured
            .message
            .contains("no request parameter can restore it"));
    }

    #[test]
    fn literal_search_response_maps_tail_and_zero_hit_budget_without_mislabeling() {
        use xref_index::search::{
            LiteralPatternKind, LiteralSearchBudgetKind, LiteralSearchOutcome, LiteralSearchPage,
            LiteralSearchWork, LITERAL_SEARCH_ALGORITHM, LITERAL_SEARCH_CURSOR_VERSION,
        };
        let base_page = |outcome: LiteralSearchOutcome,
                         hits: Vec<xref_index::search::SearchHit>,
                         next_cursor: Option<String>,
                         budget: Option<LiteralSearchBudgetKind>|
         -> LiteralSearchPage {
            let limit = 7usize;
            let entries = hits.len();
            LiteralSearchPage {
                snapshot_id: "gen-example".to_string(),
                literal: "needle".to_string(),
                pattern_kind: LiteralPatternKind::Substring,
                case_sensitive: false,
                limit,
                hits,
                outcome,
                next_cursor,
                work: LiteralSearchWork {
                    algorithm: LITERAL_SEARCH_ALGORITHM,
                    cursor_version: LITERAL_SEARCH_CURSOR_VERSION,
                    limit,
                    full_scan: true,
                    non_ascii_superset_applied: false,
                    candidate_planner_runs: 1,
                    candidate_files: 1,
                    candidate_order_rank_lookups: 0,
                    candidate_order_sorted_files: 0,
                    candidate_metadata_files: 1,
                    candidate_metadata_bytes: 6,
                    scanned_files: 1,
                    content_read_files: 1,
                    content_read_bytes: 12,
                    content_decoded_bytes: 12,
                    regex_evaluated_bytes: 12,
                    matches_generated: entries,
                    position_conversions: entries,
                    line_table_builds: 1,
                    line_table_bytes: 12,
                    entries_returned: entries,
                    recomputed_previous_page_hits: 0,
                    budget_exhausted_kind: budget,
                },
            }
        };
        // First-page empty exhausted is the only global no-match.
        let first = literal_search_response_json(
            &base_page(LiteralSearchOutcome::Exhausted, Vec::new(), None, None),
            false,
        );
        assert_eq!(first["outcome"], "exhausted");
        assert_eq!(first["global_no_match"], true);
        assert_eq!(first["continuation"], false);
        // The same empty exhausted page on continuation is only a tail.
        let tail = literal_search_response_json(
            &base_page(LiteralSearchOutcome::Exhausted, Vec::new(), None, None),
            true,
        );
        assert_eq!(tail["outcome"], "exhausted");
        assert_eq!(tail["global_no_match"], false);
        assert_eq!(tail["continuation"], true);
        // Zero-hit budget_exhausted is terminal, never exhausted/no-match.
        let budget = base_page(
            LiteralSearchOutcome::BudgetExhausted,
            Vec::new(),
            None,
            Some(LiteralSearchBudgetKind::CandidateMetadataFiles),
        );
        let budget_json = literal_search_response_json(&budget, false);
        assert_eq!(budget_json["outcome"], "budget_exhausted");
        assert_eq!(budget_json["global_no_match"], false);
        assert_eq!(budget_json["next_cursor"], Value::Null);
        assert_eq!(budget_json["continuable"], false);
        assert_eq!(
            budget_json["budget_exhausted_reason"],
            "candidate_metadata_files"
        );
        assert_eq!(
            budget_json["work"]["budget_exhausted_kind"],
            "candidate_metadata_files"
        );
    }

    #[test]
    fn literal_search_response_size_cap_and_adapter_render_serialization_deadline_gates() {
        use xref_index::search::{
            LiteralPatternKind, LiteralSearchOutcome, LiteralSearchPage, LiteralSearchWork,
            SearchHit, SearcherPool, LITERAL_SEARCH_ALGORITHM, LITERAL_SEARCH_CURSOR_VERSION,
        };

        // Synthetic 200-hit page with long paths exceeds the fixed 2 MiB JSON
        // serialization cap and becomes typed 413 before any 200 response.
        let long_path = format!("{}/hit.txt", "p".repeat(12_000));
        let hits: Vec<SearchHit> = (0..200usize)
            .map(|index| SearchHit {
                path: format!("{index:03}_{long_path}"),
                line: 1,
                col: 1,
                start_byte: 0,
                end_byte: 6,
                text: "needle".to_string(),
                kind: "match".to_string(),
                highlight_start: Some(0),
                highlight_end: Some(6),
            })
            .collect();
        let oversized = LiteralSearchPage {
            snapshot_id: "gen-example".to_string(),
            literal: "needle".to_string(),
            pattern_kind: LiteralPatternKind::Substring,
            case_sensitive: false,
            limit: 200,
            hits,
            outcome: LiteralSearchOutcome::Exhausted,
            next_cursor: None,
            work: LiteralSearchWork {
                algorithm: LITERAL_SEARCH_ALGORITHM,
                cursor_version: LITERAL_SEARCH_CURSOR_VERSION,
                limit: 200,
                full_scan: true,
                non_ascii_superset_applied: false,
                candidate_planner_runs: 1,
                candidate_files: 200,
                candidate_order_rank_lookups: 0,
                candidate_order_sorted_files: 0,
                candidate_metadata_files: 200,
                candidate_metadata_bytes: 2_500_000,
                scanned_files: 200,
                content_read_files: 200,
                content_read_bytes: 1000,
                content_decoded_bytes: 1000,
                regex_evaluated_bytes: 1000,
                matches_generated: 200,
                position_conversions: 200,
                line_table_builds: 200,
                line_table_bytes: 1000,
                entries_returned: 200,
                recomputed_previous_page_hits: 0,
                budget_exhausted_kind: None,
            },
        };
        let error = literal_search_response_bytes(&oversized, false).unwrap_err();
        assert_eq!(error.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(error.code, "response_too_large");
        assert!(error.message.contains("2097152"));

        // Deterministic adapter gates after the library page and after
        // serialization: allow all library checkpoint calls, then fail exactly
        // the render pre-gate or the final post-serialization gate.
        let (_root, idx, snapshot) = build_search_fixture();
        let pool = SearcherPool::open(idx.path(), 1).unwrap();
        let searcher = pool.acquire().unwrap();
        let make_p = || V1SearchLiteral {
            snapshot_id: Some(snapshot.clone()),
            q: Some("needle".to_string()),
            limit: Some("7".to_string()),
            cursor: None,
        };
        let mut total_calls = 0usize;
        let response = v1_search_literal_in_with_checkpoint(&searcher, make_p(), &mut || {
            total_calls += 1;
            false
        })
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
        assert!(
            total_calls >= 5,
            "library plus render/serialization gates must run: {total_calls}"
        );

        // First call that returns true is the adapter pre-render gate
        // (total_calls - 1), after all library checkpoint calls.
        let mut calls = 0usize;
        let error = v1_search_literal_in_with_checkpoint(&searcher, make_p(), &mut || {
            calls += 1;
            calls == total_calls - 1
        })
        .unwrap_err();
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(error.code, "search_deadline_exceeded");
        assert!(error.message.contains("before response rendering"));
        assert_eq!(calls, total_calls - 1);

        // Allow render, then fail the final post-serialization gate.
        let mut calls = 0usize;
        let error = v1_search_literal_in_with_checkpoint(&searcher, make_p(), &mut || {
            calls += 1;
            calls == total_calls
        })
        .unwrap_err();
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(error.code, "search_deadline_exceeded");
        assert!(error.message.contains("while serializing"));
        assert_eq!(calls, total_calls);
    }

    #[test]
    fn literal_search_error_mapping_is_typed_and_sanitized() {
        use xref_index::search::LiteralSearchError;
        let cases = [
            (
                LiteralSearchError::SnapshotMismatch {
                    requested: "old".into(),
                    loaded: "new".into(),
                },
                409,
                "snapshot_mismatch",
            ),
            (
                LiteralSearchError::CursorSnapshotMismatch {
                    requested: "old".into(),
                    loaded: "new".into(),
                },
                409,
                "snapshot_mismatch",
            ),
            (
                LiteralSearchError::CursorQueryMismatch,
                409,
                "cursor_query_mismatch",
            ),
            (
                LiteralSearchError::CursorCaseMismatch,
                409,
                "cursor_case_mismatch",
            ),
            (
                LiteralSearchError::NonAdvancingCursor,
                400,
                "non_advancing_cursor",
            ),
            (
                LiteralSearchError::InvalidCursor {
                    reason: "bad".into(),
                },
                400,
                "invalid_cursor",
            ),
            (
                LiteralSearchError::CursorPositionInvalid {
                    reason: "bad".into(),
                },
                400,
                "invalid_cursor",
            ),
            (
                LiteralSearchError::CursorTooLarge {
                    length: 5000,
                    max: 4096,
                },
                400,
                "invalid_cursor",
            ),
            (
                LiteralSearchError::UnsupportedCursorVersion {
                    version: "lsf2".into(),
                },
                400,
                "unsupported_cursor_version",
            ),
            (
                LiteralSearchError::UnsupportedQueryShape {
                    message: "bad".into(),
                },
                400,
                "bad_request",
            ),
            (
                LiteralSearchError::InvalidQueryLiteral {
                    message: "bad".into(),
                },
                400,
                "bad_request",
            ),
            (
                LiteralSearchError::InvalidLimit { limit: 0, max: 200 },
                400,
                "bad_request",
            ),
            (
                LiteralSearchError::DeadlineExceeded {
                    scanned_files: 1,
                    candidate_files: 2,
                },
                504,
                "search_deadline_exceeded",
            ),
        ];
        for (error, status, code) in cases {
            let api = literal_search_api_error(error);
            assert_eq!(api.status.as_u16(), status, "{code}");
            assert_eq!(api.code, code);
            assert!(!api.message.is_empty());
        }
        for error in [
            LiteralSearchError::ContentMissing {
                path: "secret-host-path/source.c".into(),
            },
            LiteralSearchError::Search {
                message: "secret sqlite SELECT local path".into(),
            },
        ] {
            let api = literal_search_api_error(error);
            assert_eq!(api.status.as_u16(), 500);
            assert_eq!(api.code, "internal");
            assert_eq!(api.message, "literal full-text search failed");
            assert!(!api.message.contains("secret"));
            assert!(!api.message.contains("sqlite"));
        }
    }
}
