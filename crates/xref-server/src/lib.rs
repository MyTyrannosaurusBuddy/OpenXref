//! xref-server: JSON API over the index plus static hosting of the web UI.
//!
//! `/api/v1` is the contract: 0-based UTF-16 line/character coordinates,
//! snapshot-scoped ids, bounded pagination. The legacy `/api` routes remain
//! only until the CLI/UI migration completes (M3).
//!
//! Requests are served from an immutable snapshot shared by a pool of
//! read-only SQLite connections. Blocking work runs on `spawn_blocking`
//! tasks bounded by a semaphore, so no global lock serializes queries.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

use xref_index::search::{
    byte_to_utf16_position, utf16_to_byte_col, QueryError, Searcher, SearcherPool,
};
use xref_search::parse_query;

/// Server-side caps.
const MAX_SEARCH_LIMIT: usize = 200;
const MAX_OFFSET: usize = 10_000;
const MAX_FILE_LINES: usize = 5_000;
const DEFAULT_FILE_LINES: usize = 2_000;
const MAX_TREE_DEPTH: usize = 3;
/// Upper bound on concurrently executing blocking workers.
const MAX_WORKERS: usize = 64;

pub struct AppState {
    pool: Arc<SearcherPool>,
    sem: Arc<Semaphore>,
}

type Shared = Arc<AppState>;

impl AppState {
    pub fn new(pool: Arc<SearcherPool>, workers: usize) -> Arc<Self> {
        let workers = workers.clamp(1, MAX_WORKERS).min(pool.workers().max(1));
        Arc::new(Self {
            pool,
            sem: Arc::new(Semaphore::new(workers)),
        })
    }
}

/// Run `f` on a bounded blocking worker with a pooled read-only connection.
async fn run<T, F>(st: &AppState, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Searcher) -> Result<T, ApiError> + Send + 'static,
{
    let permit = st
        .sem
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::internal("server shutting down".into()))?;
    let pool = Arc::clone(&st.pool);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let searcher = pool
            .acquire()
            .ok_or_else(|| ApiError::internal("no idle connection".into()))?;
        f(&searcher)
    })
    .await
    .map_err(|e| ApiError::internal(format!("worker failed: {e}")))?
}

/// Clamp a requested worker count to what the pool can actually serve.
pub fn effective_workers(requested: usize, available: usize) -> usize {
    requested.clamp(1, MAX_WORKERS).min(available.max(1))
}

pub struct ServerOptions {
    pub root: PathBuf,
    pub index_dir: PathBuf,
    pub static_dir: Option<PathBuf>,
    pub port: u16,
    pub bind: String,
    pub workers: usize,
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
    let workers = effective_workers(workers, pool.workers());
    let state = AppState::new(pool, workers);
    let v1 = Router::new()
        .route("/api/v1/search", get(v1_search))
        .route("/api/v1/file", get(v1_file))
        .route("/api/v1/tree", get(v1_tree))
        .route("/api/v1/xref", get(v1_xref))
        .route("/api/v1/symbols", get(v1_symbols))
        .route("/api/v1/refs", get(v1_refs))
        .route("/api/v1/stats", get(v1_stats));
    // Legacy routes: removed in a separate cleanup commit once the UI and
    // CLI use /api/v1 exclusively.
    let legacy = Router::new()
        .route("/api/search", get(api_search))
        .route("/api/file", get(api_file))
        .route("/api/tree", get(api_tree))
        .route("/api/symbol", get(api_symbol))
        .route("/api/xref", get(api_xref))
        .route("/api/refs", get(api_refs))
        .route("/api/stats", get(api_stats));
    let mut api = v1.merge(legacy).with_state(state);
    // CORS is off by default; only explicitly allowlisted origins are served.
    if !cors_origins.is_empty() {
        let origins: Vec<axum::http::HeaderValue> =
            cors_origins.iter().filter_map(|o| o.parse().ok()).collect();
        if !origins.is_empty() {
            api = api.layer(
                CorsLayer::new()
                    .allow_origin(AllowOrigin::list(origins))
                    .allow_methods([axum::http::Method::GET]),
            );
        }
    }
    match static_dir {
        Some(dir) => {
            let index = dir.join("index.html");
            api.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)))
        }
        None => api,
    }
}

/// Open the index and serve until the process is stopped.
pub fn serve(opts: &ServerOptions) -> Result<()> {
    // Clamp before the pool opens any connection: a huge worker setting must
    // not create thousands of SQLite connections at startup.
    let workers = opts.workers.clamp(1, MAX_WORKERS);
    let pool = SearcherPool::open(&opts.index_dir, workers)?;
    let workers = effective_workers(workers, pool.workers());
    let app = router_with_workers(
        pool,
        opts.static_dir.clone(),
        workers,
        opts.cors_origins.clone(),
    );
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let addr: SocketAddr = format!("{}:{}", opts.bind, opts.port)
            .parse()
            .map_err(|e| anyhow::anyhow!("bad bind address: {e}"))?;
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("OpenXref listening on http://{addr}");
        axum::serve(listener, app).await?;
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

/// File content from the snapshot, cached per request.
fn file_text<'a>(
    searcher: &Searcher,
    cache: &'a mut HashMap<String, String>,
    path: &str,
) -> Result<&'a str, ApiError> {
    if !cache.contains_key(path) {
        let bytes = searcher.read_file(path)?;
        cache.insert(
            path.to_string(),
            String::from_utf8_lossy(&bytes).into_owned(),
        );
    }
    Ok(cache.get(path).unwrap())
}

// ---------------------------------------------------------------------------
// /api/v1 handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct V1Search {
    q: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn v1_search(
    State(st): State<Shared>,
    Query(p): Query<V1Search>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_search_in(s, p)).await
}

fn v1_search_in(searcher: &Searcher, p: V1Search) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let limit = p.limit.unwrap_or(100).clamp(1, MAX_SEARCH_LIMIT);
    let offset = p.offset.unwrap_or(0).min(MAX_OFFSET);
    let query = parse_query(&p.q);
    let out = searcher.search(&query, limit + offset + 1)?;

    let mut cache: HashMap<String, String> = HashMap::new();
    let mut hits = Vec::new();
    for h in out.hits.iter().skip(offset).take(limit) {
        let text = file_text(searcher, &mut cache, &h.path)?;
        let (sl, sc) = byte_to_utf16_position(text, h.start_byte as usize);
        let (el, ec) = byte_to_utf16_position(text, h.end_byte as usize);
        hits.push(json!({
            "path": h.path, "kind": h.kind, "text": h.text,
            "start_byte": h.start_byte, "end_byte": h.end_byte,
            "start_line": sl, "start_character": sc,
            "end_line": el, "end_character": ec,
        }));
    }
    // `has_more` is about retained hits; `complete` also covers local caps.
    let has_more = out.hits.len() > offset + hits.len();
    let next_offset = if has_more {
        json!(offset + hits.len())
    } else {
        Value::Null
    };
    let complete = !out.truncated && !has_more;
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "hits": hits,
        "next_offset": next_offset,
        "complete": complete,
        "truncated": out.truncated,
        "candidate_files": out.candidate_files,
        "scanned_files": out.scanned_files,
        "full_scan": out.full_scan,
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
    Query(p): Query<V1File>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_file_in(s, p)).await
}

fn v1_file_in(searcher: &Searcher, p: V1File) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let meta = searcher
        .store()
        .file_by_path(&p.path)?
        .ok_or_else(|| ApiError::not_found(format!("file not found: {}", p.path)))?;
    let bytes = searcher.read_file(&p.path)?;
    let content = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = content.split('\n').collect();
    let start = p.start_line.unwrap_or(0);
    let end = p.end_line.unwrap_or(start + DEFAULT_FILE_LINES);
    if start > all.len() || end < start {
        return Err(ApiError::bad_request(format!(
            "invalid line range: start={start}, end={end}, total={}",
            all.len()
        )));
    }
    let want_end = end.min(start + MAX_FILE_LINES).min(all.len());
    let lines: Vec<&str> = all[start..want_end].to_vec();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "path": p.path,
        "lang": meta.lang,
        "encoding": "utf-8-lossy",
        "start_line": start,
        "end_line": want_end,
        "total_lines": all.len(),
        "lines": lines,
    })))
}

#[derive(Deserialize)]
struct V1Tree {
    snapshot_id: Option<String>,
    path: Option<String>,
    depth: Option<usize>,
}

async fn v1_tree(
    State(st): State<Shared>,
    Query(p): Query<V1Tree>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_tree_in(s, p)).await
}

fn v1_tree_in(searcher: &Searcher, p: V1Tree) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let depth = p.depth.unwrap_or(1).clamp(1, MAX_TREE_DEPTH);
    let entries: Vec<Value> = searcher
        .tree(p.path.as_deref().unwrap_or(""), depth)
        .into_iter()
        .map(|e| json!({ "path": e.path, "dir": e.is_dir, "lang": e.lang }))
        .collect();
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "entries": entries,
    })))
}

#[derive(Deserialize)]
struct V1Xref {
    path: String,
    line: u32,
    character: u32,
    snapshot_id: Option<String>,
}

async fn v1_xref(
    State(st): State<Shared>,
    Query(p): Query<V1Xref>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_xref_in(s, p)).await
}

fn v1_xref_in(searcher: &Searcher, p: V1Xref) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let meta = searcher
        .store()
        .file_by_path(&p.path)?
        .ok_or_else(|| ApiError::not_found(format!("file not found: {}", p.path)))?;
    let content = String::from_utf8_lossy(&searcher.read_file(&p.path)?).into_owned();
    let lines: Vec<&str> = content.split('\n').collect();
    if p.line as usize >= lines.len() {
        return Err(ApiError::bad_request(format!(
            "line {} is out of range ({} lines)",
            p.line,
            lines.len()
        )));
    }
    let line_text = lines[p.line as usize].trim_end_matches('\r');
    let byte_col = utf16_to_byte_col(line_text, p.character);

    let x = searcher.store().xref_at(meta.id, p.line + 1, byte_col)?;
    let mut cache: HashMap<String, String> = HashMap::new();
    let mut targets: Vec<Value> = Vec::new();
    for t in &x.targets {
        let text = file_text(searcher, &mut cache, &t.path)?;
        let (sl, sc) = byte_to_utf16_position(text, t.start_byte as usize);
        let (el, ec) = byte_to_utf16_position(text, t.end_byte as usize);
        targets.push(json!({
            "symbol_id": t.symbol_id, "rank": t.rank, "confidence": t.confidence,
            "name": t.name, "kind": t.kind, "path": t.path, "role": t.role,
            "start_byte": t.start_byte, "end_byte": t.end_byte,
            "start_line": sl, "start_character": sc, "end_line": el, "end_character": ec,
        }));
    }
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "status": x.status,
        "targets": targets,
        "refs_for": if x.status == "resolved" { x.targets.first().map(|t| t.symbol_id) } else { None },
        "refs_endpoint": "/api/v1/refs",
        "via_reference": x.via_ref,
        "candidate_count": x.candidate_count,
        "candidates_truncated": x.candidates_truncated,
    })))
}

#[derive(Deserialize)]
struct V1Symbols {
    name: String,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn v1_symbols(
    State(st): State<Shared>,
    Query(p): Query<V1Symbols>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_symbols_in(s, p)).await
}

fn v1_symbols_in(searcher: &Searcher, p: V1Symbols) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let limit = p.limit.unwrap_or(50).clamp(1, 500);
    let offset = p.offset.unwrap_or(0).min(MAX_OFFSET);
    let rows = searcher
        .store()
        .search_symbols(&p.name, limit + offset + 1)?;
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
    let next_offset = if rows.len() > offset + symbols.len() {
        json!(offset + symbols.len())
    } else {
        Value::Null
    };
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        // Each entry is one symbol with its representative location
        // (definition first); pages are ordered by (name, symbol id).
        "symbols": symbols,
        "next_offset": next_offset,
    })))
}

#[derive(Deserialize)]
struct V1Refs {
    symbol_id: i64,
    snapshot_id: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn v1_refs(
    State(st): State<Shared>,
    Query(p): Query<V1Refs>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_refs_in(s, p)).await
}

fn v1_refs_in(searcher: &Searcher, p: V1Refs) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let limit = p.limit.unwrap_or(100).clamp(1, 1000);
    let offset = p.offset.unwrap_or(0).min(MAX_OFFSET);
    // Bounded in SQL: read limit+1 rows to know whether more remain.
    let page = searcher
        .store()
        .refs_for_symbol_page(p.symbol_id, limit + 1, offset)?;
    let mut cache: HashMap<String, String> = HashMap::new();
    let mut references: Vec<Value> = Vec::new();
    for r in page.iter().take(limit) {
        let text = file_text(searcher, &mut cache, &r.path)?;
        let (sl, sc) = byte_to_utf16_position(text, r.start_byte as usize);
        let (el, ec) = byte_to_utf16_position(text, r.end_byte as usize);
        references.push(json!({
            "path": r.path, "kind": r.kind, "status": r.status,
            "confidence": r.confidence,
            "start_byte": r.start_byte, "end_byte": r.end_byte,
            "start_line": sl, "start_character": sc, "end_line": el, "end_character": ec,
        }));
    }
    let complete = page.len() <= limit;
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "references": references,
        "next_offset": if complete { Value::Null } else { json!(offset + references.len()) },
        "complete": complete,
    })))
}

#[derive(Deserialize)]
struct V1Stats {
    snapshot_id: Option<String>,
}

async fn v1_stats(
    State(st): State<Shared>,
    Query(p): Query<V1Stats>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| v1_stats_in(s, p)).await
}

fn v1_stats_in(searcher: &Searcher, p: V1Stats) -> Result<Json<Value>, ApiError> {
    check_snapshot(searcher, p.snapshot_id.as_deref())?;
    let (files, symbols, refs) = searcher.store().counts()?;
    Ok(Json(json!({
        "snapshot_id": searcher.snapshot_id(),
        "generation": searcher.generation(),
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "indexed_files": searcher.file_count(),
    })))
}

// ---------------------------------------------------------------------------
// Legacy handlers (removed after the CLI/UI migration)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SearchParams {
    q: String,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn api_search(
    State(st): State<Shared>,
    Query(p): Query<SearchParams>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| api_search_in(s, p)).await
}

fn api_search_in(searcher: &Searcher, p: SearchParams) -> Result<Json<Value>, ApiError> {
    let query = parse_query(&p.q);
    let limit = p.limit.unwrap_or(200).clamp(1, 2000);
    let offset = p.offset.unwrap_or(0);
    let out = searcher.search(&query, limit + offset)?;
    let hits: Vec<Value> = out
        .hits
        .iter()
        .skip(offset)
        .map(|h| {
            json!({
                "path": h.path, "line": h.line, "col": h.col,
                "text": h.text, "kind": h.kind
            })
        })
        .collect();
    Ok(Json(json!({
        "hits": hits,
        "total_hits": out.hits.len(),
        "files_matched": out.files_matched,
        "candidate_files": out.candidate_files,
        "scanned_files": out.scanned_files,
        "truncated": out.truncated,
        "full_scan": out.full_scan,
        "degraded": out.degraded,
        "generation": searcher.generation(),
    })))
}

#[derive(Deserialize)]
struct FileParams {
    path: String,
}

async fn api_file(
    State(st): State<Shared>,
    Query(p): Query<FileParams>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| api_file_in(s, p)).await
}

fn api_file_in(searcher: &Searcher, p: FileParams) -> Result<Json<Value>, ApiError> {
    let bytes = searcher.read_file(&p.path)?;
    let content = String::from_utf8_lossy(&bytes).into_owned();
    let store = searcher.store();
    let meta = store.file_by_path(&p.path)?;
    let (symbols, refs) = match &meta {
        Some(m) => {
            let syms: Vec<Value> = store
                .symbols_in_file(m.id)?
                .into_iter()
                .map(|s| {
                    json!({
                        "id": s.id, "name": s.name, "kind": s.kind,
                        "line": s.line, "col": s.col,
                        "end_line": s.end_line, "end_col": s.end_col
                    })
                })
                .collect();
            let refs: Vec<Value> = store
                .refs_in_file(m.id)?
                .into_iter()
                .map(|r| {
                    json!({
                        "id": r.id, "name": r.name, "kind": r.kind,
                        "line": r.line, "col": r.col,
                        "end_line": r.end_line, "end_col": r.end_col,
                        "status": r.status, "target": r.target
                    })
                })
                .collect();
            (syms, refs)
        }
        None => (Vec::new(), Vec::new()),
    };
    Ok(Json(json!({
        "path": p.path,
        "lang": meta.as_ref().map(|m| m.lang.clone()),
        "size": bytes.len(),
        "content": content,
        "symbols": symbols,
        "refs": refs,
    })))
}

#[derive(Deserialize)]
struct TreeParams {
    path: Option<String>,
    depth: Option<usize>,
}

async fn api_tree(
    State(st): State<Shared>,
    Query(p): Query<TreeParams>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| api_tree_in(s, p)).await
}

fn api_tree_in(searcher: &Searcher, p: TreeParams) -> Result<Json<Value>, ApiError> {
    let entries: Vec<Value> = searcher
        .tree(
            p.path.as_deref().unwrap_or(""),
            p.depth.unwrap_or(1).min(MAX_TREE_DEPTH),
        )
        .into_iter()
        .map(|e| json!({ "path": e.path, "dir": e.is_dir, "lang": e.lang }))
        .collect();
    Ok(Json(json!({ "entries": entries })))
}

#[derive(Deserialize)]
struct SymbolParams {
    name: String,
    limit: Option<usize>,
}

async fn api_symbol(
    State(st): State<Shared>,
    Query(p): Query<SymbolParams>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| api_symbol_in(s, p)).await
}

fn api_symbol_in(searcher: &Searcher, p: SymbolParams) -> Result<Json<Value>, ApiError> {
    let rows = searcher
        .store()
        .search_symbols(&p.name, p.limit.unwrap_or(50).clamp(1, 500))?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id, "name": s.name, "kind": s.kind, "path": s.path,
                "line": s.line, "col": s.col, "end_line": s.end_line, "end_col": s.end_col
            })
        })
        .collect();
    Ok(Json(json!({ "symbols": out })))
}

#[derive(Deserialize)]
struct XrefParams {
    path: String,
    line: u32,
    col: u32,
}

async fn api_xref(
    State(st): State<Shared>,
    Query(p): Query<XrefParams>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| api_xref_in(s, p)).await
}

fn api_xref_in(searcher: &Searcher, p: XrefParams) -> Result<Json<Value>, ApiError> {
    let store = searcher.store();
    let meta = store
        .file_by_path(&p.path)?
        .ok_or_else(|| ApiError::not_found(format!("file not found: {}", p.path)))?;
    let x = store.xref_at(meta.id, p.line, p.col)?;
    let targets: Vec<Value> = x
        .targets
        .iter()
        .map(|t| {
            json!({
                "symbol_id": t.symbol_id, "rank": t.rank, "confidence": t.confidence,
                "name": t.name, "kind": t.kind, "path": t.path,
                "line": t.line, "col": t.col, "end_line": t.end_line, "end_col": t.end_col,
                "role": t.role
            })
        })
        .collect();
    // Only a resolved xref has a single reference set to show. Ambiguous
    // results leave target selection to the client.
    let (refs, refs_complete) = if x.status == "resolved" {
        match x.targets.first() {
            Some(t) => {
                let page = store.refs_for_symbol_page(t.symbol_id, 101, 0)?;
                let complete = page.len() <= 100;
                let vals: Vec<Value> = page
                    .into_iter()
                    .take(100)
                    .map(|r| {
                        json!({
                            "path": r.path, "line": r.line, "col": r.col,
                            "end_line": r.end_line, "end_col": r.end_col,
                            "kind": r.kind, "confidence": r.confidence
                        })
                    })
                    .collect();
                (vals, complete)
            }
            None => (Vec::new(), true),
        }
    } else {
        (Vec::new(), true)
    };
    Ok(Json(json!({
        "status": x.status,
        "targets": targets,
        "references": refs,
        "refs_complete": refs_complete,
        "via_reference": x.via_ref,
        "candidate_count": x.candidate_count,
        "candidates_truncated": x.candidates_truncated
    })))
}

#[derive(Deserialize)]
struct RefsParams {
    symbol_id: i64,
}

async fn api_refs(
    State(st): State<Shared>,
    Query(p): Query<RefsParams>,
) -> Result<Json<Value>, ApiError> {
    run(&st, move |s| api_refs_in(s, p)).await
}

fn api_refs_in(searcher: &Searcher, p: RefsParams) -> Result<Json<Value>, ApiError> {
    let refs: Vec<Value> = searcher
        .store()
        .refs_for_symbol_page(p.symbol_id, 1000, 0)?
        .into_iter()
        .map(|r| {
            json!({
                "path": r.path, "line": r.line, "col": r.col,
                "end_line": r.end_line, "end_col": r.end_col,
                "kind": r.kind, "confidence": r.confidence
            })
        })
        .collect();
    Ok(Json(json!({ "references": refs })))
}

async fn api_stats(State(st): State<Shared>) -> Result<Json<Value>, ApiError> {
    run(&st, |s| {
        let (files, symbols, refs) = s.store().counts()?;
        Ok(Json(json!({
            "generation": s.generation(),
            "files": files,
            "symbols": symbols,
            "refs": refs,
            "indexed_files": s.file_count(),
        })))
    })
    .await
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn not_found(message: String) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message,
        }
    }
    fn conflict(message: String) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message,
        }
    }
    fn bad_request(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }
    fn internal(message: String) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message,
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        // Typed errors first: never guess the status from message text.
        if let Some(q) = e.downcast_ref::<QueryError>() {
            return ApiError::bad_request(q.0.clone());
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
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// Convenience for the CLI: resolve the index root from a manifest.
pub fn manifest_root(index_dir: &Path) -> Option<PathBuf> {
    let current = std::fs::read_to_string(index_dir.join("CURRENT")).ok()?;
    let gen_dir = index_dir.join("generations").join(current.trim());
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(gen_dir.join("manifest.json")).ok()?).ok()?;
    manifest["root"].as_str().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
