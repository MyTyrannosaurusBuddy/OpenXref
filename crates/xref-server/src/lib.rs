//! xref-server: JSON API over the index plus static hosting of the web UI.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use xref_index::search::Searcher;
use xref_search::parse_query;

type Shared = Arc<Mutex<Searcher>>;

pub struct ServerOptions {
    pub root: PathBuf,
    pub index_dir: PathBuf,
    pub static_dir: Option<PathBuf>,
    pub port: u16,
    pub bind: String,
}

/// Build the axum app. Exposed for tests.
pub fn router(searcher: Searcher, static_dir: Option<PathBuf>) -> Router {
    let state: Shared = Arc::new(Mutex::new(searcher));
    let api = Router::new()
        .route("/api/search", get(api_search))
        .route("/api/file", get(api_file))
        .route("/api/tree", get(api_tree))
        .route("/api/symbol", get(api_symbol))
        .route("/api/xref", get(api_xref))
        .route("/api/refs", get(api_refs))
        .route("/api/stats", get(api_stats))
        .layer(CorsLayer::permissive())
        .with_state(state);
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
    let searcher = Searcher::open(&opts.root, &opts.index_dir)?;
    let app = router(searcher, opts.static_dir.clone());
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let addr: SocketAddr = format!("{}:{}", opts.bind, opts.port)
            .parse()
            .map_err(|e| anyhow::anyhow!("bad bind address: {e}"))?;
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("xref listening on http://{addr}");
        axum::serve(listener, app).await?;
        Ok::<_, anyhow::Error>(())
    })
}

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
    let query = parse_query(&p.q);
    let limit = p.limit.unwrap_or(200).clamp(1, 2000);
    let offset = p.offset.unwrap_or(0);
    let searcher = st.lock().unwrap();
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
    let searcher = st.lock().unwrap();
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
    let searcher = st.lock().unwrap();
    let entries: Vec<Value> = searcher
        .tree(p.path.as_deref().unwrap_or(""), p.depth.unwrap_or(1))
        .into_iter()
        .map(|e| {
            json!({
                "path": e.path, "dir": e.is_dir, "lang": e.lang
            })
        })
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
    let searcher = st.lock().unwrap();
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
    let searcher = st.lock().unwrap();
    let store = searcher.store();
    let meta = store
        .file_by_path(&p.path)?
        .ok_or_else(|| anyhow::anyhow!("file not found: {}", p.path))?;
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
    let refs: Vec<Value> = x
        .refs
        .into_iter()
        .map(|r| {
            json!({
                "path": r.path, "line": r.line, "col": r.col,
                "end_line": r.end_line, "end_col": r.end_col,
                "kind": r.kind, "confidence": r.confidence
            })
        })
        .collect();
    Ok(Json(json!({
        "status": x.status,
        "targets": targets,
        "references": refs,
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
    let searcher = st.lock().unwrap();
    let refs: Vec<Value> = searcher
        .store()
        .refs_for_symbol(p.symbol_id)?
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
    let searcher = st.lock().unwrap();
    let (files, symbols, refs) = searcher.store().counts()?;
    Ok(Json(json!({
        "generation": searcher.generation(),
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "indexed_files": searcher.file_count(),
    })))
}

struct ApiError(anyhow::Error);

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let msg = format!("{:#}", self.0);
        let status = if msg.contains("not found") || msg.contains("does not exist") {
            StatusCode::NOT_FOUND
        } else if msg.contains("invalid path") || msg.contains("escapes") {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        (status, Json(json!({ "error": msg }))).into_response()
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
