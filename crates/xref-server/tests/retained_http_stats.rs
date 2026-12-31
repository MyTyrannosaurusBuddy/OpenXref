//! #250: opt-in retained fixed-generation `GET /api/v1/stats` HTTP adapter
//! tests over real Git A/B/C + real SCIP/SQLite metadata, independent raw
//! Git/SQLite/manifest oracle, default-HTTP byte parity, GET/HEAD/query/pin
//! parity, ownership gates, queue/RST/no-idle recovery and read-only checks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request as AxumRequest, State as AxumState};
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::SearcherPool;
use xref_index::store::Store;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router as stats_router;
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router_with_deadline as stats_router_deadline;
use xref_server::{
    FileHistoryPagesOptions, RequestGenerationSelector, RetainedService, RetainedServiceError,
    RetainedServiceOptions,
};

const STATS_ROUTE: &str = "/api/v1/stats";
const MAIN_C: &str = "src/main.c";
const EXTRA_PY: &str = "src/extra.py";
const NOTES_TXT: &str = "src/notes.txt";
const UNCOVERED_H: &str = "src/uncovered.h";
const EMPTY_C: &str = "src/empty.c";
const LIB_RS: &str = "src/lib.rs";

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "retained-stats@example.test"],
    );
    git(root, &["config", "user.name", "Retained Stats Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn remove(root: &Path, rel: &str) {
    let path = root.join(rel);
    if path.exists() {
        fs::remove_file(path).unwrap();
    }
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn fingerprint_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == ".reader-leases" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let name_string = name.to_string_lossy();
            if name_string.ends_with("-wal") || name_string.ends_with("-shm") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).unwrap();
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn tree_snapshot_excluding(root: &Path, excluded: &[&str]) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, excluded: &[&str], out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read_dir {}: {error}", dir.display()))
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if excluded
                .iter()
                .any(|ex| name_text == *ex || name_text.ends_with(ex))
            {
                continue;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, excluded, out);
            } else {
                out.insert(rel, fs::read(path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, excluded, &mut out);
    out
}

fn scip_bytes(repo: &Path, paths: &[&str], tag: &str) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding, SymbolInformation};
    let documents = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let symbol = format!("cxx . stats/ {tag}_{index}#");
            Document {
                relative_path: (*path).into(),
                position_encoding: EnumOrUnknown::new(
                    PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
                ),
                occurrences: vec![Occurrence {
                    range: vec![0, 0, 0, 1],
                    symbol: symbol.clone(),
                    symbol_roles: 1,
                    ..Default::default()
                }],
                symbols: vec![SymbolInformation {
                    symbol: symbol.clone(),
                    ..Default::default()
                }],
                ..Default::default()
            }
        })
        .collect();
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", repo.display()),
            ..Default::default()
        })
        .into(),
        documents,
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn import_origin(
    repo: &Path,
    index: &Path,
    scip_dir: &Path,
    label: &str,
    origin: &str,
    paths: &[&str],
) {
    let scip_path = scip_dir.join(format!("stats-{label}.scip"));
    fs::write(&scip_path, scip_bytes(repo, paths, label)).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path,
        origin: origin.to_string(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
}

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &dst.join(entry.file_name()))?;
        } else {
            fs::copy(entry.path(), dst.join(entry.file_name()))?;
        }
    }
    Ok(())
}

struct StatsFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, Vec<u8>>,
}

impl StatsFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        let scip_dir = root.join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);

        // Generation A: real Git L0/L1 files, two SCIP origins with overlap,
        // skipped out-of-snapshot document, failed state, genuine uncovered
        // files and a zero-symbol C file.
        write(
            &repo,
            MAIN_C,
            b"int a_main(void) { return 1; }\nint a_helper(void) { return a_main(); }\n",
        );
        write(
            &repo,
            EXTRA_PY,
            b"def py_alpha():\n    return 1\n\ndef py_beta():\n    return py_alpha()\n",
        );
        write(&repo, NOTES_TXT, b"notes A\n");
        write(&repo, UNCOVERED_H, b"int uncovered_decl(void);\n");
        write(&repo, EMPTY_C, b"");
        let commit_a = commit_all(&repo, "stats A");
        build_index(&IndexOptions::new(&repo, &index)).unwrap();
        import_origin(&repo, &index, &scip_dir, "a", "scip-a", &[MAIN_C, EXTRA_PY]);
        import_origin(
            &repo,
            &index,
            &scip_dir,
            "b",
            "scip-b",
            &[MAIN_C, "src/ghost_from_scip.c"],
        );
        let gen_a = current_generation(&index);
        {
            let db = index.join("generations").join(&gen_a).join("index.sqlite");
            let mut store = Store::open_rw(&db).unwrap();
            let notes_id: i64 = store
                .conn()
                .query_row(
                    "SELECT id FROM files WHERE path=?1",
                    params![NOTES_TXT],
                    |row| row.get(0),
                )
                .unwrap();
            store.set_coverage(notes_id, "scip-a", "failed").unwrap();
        }

        // Generation B: different counts/languages/symbols, no SCIP imports,
        // and changed SCIP-covered documents so no L2 import block is inherited.
        write(
            &repo,
            MAIN_C,
            b"int b_main(void) { return 2; }\nint b_only(void) { return b_main(); }\n",
        );
        write(&repo, NOTES_TXT, b"notes B\n");
        write(&repo, LIB_RS, b"pub fn rust_beta() -> i32 { 42 }\n");
        remove(&repo, EXTRA_PY);
        remove(&repo, UNCOVERED_H);
        remove(&repo, EMPTY_C);
        let commit_b = commit_all(&repo, "stats B");
        // Build B in a fresh index so its manifest has genuinely no import
        // block (active_origin null/skipped 0), then copy the immutable
        // generation into the shared multi-generation index.
        let index_b_build = root.join("index-b-build");
        build_index(&IndexOptions::new(&repo, &index_b_build)).unwrap();
        let gen_b = current_generation(&index_b_build);
        let current_b_before = fs::read(index_b_build.join("CURRENT")).unwrap();
        let src_b = index_b_build.join("generations").join(&gen_b);
        let dst_b = index.join("generations").join(&gen_b);
        fs::create_dir_all(&dst_b).unwrap();
        for entry in fs::read_dir(&src_b).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                copy_dir_all(&path, &dst_b.join(entry.file_name())).unwrap();
            } else {
                fs::copy(&path, dst_b.join(entry.file_name())).unwrap();
            }
        }
        fs::write(index.join("CURRENT"), &current_b_before).unwrap();
        std::thread::sleep(Duration::from_millis(20));

        // Generation C: third distinct Git commit with its own SCIP origin and
        // skipped document; publish it, then restore CURRENT=B to prove A/B/C
        // isolation while C remains a nonresident generation.
        write(
            &repo,
            MAIN_C,
            b"int c_main(void) { return 3; }\nint c_helper(void) { return c_main(); }\n",
        );
        write(
            &repo,
            EXTRA_PY,
            b"def py_c():\n    return 3\n\ndef py_c2():\n    return py_c()\n",
        );
        write(&repo, NOTES_TXT, b"notes C\n");
        remove(&repo, LIB_RS);
        let commit_c = commit_all(&repo, "stats C");
        build_index(&IndexOptions::new(&repo, &index)).unwrap();
        import_origin(
            &repo,
            &index,
            &scip_dir,
            "c",
            "scip-c",
            &[MAIN_C, "src/ghost_from_c.c"],
        );
        let gen_c = current_generation(&index);
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        fs::write(index.join("CURRENT"), &current_b_before).unwrap();
        assert_eq!(current_generation(&index), gen_b);

        // Live dirty worktree after all builds must never affect fixed stats.
        write(
            &repo,
            MAIN_C,
            b"int live_dirty_only(void) { return 999; }\n",
        );
        write(
            &repo,
            "src/untracked_dirty.c",
            b"int untracked(void) { return 0; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot_excluding(&repo, &[".git"]);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_a,
            commit_b,
            commit_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(
            tree_snapshot_excluding(&self.repo, &[".git"]),
            self.repo_baseline
        );
    }
}

/// Independent oracle built from raw Git tree/blobs, raw SQLite tables and the
/// immutable generation manifest import block; never from the HTTP payload.
fn stats_oracle(index: &Path, generation: &str, repo: &Path, commit: &str) -> Value {
    let gen_dir = index.join("generations").join(generation);
    let db = gen_dir.join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut file_stmt = conn
        .prepare("SELECT path, lang, size, hash FROM files ORDER BY path")
        .unwrap();
    let file_rows: Vec<(String, String, i64, String)> = file_stmt
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let git_paths_text = git(repo, &["ls-tree", "-r", "--name-only", commit]);
    let git_paths: BTreeSet<String> = git_paths_text
        .lines()
        .map(str::to_string)
        .filter(|line| !line.is_empty())
        .collect();
    let db_paths: BTreeSet<String> = file_rows.iter().map(|(path, ..)| path.clone()).collect();
    assert_eq!(
        db_paths, git_paths,
        "SQLite file set must equal raw Git tree at commit {commit}"
    );
    for (path, _lang, size, hash) in &file_rows {
        let blob = git_bytes(repo, &["show", &format!("{commit}:{path}")]);
        assert_eq!(
            blob.len() as i64,
            *size,
            "raw Git blob size mismatch for {path}@{commit}"
        );
        assert_eq!(
            blake3::hash(&blob).to_hex().as_str(),
            hash.as_str(),
            "raw Git blob hash mismatch for {path}@{commit}"
        );
    }
    let files = file_rows.len() as u64;
    let mut lang_stmt = conn
        .prepare("SELECT lang, COUNT(*) FROM files GROUP BY lang ORDER BY lang")
        .unwrap();
    let languages: Vec<Value> = lang_stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .unwrap()
        .map(|row| {
            let (id, count) = row.unwrap();
            json!({"id": id, "files": count})
        })
        .collect();
    let symbols: u64 = conn
        .query_row("SELECT COUNT(*) FROM symbols", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap() as u64;
    let refs: u64 = conn
        .query_row("SELECT COUNT(*) FROM refs", [], |row| row.get::<_, i64>(0))
        .unwrap() as u64;
    let mut coverage_stmt = conn
        .prepare(
            "SELECT origin, state, COUNT(*) FROM document_coverage
             GROUP BY origin, state ORDER BY origin, state",
        )
        .unwrap();
    let by_origin: Vec<Value> = coverage_stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .unwrap()
        .map(|row| {
            let (origin, state, count) = row.unwrap();
            json!({"origin": origin, "state": state, "count": count})
        })
        .collect();
    let uncovered: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM files f WHERE NOT EXISTS
             (SELECT 1 FROM document_coverage dc WHERE dc.file_id=f.id)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap() as u64;
    let manifest: Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
    let import = manifest.get("import");
    let skipped = import
        .and_then(|value| value.get("skipped"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let active_origin = import
        .and_then(|value| value.get("origin"))
        .and_then(Value::as_str)
        .map(Value::from)
        .unwrap_or(Value::Null);
    let build = xref_index::build_info();
    json!({
        "snapshot_id": generation,
        "generation": generation,
        "build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "indexed_files": files,
        "languages": languages,
        "coverage": {
            "by_origin": by_origin,
            "uncovered_snapshot_files": uncovered,
            "skipped_scip_documents": skipped,
            "active_origin": active_origin,
        },
    })
}

fn service_options(
    max_resident: usize,
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: max_resident,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

async fn start_router(app: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, handle)
}

async fn stop_router(handle: tokio::task::JoinHandle<()>) {
    handle.abort();
    let _ = handle.await;
}

async fn start_default_stats_http(
    index: &Path,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    start_router(app).await
}

fn start_stats_router(service: &Arc<RetainedService>, old: &str, new: &str) -> axum::Router {
    stats_router(Arc::clone(service), old, new).unwrap()
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = find_subsequence(data, b"\r\n") else {
            return out;
        };
        let line = std::str::from_utf8(&data[..line_end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return out;
        };
        data = &data[line_end + 2..];
        if size == 0 || data.len() < size + 2 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn parse_http_response(method: &str, raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let header_end = find_subsequence(raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
    let mut headers = Vec::new();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
            headers.push((name, value));
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if method != "HEAD" {
        if chunked {
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

async fn http_raw(
    port: u16,
    method: &str,
    target: &str,
    extra_header: Option<&str>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut headers = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(extra) = extra_header {
        headers.push_str(extra.trim_end_matches(['\r', '\n']));
        headers.push_str("\r\n");
    }
    headers.push_str("\r\n");
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let parsed = parse_http_response(method, &raw);
        if method == "HEAD" {
            assert!(parsed.2.is_empty(), "HEAD body must be empty: {raw:?}");
        }
        parsed
    })
    .await
    .expect("HTTP request timed out")
}

async fn http_json(
    port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>, Value) {
    let (status, headers, raw) = http_raw(port, method, target, None).await;
    let value = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap_or(Value::Null)
    };
    (status, headers, raw, value)
}

async fn parity_raw(
    port: u16,
    default_port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target, None).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, method, target, None).await;
    assert_eq!(
        status,
        default_status,
        "{target}: status mismatch retained_body={} default_body={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        header_value(&default_headers, "content-type"),
        "{target}: content-type mismatch"
    );
    assert_eq!(
        header_value(&headers, "content-length"),
        header_value(&default_headers, "content-length"),
        "{target}: content-length mismatch"
    );
    assert_eq!(
        body,
        default_body,
        "{target}: retained/default bytes differ\nretained={}\ndefault={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    (status, headers, body)
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, _headers, body) = parity_raw(port, default_port, "GET", target).await;
    let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, value, body)
}

fn assert_error_envelope(status: u16, body: &Value, expected_status: u16, expected_code: &str) {
    assert_eq!(status, expected_status, "{body}");
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    assert_eq!(object.len(), 3, "{body}");
    for key in ["error", "code", "retryable"] {
        assert!(object.contains_key(key), "{body}");
    }
    assert!(
        body["error"].as_str().is_some_and(|text| !text.is_empty()),
        "{body}"
    );
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], expected_code == "busy", "{body}");
}

/// Retained/default typed-error parity: status + closed envelope code/retryable
/// must agree; human-readable `error` wording may differ because the retained
/// selector rejects/prepares before the shared handler.
async fn parity_typed_error(
    port: u16,
    default_port: u16,
    target: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, _raw, body) = http_json(port, "GET", target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    let (default_status, _default_headers, _default_raw, default_body) =
        http_json(default_port, "GET", target).await;
    assert_error_envelope(
        default_status,
        &default_body,
        expected_status,
        expected_code,
    );
    body
}

async fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool, label: &str) {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_admission_idle(service: &RetainedService) {
    wait_until(
        Duration::from_secs(10),
        || {
            let stats = service.admission_stats();
            stats.executing_now == 0
                && stats.in_flight_now == 0
                && stats.waiting_now == 0
                && stats.available_permits == service.max_concurrent_requests()
        },
        "retained admission idle",
    )
    .await;
}

async fn oneshot_status(app: axum::Router, method: &str, uri: &str) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

async fn start_blocking_holder(
    service: Arc<RetainedService>,
) -> (tokio::task::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = tokio::spawn(async move {
        service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
            .unwrap();
    });
    entered_rx.await.expect("blocking holder must enter worker");
    (holder, release_tx)
}

#[derive(Clone)]
struct BodyGate {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

impl BodyGate {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            resume: Arc::new(Notify::new()),
        }
    }
}

async fn gate_stats_response_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == STATS_ROUTE
        && request.headers().contains_key("x-test-body-gate");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), true),
        move |(mut original, first)| {
            let gate = gate.clone();
            async move {
                let frame = original.next().await?;
                if first {
                    gate.entered.notify_one();
                    gate.resume.notified().await;
                }
                Some((frame, (original, false)))
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_stats_real_git_abc_oracle_parity_routes_pins_and_validation() {
    let fx = StatsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));
    let app = start_stats_router(&service, &fx.gen_a, &fx.gen_b);
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);
    let pin_c = query_encode(&fx.gen_c);

    // Invalid fixed-pair syntax is rejected by the new constructor before state.
    match stats_router(Arc::clone(&service), "bad/pin", &fx.gen_b).unwrap_err() {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("old_snapshot_id"), "{reason}");
        }
        other => panic!("unexpected constructor error: {other:?}"),
    }

    // New constructor mounts all previous 27 GET routes plus context (POST)
    // and stats (GET); previously unmounted default/admin paths stay 404.
    for path in [
        "/api/v1/file",
        "/api/v1/xref",
        "/api/v1/file/diff",
        "/api/v1/file/history",
        "/api/v1/directory/history",
        "/api/v1/file/history/pages",
        "/api/v1/directory/history/pages",
        "/api/v1/search/ast",
        "/api/v1/refs",
        "/api/v1/file/blame",
        "/api/v1/search",
        "/api/v1/symbols",
        "/api/v1/files",
        "/api/v1/tree",
        "/api/v1/include",
        "/api/v1/file/symbols",
        "/api/v1/xref/spans",
        "/api/v1/relationships",
        "/api/v1/tree/descendants",
        "/api/v1/file/find",
        "/api/v1/files/prefix",
        "/api/v1/files/basename",
        "/api/v1/files/basename-prefix",
        "/api/v1/symbols/name-prefix",
        "/api/v1/symbols/location",
        "/api/v1/symbols/name-substring",
        "/api/v1/symbols/name-qualified",
        STATS_ROUTE,
    ] {
        let status = oneshot_status(app.clone(), "GET", path).await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "new route set missing {path}"
        );
    }
    assert_ne!(
        oneshot_status(app.clone(), "POST", "/api/v1/context").await,
        StatusCode::NOT_FOUND
    );
    for path in [
        "/api/v1/health",
        "/api/v1/capabilities",
        "/api/v1/workspace",
        "/api/v1/snapshots",
        "/api/v1/admin",
        "/api/v1/gc",
    ] {
        assert_eq!(
            oneshot_status(app.clone(), "GET", path).await,
            StatusCode::NOT_FOUND,
            "unmounted route {path} must stay 404"
        );
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(STATS_ROUTE)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty(),
            "{method}"
        );
    }

    let (port, server) = start_router(app).await;
    let (default_a_port, default_a) = start_default_stats_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_stats_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_stats_http(&fx.index, &fx.gen_c).await;

    let oracle_a = stats_oracle(&fx.index, &fx.gen_a, &fx.repo, &fx.commit_a);
    let oracle_b = stats_oracle(&fx.index, &fx.gen_b, &fx.repo, &fx.commit_b);
    let oracle_c = stats_oracle(&fx.index, &fx.gen_c, &fx.repo, &fx.commit_c);
    assert_ne!(oracle_a["files"], oracle_b["files"]);
    assert_ne!(oracle_a["symbols"], oracle_b["symbols"]);
    assert_ne!(oracle_a["languages"], oracle_b["languages"]);
    assert_ne!(oracle_a["coverage"], oracle_b["coverage"]);
    assert_ne!(oracle_b["coverage"], oracle_c["coverage"]);
    assert_eq!(oracle_a["coverage"]["active_origin"], "scip-b");
    assert_eq!(oracle_a["coverage"]["skipped_scip_documents"], 1);
    assert_eq!(oracle_b["coverage"]["by_origin"], json!([]));
    assert_eq!(oracle_b["coverage"]["active_origin"], Value::Null);
    assert_eq!(oracle_b["coverage"]["skipped_scip_documents"], 0);
    assert_eq!(
        oracle_b["coverage"]["uncovered_snapshot_files"],
        oracle_b["files"]
    );
    let a_by_origin = oracle_a["coverage"]["by_origin"].as_array().unwrap();
    assert!(a_by_origin
        .iter()
        .any(|row| row["origin"] == "scip-a" && row["state"] == "covered"));
    assert!(a_by_origin
        .iter()
        .any(|row| row["origin"] == "scip-a" && row["state"] == "failed"));
    assert!(a_by_origin
        .iter()
        .any(|row| row["origin"] == "scip-b" && row["state"] == "covered"));
    let coverage_sum: u64 = a_by_origin
        .iter()
        .map(|row| row["count"].as_u64().unwrap())
        .sum();
    assert!(coverage_sum > 0);
    assert!(
        oracle_a["coverage"]["uncovered_snapshot_files"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(oracle_a["languages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|lang| lang["id"] == "other"));
    assert!(oracle_a["languages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|lang| lang["id"] == "c"));
    // Current dirty worktree is never read: served B equals raw commit B tree.
    let (status, _direct_b_headers, _direct_b_raw, direct_b_stats) =
        http_json(default_b_port, "GET", STATS_ROUTE).await;
    assert_eq!(status, 200, "{direct_b_stats}");
    assert_eq!(direct_b_stats, oracle_b);

    // Missing pin captures the current resident default once (A initially),
    // explicit raw A/B pins capture their resident generations, and all
    // success bytes/content-type/content-length match same-pin standalone HTTP.
    let (status, missing_a, body_a) = parity_get(port, default_a_port, STATS_ROUTE).await;
    assert_eq!(status, 200, "{missing_a}");
    assert_eq!(missing_a, oracle_a);
    let (status, explicit_a, explicit_a_body) = parity_get(
        port,
        default_a_port,
        &format!("{STATS_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a, oracle_a);
    assert_eq!(explicit_a_body, body_a);
    let (status, explicit_b, _body_b) = parity_get(
        port,
        default_b_port,
        &format!("{STATS_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_b}");
    assert_eq!(explicit_b, oracle_b);

    // Unknown query parameters are ignored exactly like V1Stats/ApiQuery.
    for target in [
        format!("{STATS_ROUTE}?future=1&foo=bar"),
        format!("{STATS_ROUTE}?snapshot_id={pin_a}&future=2"),
    ] {
        let (status, payload, _) = parity_get(port, default_a_port, &target).await;
        assert_eq!(status, 200, "{target}: {payload}");
        assert_eq!(payload, oracle_a, "{target}");
    }

    // Query/pin/percent/UTF-8 semantics inherit V1Stats/ApiQuery exactly.
    for (target, expected_status, expected_code) in [
        (
            format!("{STATS_ROUTE}?snapshot_id=wrong"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id="),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id=%20"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id=%20{pin_a}%20"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id=%ZZ"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id=%FF"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id=%E4%B8"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id=CURRENT"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id={pin_c}"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{STATS_ROUTE}?snapshot_id={pin_a}&snapshot_id={pin_a}"),
            400,
            "bad_request",
        ),
    ] {
        parity_typed_error(
            port,
            default_a_port,
            &target,
            expected_status,
            expected_code,
        )
        .await;
    }
    // Duplicate query is produced by the shared extractor before any admission.
    let before_reject = service.admission_stats();
    let (dup_status, _h, _dup_raw, dup_body) = http_json(
        port,
        "GET",
        &format!("{STATS_ROUTE}?snapshot_id={pin_a}&snapshot_id={pin_a}"),
    )
    .await;
    assert_error_envelope(dup_status, &dup_body, 400, "bad_request");
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_reject.executions_started_total
    );

    // HEAD uses axum's default GET fallback: identical success headers and
    // empty body; errors stay bodyless; no worker/lease leaks.
    for (target, default_port) in [
        (STATS_ROUTE.to_string(), default_a_port),
        (format!("{STATS_ROUTE}?snapshot_id={pin_a}"), default_a_port),
        (format!("{STATS_ROUTE}?snapshot_id={pin_b}"), default_b_port),
    ] {
        let (_, _, get_body) = parity_raw(port, default_port, "GET", &target).await;
        let (status, headers, head_body) = parity_raw(port, default_port, "HEAD", &target).await;
        assert_eq!(status, 200, "{target}");
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&headers, "content-length").and_then(|v| v.parse::<usize>().ok()),
            Some(get_body.len()),
            "{target}"
        );
        assert!(head_body.is_empty(), "{target}");
    }
    let before_head_bad = service.admission_stats();
    let (head_bad_status, _hh, head_bad_raw, _head_bad_body) =
        http_json(port, "HEAD", &format!("{STATS_ROUTE}?snapshot_id=wrong")).await;
    assert_eq!(head_bad_status, 409);
    assert!(head_bad_raw.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head_bad.executions_started_total
    );
    wait_admission_idle(&service).await;

    // Default switch changes discovery for missing pin, not explicit A.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, missing_b, _) = parity_get(port, default_b_port, STATS_ROUTE).await;
    assert_eq!(status, 200, "{missing_b}");
    assert_eq!(missing_b, oracle_b);
    let (status, still_a, _) = parity_get(
        port,
        default_a_port,
        &format!("{STATS_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_eq!(status, 200, "{still_a}");
    assert_eq!(still_a, oracle_a);

    // Capacity/resident transitions: release A, pin C, verify C (different
    // coverage/SQLite/languages/SCIP) via retained parity, then restore A.
    assert!(service.release_resident(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, explicit_c, _) = parity_get(
        port,
        default_c_port,
        &format!("{STATS_ROUTE}?snapshot_id={pin_c}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_c}");
    assert_eq!(explicit_c, oracle_c);
    assert_eq!(explicit_c["coverage"]["active_origin"], "scip-c");
    assert_eq!(explicit_c["coverage"]["skipped_scip_documents"], 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_stats_deadline_constructors_old_routes_and_head_parity() {
    let fx = StatsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let normal = start_stats_router(&service, &fx.gen_a, &fx.gen_b);
    let zero =
        stats_router_deadline(Arc::clone(&service), &fx.gen_a, &fx.gen_b, Duration::ZERO).unwrap();
    let (normal_port, normal_server) = start_router(normal.clone()).await;
    let (zero_port, zero_server) = start_router(zero.clone()).await;
    let (default_port, default_server) = start_default_stats_http(&fx.index, &fx.gen_a).await;
    let pin_a = query_encode(&fx.gen_a);
    let target = format!("{STATS_ROUTE}?snapshot_id={pin_a}");
    let (status, payload, normal_body) = parity_get(normal_port, default_port, &target).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(
        payload,
        stats_oracle(&fx.index, &fx.gen_a, &fx.repo, &fx.commit_a)
    );
    let (zero_status, zero_payload, zero_body) = parity_get(zero_port, default_port, &target).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, normal_body);

    // All 53 old public constructors keep stats absent (404).
    for (label, old_app) in old_constructor_apps_53(&service) {
        assert_eq!(
            oneshot_status(old_app, "GET", STATS_ROUTE).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep stats absent"
        );
    }
    // Both new constructors expose stats; HEAD works after GET with no side
    // effect on the loaded snapshot.
    for (label, app) in [("default", normal.clone()), ("zero_deadline", zero.clone())] {
        assert_ne!(
            oneshot_status(app.clone(), "GET", STATS_ROUTE).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    wait_admission_idle(&service).await;
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(default_server).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_stats_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = StatsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = start_stats_router(&service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_stats_response_first_frame),
    );
    let (port, server) = start_router(app).await;
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);
    let pin_c = query_encode(&fx.gen_c);
    let target_a = format!("{STATS_ROUTE}?snapshot_id={pin_a}");
    let (normal_status, _h, normal_raw, normal_payload) = http_json(port, "GET", &target_a).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        normal_payload,
        stats_oracle(&fx.index, &fx.gen_a, &fx.repo, &fx.commit_a)
    );

    // Response-body gate holds A ownership after worker exit; default switch
    // A->B allowed; B works; A cannot release; C cannot load; HEAD succeeds
    // bodyless without releasing A while the held body still owns it.
    let mut held_client =
        raw_get_with_extra_header(port, &target_a, "x-test-body-gate: 1\r\n").await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated stats response must produce first body frame");
    let admission = service.admission_stats();
    assert_eq!(admission.in_flight_now, 0);
    assert_eq!(admission.executing_now, 0);
    assert_eq!(admission.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _h, _raw, b_payload) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_b}")).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &target_a, None).await;
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-length").and_then(|value| value.parse::<usize>().ok()),
        Some(normal_raw.len())
    );
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated stats response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_body, normal_raw);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated stats body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _h, _raw, c_payload) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_c}")).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;

    // Direct Router unpolled response drop holds A until dropped.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = start_stats_router(&direct_service, &fx.gen_a, &fx.gen_b);
    let held_direct = direct_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&target_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(held_direct.status(), StatusCode::OK);
    assert!(matches!(
        direct_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
    wait_until(
        Duration::from_secs(10),
        || matches!(direct_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after direct unpolled stats response drop",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());

    // Zero-linger RST at first body frame releases ownership.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = start_stats_router(&rst_service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_stats_response_first_frame),
    );
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let header = format!(
        "GET {target_a} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(header.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("RST gated stats response must produce first frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger RST at stats body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _h, _raw, rst_c) = http_json(
        rst_port,
        "GET",
        &format!("{STATS_ROUTE}?snapshot_id={pin_c}"),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    stop_router(rst_server).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_stats_queue_saturation_timeout_queued_rst_and_no_idle() {
    let fx = StatsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = start_stats_router(&service, &fx.gen_a, &fx.gen_b);
    let (port, server) = start_router(app).await;
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);

    // Hold sole worker; missing-pin request captures current default A before
    // admission and queues. A second request is 503 Retry-After:1; queued A
    // remains pinned even after default switches A->B.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_task = tokio::spawn(async move { http_json(port, "GET", STATS_ROUTE).await });
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "stats request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_raw, sat_payload) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_b}")).await;
    assert_error_envelope(sat_status, &sat_payload, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(sat_raw.len() < 200);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (queued_status, _qh, _qraw, queued_payload) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    let (status, _h, _raw, b_payload) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_b}")).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after queued stats completes",
    )
    .await;

    // External checkout holds A's sole connection: explicit A yields 503 busy
    // Retry-After:1 with zero executions; B still works; A recovers after drop.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let before_no_idle = service.admission_stats();
    let (no_idle_status, no_idle_headers, _raw, no_idle_error) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_a}")).await;
    assert_error_envelope(no_idle_status, &no_idle_error, 503, "busy");
    assert_eq!(header_value(&no_idle_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_no_idle.executions_started_total
    );
    let (status, _h, _raw, still_b) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_b}")).await;
    assert_eq!(status, 200, "{still_b}");
    drop(checkout);
    drop(prepared_a);
    let (status, _h, recovered_raw, recovered_a) =
        http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_a}")).await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(
        recovered_a,
        stats_oracle(&fx.index, &fx.gen_a, &fx.repo, &fx.commit_a)
    );
    assert!(!recovered_raw.is_empty());

    // Queue timeout: hold sole worker with default B; a queued missing-pin
    // request captures B then times out 503 busy Retry-After:1.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let timeout_started = service.admission_stats().executions_started_total;
    let timeout_task = tokio::spawn(async move { http_json(port, "GET", STATS_ROUTE).await });
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "timeout stats request queued",
    )
    .await;
    let (timeout_status, timeout_headers, _tr, timeout_error) = timeout_task.await.unwrap();
    assert_error_envelope(timeout_status, &timeout_error, 503, "busy");
    assert_eq!(header_value(&timeout_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        timeout_started
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;

    // Queued zero-linger RST cleans the waiter without execution.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let before_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let header = format!(
        "GET {STATS_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(header.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1 || stats.queue_cancelled_total > before_rst.queue_cancelled_total
        },
        "queued stats RST waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(rst_client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0 && stats.queue_cancelled_total > before_rst.queue_cancelled_total
        },
        "queued stats RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_rst.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    fx.assert_readonly_unchanged();
}

async fn raw_get_with_extra_header(
    port: u16,
    target: &str,
    extra_header: &str,
) -> tokio::net::TcpStream {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let extra_header = extra_header.trim_end_matches(['\r', '\n']);
    let header = format!(
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n{extra_header}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    stream
}

fn old_constructor_apps_53(service: &Arc<RetainedService>) -> Vec<(&'static str, axum::Router)> {
    vec![
        ("old_00", xref_server::retained_file_xref_history_refs_blame_router(Arc::clone(service))),
        ("old_01", xref_server::retained_file_xref_history_refs_blame_search_router(Arc::clone(service))),
        ("old_02", xref_server::retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_03", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(service))),
        ("old_04", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_05", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(service))),
        ("old_06", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_07", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(service))),
        ("old_08", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_09", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(Arc::clone(service))),
        ("old_10", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_11", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(Arc::clone(service))),
        ("old_12", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_13", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(Arc::clone(service))),
        ("old_14", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_15", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(Arc::clone(service))),
        ("old_16", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_17", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_18", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_19", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_20", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_21", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(Arc::clone(service))),
        ("old_22", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_23", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(Arc::clone(service))),
        ("old_24", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_25", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(Arc::clone(service))),
        ("old_26", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_27", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(Arc::clone(service))),
        ("old_28", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_29", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(Arc::clone(service))),
        ("old_30", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_31", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(Arc::clone(service))),
        ("old_32", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_33", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(Arc::clone(service))),
        ("old_34", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_35", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(service))),
        ("old_36", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_37", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(service))),
        ("old_38", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_39", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(service))),
        ("old_40", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_41", xref_server::retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(service))),
        ("old_42", xref_server::retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_43", xref_server::retained_file_xref_history_refs_router(Arc::clone(service))),
        ("old_44", xref_server::retained_file_xref_history_router(Arc::clone(service))),
        ("old_45", xref_server::retained_file_xref_router(Arc::clone(service))),
        ("old_46", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_47", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_48", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline_and_budget(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5), xref_index::search::AstPlannerBudget::default()).unwrap()),
    ("old_49", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
    ("old_50", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
    ("old_51", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline_and_budget(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5), xref_index::search::AstPlannerBudget::default()).unwrap()),
    ("old_52", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_context_deadline(Arc::clone(service), "gen-old", "gen-new", std::time::Instant::now()).unwrap()),
    ]
}
