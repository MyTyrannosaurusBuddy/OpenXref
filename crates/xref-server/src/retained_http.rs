//! Opt-in service-internal HTTP adapters for the retained fixed-generation
//! request service (#191/#194/#196/#198/#200/#201/#203/#206/#208/#210/#212/#214/#216/#218/#219/#222/#224/#225/#227/#230/#232/#234/#236/#240).
//! Each constructor mounts only existing read routes on an explicitly
//! constructed Router: #191 file/xref, #194 file/xref/file-history-pages,
//! #196 those plus refs, #198 those plus file/blame, #200 those five plus
//! full-text search, #201 those six plus symbols, #203 those seven plus files,
//! #206 those eight plus directory tree, #208 those nine plus include/import
//! resolution, #210 those ten plus single-file symbol outline, #212 those
//! eleven plus xref evidence spans, #214 those twelve plus stored one-hop
//! relationships, #216 those thirteen plus bounded recursive
//! descendant-directory Top-K, #218 those fourteen plus whole-file
//! single-line literal find, #219 those fifteen plus raw path-prefix
//! keyset pagination, #222 those sixteen plus exact-basename Top-K,
//! #224 those seventeen plus basename-prefix Top-K, #225 those eighteen plus
//! symbol-name prefix Top-K, #227 those nineteen plus fixed-snapshot
//! single-identity symbol location (#104/#105), #230 those twenty plus
//! loopback-only opt-in literal symbol-name substring Top-K (#108/#109),
//! #232 those twenty-one plus loopback-only opt-in qualified symbol exact Top-K
//! (#118/#119), #234 those twenty-two plus bounded recent single-file
//! history (#70/#220) over the fixed authorized repository root, #236
//! those twenty-three plus bounded first-parent single-directory history
//! (#92/#93/#226) over that fixed authorized root, #240 those twenty-four
//! plus the explicit operator-configured fixed old/new retained single-file
//! text diff (#80/#81/#223/#238) over the same fixed authorized root, #244
//! those twenty-five plus the opt-in retained fixed-generation paged directory
//! history route (#96/#242) using the same authorized root and #242 directory
//! session ownership, #246 those twenty-six plus the existing fixed-prompt
//! text/path AST keyset search route (#59/#71/#243) using the configured
//! planner budget and worker execution deadline, #248 those twenty-seven
//! plus the existing explicit-pin fixed-generation `POST /api/v1/context`
//! route (#132/#183/#186/#187/#189) using the shared request parser and the
//! same item-independent worker admission/ownership path with a fixed 5000 ms
//! batch deadline measured from worker execution start, and #250 those
//! twenty-eight plus the existing `GET /api/v1/stats` route (#195) reusing
//! `V1Stats`/`v1_stats_in` with optional resident-default discovery or explicit
//! resident pin capture before admission and no search/context deadline, and
//! #252 those twenty-nine plus the existing `GET /api/v1/workspace` route
//! (#190/#192) reusing `V1Workspace`/`v1_workspace_in` with the same fixed
//! resident selection/ownership and no live Git/CURRENT/worktree query. None
//! is wired to `serve()`,
//! `AppState`, the default CLI,
//! OpenAPI paths, admin APIs, watchers or deployment; existing constructors
//! keep their original path sets unchanged.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{FromRef, RawQuery, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde_json::{json, Value};

use xref_index::pool_registry::PoolRegistryError;
use xref_index::search::{AstPlannerBudget, DEFAULT_AST_PLANNER_BUDGET};

use super::directory_history_pages::{self, V1DirectoryHistoryPages};
use super::file_history_pages::{self, V1FileHistoryPages};
use super::retained_service::{
    RequestGenerationSelector, RetainedPairResponse, RetainedResponse, RetainedService,
    RetainedServiceError,
};
use super::{ApiError, ApiQuery, V1File, V1FileBlame, V1Refs, V1Xref};

/// Build the opt-in retained HTTP harness Router for only the existing
/// `GET /api/v1/file` and `GET /api/v1/xref` read paths. Callers explicitly
/// own the `RetainedService` (including its operator-only initialize/pin/CAS
/// methods) and bind any listener themselves; this function never exposes an
/// admin endpoint or changes the default single-snapshot `serve()` router.
pub fn retained_file_xref_router(service: Arc<RetainedService>) -> Router {
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .with_state(service)
}

/// Build the opt-in retained HTTP harness including the existing
/// `GET /api/v1/file/history/pages` route over #188 history sessions. This is
/// an explicit library-only constructor; the default `serve()` router and
/// `retained_file_xref_router` remain unchanged.
pub fn retained_file_xref_history_router(service: Arc<RetainedService>) -> Router {
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .with_state(service)
}

/// Build the opt-in retained HTTP harness including the existing
/// `GET /api/v1/refs` route (legacy v1 cursor/offset and explicit #143
/// exact_path v2). Existing `retained_file_xref_router` and
/// `retained_file_xref_history_router` keep their exact path sets (refs 404).
pub fn retained_file_xref_history_refs_router(service: Arc<RetainedService>) -> Router {
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .with_state(service)
}

/// Build the opt-in retained HTTP harness including the existing
/// `GET /api/v1/file/blame` route (#78/#198) in addition to the four existing
/// retained read routes. Existing `retained_file_xref_router`,
/// `retained_file_xref_history_router` and
/// `retained_file_xref_history_refs_router` keep their exact path sets
/// (blame 404). HEAD follows the default GET-only axum fallback (same
/// status/headers, empty body), not an explicit 405.
pub fn retained_file_xref_history_refs_blame_router(service: Arc<RetainedService>) -> Router {
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .with_state(service)
}

/// Build the opt-in retained HTTP harness including the existing full-text
/// `GET /api/v1/search` route (#200) in addition to the five existing retained
/// read routes. Uses the existing 5000 ms cooperative execution deadline
/// (measured from worker start, separate from admission queue wait). The old
/// four constructors keep their exact path sets (search 404), and search is
/// not wired to default `serve()`/AppState/CLI/MCP/Web/OpenAPI or h2c cancel.
pub fn retained_file_xref_history_refs_blame_search_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained search adapter:
/// same routes as `retained_file_xref_history_refs_blame_search_router` with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and deterministic zero-deadline injection). This deadline is not a request
/// parameter and does not alter existing constructors, options or routes.
pub fn retained_file_xref_history_refs_blame_search_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing symbol
/// navigation `GET /api/v1/symbols` route (#201) in addition to the six
/// existing retained routes. Uses the existing 5000 ms cooperative search
/// deadline for the search route; symbols has no search deadline. The six
/// previous constructors keep their exact path sets (symbols 404).
pub fn retained_file_xref_history_refs_blame_search_symbols_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained symbols adapter:
/// same seven routes as the default symbols constructor with a caller-supplied
/// cooperative search execution deadline (for comparison tests and zero
/// deadline injection). Symbols semantics and old constructor path sets are
/// unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing path
/// discovery `GET /api/v1/files` route (#203) in addition to the seven existing
/// retained routes. Uses the existing 5000 ms cooperative search deadline for
/// search; files has no search deadline. The eight previous constructors keep
/// their exact path sets (files 404).
pub fn retained_file_xref_history_refs_blame_search_symbols_files_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained files adapter:
/// same eight routes as the default files constructor with a caller-supplied
/// cooperative search execution deadline (for comparison tests and zero
/// deadline injection). Files semantics and old constructor path sets are
/// unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing directory
/// tree `GET /api/v1/tree` route (#206) in addition to the eight existing
/// retained routes. Uses the existing 5000 ms cooperative search deadline for
/// search; tree has no search deadline. The ten previous constructors keep
/// their exact path sets (tree 404), and neither `/api/v1/tree/descendants`
/// nor any other tree special route is mounted.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained tree adapter:
/// same nine routes as the default tree constructor with a caller-supplied
/// cooperative search execution deadline (for comparison tests and zero
/// deadline injection). Tree semantics and old constructor path sets are
/// unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing include/import
/// resolution `GET /api/v1/include` route (#208) in addition to the nine
/// existing retained routes. Uses the existing 5000 ms cooperative search
/// deadline for search; include has no search deadline. The twelve previous
/// constructors keep their exact path sets (include 404), and no admin, GC,
/// deployment or other new route is mounted.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained include adapter:
/// same ten routes as the default include constructor with a caller-supplied
/// cooperative search execution deadline (for comparison tests and zero
/// deadline injection). Include semantics and old constructor path sets are
/// unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing single-file
/// symbol outline `GET /api/v1/file/symbols` route (#210) in addition to the
/// ten existing retained routes. Uses the existing 5000 ms cooperative search
/// deadline for search; file symbols has no search deadline. The fourteen
/// previous constructors keep their exact path sets (file/symbols 404), and
/// no admin, GC, deployment or other new route is mounted.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained file-symbol
/// outline adapter: same eleven routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). File-symbol semantics and old constructor
/// path sets are unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing xref evidence
/// spans `GET /api/v1/xref/spans` route (#212) in addition to the eleven
/// existing retained routes. Uses the existing 5000 ms cooperative search
/// deadline for search; xref spans has no search deadline. The sixteen previous
/// constructors keep their exact path sets (xref/spans 404), and no admin, GC,
/// deployment or other new route is mounted.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained xref spans
/// adapter: same twelve routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). Xref-span semantics and old constructor path
/// sets are unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing one-hop
/// stored relationships `GET /api/v1/relationships` route (#214) in addition
/// to the twelve existing retained routes. Uses the existing 5000 ms
/// cooperative search deadline for search; relationships has no search
/// deadline. The eighteen previous constructors keep their exact path sets
/// (relationships 404), and no admin, GC, deployment or other new route is
/// mounted.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained relationships
/// adapter: same thirteen routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). Relationship semantics (including required
/// trimmed snapshot pin and typed errors) and old constructor path sets are
/// unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing bounded
/// recursive descendant-directory Top-K `GET /api/v1/tree/descendants` route
/// (#216) in addition to the thirteen existing retained routes. Uses the
/// existing 5000 ms cooperative search deadline for search; tree descendants
/// has no search deadline. The twenty previous constructors keep their exact
/// path sets (tree/descendants 404), and no admin, GC, deployment or other new
/// route is mounted. This explicit embedding opt-in does not change the
/// standalone default/loopback serve policy.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained descendant
/// directory Top-K adapter: same fourteen routes as the default constructor
/// with a caller-supplied cooperative search execution deadline (for
/// comparison tests and zero deadline injection). Tree-descendant semantics
/// (including raw non-empty snapshot pin, strict query whitelist and explicit
/// HEAD 405/Allow: GET) and old constructor path sets are unchanged, and the
/// deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing whole-file
/// single-line literal find `GET /api/v1/file/find` route (#218) in addition
/// to the fourteen existing retained routes. Uses the existing 5000 ms
/// cooperative search deadline for search; file find has no search deadline.
/// The twenty-two previous constructors keep their exact path sets
/// (file/find 404), and no admin, GC, deployment or other new route is
/// mounted. This explicit embedding opt-in does not change the standalone
/// default serve route or other policies.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained file-find
/// adapter: same fifteen routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). File-find semantics (including raw non-empty
/// snapshot pin, strict four-parameter whitelist and explicit HEAD 405/Allow:
/// GET) and old constructor path sets are unchanged, and the deadline is not a
/// request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing raw
/// path-prefix keyset route `GET /api/v1/files/prefix` (#219) in addition to
/// the fifteen existing retained routes. Uses the existing 5000 ms cooperative
/// search deadline for search; files prefix has no search deadline. The
/// twenty-four previous constructors keep their exact path sets
/// (files/prefix 404), and no admin, GC, deployment or other new route is
/// mounted. This explicit embedding opt-in does not change the standalone
/// default serve route or other policies.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained files-prefix
/// adapter: same sixteen routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). Files-prefix semantics (optional snapshot_id
/// with raw byte-literal Some pins, Default selection captured before
/// admission, legacy cursor stats, GET-fallback HEAD) and old constructor path
/// sets are unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing exact
/// basename Top-K route `GET /api/v1/files/basename` (#222) in addition to
/// the sixteen existing retained routes. Uses the existing 5000 ms
/// cooperative search deadline for search; files basename has no search
/// deadline. The twenty-six previous constructors keep their exact path sets
/// (files/basename 404), and no admin, GC, deployment or other new route is
/// mounted. This explicit embedding opt-in does not change the standalone
/// default serve route or other policies.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained exact-basename
/// adapter: same seventeen routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). Basename semantics (strict three-parameter
/// whitelist, raw non-empty snapshot pin without trimming and explicit HEAD
/// 405/Allow: GET) and old constructor path sets are unchanged, and the
/// deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing
/// basename-prefix Top-K route `GET /api/v1/files/basename-prefix` (#224) in
/// addition to the seventeen existing retained routes. Uses the existing
/// 5000 ms cooperative search deadline for search; files basename-prefix has
/// no search deadline. The twenty-eight previous constructors keep their exact
/// path sets (files/basename-prefix 404), and no admin, GC, deployment or
/// other new route is mounted. This explicit embedding opt-in does not change
/// the standalone default serve route or other policies.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained basename-prefix
/// adapter: same eighteen routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). Basename-prefix semantics (strict
/// three-parameter whitelist, raw non-empty snapshot pin without trimming and
/// explicit HEAD 405/Allow: GET) and old constructor path sets are unchanged,
/// and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing symbol-name
/// prefix Top-K route `GET /api/v1/symbols/name-prefix` (#225) in addition to
/// the eighteen existing retained routes. Uses the existing 5000 ms
/// cooperative search deadline for search; symbols name-prefix has no search
/// deadline. The thirty previous constructors keep their exact path sets
/// (symbols/name-prefix 404), and no admin, GC, deployment or other new route
/// is mounted. This explicit embedding opt-in does not change the standalone
/// default serve route or other policies.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained symbol-name
/// prefix adapter: same nineteen routes as the default constructor with a
/// caller-supplied cooperative search execution deadline (for comparison tests
/// and zero deadline injection). Symbol-name prefix semantics (strict
/// three-parameter whitelist, raw non-empty snapshot pin without trimming and
/// explicit HEAD 405/Allow: GET) and old constructor path sets are unchanged,
/// and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing fixed-snapshot
/// single-identity symbol location route `GET /api/v1/symbols/location`
/// (#227/#104/#105) in addition to the nineteen #225 routes. Uses the existing
/// 5000 ms cooperative search deadline for search only; symbol location has no
/// search deadline. The thirty-two previous constructors keep their exact path
/// sets (symbols/location 404), and no admin, GC, deployment or other new route
/// is mounted. This explicit embedding opt-in does not change standalone
/// default serve or other policies.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained symbol-location
/// adapter: same twenty routes as the default constructor with a caller-supplied
/// cooperative search execution deadline (for comparison tests and zero
/// deadline injection). Symbol-location semantics (strict two-parameter
/// whitelist, raw non-empty snapshot pin without trimming, explicit HEAD 405/
/// Allow: GET, shared v1 handler/library/error mapping) and old constructor
/// path sets are unchanged, and the deadline is not a request parameter.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(retained_v1_symbols_location).head(super::v1_symbols_location_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing
/// loopback-only literal symbol-name substring route
/// `GET /api/v1/symbols/name-substring` (#230/#108/#109) in addition to the
/// twenty #227 routes. Uses the existing 5000 ms cooperative search deadline
/// for search only; symbol-name substring has no search deadline. The
/// thirty-four previous constructors keep their exact path sets
/// (symbols/name-substring still 404), and neither standalone default serve
/// disabled 409 `symbol_name_substring_unavailable` nor the
/// `--symbol-name-substring` loopback-only CLI gate is changed. This explicit
/// embedding opt-in is programmatic selection only and does not control the
/// caller's bind address; callers remain responsible for the documented
/// loopback-only deployment boundary.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained literal
/// symbol-name substring adapter: same twenty-one routes as the default
/// constructor with a caller-supplied cooperative search execution deadline
/// (for comparison tests and zero deadline injection). Symbol-name substring
/// semantics (strict three-parameter whitelist, raw non-empty snapshot pin
/// without trimming, explicit HEAD 405/Allow: GET, shared
/// v1_symbols_name_substring_in handler/library/error mapping) and old
/// constructor path sets are unchanged; the deadline is not a request
/// parameter and the caller remains responsible for loopback-only deployment.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(retained_v1_symbols_location).head(super::v1_symbols_location_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_SUBSTRING_ENDPOINT,
            get(retained_v1_symbols_name_substring)
                .head(super::v1_symbols_name_substring_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing
/// loopback-only qualified symbol exact route
/// `GET /api/v1/symbols/name-qualified` (#232/#118/#119) in addition to the
/// twenty-one #230 routes. Uses the existing 5000 ms cooperative search
/// deadline for search only; qualified symbol exact has no search deadline.
/// The thirty-six previous constructors keep their exact path sets
/// (symbols/name-qualified still 404), and neither standalone default serve
/// disabled 409 `symbol_name_qualified_unavailable` nor the
/// `--symbol-name-qualified` loopback-only CLI gate is changed. This explicit
/// embedding opt-in is programmatic selection only and does not control the
/// caller's bind address; callers remain responsible for the documented
/// loopback-only deployment boundary.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained qualified
/// symbol exact adapter: same twenty-two routes as the default constructor
/// with a caller-supplied cooperative search execution deadline (for
/// comparison tests and zero deadline injection). Qualified symbol exact
/// semantics (strict four-parameter whitelist, raw non-empty snapshot pin
/// without trimming, explicit HEAD 405/Allow: GET, shared
/// v1_symbols_name_qualified_in handler/library/error mapping) and old
/// constructor path sets are unchanged; the deadline is not a request
/// parameter and the caller remains responsible for loopback-only deployment.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(retained_v1_symbols_location).head(super::v1_symbols_location_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_SUBSTRING_ENDPOINT,
            get(retained_v1_symbols_name_substring)
                .head(super::v1_symbols_name_substring_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_QUALIFIED_ENDPOINT,
            get(retained_v1_symbols_name_qualified)
                .head(super::v1_symbols_name_qualified_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the existing bounded
/// recent single-file history route `GET /api/v1/file/history` (#234/#70/#220)
/// in addition to the twenty-two #232 routes. Uses the existing 5000 ms
/// cooperative search deadline for search only; single-file history has no
/// search deadline. The thirty-eight previous constructors keep their exact
/// path sets (file/history still 404). The handler reuses the existing
/// V1FileHistory/ApiQuery extractor and v1_file_history_in over the retained
/// service's fixed authorized repository root captured before admission; HEAD
/// keeps the route's existing GET fallback (same status/Content-Type/Length,
/// empty body, real handler/ownership execution), unknown query extensions
/// stay ignored, and no request can select another root/revision. This
/// explicit embedding opt-in is programmatic selection only and does not
/// change default serve, CLI/MCP/Web, schema/index, #194/#221 paged history or
/// deployment policy.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained bounded recent
/// single-file history adapter: same twenty-three routes as the default
/// constructor with a caller-supplied cooperative search execution deadline
/// (for comparison tests and zero deadline injection). The deadline applies
/// only to search and is not a request parameter; single-file history reuses
/// v1_file_history_in, the existing typed history error mapping, fixed
/// authorized repo_root capture before admission and GET-fallback HEAD
/// semantics, and old constructor path sets are unchanged.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route("/api/v1/file/history", get(retained_v1_file_history))
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(retained_v1_symbols_location).head(super::v1_symbols_location_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_SUBSTRING_ENDPOINT,
            get(retained_v1_symbols_name_substring)
                .head(super::v1_symbols_name_substring_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_QUALIFIED_ENDPOINT,
            get(retained_v1_symbols_name_qualified)
                .head(super::v1_symbols_name_qualified_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including both existing history
/// routes `GET /api/v1/file/history` (#234) and
/// `GET /api/v1/directory/history` (#236/#92/#93/#226) in addition to the
/// twenty-two #232 routes. Uses the existing 5000 ms cooperative search
/// deadline for search only; file/directory history have no search deadline.
/// The forty previous constructors keep their exact path sets (directory
/// history still 404). Directory history reuses the strict four-parameter
/// query validator, ApiQuery<V1DirectoryHistory>, v1_directory_history_in,
/// DirectoryHistoryOptions, directory_first_parent_history_for_snapshot and
/// typed error mappings over the retained service's fixed authorized
/// repository root captured before admission; HEAD is explicitly 405 Allow GET
/// with an empty body and zero selection/admission/Git work (unlike #234 file
/// history's GET fallback), POST and other methods are 405, unknown/duplicate
/// query keys are typed 400 at validation, and no request can select another
/// root/revision or create a history session. This explicit embedding opt-in
/// does not change default serve, CLI/MCP/Web, OpenAPI/schema/index,
/// #194/#221 paged history, #234 file history or deployment policy.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(
    service: Arc<RetainedService>,
) -> Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(
        service,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained bounded
/// first-parent single-directory history adapter: same twenty-four routes as
/// the default constructor with a caller-supplied cooperative search execution
/// deadline (for comparison tests and zero deadline injection). The deadline
/// applies only to search; directory history reuses the strict query
/// validator, ApiQuery<V1DirectoryHistory>, v1_directory_history_in, fixed
/// authorized repo_root capture before admission, typed history error mappings
/// and explicit HEAD 405 semantics, and old constructor path sets are
/// unchanged.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(
    service: Arc<RetainedService>,
    search_deadline: Duration,
) -> Router {
    let state = RetainedSearchRouterState {
        service,
        search_deadline,
    };
    Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route("/api/v1/file/history", get(retained_v1_file_history))
        .route(
            "/api/v1/directory/history",
            get(retained_v1_directory_history).head(super::v1_directory_history_head_not_allowed),
        )
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(retained_v1_symbols_location).head(super::v1_symbols_location_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_SUBSTRING_ENDPOINT,
            get(retained_v1_symbols_name_substring)
                .head(super::v1_symbols_name_substring_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_QUALIFIED_ENDPOINT,
            get(retained_v1_symbols_name_qualified)
                .head(super::v1_symbols_name_qualified_head_not_allowed),
        )
        .with_state(state)
}

/// Build the opt-in retained HTTP harness including the explicit operator-
/// configured fixed old/new retained single-file text diff route
/// `GET /api/v1/file/diff` (#240/#80/#81/#223/#238) in addition to the
/// twenty-four #236 routes. The caller supplies the ordered immutable
/// old/new generation IDs at construction time; the constructor only
/// validates their pin syntax (fail-closed typed `InvalidGeneration`) and
/// never captures/loads pools, reads CURRENT or switches generations. Each
/// valid request validates strict query/required pins/path/pair match before
/// admission and then captures both resident endpoints through #238
/// `prepare_pair_request` (nonresident/released endpoint -> typed 409, B/B
/// legal shared pool/lease); the fixed authorized repository root and both
/// captured immutable manifests drive the existing #223 diff renderer/error
/// mapping. The old forty-two constructors keep the exact path sets
/// (`/api/v1/file/diff` remains 404), standalone fixed file-diff and all
/// default/CLI/MCP/Web/schema/index/other behavior are unchanged.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained fixed-pair
/// single-file diff adapter: same twenty-five routes as the default
/// constructor with a caller-supplied cooperative search execution deadline
/// (for comparison tests and zero deadline injection). The deadline applies
/// only to search and is not a request parameter; route HEAD keeps the
/// existing GET fallback (actual handler/ownership execution, empty body),
/// other methods are 405, and the configured pair cannot be changed per
/// request. Invalid configured generation syntax fails closed here before any
/// pool/router state is built.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        DEFAULT_AST_PLANNER_BUDGET,
        false,
        false,
        false,
        None,
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_retained_file_diff_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
    ast_planner_budget: AstPlannerBudget,
    include_directory_history_pages: bool,
    include_search_ast: bool,
    include_context_batch: bool,
    context_batch_deadline: Option<Instant>,
    include_stats: bool,
    include_workspace: bool,
) -> Result<Router, RetainedServiceError> {
    validate_configured_file_diff_generation("old_snapshot_id", old_generation)?;
    validate_configured_file_diff_generation("new_snapshot_id", new_generation)?;
    let state = RetainedFileDiffRouterState {
        service,
        search_deadline,
        ast_planner_budget,
        context_batch_deadline,
        old_generation: old_generation.to_string(),
        new_generation: new_generation.to_string(),
    };
    let router = Router::new()
        .route("/api/v1/file", get(retained_v1_file))
        .route("/api/v1/xref", get(retained_v1_xref))
        .route("/api/v1/file/diff", get(retained_v1_file_diff))
        .route("/api/v1/file/history", get(retained_v1_file_history))
        .route(
            "/api/v1/directory/history",
            get(retained_v1_directory_history).head(super::v1_directory_history_head_not_allowed),
        )
        .route(
            file_history_pages::FILE_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_file_history_pages)
                .head(file_history_pages::file_history_pages_head_not_allowed),
        )
        .route(
            "/api/v1/refs",
            get(retained_v1_refs).head(super::v1_refs_head_not_allowed),
        )
        .route("/api/v1/file/blame", get(retained_v1_file_blame))
        .route("/api/v1/search", get(retained_v1_search))
        .route("/api/v1/symbols", get(retained_v1_symbols))
        .route("/api/v1/files", get(retained_v1_files))
        .route("/api/v1/tree", get(retained_v1_tree))
        .route("/api/v1/include", get(retained_v1_include))
        .route("/api/v1/file/symbols", get(retained_v1_file_symbols))
        .route("/api/v1/xref/spans", get(retained_v1_xref_spans))
        .route("/api/v1/relationships", get(retained_v1_relationships))
        .route(
            super::TREE_DESCENDANT_ENDPOINT,
            get(retained_v1_tree_descendants).head(super::v1_tree_descendants_head_not_allowed),
        )
        .route(
            "/api/v1/file/find",
            get(retained_v1_file_find).head(super::v1_file_find_head_not_allowed),
        )
        .route("/api/v1/files/prefix", get(retained_v1_files_prefix))
        .route(
            "/api/v1/files/basename",
            get(retained_v1_files_basename).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/files/basename-prefix",
            get(retained_v1_files_basename_prefix).head(super::v1_files_basename_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/name-prefix",
            get(retained_v1_symbols_name_prefix)
                .head(super::v1_symbols_name_prefix_head_not_allowed),
        )
        .route(
            "/api/v1/symbols/location",
            get(retained_v1_symbols_location).head(super::v1_symbols_location_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_SUBSTRING_ENDPOINT,
            get(retained_v1_symbols_name_substring)
                .head(super::v1_symbols_name_substring_head_not_allowed),
        )
        .route(
            super::SYMBOL_NAME_QUALIFIED_ENDPOINT,
            get(retained_v1_symbols_name_qualified)
                .head(super::v1_symbols_name_qualified_head_not_allowed),
        );
    let router = if include_directory_history_pages {
        router.route(
            directory_history_pages::DIRECTORY_HISTORY_PAGES_ENDPOINT,
            get(retained_v1_directory_history_pages)
                .head(directory_history_pages::directory_history_pages_head_not_allowed),
        )
    } else {
        router
    };
    let router = if include_search_ast {
        router.route("/api/v1/search/ast", get(retained_v1_search_ast))
    } else {
        router
    };
    let router = if include_context_batch {
        router.route("/api/v1/context", post(retained_v1_context))
    } else {
        router
    };
    let router = if include_stats {
        router.route("/api/v1/stats", get(retained_v1_stats))
    } else {
        router
    };
    let router = if include_workspace {
        router.route("/api/v1/workspace", get(retained_v1_workspace))
    } else {
        router
    };
    Ok(router.with_state(state))
}

/// Build the opt-in retained HTTP harness including the explicit operator-
/// configured fixed old/new retained single-file text diff route and the
/// explicit opt-in retained fixed-generation paged directory-history route
/// `GET /api/v1/directory/history/pages` (#244/#96/#242) in addition to the
/// twenty-five #240 routes. The fixed old/new pair configuration, validation
/// and route behavior are preserved verbatim; the new route is mounted only
/// by this constructor (and its explicit-deadline sibling), while all forty-
/// four older constructors keep their exact path sets (`/api/v1/directory/
/// history/pages` remains 404 there). Default uses the existing 5000 ms
/// search deadline, which does not apply to directory history.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit constructor configuration for the opt-in retained paged
/// directory-history adapter: same twenty-six routes as the default
/// constructor with a caller-supplied cooperative search execution deadline.
/// The deadline applies only to search; directory history keeps its own
/// strict query validation, fixed schema/response helpers, #242 session
/// ownership, opaque `dhp1` token protocol and explicit HEAD 405 semantics.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        DEFAULT_AST_PLANNER_BUDGET,
        true,
        false,
        false,
        None,
        false,
        false,
    )
}

/// Build the opt-in retained HTTP harness including the existing fixed-snapshot
/// text/path AST keyset search route `GET /api/v1/search/ast` (#59/#71/#243)
/// in addition to the twenty-six #244 routes. Uses the production default
/// `DEFAULT_AST_PLANNER_BUDGET` and 5000 ms worker execution deadline; this
/// constructor, its `_with_deadline` sibling and the explicit
/// `_with_deadline_and_budget` test constructor are the only new public
/// constructors. All forty-six previous constructors keep their exact path
/// sets (AST remains 404 there). No request can override the planner budget or
/// deadline, and no default/CLI/MCP/Web/OpenAPI/AppState route is changed.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit deadline configuration for the retained AST search adapter: same
/// twenty-seven routes as the default constructor with a caller-supplied
/// cooperative worker execution deadline and the default planner budget.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline_and_budget(
        service,
        old_generation,
        new_generation,
        search_deadline,
        DEFAULT_AST_PLANNER_BUDGET,
    )
}

/// Explicit test/embedding constructor configuration for the retained AST
/// search adapter: same twenty-seven routes with caller-supplied worker
/// execution deadline and `AstPlannerBudget` (never request-overridable).
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline_and_budget(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
    ast_planner_budget: AstPlannerBudget,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        ast_planner_budget,
        true,
        true,
        false,
        None,
        false,
        false,
    )
}

/// Build the opt-in retained HTTP harness including the existing explicit-pin
/// fixed-generation `POST /api/v1/context` route (#132/#183/#186/#187/#189) in
/// addition to the twenty-seven #246 routes. This is the only new default
/// public constructor (#248); its explicit-deadline/budget/context-deadline
/// siblings exist for comparison and deterministic embedding tests. All
/// forty-nine previous constructors keep their exact path sets (`/api/v1/context`
/// remains 404 there), fixed old/new pair configuration, search deadline and
/// AST planner budget semantics unchanged. Context requests parse with the
/// shared #132 request parser before admission, require an explicit raw
/// resident pin (never default/CURRENT fallback), capture that resident
/// generation once before admission, execute the entire batch in one worker,
/// and use the existing 5000 ms context batch deadline measured from worker
/// execution start (not the search deadline). No request can override the
/// batch deadline or budgets.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit search-deadline configuration for the opt-in retained context
/// batch adapter: same twenty-eight routes as the default constructor. The
/// caller-supplied deadline applies only to search/AST search; the context
/// route always uses the fixed 5000 ms batch deadline from worker start and
/// planner budget remains the production default.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        DEFAULT_AST_PLANNER_BUDGET,
        true,
        true,
        true,
        None,
        false,
        false,
    )
}

/// Explicit test/embedding constructor configuration for the retained context
/// batch adapter: same twenty-eight routes with caller-supplied search
/// deadline and `AstPlannerBudget`; context keeps its fixed worker-start 5000
/// ms deadline. Never wired to default serve()/CLI/MCP/Web/OpenAPI.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline_and_budget(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
    ast_planner_budget: AstPlannerBudget,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        ast_planner_budget,
        true,
        true,
        true,
        None,
        false,
        false,
    )
}

/// Explicit context-deadline injection constructor for deterministic tests and
/// embeddings: same twenty-eight routes and production default search deadline
/// / AST planner budget, while the context batch passes this absolute deadline
/// directly to the shared `v1_context_in_with_deadline`. It is constructor
/// configuration only (never a request parameter or budget) and the default
/// constructor always uses the fixed 5000 ms deadline measured from worker
/// execution start.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_context_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    context_batch_deadline: Instant,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
        DEFAULT_AST_PLANNER_BUDGET,
        true,
        true,
        true,
        Some(context_batch_deadline),
        false,
        false,
    )
}

/// Build the opt-in retained HTTP harness including the existing fixed-snapshot
/// `GET /api/v1/stats` route (#195) in addition to the twenty-eight #248
/// routes. This is the only new default public constructor (#250); its
/// explicit search-deadline sibling exists for comparison and deterministic
/// embedding tests. All fifty-three previous constructors keep their exact
/// path sets (`/api/v1/stats` remains 404 there). The stats handler reuses
/// `V1Stats`, `ApiQuery` and the shared `v1_stats_in` inside one captured
/// resident generation: a missing pin captures the service's current resident
/// default once before admission; an explicit non-empty raw pin is captured
/// literally without trimming, fallback or cold-load; empty/whitespace/unknown
/// pins follow the existing V1Stats/ApiQuery pin-priority behavior (typed 409
/// `snapshot_mismatch`). GET/HEAD use the existing owned JSON response/body
/// ownership path; no search execution deadline, context batch budget, cache,
/// second SQL, cross-generation stats, history session or write is added.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router_with_deadline(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit search-deadline configuration for the opt-in retained stats
/// adapter: same twenty-nine routes as the default constructor. The
/// caller-supplied deadline applies only to search/AST search; stats and
/// context keep their own fixed semantics and no request can override any
/// deadline or budget.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        DEFAULT_AST_PLANNER_BUDGET,
        true,
        true,
        true,
        None,
        true,
        false,
    )
}

/// Build the opt-in retained HTTP harness including the existing fixed-snapshot
/// `GET /api/v1/workspace` route (#190/#192) in addition to the twenty-nine
/// #250 routes. This is the only new default public constructor (#252); its
/// explicit search-deadline sibling exists for comparison and deterministic
/// embedding tests. All fifty-five previous constructors keep their exact
/// path sets (`/api/v1/workspace` remains 404 there). The workspace handler
/// reuses `V1Workspace`, `ApiQuery` and the shared `v1_workspace_in` inside one
/// captured resident generation: a missing pin captures the service's current
/// resident default once before admission; an explicit non-empty raw pin is
/// captured literally without trimming, fallback or cold-load; empty/whitespace
/// and unknown/nonresident pins follow the existing V1Workspace/ApiQuery
/// behavior (typed 409 snapshot_mismatch). GET/HEAD use the existing owned
/// JSON response/body ownership path; no search execution deadline, context
/// budget, second workspace parser/normalizer, live Git query, CURRENT/HEAD/cwd
/// read, history session or write is added.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router_with_deadline(
        service,
        old_generation,
        new_generation,
        Duration::from_millis(super::DEFAULT_SEARCH_EXECUTION_DEADLINE_MS),
    )
}

/// Explicit search-deadline configuration for the opt-in retained workspace
/// adapter: same thirty routes as the default constructor. The caller-supplied
/// deadline applies only to search/AST search; workspace, stats and context
/// keep their own fixed semantics and no request can override any deadline or
/// budget.
pub fn retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    search_deadline: Duration,
) -> Result<Router, RetainedServiceError> {
    build_retained_file_diff_router(
        service,
        old_generation,
        new_generation,
        search_deadline,
        DEFAULT_AST_PLANNER_BUDGET,
        true,
        true,
        true,
        None,
        true,
        true,
    )
}

fn validate_configured_file_diff_generation(
    role: &str,
    generation: &str,
) -> Result<(), RetainedServiceError> {
    let invalid = |reason: &str| {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration {
            generation: generation.to_string(),
            reason: format!("configured file diff {role} generation {reason}"),
        })
    };
    if generation.is_empty() {
        return Err(invalid("must be non-empty"));
    }
    if generation.trim() != generation
        || generation
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(invalid(
            "must not contain whitespace or control characters (no trimming is performed)",
        ));
    }
    if generation == "CURRENT" {
        return Err(invalid(
            "reserved name CURRENT is not an explicit generation pin",
        ));
    }
    if !xref_index::segments::is_safe_component(generation) {
        return Err(invalid("expected one safe relative path component"));
    }
    Ok(())
}

#[derive(Clone)]
struct RetainedFileDiffRouterState {
    service: Arc<RetainedService>,
    search_deadline: Duration,
    ast_planner_budget: AstPlannerBudget,
    context_batch_deadline: Option<Instant>,
    old_generation: String,
    new_generation: String,
}

impl FromRef<RetainedFileDiffRouterState> for Arc<RetainedService> {
    fn from_ref(state: &RetainedFileDiffRouterState) -> Self {
        Arc::clone(&state.service)
    }
}

impl FromRef<RetainedFileDiffRouterState> for RetainedSearchRouterState {
    fn from_ref(state: &RetainedFileDiffRouterState) -> Self {
        Self {
            service: Arc::clone(&state.service),
            search_deadline: state.search_deadline,
        }
    }
}

#[derive(Clone)]
struct RetainedSearchRouterState {
    service: Arc<RetainedService>,
    search_deadline: Duration,
}

impl FromRef<RetainedSearchRouterState> for Arc<RetainedService> {
    fn from_ref(state: &RetainedSearchRouterState) -> Self {
        Arc::clone(&state.service)
    }
}

fn selector_from_pin(snapshot_id: Option<&str>) -> RequestGenerationSelector {
    match snapshot_id {
        Some(pin) => RequestGenerationSelector::Pinned(pin.to_string()),
        None => RequestGenerationSelector::Default,
    }
}

async fn retained_v1_file(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<V1File>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service
        .file_window_json(selector, &p.path, p.start_line, p.end_line)
        .await
    {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_xref(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<V1Xref>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service
        .point_xref_json(selector, &p.path, p.line, p.character, p.origin.as_deref())
        .await
    {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_refs(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<V1Refs>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_refs_exact_path_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    let selector = if p.exact_path.is_some() {
        let pin = p.snapshot_id.as_deref().unwrap_or("");
        if pin.trim().is_empty() {
            return api_error_response(ApiError::bad_request(
                "snapshot_id is required for exact_path refs and must be non-empty".to_string(),
            ));
        }
        RequestGenerationSelector::Pinned(pin.to_string())
    } else {
        selector_from_pin(p.snapshot_id.as_deref())
    };
    match service.refs_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_file_blame(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<V1FileBlame>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_blame_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    let pin = p.snapshot_id.as_deref().unwrap_or("");
    if pin.trim().is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/blame and must be non-empty".to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(pin.to_string());
    match service.blame_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_search(
    State(state): State<RetainedSearchRouterState>,
    RawQuery(raw): RawQuery,
    ApiQuery(p): ApiQuery<super::V1Search>,
) -> Response {
    if let Err(error) = super::validate_search_mount_query_parameters(
        raw.as_deref(),
        p.mount.is_some(),
        p.scope_evidence.is_some(),
    ) {
        return api_error_response(error);
    }
    if let Err(error) = super::validate_retained_mount_scope_pin(&p) {
        return api_error_response(error);
    }
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match state
        .service
        .search_json(selector, p, state.search_deadline)
        .await
    {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_search_ast(
    State(state): State<RetainedFileDiffRouterState>,
    ApiQuery(p): ApiQuery<super::V1SearchAst>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match state
        .service
        .search_ast_json(selector, p, state.search_deadline, state.ast_planner_budget)
        .await
    {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_context(
    State(state): State<RetainedFileDiffRouterState>,
    request: axum::extract::Request,
) -> Response {
    // Shared parser runs before admission/pin capture: Content-Type/Length,
    // bounded 5s body read, closed JSON schema and snapshot/items validation
    // are identical to default POST /api/v1/context and hold no worker permit,
    // pool Arc/lease or source read.
    let p = match super::parse_context_request(request).await {
        Ok(p) => p,
        Err(error) => return api_error_response(error),
    };
    // Explicit pin only: never default fallback; the raw parsed pin is
    // captured once before admission and never re-selected inside the batch.
    let selector = RequestGenerationSelector::Pinned(p.snapshot_id().to_string());
    match state
        .service
        .context_batch_json(selector, p, state.context_batch_deadline)
        .await
    {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_stats(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Stats>,
) -> Response {
    // Existing V1Stats/ApiQuery semantics: missing pin selects the service's
    // current resident default once before admission; explicit raw pins are
    // captured literally; V1Stats/v1_stats_in own snapshot echo, counts,
    // coverage and error precedence inside the worker. No search deadline or
    // context budget applies.
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.stats_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_workspace(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Workspace>,
) -> Response {
    // Existing V1Workspace/ApiQuery semantics: missing pin selects the
    // service's current resident default once before admission; explicit raw
    // pins are captured literally; v1_workspace_in owns repository/selection/
    // source_revision normalization and error precedence inside the worker.
    // No search deadline, context budget or live Git/CURRENT/worktree query.
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.workspace_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_symbols(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Symbols>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.symbols_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_files(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Files>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.files_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_tree(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Tree>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.tree_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_include(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Include>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.include_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_file_symbols(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1FileSymbols>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.file_symbols_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_xref_spans(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1XrefSpans>,
) -> Response {
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.xref_spans_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_relationships(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1Relationships>,
) -> Response {
    // Existing /api/v1/relationships contract (unlike the other adapters):
    // snapshot_id is required, trimmed, and must be non-empty. Missing/empty/
    // whitespace-only pin is a 400 before any admission/default capture; a
    // trimmed resident pin selects that exact fixed generation.
    let snapshot_id = p.snapshot_id.as_deref().map(str::trim).unwrap_or("");
    if snapshot_id.is_empty() {
        return retained_error_response(RetainedServiceError::Query {
            status: 400,
            code: "bad_request".to_string(),
            message: "snapshot_id is required for /api/v1/relationships and must be non-empty"
                .to_string(),
        });
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.relationships_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_tree_descendants(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1TreeDescendants>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_tree_descendants_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/tree/descendants contract (unlike the relationships
    // adapter): raw snapshot_id is required and non-empty with NO trimming.
    // Missing/empty is a 400 before any admission/default capture; every
    // non-empty value (including whitespace/padded wrappers) is pinned
    // byte-literally and never falls back to default/CURRENT or cold-loads.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/tree/descendants and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.tree_descendants_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_file_find(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1FileFind>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_file_find_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/file/find contract: raw snapshot_id is required and
    // non-empty with NO trimming (unlike blame); missing/empty is 400 before
    // any admission/default capture, and every non-empty value (including
    // whitespace/padded wrappers) is pinned byte-literally so nonresident pins
    // 409 before limit/path/needle validation without CURRENT/cold-load/fallback.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/find and must be non-empty".to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.file_find_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_files_prefix(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1FilesPrefix>,
) -> Response {
    // Existing /api/v1/files/prefix contract: ApiQuery extraction (including
    // required prefix, duplicate/type errors and legacy unknown-param ignore)
    // runs before selection; snapshot_id is optional, None selects the
    // current default generation captured before admission (never from the
    // cursor), and Some(raw) is a byte-literal pin with no trim so empty,
    // whitespace and padded values mismatch. Resident prefix/limit/cursor
    // checks happen in the shared handler inside the service worker.
    let selector = selector_from_pin(p.snapshot_id.as_deref());
    match service.files_prefix_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_files_basename(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1FilesBasename>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_files_basename_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/files/basename contract: raw snapshot_id is required,
    // non-empty and byte-literal with NO trimming (missing/empty is 400 before
    // any admission/default work; whitespace/padded/CURRENT/unknown are 409
    // before limit/basename validation and never cold-load/fallback). Resident
    // limit/basename checks run in the shared handler inside the worker.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/files/basename and must be non-empty".to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.files_basename_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_files_basename_prefix(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1FilesBasenamePrefix>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_files_basename_prefix_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/files/basename-prefix contract: raw snapshot_id is
    // required, non-empty and byte-literal with NO trimming (missing/empty is
    // 400 before any admission/default work; whitespace/padded/CURRENT/unknown
    // are 409 before limit/prefix validation and never cold-load/fallback).
    // Resident limit/prefix checks run in the shared handler inside the worker.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/files/basename-prefix and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.files_basename_prefix_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_symbols_name_prefix(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1SymbolsNamePrefix>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_symbols_name_prefix_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/symbols/name-prefix contract: raw snapshot_id is
    // required, non-empty and byte-literal with NO trimming (missing/empty is
    // 400 before any admission/default work; whitespace/padded/CURRENT/unknown
    // are 409 before limit/prefix validation and never cold-load/fallback).
    // Resident limit/prefix checks run in the shared handler inside the worker.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-prefix and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.symbols_name_prefix_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_symbols_location(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1SymbolsLocation>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_symbols_location_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/symbols/location contract: raw snapshot_id is required,
    // non-empty and byte-literal with NO trimming (missing/empty is 400 before
    // any admission/default work; whitespace/padded/CURRENT/unknown are 409
    // before symbol_id parsing/validation and never cold-load/fallback).
    // Resident symbol_id validation runs in the shared handler inside the worker.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/location and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.symbol_location_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_symbols_name_substring(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1SymbolsNameSubstring>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_symbols_name_substring_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/symbols/name-substring contract: raw snapshot_id is
    // required, non-empty and byte-literal with NO trimming (missing/empty is
    // 400 before any admission/default work; whitespace/padded/CURRENT/unknown/
    // nonresident are 409 before limit/substring validation and never
    // cold-load/fallback). Resident limit/substring checks run in the shared
    // handler inside the worker. This explicit retained constructor is the
    // programmatic opt-in equivalent; standalone default serve keeps its
    // default-disabled 409 and loopback gate.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-substring and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.symbol_name_substring_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_symbols_name_qualified(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1SymbolsNameQualified>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = super::validate_symbols_name_qualified_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    // Existing /api/v1/symbols/name-qualified contract: raw snapshot_id is
    // required, non-empty and byte-literal with NO trimming (missing/empty is
    // 400 before any admission/default work; whitespace/padded/CURRENT/unknown/
    // nonresident are 409 before limit/container/name validation and never
    // cold-load/fallback). Resident limit/container/name checks run in the
    // shared handler inside the worker. This explicit retained constructor is
    // the programmatic opt-in equivalent; standalone default serve keeps its
    // default-disabled 409 and loopback gate.
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/symbols/name-qualified and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service.symbol_name_qualified_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_file_history(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1FileHistory>,
) -> Response {
    // Existing /api/v1/file/history semantics: unknown query extensions are
    // ignored by ApiQuery, snapshot_id missing/empty or Rust-trim-whitespace
    // is local 400, and any remaining raw pin is kept byte-literal (no trim)
    // for pinned residency selection before admission/Git/path validation.
    // Valid resident requests reuse v1_file_history_in over the service's
    // fixed non-empty authorized repo_root. HEAD uses axum's GET fallback
    // (real handler execution, empty body) rather than a 405/zero-query route.
    let raw_snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if raw_snapshot_id.trim().is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/history and must be non-empty".to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(raw_snapshot_id.to_string());
    match service.file_history_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_directory_history(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<super::V1DirectoryHistory>,
    RawQuery(raw): RawQuery,
) -> Response {
    // Existing /api/v1/directory/history semantics: strict four-parameter
    // query validation (once form/percent decode, unknown/duplicate decoded
    // keys and malformed encoding are typed 400) runs after ApiQuery
    // extraction before pin selection. Missing/empty or Rust-trim-whitespace
    // snapshot_id is local 400; any remaining raw pin stays byte-literal (no
    // trim) for Pinned residency selection before admission/path/budget/root/
    // Git work. Valid resident requests reuse v1_directory_history_in over the
    // service's fixed non-empty authorized repo_root. HEAD is explicit 405
    // Allow: GET with an empty body and zero selection/admission/Git work via
    // the route's .head handler (unlike #234 file history GET fallback).
    if let Err(error) = super::validate_directory_history_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    let raw_snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if raw_snapshot_id.trim().is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/directory/history and must be non-empty"
                .to_string(),
        ));
    }
    let selector = RequestGenerationSelector::Pinned(raw_snapshot_id.to_string());
    match service.directory_history_json(selector, p).await {
        Ok(response) => owned_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_file_diff(
    State(state): State<RetainedFileDiffRouterState>,
    ApiQuery(p): ApiQuery<super::V1FileDiff>,
    RawQuery(raw): RawQuery,
) -> Response {
    // Exact source precedence is preserved before selection/admission/Git:
    // ApiQuery extraction -> strict three-parameter once-decoded query
    // validation -> required old/new/path (trim only rejects blank pins;
    // non-empty raw pins are not trimmed) -> configured pair swap/mismatch.
    // Only after that does this route capture both resident pair endpoints
    // (#238, before admission; nonresident/released -> typed 409, no
    // cold-load/CURRENT/fallback) and run the shared diff over the fixed
    // authorized service root + both captured immutable manifests.
    if let Err(error) = super::validate_file_diff_query_parameters(raw.as_deref()) {
        return api_error_response(error);
    }
    let path = match super::validate_file_diff_against_pair(
        &p,
        &state.old_generation,
        &state.new_generation,
    ) {
        Ok(path) => path.to_string(),
        Err(error) => return api_error_response(error),
    };
    match state
        .service
        .file_diff_pair_json(&state.old_generation, &state.new_generation, path)
        .await
    {
        Ok(response) => owned_pair_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_file_history_pages(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<V1FileHistoryPages>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) = file_history_pages::validate_file_history_pages_query(raw.as_deref()) {
        return api_error_response(error);
    }
    if let Some(raw_token) = p.page_token.as_deref() {
        return match service.continue_history_page_json(raw_token).await {
            Ok(response) => owned_history_json_response(response),
            Err(error) => retained_error_response(error),
        };
    }
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.trim().is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/file/history/pages and must be non-empty"
                .to_string(),
        ));
    }
    let path = p.path.as_deref().unwrap_or("");
    if path.is_empty() {
        return api_error_response(ApiError::bad_request(
            "path is required for /api/v1/file/history/pages and must be non-empty".to_string(),
        ));
    }
    let limits = service.history_limits();
    let page_size =
        match file_history_pages::parse_initial_page_size(p.page_size.as_deref(), &limits) {
            Ok(page_size) => page_size,
            Err(error) => return api_error_response(error),
        };
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service
        .open_history_page_json(selector, path, page_size)
        .await
    {
        Ok(response) => owned_history_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

async fn retained_v1_directory_history_pages(
    State(service): State<Arc<RetainedService>>,
    ApiQuery(p): ApiQuery<V1DirectoryHistoryPages>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(error) =
        directory_history_pages::validate_directory_history_pages_query(raw.as_deref())
    {
        return api_error_response(error);
    }
    if let Some(raw_token) = p.page_token.as_deref() {
        return match service
            .continue_directory_history_page_json(raw_token)
            .await
        {
            Ok(response) => owned_history_json_response(response),
            Err(error) => retained_error_response(error),
        };
    }
    let snapshot_id = p.snapshot_id.as_deref().unwrap_or("");
    if snapshot_id.trim().is_empty() {
        return api_error_response(ApiError::bad_request(
            "snapshot_id is required for /api/v1/directory/history/pages and must be non-empty"
                .to_string(),
        ));
    }
    let path = p.path.as_deref().unwrap_or("");
    if path.is_empty() {
        return api_error_response(ApiError::bad_request(
            "path is required for /api/v1/directory/history/pages and must be non-empty"
                .to_string(),
        ));
    }
    let limits = service.directory_history_limits();
    let page_size =
        match directory_history_pages::parse_initial_page_size(p.page_size.as_deref(), &limits) {
            Ok(page_size) => page_size,
            Err(error) => return api_error_response(error),
        };
    let selector = RequestGenerationSelector::Pinned(snapshot_id.to_string());
    match service
        .open_directory_history_page_json(selector, path, page_size)
        .await
    {
        Ok(response) => owned_history_json_response(response),
        Err(error) => retained_error_response(error),
    }
}

/// Stream the already-serialized retained JSON body while keeping the
/// `RetainedResponse` ownership guard in the body itself. Normal completion,
/// HEAD body stripping, client disconnect and response cancellation all drop
/// the stream and therefore release the generation pool/lease ownership; the
/// guard is never dropped before the body is handed to the HTTP layer.
struct RetainedJsonStream {
    _ownership: Option<RetainedResponse<Value>>,
    bytes: Bytes,
}

const STREAM_CHUNK_BYTES: usize = 16 * 1024;

impl Stream for RetainedJsonStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.bytes.is_empty() {
            return Poll::Ready(None);
        }
        // Yield bounded chunks so HTTP backpressure keeps the body stream
        // (and thus the fixed-generation ownership guard) alive while a large
        // response is still unfinished on the wire.
        let take = this.bytes.len().min(STREAM_CHUNK_BYTES);
        Poll::Ready(Some(Ok(this.bytes.split_to(take))))
    }
}

/// History-page JSON body: no Content-Length so HTTP/1.1 uses chunked framing
/// and polls the stream to `None` after the final data chunk; only that
/// completion commits pending session/sequence ownership. Dropping the body
/// before completion (never polled, client RST, error/cancel) drops the armed
/// guard and fails the owned session closed.
struct RetainedHistoryJsonStream {
    ownership: Option<RetainedResponse<Value>>,
    bytes: Bytes,
}

impl Stream for RetainedHistoryJsonStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.bytes.is_empty() {
            if let Some(ownership) = this.ownership.as_mut() {
                ownership.commit_http_body();
            }
            return Poll::Ready(None);
        }
        let take = this.bytes.len().min(STREAM_CHUNK_BYTES);
        Poll::Ready(Some(Ok(this.bytes.split_to(take))))
    }
}

fn owned_history_json_response(response: RetainedResponse<Value>) -> Response {
    let bytes = match &response.body {
        Some(body) => Bytes::copy_from_slice(body),
        None => Bytes::from(
            serde_json::to_vec(&response.value).expect("retained JSON value must serialize"),
        ),
    };
    let mut http = Response::new(Body::from_stream(RetainedHistoryJsonStream {
        ownership: Some(response),
        bytes,
    }));
    *http.status_mut() = StatusCode::OK;
    http.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    http
}

/// Stream the already-serialized fixed-pair file-diff JSON body while keeping
/// the #238 `RetainedPairResponse` dual-generation ownership guard in the body
/// itself. Normal drain, HEAD body stripping, direct unpolled response drop,
/// client RST and error paths drop the stream/guard and release both endpoint
/// owners; the old owner is never dropped after worker exit/JSON serialization
/// alone.
struct RetainedPairJsonStream {
    _ownership: Option<RetainedPairResponse<Value>>,
    bytes: Bytes,
}

impl Stream for RetainedPairJsonStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.bytes.is_empty() {
            return Poll::Ready(None);
        }
        let take = this.bytes.len().min(STREAM_CHUNK_BYTES);
        Poll::Ready(Some(Ok(this.bytes.split_to(take))))
    }
}

fn owned_pair_json_response(response: RetainedPairResponse<Value>) -> Response {
    let bytes = match &response.body {
        Some(body) => Bytes::copy_from_slice(body),
        None => Bytes::from(
            serde_json::to_vec(&response.value).expect("retained pair JSON value must serialize"),
        ),
    };
    let length = bytes.len();
    let mut http = Response::new(Body::from_stream(RetainedPairJsonStream {
        _ownership: Some(response),
        bytes,
    }));
    *http.status_mut() = StatusCode::OK;
    let headers = http.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).expect("body length must be a header value"),
    );
    http
}

fn owned_json_response(response: RetainedResponse<Value>) -> Response {
    let bytes = match &response.body {
        Some(body) => Bytes::copy_from_slice(body),
        None => Bytes::from(
            serde_json::to_vec(&response.value).expect("retained JSON value must serialize"),
        ),
    };
    let length = bytes.len();
    let mut http = Response::new(Body::from_stream(RetainedJsonStream {
        _ownership: Some(response),
        bytes,
    }));
    *http.status_mut() = StatusCode::OK;
    let headers = http.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).expect("body length must be a header value"),
    );
    http
}

fn api_error_response(error: ApiError) -> Response {
    error_json_response(error.status, error.code, error.message)
}

fn error_json_response(status: StatusCode, code: &'static str, message: String) -> Response {
    let retryable = code == "busy";
    let mut response = (
        status,
        Json(json!({
            "error": message,
            "code": code,
            "retryable": retryable,
        })),
    )
        .into_response();
    if retryable {
        response
            .headers_mut()
            .insert("retry-after", HeaderValue::from_static("1"));
    }
    response
}

fn query_error_response(_status: u16, code: String, message: String) -> Response {
    match code.as_str() {
        "bad_request" => error_json_response(StatusCode::BAD_REQUEST, "bad_request", message),
        "not_found" => error_json_response(StatusCode::NOT_FOUND, "not_found", message),
        "snapshot_mismatch" => {
            error_json_response(StatusCode::CONFLICT, "snapshot_mismatch", message)
        }
        "search_deadline_exceeded" => error_json_response(
            StatusCode::GATEWAY_TIMEOUT,
            "search_deadline_exceeded",
            message,
        ),
        "response_too_large" => {
            error_json_response(StatusCode::PAYLOAD_TOO_LARGE, "response_too_large", message)
        }
        "file_content_unavailable" => {
            error_json_response(StatusCode::CONFLICT, "file_content_unavailable", message)
        }
        "busy" => error_json_response(StatusCode::SERVICE_UNAVAILABLE, "busy", message),
        "invalid_page_token" => {
            error_json_response(StatusCode::BAD_REQUEST, "invalid_page_token", message)
        }
        "file_history_page_unavailable" => {
            error_json_response(StatusCode::GONE, "file_history_page_unavailable", message)
        }
        "file_history_page_mismatch" => {
            error_json_response(StatusCode::CONFLICT, "file_history_page_mismatch", message)
        }
        "file_history_page_conflict" => {
            error_json_response(StatusCode::CONFLICT, "file_history_page_conflict", message)
        }
        "file_history_pages_capacity_reached" => error_json_response(
            StatusCode::TOO_MANY_REQUESTS,
            "file_history_pages_capacity_reached",
            message,
        ),
        "directory_history_page_unavailable" => error_json_response(
            StatusCode::GONE,
            "directory_history_page_unavailable",
            message,
        ),
        "directory_history_page_mismatch" => error_json_response(
            StatusCode::CONFLICT,
            "directory_history_page_mismatch",
            message,
        ),
        "directory_history_page_conflict" => error_json_response(
            StatusCode::CONFLICT,
            "directory_history_page_conflict",
            message,
        ),
        "directory_history_pages_capacity_reached" => error_json_response(
            StatusCode::TOO_MANY_REQUESTS,
            "directory_history_pages_capacity_reached",
            message,
        ),
        "invalid_cursor" => error_json_response(StatusCode::BAD_REQUEST, "invalid_cursor", message),
        "unsupported_cursor_version" => error_json_response(
            StatusCode::BAD_REQUEST,
            "unsupported_cursor_version",
            message,
        ),
        "cursor_prefix_mismatch" => {
            error_json_response(StatusCode::CONFLICT, "cursor_prefix_mismatch", message)
        }
        "cursor_query_mismatch" => {
            error_json_response(StatusCode::CONFLICT, "cursor_query_mismatch", message)
        }
        "cursor_plan_mismatch" => {
            error_json_response(StatusCode::CONFLICT, "cursor_plan_mismatch", message)
        }
        "file_diff_unavailable" => {
            error_json_response(StatusCode::CONFLICT, "file_diff_unavailable", message)
        }
        "file_diff_repository_identity_mismatch" => error_json_response(
            StatusCode::CONFLICT,
            "file_diff_repository_identity_mismatch",
            message,
        ),
        "file_diff_unsupported_change" => error_json_response(
            StatusCode::CONFLICT,
            "file_diff_unsupported_change",
            message,
        ),
        "file_diff_non_text_blob" => {
            error_json_response(StatusCode::CONFLICT, "file_diff_non_text_blob", message)
        }
        "file_diff_input_too_large" => {
            error_json_response(StatusCode::CONFLICT, "file_diff_input_too_large", message)
        }
        "refs_exact_path_unavailable" => {
            error_json_response(StatusCode::CONFLICT, "refs_exact_path_unavailable", message)
        }
        "relationship_origin_index_missing" => error_json_response(
            StatusCode::CONFLICT,
            "relationship_origin_index_missing",
            message,
        ),
        "mount_search_catalog_unavailable" => error_json_response(
            StatusCode::CONFLICT,
            "mount_search_catalog_unavailable",
            message,
        ),
        "mount_search_catalog_unsupported" => error_json_response(
            StatusCode::CONFLICT,
            "mount_search_catalog_unsupported",
            message,
        ),
        "snapshot_revision_unavailable" => error_json_response(
            StatusCode::CONFLICT,
            "snapshot_revision_unavailable",
            message,
        ),
        "history_repository_unavailable" => error_json_response(
            StatusCode::CONFLICT,
            "history_repository_unavailable",
            message,
        ),
        "history_repository_unsupported" => error_json_response(
            StatusCode::CONFLICT,
            "history_repository_unsupported",
            message,
        ),
        "history_object_missing" => {
            error_json_response(StatusCode::CONFLICT, "history_object_missing", message)
        }
        "history_git_unsupported" => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "history_git_unsupported",
            message,
        ),
        "symbol_location_limit_exceeded" => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "symbol_location_limit_exceeded",
            message,
        ),
        "internal" => error_json_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", message),
        _ => error_json_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", message),
    }
}

fn retained_error_response(error: RetainedServiceError) -> Response {
    match error {
        RetainedServiceError::Query {
            status,
            code,
            message,
        } => query_error_response(status, code, message),
        RetainedServiceError::History(error) => api_error_response(super::history_api_error(error)),
        RetainedServiceError::InvalidHistoryPageSize { page_size, max } => error_json_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!(
                "page_size {page_size} must be between 1 and {max}; server session budgets are fixed"
            ),
        ),
        RetainedServiceError::HistoryCapacityReached {
            max_active_sessions,
        } => error_json_response(
            StatusCode::TOO_MANY_REQUESTS,
            "file_history_pages_capacity_reached",
            format!(
                "active history page sessions reached server capacity {max_active_sessions}; retry after existing sessions finish or expire"
            ),
        ),
        RetainedServiceError::HistorySessionUnavailable { .. }
        | RetainedServiceError::HistorySessionExpired { .. }
        | RetainedServiceError::ForeignHistorySession { .. }
        | RetainedServiceError::HistoryPageTokenUnavailable => error_json_response(
            StatusCode::GONE,
            "file_history_page_unavailable",
            "page_token is unavailable or expired; start a new first-page request to create a fresh session"
                .to_string(),
        ),
        RetainedServiceError::HistorySessionBusy { .. }
        | RetainedServiceError::HistoryPageTokenConflict => error_json_response(
            StatusCode::CONFLICT,
            "file_history_page_conflict",
            "page_token has already been consumed or superseded; use next_page_token from the successful response"
                .to_string(),
        ),
        RetainedServiceError::HistoryIdentityMismatch { .. }
        | RetainedServiceError::HistoryPageTokenMismatch => error_json_response(
            StatusCode::CONFLICT,
            "file_history_page_mismatch",
            "page_token binding does not match its session snapshot/path or the token was altered"
                .to_string(),
        ),
        RetainedServiceError::HistorySessionPoisoned => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "history page session lock is poisoned".to_string(),
        ),
        RetainedServiceError::PinNotResident { generation } => error_json_response(
            StatusCode::CONFLICT,
            "snapshot_mismatch",
            format!("snapshot {generation:?} is not resident on this retained service"),
        ),
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration {
            generation,
            reason,
        }) => error_json_response(
            StatusCode::CONFLICT,
            "snapshot_mismatch",
            format!("snapshot {generation:?} cannot be selected: {reason}"),
        ),
        RetainedServiceError::Registry(PoolRegistryError::NoDefaultGeneration) => {
            error_json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "no default generation is initialized on this retained service".to_string(),
            )
        }
        RetainedServiceError::QueueSaturated {
            waiting,
            max_queued,
        } => error_json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            format!("request queue saturated: waiting={waiting}, max_queued={max_queued}"),
        ),
        RetainedServiceError::QueueTimeout { timeout_ms } => error_json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            format!("request queue exceeded {timeout_ms} ms"),
        ),
        RetainedServiceError::NoIdleConnection { generation } => error_json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            format!("no idle SQLite connection available for generation '{generation}'"),
        ),
        RetainedServiceError::QueueClosed => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "request admission queue is closed".to_string(),
        ),
        RetainedServiceError::WorkerFailed { message } => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("request worker failed: {message}"),
        ),
        RetainedServiceError::ExecutionPanicked => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "request execution panicked".to_string(),
        ),
        RetainedServiceError::Serialization { message } => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("request response serialization failed: {message}"),
        ),
        RetainedServiceError::GenerationSnapshotMismatch { expected, actual } => {
            error_json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!(
                    "service pool generation mismatch: expected '{expected}' but selected pool reports '{actual}'"
                ),
            )
        }
        RetainedServiceError::DirectoryHistory(error) => {
            api_error_response(super::directory_history_api_error(*error))
        }
        RetainedServiceError::InvalidDirectoryHistoryPageSize { page_size, max } => {
            error_json_response(
                StatusCode::BAD_REQUEST,
                "bad_request",
                format!(
                    "page_size {page_size} must be between 1 and {max}; server session budgets are fixed"
                ),
            )
        }
        RetainedServiceError::DirectoryHistoryCapacityReached {
            max_active_sessions,
        } => error_json_response(
            StatusCode::TOO_MANY_REQUESTS,
            "directory_history_pages_capacity_reached",
            format!(
                "active directory history page sessions reached server capacity {max_active_sessions}; retry after existing sessions finish or expire"
            ),
        ),
        RetainedServiceError::DirectoryHistorySessionUnavailable { .. }
        | RetainedServiceError::DirectoryHistorySessionExpired { .. }
        | RetainedServiceError::ForeignDirectoryHistorySession { .. }
        | RetainedServiceError::DirectoryHistoryPageTokenUnavailable => error_json_response(
            StatusCode::GONE,
            "directory_history_page_unavailable",
            "page_token is unavailable or expired; start a new first-page request to create a fresh directory history session"
                .to_string(),
        ),
        RetainedServiceError::DirectoryHistorySessionBusy { .. }
        | RetainedServiceError::DirectoryHistoryPageTokenConflict => error_json_response(
            StatusCode::CONFLICT,
            "directory_history_page_conflict",
            "page_token has already been consumed or superseded; use next_page_token from the successful response"
                .to_string(),
        ),
        RetainedServiceError::DirectoryHistoryIdentityMismatch(_)
        | RetainedServiceError::DirectoryHistoryPageTokenMismatch => error_json_response(
            StatusCode::CONFLICT,
            "directory_history_page_mismatch",
            "page_token binding does not match its directory session snapshot/path/type or the token was altered"
                .to_string(),
        ),
        RetainedServiceError::DirectoryHistorySessionPoisoned => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "directory history page session lock is poisoned".to_string(),
        ),
        other => error_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            other.to_string(),
        ),
    }
}
