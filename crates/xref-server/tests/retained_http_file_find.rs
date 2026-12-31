//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/file/find` (#218).
//!
//! Explicit 15-route retained constructor over real Git A/B/C content bytes,
//! independent raw Git blob byte/UTF-16 oracle, same-generation default HTTP
//! byte parity, strict query/raw pin semantics, old constructor path sets,
//! explicit HEAD 405, deadline/no-default compatibility, real TCP queue/timeout/
//! queued RST/no-idle and deterministic body-gate ownership release, plus
//! loadable content-error and 8 MiB budget fixtures.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_router,
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline,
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
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const FILE_FIND_ROUTE: &str = "/api/v1/file/find";
const SCAN_BUDGET: usize = 8 * 1024 * 1024;
const ALGORITHM: &str = "content_pack_bytes_kmp_utf16_lines";
const PINNED_PATH: &str = "src/中文 空格+%2B.c";
const NEIGHBOR_PATH: &str = "src/中文 空格++.c";
const CODE_PATH: &str = "src/code.c";
const OVERLAP_PATH: &str = "src/overlap.txt";
const EOL_PATH: &str = "src/eol.txt";
const UNICODE_PATH: &str = "src/unicode.txt";
const LONG_PATH: &str = "src/long.txt";
const EXACT_PATH: &str = "src/exact.txt";
const MANY_PATH: &str = "src/many.txt";
const ONE_PATH: &str = "src/one.txt";
const NOHIT_PATH: &str = "src/nohit.txt";
const EMPTY_PATH: &str = "src/empty.txt";
const NEEDLE_4096_PATH: &str = "src/needle_4096.txt";
const SKIP_BINARY_PATH: &str = "src/skip_binary.bin";
const SKIP_BAD_UTF8_PATH: &str = "src/skip_bad_utf8.txt";
const NFC_PATH: &str = "src/nfc/caf\u{e9}+%_ name.txt";
const NFD_PATH: &str = "src/nfd/cafe\u{301}+%_ name.txt";
const RAW_PINNED_PLUS: &str = "src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B%252B.c";
const RAW_PINNED_SPACE: &str = "src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B%252B.c";
const RAW_NEIGHBOR: &str = "src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B%2B.c";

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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "retained-file-find@example.com"],
    );
    git(root, &["config", "user.name", "Retained File Find Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    // Keep NFC/NFD literal path fixtures byte-faithful on macOS runners too.
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    build_generation_with_limit(root, index, None)
}

fn build_generation_with_limit(root: &Path, index: &Path, max_file_size: Option<u64>) -> String {
    let mut options = IndexOptions::new(root, index);
    if let Some(limit) = max_file_size {
        options.max_file_size = limit;
    }
    let report = build_index(&options).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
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

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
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

fn find_url(
    snapshot_id: Option<&str>,
    path: Option<&str>,
    needle: Option<&str>,
    limit: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(path) = path {
        params.push(format!("path={}", query_encode(path)));
    }
    if let Some(needle) = needle {
        params.push(format!("needle={}", query_encode(needle)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    let mut url = if params.is_empty() {
        FILE_FIND_ROUTE.to_string()
    } else {
        format!("{FILE_FIND_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn raw_git_blob(repo: &Path, commit: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["cat-file", "blob", &format!("{commit}:{path}")])
        .output()
        .expect("git cat-file blob");
    assert!(
        output.status.success(),
        "git cat-file blob {commit}:{path} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn coordinate_at(text: &str, byte: usize) -> (u32, u32) {
    let mut line = 0u32;
    let mut character = 0u32;
    for (index, ch) in text.char_indices() {
        if index >= byte {
            break;
        }
        if ch == '\n' {
            line += 1;
            character = 0;
        } else {
            character += ch.len_utf16() as u32;
        }
    }
    (line, character)
}

/// Independent raw Git blob byte/UTF-16 oracle (does not call production
/// file-literal scanning).
fn oracle_find(snapshot_id: &str, path: &str, content: &[u8], needle: &str, limit: usize) -> Value {
    let sniff_len = content.len().min(8192);
    assert!(
        !content[..sniff_len].contains(&0),
        "oracle called on binary content"
    );
    let scan_limit = content.len().min(SCAN_BUDGET);
    let budget_covers_all = scan_limit == content.len();
    let slice = &content[..scan_limit];
    let text = match std::str::from_utf8(slice) {
        Ok(text) => text,
        Err(error) if !budget_covers_all && error.error_len().is_none() => {
            let valid = error.valid_up_to();
            std::str::from_utf8(&slice[..valid]).unwrap()
        }
        Err(_) => panic!("oracle called on invalid UTF-8 content"),
    };
    let needle_bytes = needle.as_bytes();
    assert!(!needle_bytes.is_empty(), "oracle needs a non-empty needle");
    let mut raw_matches: Vec<(usize, usize)> = Vec::new();
    if text.len() >= needle_bytes.len() {
        let last_start = text.len() - needle_bytes.len();
        for start in 0..=last_start {
            if &text.as_bytes()[start..start + needle_bytes.len()] == needle_bytes {
                raw_matches.push((start, start + needle_bytes.len()));
                if raw_matches.len() == limit + 1 {
                    break;
                }
            }
        }
    }
    let truncated = raw_matches.len() > limit;
    let matches_seen = raw_matches.len();
    let bytes_scanned = if truncated {
        raw_matches[limit].1
    } else {
        text.len()
    };
    let outcome = if truncated {
        "truncated"
    } else if budget_covers_all {
        "complete"
    } else {
        "budget_exhausted"
    };
    let entries: Vec<Value> = raw_matches
        .iter()
        .take(limit)
        .map(|(start, end)| {
            let (line, character) = coordinate_at(text, *start);
            let (end_line, end_character) = coordinate_at(text, *end);
            assert_eq!(line, end_line);
            json!({
                "line": line,
                "character": character,
                "end_line": end_line,
                "end_character": end_character,
                "byte_start": *start,
                "byte_end": *end,
            })
        })
        .collect();
    json!({
        "snapshot_id": snapshot_id,
        "path": path,
        "needle": needle,
        "limit": limit,
        "entries": entries,
        "outcome": outcome,
        "work": {
            "algorithm": ALGORITHM,
            "scan_budget_bytes": SCAN_BUDGET,
            "bytes_read": text.len(),
            "bytes_scanned": bytes_scanned,
            "files_read": 1,
            "files_scanned": 1,
            "matches_seen": matches_seen,
            "entries_returned": entries.len(),
        },
    })
}

type BlobCache = RefCell<HashMap<(String, String), Arc<Vec<u8>>>>;

struct FileFindFixture {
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
    repo_baseline: BTreeMap<String, String>,
    needle_4096: String,
    blobs: BlobCache,
}

impl FileFindFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        let long: String = (0..5200)
            .map(|line| match line {
                0 => "begin long_needle start\n".to_string(),
                5000 => "line5000 long_needle tail\n".to_string(),
                5199 => "last long_needle end\n".to_string(),
                _ => "padding line without the pattern\n".to_string(),
            })
            .collect();
        let needle_4096 = format!("{}b", "a".repeat(4095));
        write_bytes(&repo, PINNED_PATH, b"alpha needle beta\nneedle alpha\n");
        write_bytes(&repo, NEIGHBOR_PATH, b"neighbor needle\n");
        write_bytes(
            &repo,
            CODE_PATH,
            b"#include \"x.h\"\nint retained_find_symbol(int value) { return value; }\n",
        );
        write_bytes(&repo, OVERLAP_PATH, b"aaaa\nababa\n");
        write_bytes(
            &repo,
            EOL_PATH,
            "first target\r\n😀 target\r\nbare\rtarget\nno-tail target".as_bytes(),
        );
        write_bytes(
            &repo,
            UNICODE_PATH,
            "caf\u{e9} literal %+ plus space  end\ncafe\u{301} literal %+ plus space  end\n"
                .as_bytes(),
        );
        write_bytes(&repo, LONG_PATH, long.as_bytes());
        write_bytes(&repo, EXACT_PATH, "m ".repeat(200).as_bytes());
        write_bytes(&repo, MANY_PATH, "m ".repeat(201).as_bytes());
        write_bytes(&repo, ONE_PATH, b"one needle\n");
        write_bytes(&repo, NOHIT_PATH, b"nothing here\n");
        write_bytes(&repo, EMPTY_PATH, b"");
        write_bytes(
            &repo,
            NEEDLE_4096_PATH,
            format!("{needle_4096}\n").as_bytes(),
        );
        write_bytes(&repo, NFC_PATH, b"nfc path needle\n");
        write_bytes(&repo, NFD_PATH, b"nfd path needle\n");
        write_bytes(&repo, SKIP_BINARY_PATH, b"abc\0def\n");
        write_bytes(&repo, SKIP_BAD_UTF8_PATH, b"ok\xffbad\n");
        let commit_a = commit_all(&repo, "file find A");
        let gen_a = build_generation(&repo, &index);
        let manifest_a: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

        std::thread::sleep(Duration::from_millis(15));
        write_bytes(
            &repo,
            PINNED_PATH,
            b"alpha needle beta\nneedle B changed\nthird needle\n",
        );
        write_bytes(&repo, OVERLAP_PATH, b"aaaa\nababa B needle\n");
        write_bytes(&repo, "src/b_only.txt", b"b only needle\n");
        let commit_b = commit_all(&repo, "file find B");
        let gen_b = build_generation(&repo, &index);
        let manifest_b: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());

        std::thread::sleep(Duration::from_millis(15));
        write_bytes(
            &repo,
            PINNED_PATH,
            b"alpha needle beta\nneedle C live\nthird needle\nfourth needle\n",
        );
        write_bytes(&repo, "src/c_only.txt", b"c only needle\n");
        let commit_c = commit_all(&repo, "file find C");
        let gen_c = build_generation(&repo, &index);
        let manifest_c: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_c).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_ne!(commit_a, commit_b);
        assert_ne!(commit_b, commit_c);

        write_bytes(&repo, PINNED_PATH, b"dirty worktree needle\n");
        write_bytes(&repo, "src/untracked.txt", b"untracked needle\n");
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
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
            needle_4096,
            blobs: RefCell::new(HashMap::new()),
        }
    }

    fn commit_for(&self, gen: &str) -> &str {
        if gen == self.gen_a {
            &self.commit_a
        } else if gen == self.gen_b {
            &self.commit_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.commit_c
        }
    }

    fn blob(&self, gen: &str, path: &str) -> Arc<Vec<u8>> {
        let key = (gen.to_string(), path.to_string());
        if let Some(existing) = self.blobs.borrow().get(&key) {
            return Arc::clone(existing);
        }
        let bytes = Arc::new(raw_git_blob(&self.repo, self.commit_for(gen), path));
        self.blobs.borrow_mut().insert(key, Arc::clone(&bytes));
        bytes
    }

    fn oracle(&self, gen: &str, path: &str, needle: &str, limit: usize) -> Value {
        let content = self.blob(gen, path);
        oracle_find(gen, path, &content, needle, limit)
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
        assert!(!self.repo.join(".git").join("index.lock").exists());
    }
}

fn service_options(
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: 2,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

fn new_file_find_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(service)
}

fn new_file_find_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(service, deadline)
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

async fn start_default_http(index: &Path, generation: &str) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_limits(pool, None, 2, Vec::new(), None, None);
    start_router(app).await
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

async fn http_raw(port: u16, method: &str, target: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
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
) -> (u16, Vec<(String, String)>, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!(
                "invalid JSON ({error}) for {target}: {}",
                String::from_utf8_lossy(&body)
            )
        })
    };
    (status, headers, value, body)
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

fn assert_find_shape(payload: &Value) {
    let object = payload
        .as_object()
        .unwrap_or_else(|| panic!("file find payload is not an object: {payload}"));
    let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "snapshot_id",
            "path",
            "needle",
            "limit",
            "entries",
            "outcome",
            "work"
        ]
        .into_iter()
        .collect(),
        "{payload}"
    );
    let limit = payload["limit"].as_u64().unwrap() as usize;
    assert!((1..=200).contains(&limit), "{payload}");
    let outcome = payload["outcome"].as_str().unwrap_or("");
    assert!(
        matches!(outcome, "complete" | "truncated" | "budget_exhausted"),
        "{payload}"
    );
    let needle_len = payload["needle"].as_str().unwrap().len() as u64;
    let entries = payload["entries"].as_array().unwrap();
    assert!(entries.len() <= limit, "{payload}");
    let mut previous_start: Option<u64> = None;
    for entry in entries {
        let entry_keys: BTreeSet<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            entry_keys,
            [
                "line",
                "character",
                "end_line",
                "end_character",
                "byte_start",
                "byte_end"
            ]
            .into_iter()
            .collect(),
            "{entry}"
        );
        assert_eq!(entry["line"], entry["end_line"], "{entry}");
        assert_eq!(
            entry["byte_end"].as_u64().unwrap() - entry["byte_start"].as_u64().unwrap(),
            needle_len,
            "{entry}"
        );
        let start = entry["byte_start"].as_u64().unwrap();
        if let Some(previous) = previous_start {
            assert!(start >= previous, "{entry}");
        }
        previous_start = Some(start);
    }
    let work = payload["work"].as_object().unwrap();
    let work_keys: BTreeSet<&str> = work.keys().map(String::as_str).collect();
    assert_eq!(
        work_keys,
        [
            "algorithm",
            "scan_budget_bytes",
            "bytes_read",
            "bytes_scanned",
            "files_read",
            "files_scanned",
            "matches_seen",
            "entries_returned"
        ]
        .into_iter()
        .collect(),
        "{payload}"
    );
    assert_eq!(payload["work"]["algorithm"], ALGORITHM, "{payload}");
    assert_eq!(
        payload["work"]["scan_budget_bytes"], SCAN_BUDGET,
        "{payload}"
    );
    assert_eq!(payload["work"]["files_read"], 1, "{payload}");
    assert_eq!(payload["work"]["files_scanned"], 1, "{payload}");
    assert_eq!(
        payload["work"]["entries_returned"],
        entries.len(),
        "{payload}"
    );
    let matches_seen = payload["work"]["matches_seen"].as_u64().unwrap() as usize;
    assert_eq!(
        payload["work"]["entries_returned"],
        entries.len(),
        "{payload}"
    );
    assert!(
        payload["work"]["bytes_scanned"].as_u64().unwrap()
            <= payload["work"]["bytes_read"].as_u64().unwrap(),
        "{payload}"
    );
    match outcome {
        "complete" => {
            assert_eq!(matches_seen, entries.len(), "{payload}");
        }
        "truncated" => {
            assert_eq!(entries.len(), limit, "{payload}");
            assert_eq!(matches_seen, entries.len() + 1, "{payload}");
        }
        "budget_exhausted" => {
            assert_eq!(matches_seen, entries.len(), "{payload}");
        }
        _ => unreachable!(),
    }
}

async fn assert_find_error(
    port: u16,
    url: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, body, _raw) = http_json(port, "GET", url).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    body
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, "GET", target).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, "GET", target).await;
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
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value, body)
}

async fn parity_find(
    retained_port: u16,
    default_port: u16,
    fx: &FileFindFixture,
    gen: &str,
    path: &str,
    needle: &str,
    limit: Option<&str>,
) -> (Value, Vec<u8>) {
    let url = find_url(Some(gen), Some(path), Some(needle), limit, "");
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_find_shape(&payload);
    let parsed_limit = limit.map(|raw| raw.parse::<usize>().unwrap()).unwrap_or(20);
    let expected = fx.oracle(gen, path, needle, parsed_limit);
    assert_eq!(payload, expected, "{url}");
    assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
    (payload, body)
}

async fn parity_budget_find(
    retained_port: u16,
    default_port: u16,
    snapshot_id: &str,
    path: &str,
    blob: &[u8],
    needle: &str,
    limit: Option<&str>,
) -> Value {
    let url = find_url(Some(snapshot_id), Some(path), Some(needle), limit, "");
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_find_shape(&payload);
    let parsed_limit = limit.map(|raw| raw.parse::<usize>().unwrap()).unwrap_or(20);
    let expected = oracle_find(snapshot_id, path, blob, needle, parsed_limit);
    assert_eq!(payload, expected, "{url}");
    assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
    payload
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

async fn gate_file_find_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == FILE_FIND_ROUTE
        && request.headers().contains_key("x-test-body-gate");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
    let gate = gate.clone();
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

fn pack_path_for_file(index: &Path, generation: &str, path: &str) -> (PathBuf, u64) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let (pack_id, offset): (String, i64) = conn
        .query_row(
            "SELECT content_pack, content_offset FROM files WHERE path=?1",
            [path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let pack = manifest["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pack| pack["id"].as_str() == Some(pack_id.as_str()))
        .unwrap_or_else(|| panic!("pack {pack_id} missing"));
    let pack_generation = pack["generation"].as_str().unwrap_or(generation);
    let pack_file = pack["file"].as_str().unwrap();
    (
        index
            .join("generations")
            .join(pack_generation)
            .join(pack_file),
        offset as u64,
    )
}

fn overwrite_byte(pack_path: &Path, offset: u64, byte: u8) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pack_path)
        .unwrap();
    let mut current = [0u8; 1];
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.read_exact(&mut current).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&[byte]).unwrap();
    file.sync_all().unwrap();
}

fn sqlite_symbol_id(index: &Path, generation: &str) -> i64 {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT id FROM symbols ORDER BY id LIMIT 1", [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn relationships_url(snapshot_id: Option<&str>, symbol_id: i64) -> String {
    let mut params = vec![
        format!("symbol_id={symbol_id}"),
        "direction=outgoing".to_string(),
    ];
    if let Some(snapshot_id) = snapshot_id {
        params.insert(0, format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    format!("/api/v1/relationships?{}", params.join("&"))
}

fn no_deadline_route_urls(
    generation: &str,
    symbol_id: i64,
    file_find_url: &str,
) -> Vec<(&'static str, String)> {
    let pin = query_encode(generation);
    vec![
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "symbols",
            format!("/api/v1/symbols?name=retained_find_symbol&snapshot_id={pin}"),
        ),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=x.h&quoted=true&snapshot_id={pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "relationships",
            relationships_url(Some(generation), symbol_id),
        ),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={pin}&directory=src"),
        ),
        ("file_find", file_find_url.to_string()),
    ]
}

async fn expect_file_find_queued_rst(
    service: &Arc<RetainedService>,
    port: u16,
    a_url: &str,
    b_url: &str,
) {
    let (holder, release_holder) = start_blocking_holder(Arc::clone(service)).await;
    let stats_holder = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {a_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    client.write_all(rst_request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1
                || stats.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued file-find RST request waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0
                && stats.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued file-find RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(service).await;
    let (status, _headers, b_payload, _) = http_json(port, "GET", b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(
        b_payload["snapshot_id"],
        service.registry_status().default_generation.unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_find_fixed_git_abc_oracle_routes_parity_and_pins() {
    let fx = FileFindFixture::new();
    assert_ne!(fx.gen_a, fx.gen_b);
    assert_ne!(fx.gen_b, fx.gen_c);
    assert_ne!(fx.gen_a, fx.gen_c);
    let symbol_a = sqlite_symbol_id(&fx.index, &fx.gen_a);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let c_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(c_service.pin_generation(&fx.gen_c).unwrap());

    let probe_url = find_url(Some(&fx.gen_a), Some(PINNED_PATH), Some("needle"), None, "");
    // All twenty-two previous constructors keep their exact path sets
    // (file/find still 404).
    for (label, app) in [
        ("file_xref", retained_file_xref_router(Arc::clone(&service))),
        (
            "file_xref_history",
            retained_file_xref_history_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs",
            retained_file_xref_history_refs_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs_blame",
            retained_file_xref_history_refs_blame_router(Arc::clone(&service)),
        ),
        (
            "search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(
                &service,
            )),
        ),
        (
            "files_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
                &service,
            )),
        ),
        (
            "tree_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "include_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
                Arc::clone(&service),
            ),
        ),
        (
            "include_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "file_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
                Arc::clone(&service),
            ),
        ),
        (
            "file_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "xref_spans_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(
                Arc::clone(&service),
            ),
        ),
        (
            "xref_spans_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "relationships_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(
                Arc::clone(&service),
            ),
        ),
        (
            "relationships_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_descendants_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(
                Arc::clone(&service),
            ),
        ),
        (
            "tree_descendants_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // The new constructor mounts all fifteen routes; non-mounted endpoints stay 404.
    let gen_a_pin = query_encode(&fx.gen_a);
    let mounted = vec![
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={gen_a_pin}",
                query_encode(PINNED_PATH)
            ),
        ),
        (
            "xref",
            format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "file_history_pages",
            "/api/v1/file/history/pages".to_string(),
        ),
        ("refs", "/api/v1/refs".to_string()),
        ("file_blame", "/api/v1/file/blame".to_string()),
        (
            "search",
            format!("/api/v1/search?q=retained_find_symbol&snapshot_id={gen_a_pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=retained_find_symbol&snapshot_id={gen_a_pin}"),
        ),
        (
            "files",
            format!("/api/v1/files?path=src&snapshot_id={gen_a_pin}"),
        ),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={gen_a_pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=x.h&quoted=true&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "relationships",
            relationships_url(Some(&fx.gen_a), symbol_a),
        ),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={gen_a_pin}&directory=src"),
        ),
        ("file_find", probe_url.clone()),
    ];
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_file_find_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    assert_eq!(
        oneshot_status(
            new_file_find_router(Arc::clone(&service)),
            "GET",
            "/api/v1/context"
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        oneshot_status(
            new_file_find_router(Arc::clone(&service)),
            "GET",
            "/api/v1/health"
        )
        .await,
        StatusCode::NOT_FOUND
    );

    let (port, server) = start_router(new_file_find_router(Arc::clone(&service))).await;
    let (c_port, c_server) = start_router(new_file_find_router(Arc::clone(&c_service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| {
        if gen == fx.gen_c {
            c_port
        } else {
            port
        }
    };
    let default_for = |gen: &str| {
        if gen == fx.gen_a {
            default_a_port
        } else if gen == fx.gen_b {
            default_b_port
        } else {
            default_c_port
        }
    };

    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let retained_port = port_for(&gen);
        let default_port = default_for(&gen);
        let pin = query_encode(&gen);
        let qpath = query_encode(PINNED_PATH);

        let (pinned, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            PINNED_PATH,
            "needle",
            None,
        )
        .await;
        assert_eq!(pinned["snapshot_id"], gen);
        assert_eq!(pinned["limit"], 20);
        assert_eq!(pinned["outcome"], "complete");
        let expected_count = if gen == fx.gen_a {
            2
        } else if gen == fx.gen_b {
            3
        } else {
            4
        };
        assert_eq!(
            pinned["entries"].as_array().unwrap().len(),
            expected_count,
            "{gen}: {pinned}"
        );
        if gen == fx.gen_a {
            assert_eq!(
                pinned["entries"][0],
                json!({
                    "line": 0, "character": 6, "end_line": 0, "end_character": 12,
                    "byte_start": 6, "byte_end": 12
                })
            );
            assert_eq!(
                pinned["entries"][1],
                json!({
                    "line": 1, "character": 0, "end_line": 1, "end_character": 6,
                    "byte_start": 18, "byte_end": 24
                })
            );
        }

        // K=1 truncation and leading-zero limit normalization.
        let (limit_one, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            PINNED_PATH,
            "needle",
            Some("1"),
        )
        .await;
        assert_eq!(limit_one["limit"], 1);
        assert_eq!(limit_one["outcome"], "truncated");
        assert_eq!(limit_one["entries"].as_array().unwrap().len(), 1);
        assert_eq!(limit_one["work"]["matches_seen"], 2);
        let (limit_zero_one, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            PINNED_PATH,
            "needle",
            Some("0001"),
        )
        .await;
        assert_eq!(limit_zero_one, limit_one);

        // Overlapping matches in ascending byte order with UTF-16 coordinates.
        let (overlap, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            OVERLAP_PATH,
            "aa",
            None,
        )
        .await;
        assert_eq!(overlap["outcome"], "complete");
        assert_eq!(overlap["entries"].as_array().unwrap().len(), 3);
        assert_eq!(
            overlap["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["byte_start"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(
            overlap["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["character"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        // CRLF, bare CR, SMP UTF-16 column units, and no trailing LF.
        let (eol, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            EOL_PATH,
            "target",
            None,
        )
        .await;
        assert_eq!(eol["outcome"], "complete");
        assert_eq!(
            eol["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| (
                    entry["line"].as_u64().unwrap(),
                    entry["character"].as_u64().unwrap(),
                    entry["end_character"].as_u64().unwrap(),
                    entry["byte_start"].as_u64().unwrap()
                ))
                .collect::<Vec<_>>(),
            vec![(0, 6, 12, 6), (1, 3, 9, 19), (2, 5, 11, 32), (3, 8, 14, 47)]
        );

        // Literal NFC/NFD bytes, literal %, +, spaces and double spaces.
        let (unicode_literal, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            UNICODE_PATH,
            "literal %+ plus space  end",
            None,
        )
        .await;
        assert_eq!(unicode_literal["entries"].as_array().unwrap().len(), 2);
        let (nfc_needle, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            UNICODE_PATH,
            "caf\u{e9}",
            None,
        )
        .await;
        assert_eq!(
            nfc_needle["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["line"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![0]
        );
        let (nfd_needle, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            UNICODE_PATH,
            "cafe\u{301}",
            None,
        )
        .await;
        assert_eq!(
            nfd_needle["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["line"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![1]
        );

        let (long_page, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            LONG_PATH,
            "long_needle",
            None,
        )
        .await;
        assert_eq!(long_page["outcome"], "complete");
        assert_eq!(
            long_page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["line"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 5000, 5199]
        );
        let (long_two, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            LONG_PATH,
            "long_needle",
            Some("2"),
        )
        .await;
        assert_eq!(long_two["outcome"], "truncated");
        assert_eq!(long_two["entries"].as_array().unwrap().len(), 2);
        assert_eq!(long_two["work"]["matches_seen"], 3);

        // Exact K / K+1 boundaries for K=1, 20 and 200.
        let (one, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            ONE_PATH,
            "needle",
            Some("1"),
        )
        .await;
        assert_eq!(one["outcome"], "complete");
        assert_eq!(one["entries"].as_array().unwrap().len(), 1);
        assert_eq!(one["work"]["matches_seen"], 1);
        let (exact_200, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            EXACT_PATH,
            "m",
            Some("200"),
        )
        .await;
        assert_eq!(exact_200["outcome"], "complete");
        assert_eq!(exact_200["entries"].as_array().unwrap().len(), 200);
        assert_eq!(exact_200["work"]["matches_seen"], 200);
        let (exact_200_lead, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            EXACT_PATH,
            "m",
            Some("000200"),
        )
        .await;
        assert_eq!(exact_200_lead, exact_200);
        let (exact_20, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            EXACT_PATH,
            "m",
            None,
        )
        .await;
        assert_eq!(exact_20["outcome"], "truncated");
        assert_eq!(exact_20["entries"].as_array().unwrap().len(), 20);
        assert_eq!(exact_20["work"]["matches_seen"], 21);
        let (exact_1, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            EXACT_PATH,
            "m",
            Some("1"),
        )
        .await;
        assert_eq!(exact_1["outcome"], "truncated");
        assert_eq!(exact_1["entries"].as_array().unwrap().len(), 1);
        assert_eq!(exact_1["work"]["matches_seen"], 2);
        let (many_200, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            MANY_PATH,
            "m",
            Some("200"),
        )
        .await;
        assert_eq!(many_200["outcome"], "truncated");
        assert_eq!(many_200["entries"].as_array().unwrap().len(), 200);
        assert_eq!(many_200["work"]["matches_seen"], 201);
        let (many_20, _) =
            parity_find(retained_port, default_port, &fx, &gen, MANY_PATH, "m", None).await;
        assert_eq!(many_20["outcome"], "truncated");
        assert_eq!(many_20["entries"].as_array().unwrap().len(), 20);
        assert_eq!(many_20["work"]["matches_seen"], 21);
        let (many_1, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            MANY_PATH,
            "m",
            Some("1"),
        )
        .await;
        assert_eq!(many_1["outcome"], "truncated");
        assert_eq!(many_1["entries"].as_array().unwrap().len(), 1);
        assert_eq!(many_1["work"]["matches_seen"], 2);

        // Proven no-hit and empty files are Complete, not budget-exhausted.
        let (no_hit, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            NOHIT_PATH,
            "needle",
            None,
        )
        .await;
        assert_eq!(no_hit["outcome"], "complete");
        assert!(no_hit["entries"].as_array().unwrap().is_empty());
        let (empty, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            EMPTY_PATH,
            "x",
            None,
        )
        .await;
        assert_eq!(empty["outcome"], "complete");
        assert_eq!(empty["work"]["bytes_read"], 0);
        assert_eq!(empty["work"]["bytes_scanned"], 0);

        // Case-sensitive and no-trim path/needle semantics.
        let (case_miss, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            PINNED_PATH,
            "NEEDLE",
            None,
        )
        .await;
        assert_eq!(case_miss["outcome"], "complete");
        assert!(case_miss["entries"].as_array().unwrap().is_empty());
        for raw_needle in [" needle", "needle "] {
            let (untrimmed, _) = parity_find(
                retained_port,
                default_port,
                &fx,
                &gen,
                PINNED_PATH,
                raw_needle,
                None,
            )
            .await;
            assert_eq!(untrimmed["needle"], raw_needle);
            assert_eq!(
                untrimmed["entries"].as_array().unwrap().len(),
                if raw_needle == " needle" {
                    if gen == fx.gen_a {
                        1
                    } else if gen == fx.gen_b {
                        2
                    } else {
                        3
                    }
                } else {
                    2
                },
                "{gen} {raw_needle:?}: {untrimmed}"
            );
        }

        // 4096/4097 byte needle/path bounds, ASCII and multi-byte UTF-8.
        let (needle_boundary, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            NEEDLE_4096_PATH,
            &fx.needle_4096,
            None,
        )
        .await;
        assert_eq!(needle_boundary["outcome"], "complete");
        assert_eq!(needle_boundary["entries"].as_array().unwrap().len(), 1);
        assert_eq!(needle_boundary["entries"][0]["byte_end"], 4096);
        let unicode_needle_4096 = format!("{}a", "中".repeat(1365));
        assert_eq!(unicode_needle_4096.len(), 4096);
        let (unicode_needle_hit, _) = parity_find(
            retained_port,
            default_port,
            &fx,
            &gen,
            NOHIT_PATH,
            &unicode_needle_4096,
            None,
        )
        .await;
        assert_eq!(unicode_needle_hit["needle"], unicode_needle_4096);
        assert_eq!(unicode_needle_hit["outcome"], "complete");
        let unicode_needle_4097 = format!("{}ab", "中".repeat(1365));
        assert_eq!(unicode_needle_4097.len(), 4097);
        let ascii_needle_4097 = format!("{}c", "a".repeat(4096));
        assert_eq!(ascii_needle_4097.len(), 4097);
        let unicode_path_4096 = format!("{}a", "中".repeat(1365));
        let unicode_path_4097 = format!("{}ab", "中".repeat(1365));

        // Same-generation error payload parity (whitelist, strict query, pin
        // priority, invalid limit/path/needle, not-found and bounds).
        let mut error_cases: Vec<(String, u16, &'static str)> = Vec::new();
        error_cases.push((
            find_url(None, Some(PINNED_PATH), Some("needle"), None, ""),
            400,
            "bad_request",
        ));
        error_cases.push((
            find_url(Some(""), Some(PINNED_PATH), Some("needle"), None, ""),
            400,
            "bad_request",
        ));
        error_cases.push((
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&needle=needle"),
            400,
            "bad_request",
        ));
        error_cases.push((
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}"),
            400,
            "bad_request",
        ));
        error_cases.push((
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path=&needle=needle"),
            400,
            "bad_request",
        ));
        error_cases.push((
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle="),
            400,
            "bad_request",
        ));
        for raw_limit in [
            "",
            "0",
            "201",
            "-1",
            "+1",
            "%2B1",
            "1.0",
            "abc",
            "%EF%BC%91",
            "18446744073709551616",
            "1%20",
            "%20",
        ] {
            error_cases.push((
                format!(
                    "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&limit={raw_limit}"
                ),
                400,
                "bad_request",
            ));
        }
        for raw_path in [
            "..%2Fx",
            "%2E%2E",
            "a%2F..%2Fb",
            "%2Fa",
            "a%5Cb",
            "a%3Ab",
            "a%2F%2Fb",
            "a%2F.%2Fb",
            "a%00b",
            "a%0Ab",
            "a%0Db",
            "%07",
        ] {
            error_cases.push((
                format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={raw_path}&needle=needle"),
                400,
                "bad_request",
            ));
        }
        error_cases.push((
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={}&needle=needle",
                "x".repeat(4097)
            ),
            400,
            "bad_request",
        ));
        error_cases.push((
            find_url(Some(&gen), Some(&unicode_path_4097), Some("x"), None, ""),
            400,
            "bad_request",
        ));
        error_cases.push((
            find_url(Some(&gen), Some(&unicode_needle_4097), Some("x"), None, ""),
            400,
            "bad_request",
        ));
        error_cases.push((
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&limit=201"),
            400,
            "bad_request",
        ));
        for raw_needle in ["a%00b", "a%0Ab", "a%0Db"] {
            error_cases.push((
                format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle={raw_needle}"),
                400,
                "bad_request",
            ));
        }
        error_cases.push((
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle={ascii_needle_4097}"),
            400,
            "bad_request",
        ));
        for unknown in [
            "unknown=1",
            "regex=1",
            "cursor=x",
            "total=1",
            "snippet=1",
            "offset=0",
            "budget=999999999",
        ] {
            error_cases.push((
                format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&{unknown}"),
                400,
                "bad_request",
            ));
        }
        for malformed in [
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&%70ath={qpath}&needle=needle"
            ),
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&%70ath={qpath}&path={qpath}&needle=needle"
            ),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&path={qpath}&needle=needle"),
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&snapshot_id={pin}&path={qpath}&needle=needle"
            ),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&needle=needle"),
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&limit=1&limit=2"
            ),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&%256cimit=2"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&%2570ath=x"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path=%ZZ&needle=needle"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&%ZZ=1&path={qpath}"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path=%FF&needle=needle"),
            format!("{FILE_FIND_ROUTE}?snapshot_id=%FF&path={qpath}&needle=needle"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=%FF"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path=%E4&needle=needle"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&limit=%ZZ"),
            format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={qpath}&needle=needle&limit=%FF"),
        ] {
            error_cases.push((malformed, 400, "bad_request"));
        }
        for missing in [
            "src/missing.txt",
            SKIP_BINARY_PATH,
            SKIP_BAD_UTF8_PATH,
            &format!(" {}", PINNED_PATH),
            &format!("{} ", PINNED_PATH),
        ] {
            error_cases.push((
                find_url(Some(&gen), Some(missing), Some("needle"), None, ""),
                404,
                "not_found",
            ));
        }
        let ascii_path_4096 = "x".repeat(4096);
        error_cases.push((
            find_url(Some(&gen), Some(&ascii_path_4096), Some("x"), None, ""),
            404,
            "not_found",
        ));
        error_cases.push((
            find_url(Some(&gen), Some(&unicode_path_4096), Some("x"), None, ""),
            404,
            "not_found",
        ));
        for (url, expected_status, expected_code) in error_cases {
            let (status, payload, _body) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, expected_status, "{url}: {payload}");
            assert_error_envelope(status, &payload, expected_status, expected_code);
        }

        // Raw adjacent Chinese/space/+/%2B paths: single decode, no double decode.
        for (raw_path, decoded_path) in [
            (RAW_PINNED_PLUS, PINNED_PATH),
            (RAW_PINNED_SPACE, PINNED_PATH),
            (RAW_NEIGHBOR, NEIGHBOR_PATH),
        ] {
            let url = format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={raw_path}&needle={}",
                query_encode("needle")
            );
            let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_find_shape(&payload);
            assert_eq!(payload["path"], decoded_path);
            assert_eq!(payload["needle"], "needle");
            let expected = fx.oracle(&gen, decoded_path, "needle", 20);
            assert_eq!(payload, expected, "{url}");
            assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
        }
        let double_encoded_full = query_encode(&query_encode(PINNED_PATH));
        for bad_raw in [
            "src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B+.c",
            "src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC+%2B.c",
            "src%252F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B%252B.c",
            double_encoded_full.as_str(),
        ] {
            let url = format!("{FILE_FIND_ROUTE}?snapshot_id={pin}&path={bad_raw}&needle=needle");
            let (status, payload, _body) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 404, "{url}: {payload}");
            assert_error_envelope(status, &payload, 404, "not_found");
        }

        // Literal needle single decode and double-encoding negative control.
        let raw_unicode_path = query_encode(UNICODE_PATH);
        for (raw_needle, decoded_needle, expect_matches) in [
            (
                "literal+%25%2B+plus+space++end",
                "literal %+ plus space  end",
                true,
            ),
            ("%25%2B", "%+", true),
            ("%2525%252B", "%25%2B", false),
            ("%2B", "+", true),
            ("+", " ", true),
        ] {
            let url = format!(
                "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={raw_unicode_path}&needle={raw_needle}"
            );
            let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_find_shape(&payload);
            assert_eq!(payload["needle"], decoded_needle, "{url}");
            let expected = fx.oracle(&gen, UNICODE_PATH, decoded_needle, 20);
            assert_eq!(payload, expected, "{url}");
            assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
            if expect_matches {
                assert!(!payload["entries"].as_array().unwrap().is_empty(), "{url}");
            } else {
                assert!(payload["entries"].as_array().unwrap().is_empty(), "{url}");
            }
        }
        let encoded_key_url = format!(
            "{FILE_FIND_ROUTE}?snapshot_id={pin}&%70ath={qpath}&needle={}",
            query_encode("needle")
        );
        let (status, encoded_key_payload, encoded_key_body) =
            parity_get(retained_port, default_port, &encoded_key_url).await;
        assert_eq!(status, 200, "{encoded_key_url}: {encoded_key_payload}");
        assert_find_shape(&encoded_key_payload);
        assert_eq!(encoded_key_payload["path"], PINNED_PATH);
        let expected = fx.oracle(&gen, PINNED_PATH, "needle", 20);
        assert_eq!(encoded_key_payload, expected);
        assert_eq!(encoded_key_body, serde_json::to_vec(&expected).unwrap());

        // NFC/NFD literal paths are distinct; flipped aliases and double-encoded paths 404.
        for path in [NFC_PATH, NFD_PATH] {
            let (payload, _) = parity_find(
                retained_port,
                default_port,
                &fx,
                &gen,
                path,
                "path needle",
                None,
            )
            .await;
            assert_eq!(payload["path"], path);
        }
        let flip = |path: &str| {
            if path.contains("caf\u{e9}") {
                path.replace("caf\u{e9}", "cafe\u{301}")
            } else {
                path.replace("cafe\u{301}", "caf\u{e9}")
            }
        };
        for alias in [flip(NFC_PATH), flip(NFD_PATH)] {
            let url = find_url(Some(&gen), Some(&alias), Some("path needle"), None, "");
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 404, "{alias}: {payload}");
            assert_error_envelope(status, &payload, 404, "not_found");
        }
        let double_nfc = query_encode(&query_encode(NFC_PATH));
        let url = format!(
            "{FILE_FIND_ROUTE}?snapshot_id={pin}&path={double_nfc}&needle={}",
            query_encode("path needle")
        );
        let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
        assert_eq!(status, 404, "{payload}");
        assert_error_envelope(status, &payload, 404, "not_found");
    }

    // Raw non-empty pins: no trim, missing/empty 400 before admission/default
    // capture, wrong/nonresident 409 before business validation, extraction 400
    // still first, and zero load/admission/execution for rejected pins.
    let load_before = service.registry_status().load_attempts_total;
    let admission_before = service.admission_stats();
    let raw_pin_cases: Vec<(String, u16, &'static str)> = vec![
        (
            format!(
                "{FILE_FIND_ROUTE}?path={}&needle=needle",
                query_encode(PINNED_PATH)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id=&path={}&needle=needle",
                query_encode(PINNED_PATH)
            ),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_FIND_ROUTE}?snapshot_id=&path=..&needle=&limit=0"),
            400,
            "bad_request",
        ),
        (
            find_url(
                Some("wrong"),
                Some(PINNED_PATH),
                Some("needle"),
                None,
                "&unknown=1",
            ),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_FIND_ROUTE}?snapshot_id=wrong&path=%ZZ&needle=needle"),
            400,
            "bad_request",
        ),
        (
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id=wrong&path={}&needle=needle&path=x",
                query_encode(PINNED_PATH)
            ),
            400,
            "bad_request",
        ),
        (
            find_url(
                Some("wrong"),
                Some(PINNED_PATH),
                Some("needle"),
                Some("0"),
                "",
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_FIND_ROUTE}?snapshot_id=wrong&path=..&needle=&limit=201"),
            409,
            "snapshot_mismatch",
        ),
        (
            find_url(
                Some("CURRENT"),
                Some(PINNED_PATH),
                Some("needle"),
                Some("0"),
                "",
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            find_url(
                Some("../gen"),
                Some(PINNED_PATH),
                Some("needle"),
                Some("0"),
                "",
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            find_url(Some("   "), Some(".."), Some(""), Some("0"), ""),
            409,
            "snapshot_mismatch",
        ),
        (
            find_url(
                Some(&format!("  {}  ", fx.gen_a)),
                Some(".."),
                Some(""),
                Some("0"),
                "",
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id=%20{}%20&path=..&needle=&limit=0",
                query_encode(&fx.gen_a)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{FILE_FIND_ROUTE}?snapshot_id=%2520{}%2520&path=..&needle=&limit=0",
                fx.gen_a
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            find_url(Some(&fx.gen_c), Some(".."), Some(""), Some("0"), ""),
            409,
            "snapshot_mismatch",
        ),
    ];
    for (url, expected_status, expected_code) in raw_pin_cases {
        let body = assert_find_error(port, &url, expected_status, expected_code).await;
        assert!(
            body.get("entries").is_none()
                && body.get("outcome").is_none()
                && body.get("work").is_none(),
            "{url}: {body}"
        );
    }
    let admission_after = service.admission_stats();
    assert_eq!(
        admission_after.executions_started_total,
        admission_before.executions_started_total
    );
    assert_eq!(
        admission_after.queue_entries_total,
        admission_before.queue_entries_total
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(service.registry_status().load_attempts_total, load_before);

    // Switch default A -> B while keeping both resident. Raw padded A pin must
    // NOT trim (409); exact A/B pins remain fixed and byte-equal to same-gen
    // default HTTP; missing/empty pin still 400 without capturing default B.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let padded_a = format!("  {}  ", fx.gen_a);
    assert_find_error(
        port,
        &find_url(Some(&padded_a), Some(PINNED_PATH), Some("needle"), None, ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    let padded_raw_url = format!(
        "{FILE_FIND_ROUTE}?snapshot_id=%20{}%20&path={}&needle=needle",
        query_encode(&fx.gen_a),
        query_encode(PINNED_PATH)
    );
    assert_find_error(port, &padded_raw_url, 409, "snapshot_mismatch").await;
    let before_default_pin = service.admission_stats();
    let before_default_load = service.registry_status().load_attempts_total;
    assert_find_error(
        port,
        &find_url(None, Some(PINNED_PATH), Some("needle"), None, ""),
        400,
        "bad_request",
    )
    .await;
    assert_find_error(
        port,
        &find_url(Some(""), Some(PINNED_PATH), Some("needle"), None, ""),
        400,
        "bad_request",
    )
    .await;
    assert_find_error(
        port,
        &find_url(
            Some(&padded_a),
            Some(PINNED_PATH),
            Some("needle"),
            Some("0"),
            "",
        ),
        409,
        "snapshot_mismatch",
    )
    .await;
    let after_default_pin = service.admission_stats();
    assert_eq!(
        after_default_pin.executions_started_total,
        before_default_pin.executions_started_total
    );
    assert_eq!(
        after_default_pin.queue_entries_total,
        before_default_pin.queue_entries_total
    );
    assert_eq!(
        service.registry_status().load_attempts_total,
        before_default_load
    );
    let (a_after_switch, _) = parity_find(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        PINNED_PATH,
        "needle",
        None,
    )
    .await;
    assert_eq!(a_after_switch["snapshot_id"], fx.gen_a);
    let (b_after_switch, _) = parity_find(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        PINNED_PATH,
        "needle",
        None,
    )
    .await;
    assert_eq!(b_after_switch["snapshot_id"], fx.gen_b);

    // Explicit HEAD: 405 + Allow: GET + empty body, zero extraction/lease/
    // capacity/admission changes; other methods stay 405; GET afterwards works.
    let before_head = service.admission_stats();
    let before_head_load = service.registry_status().load_attempts_total;
    for head_target in [
        find_url(Some(&fx.gen_a), Some(PINNED_PATH), Some("needle"), None, ""),
        format!("{FILE_FIND_ROUTE}?snapshot_id=x&path=%ZZ&limit=999"),
        find_url(None, Some(PINNED_PATH), Some("needle"), None, ""),
        find_url(Some("wrong"), Some(".."), Some(""), Some("0"), ""),
        find_url(
            Some(&fx.gen_a),
            Some(&"x".repeat(4097)),
            Some("x"),
            None,
            "",
        ),
    ] {
        let (status, headers, body) = http_raw(port, "HEAD", &head_target).await;
        assert_eq!(status, 405, "{head_target}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty(), "{head_target}");
    }
    let after_head = service.admission_stats();
    assert_eq!(
        after_head.executions_started_total,
        before_head.executions_started_total
    );
    assert_eq!(
        after_head.queue_entries_total,
        before_head.queue_entries_total
    );
    assert_eq!(
        service.registry_status().load_attempts_total,
        before_head_load
    );
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(
            port,
            method,
            &find_url(Some(&fx.gen_a), Some(PINNED_PATH), Some("needle"), None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }
    let (after_head_payload, _) = parity_find(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        PINNED_PATH,
        "needle",
        None,
    )
    .await;
    assert_eq!(after_head_payload, b_after_switch);

    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(c_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(c_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_find_deadline_constructor_compatibility_and_no_default() {
    let fx = FileFindFixture::new();
    let symbol_a = sqlite_symbol_id(&fx.index, &fx.gen_a);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) =
        start_router(new_file_find_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_file_find_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let page_url = find_url(
        Some(&fx.gen_a),
        Some(PINNED_PATH),
        Some("needle"),
        Some("20"),
        "",
    );
    let (status, payload, normal_body) = parity_get(normal_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_find_shape(&payload);
    assert_eq!(payload, fx.oracle(&fx.gen_a, PINNED_PATH, "needle", 20));
    let (zero_status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, normal_body);

    for (label, url) in no_deadline_route_urls(&fx.gen_a, symbol_a, &page_url) {
        if label == "tree_descendants" {
            let (status, route_payload, _) = parity_get(zero_port, normal_port, &url).await;
            assert_eq!(status, 200, "{label}: {route_payload}");
        } else {
            let (status, route_payload, _) = parity_get(zero_port, default_a_port, &url).await;
            assert_eq!(status, 200, "{label}: {route_payload}");
        }
    }

    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("retained_find_symbol"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");
    let before = service.admission_stats();
    let (status, headers, error, _) = http_json(zero_port, "GET", &search_url).await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(
        after.executions_finished_total,
        before.executions_finished_total + 1
    );
    assert_eq!(
        after.executions_errored_total,
        before.executions_errored_total + 1
    );
    assert_eq!(after.search_cancelled_executions_total, 0);
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, service.max_concurrent_requests());
    assert_eq!(service.history_stats().active_sessions, 0);
    let (status, zero_page_after, _) = parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{zero_page_after}");
    assert_eq!(zero_page_after, payload);

    for (label, app) in [
        (
            "old_search_zero",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_relationships_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_descendants_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &page_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // No-default service still serves explicit resident pins and never captures
    // default, cold-loads or trims raw pins.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) =
        start_router(new_file_find_router(Arc::clone(&no_default))).await;
    let load_before = no_default.registry_status().load_attempts_total;
    let missing = assert_find_error(
        no_default_port,
        &find_url(None, Some(PINNED_PATH), Some("needle"), None, ""),
        400,
        "bad_request",
    )
    .await;
    assert!(missing["error"].as_str().unwrap().contains("snapshot_id"));
    let empty = assert_find_error(
        no_default_port,
        &find_url(Some(""), Some(PINNED_PATH), Some("needle"), None, ""),
        400,
        "bad_request",
    )
    .await;
    assert!(empty["error"].as_str().unwrap().contains("snapshot_id"));
    assert_find_error(
        no_default_port,
        &find_url(
            Some("   "),
            Some(PINNED_PATH),
            Some("needle"),
            Some("0"),
            "",
        ),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert_find_error(
        no_default_port,
        &find_url(
            Some(&format!("  {}  ", fx.gen_a)),
            Some(".."),
            Some(""),
            Some("0"),
            "",
        ),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert_find_error(
        no_default_port,
        &find_url(Some("gen_unknown"), Some(".."), Some(""), Some("0"), ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(no_default.registry_status().default_generation, None);
    let (status, pinned_payload, pinned_body) =
        parity_get(no_default_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{pinned_payload}");
    assert_find_shape(&pinned_payload);
    assert_eq!(pinned_payload, payload);
    assert_eq!(pinned_body, normal_body);
    assert_find_error(
        no_default_port,
        &find_url(
            Some("gen_unknown"),
            Some(PINNED_PATH),
            Some("needle"),
            None,
            "",
        ),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(no_default_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_find_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = FileFindFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_file_find_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let a_url = find_url(
        Some(&fx.gen_a),
        Some(PINNED_PATH),
        Some("needle"),
        Some("20"),
        "",
    );
    let b_url = find_url(
        Some(&fx.gen_b),
        Some(PINNED_PATH),
        Some("needle"),
        Some("20"),
        "",
    );
    let invalid_a_url = find_url(
        Some(&fx.gen_a),
        Some(PINNED_PATH),
        Some("needle"),
        Some("0"),
        "",
    );
    let nonresident_c_invalid_url = find_url(
        Some(&fx.gen_c),
        Some(PINNED_PATH),
        Some("needle"),
        Some("0"),
        "",
    );
    let unknown_url = format!(
        "{FILE_FIND_ROUTE}?snapshot_id={}&path={}&needle=needle&unknown=1",
        query_encode(&fx.gen_a),
        query_encode(PINNED_PATH)
    );
    let empty_pin_url = format!(
        "{FILE_FIND_ROUTE}?snapshot_id=&path={}&needle=needle",
        query_encode(PINNED_PATH)
    );
    let missing_pin_url = format!(
        "{FILE_FIND_ROUTE}?path={}&needle=needle",
        query_encode(PINNED_PATH)
    );

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let holder_queue = service.admission_stats().queue_entries_total;
    // Handler/pin errors do not queue while the sole worker is held and the
    // queue slot is free.
    for (url, expected_status, expected_code) in [
        (&unknown_url, 400, "bad_request"),
        (&empty_pin_url, 400, "bad_request"),
        (&missing_pin_url, 400, "bad_request"),
        (&nonresident_c_invalid_url, 409, "snapshot_mismatch"),
    ] {
        let _ = assert_find_error(port, url, expected_status, expected_code).await;
        let stats = service.admission_stats();
        assert_eq!(stats.executions_started_total, holder_started, "{url}");
        assert_eq!(stats.queue_entries_total, holder_queue, "{url}");
        assert_eq!(service.status().waiting_queued_requests, 0, "{url}");
    }

    // Resident invalid business input is validated in the shared handler after
    // admission: it genuinely queues behind the held worker.
    let queued_invalid = {
        let url = invalid_a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "resident invalid limit queued",
    )
    .await;
    assert_eq!(
        service.admission_stats().queue_entries_total,
        holder_queue + 1
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (status, _headers, error, _) = queued_invalid.await.unwrap();
    assert_error_envelope(status, &error, 400, "bad_request");
    let stats = service.admission_stats();
    assert_eq!(stats.executions_started_total, holder_started + 1);
    assert_eq!(stats.queue_entries_total, holder_queue + 1);
    wait_admission_idle(&service).await;

    // Valid fixed A request queued behind the held sole worker; default A->B
    // switch does not change the captured generation; saturation is 503 busy.
    let (holder2, release_holder2) = start_blocking_holder(Arc::clone(&service)).await;
    let holder2_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let url = a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP file-find A request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(port, "GET", &a_url).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder2_started
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder2.send(()).unwrap();
    holder2.await.unwrap();
    let (queued_status, _queued_headers, queued_payload, queued_body) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_find_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        queued_payload,
        fx.oracle(&fx.gen_a, PINNED_PATH, "needle", 20)
    );
    assert!(!queued_body.is_empty());
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder2_started + 1
    );
    let (status, _headers, b_payload, b_body) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_find_shape(&b_payload);
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(b_payload, fx.oracle(&fx.gen_b, PINNED_PATH, "needle", 20));
    assert!(!b_body.is_empty());

    // No idle connection: checkout occupies the generation pool's only reader.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(port, "GET", &a_url).await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("idle SQLite connection"),
        "{error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_no_idle.executions_started_total
    );
    let (status, _headers, still_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _headers, recovered_a, _) = http_json(port, "GET", &a_url).await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);
    assert_eq!(recovered_a, fx.oracle(&fx.gen_a, PINNED_PATH, "needle", 20));

    expect_file_find_queued_rst(&service, port, &a_url, &b_url).await;
    let (status, _headers, after_rst_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Zero search deadline constructor: resident invalid-limit request queues
    // behind a held worker and hits queue timeout 503 busy (NOT 504 deadline);
    // after release the same resident invalid input returns typed 400.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(new_file_find_router_with_deadline(
        Arc::clone(&timeout_service),
        Duration::ZERO,
    ))
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let invalid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &invalid_a_url),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(invalid_timeout.0, &invalid_timeout.2, 503, "busy");
    assert_eq!(header_value(&invalid_timeout.1, "retry-after"), Some("1"));
    assert!(invalid_timeout.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, invalid_payload, _) =
        parity_get(timeout_port, default_a_port, &invalid_a_url).await;
    assert_eq!(status, 400, "{invalid_payload}");
    assert_error_envelope(status, &invalid_payload, 400, "bad_request");

    let (timeout_holder2, release_timeout_holder2) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started2 = timeout_service.admission_stats().executions_started_total;
    let valid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &a_url),
    )
    .await
    .expect("valid queue timeout response must arrive");
    assert_error_envelope(valid_timeout.0, &valid_timeout.2, 503, "busy");
    assert_eq!(header_value(&valid_timeout.1, "retry-after"), Some("1"));
    assert!(valid_timeout.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats2 = timeout_service.admission_stats();
    assert_eq!(timeout_stats2.executions_started_total, timeout_started2);
    assert_eq!(timeout_stats2.queue_timeouts_total, 2);
    release_timeout_holder2.send(()).unwrap();
    timeout_holder2.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _headers, timeout_b, _) = http_json(timeout_port, "GET", &b_url).await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);
    assert_eq!(timeout_b, fx.oracle(&fx.gen_b, PINNED_PATH, "needle", 20));

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_find_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = FileFindFixture::new();
    let held_url = find_url(
        Some(&fx.gen_a),
        Some(PINNED_PATH),
        Some("needle"),
        Some("20"),
        "",
    );
    let b_url = find_url(
        Some(&fx.gen_b),
        Some(PINNED_PATH),
        Some("needle"),
        Some("20"),
        "",
    );
    let c_url = find_url(
        Some(&fx.gen_c),
        Some(PINNED_PATH),
        Some("needle"),
        Some("20"),
        "",
    );
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_file_find_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_file_find_body_first_frame),
    );
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_find_shape(&normal_payload);
    assert_eq!(
        normal_payload,
        fx.oracle(&fx.gen_a, PINNED_PATH, "needle", 20)
    );

    let mut held_client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let held_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    held_client
        .write_all(held_request.as_bytes())
        .await
        .unwrap();
    held_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated file-find response must produce its first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, service.max_concurrent_requests());
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _headers, b_payload, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(b_payload, fx.oracle(&fx.gen_b, PINNED_PATH, "needle", 20));
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let admission_before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        admission_before_head.queue_entries_total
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
    .expect("draining gated file-find response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_body, normal_body);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated file-find body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, c_payload, _) = http_json(port, "GET", &c_url).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_find_shape(&c_payload);
    assert_eq!(c_payload, fx.oracle(&fx.gen_c, PINNED_PATH, "needle", 20));
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response drop releases ownership only on drop.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app =
        new_file_find_router_with_deadline(Arc::clone(&direct_service), Duration::from_secs(5));
    let (direct_port, direct_server) = start_router(direct_app.clone()).await;
    let held_direct = direct_app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&held_url)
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
        "A release after dropping direct unpolled Response",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, direct_c, _) = http_json(direct_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_find_shape(&direct_c);
    assert_eq!(direct_c, fx.oracle(&fx.gen_c, PINNED_PATH, "needle", 20));
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Zero-linger client RST at the body gate releases A only after RST.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = new_file_find_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_file_find_body_first_frame),
    );
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(rst_request.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("round2 gated file-find response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at file-find body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, rst_c, _) = http_json(rst_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_find_shape(&rst_c);
    assert_eq!(rst_c, fx.oracle(&fx.gen_c, PINNED_PATH, "needle", 20));
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_find_loadable_content_errors_sanitized() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    let index = root.join("index");
    init_repo(&repo);
    const OK_PATH: &str = "src/ok.txt";
    const BINARY_PROBE: &str = "src/probe_binary.txt";
    const ENCODING_PROBE: &str = "src/probe_encoding.txt";
    const MISSING_PROBE: &str = "src/content_missing.txt";
    const EMPTY_FILE: &str = "src/empty.txt";
    write_bytes(&repo, OK_PATH, b"ok needle\n");
    write_bytes(&repo, BINARY_PROBE, b"probe needle\n");
    write_bytes(&repo, ENCODING_PROBE, b"probe needle\n");
    write_bytes(&repo, MISSING_PROBE, b"probe needle\n");
    write_bytes(&repo, EMPTY_FILE, b"");
    write_bytes(&repo, SKIP_BINARY_PATH, b"abc\0def\n");
    write_bytes(&repo, SKIP_BAD_UTF8_PATH, b"ok\xffbad\n");
    let commit = commit_all(&repo, "loadable content errors");
    let gen = build_generation(&repo, &index);

    // Corrupt content ranges (lengths unchanged) before the immutable pools
    // load: the generation remains loadable but query-time content is binary
    // or invalid UTF-8.
    let (binary_pack, binary_offset) = pack_path_for_file(&index, &gen, BINARY_PROBE);
    let (encoding_pack, encoding_offset) = pack_path_for_file(&index, &gen, ENCODING_PROBE);
    overwrite_byte(&binary_pack, binary_offset, 0x00);
    overwrite_byte(&encoding_pack, encoding_offset, 0xFF);

    // Both pools load while metadata is still valid.
    let service =
        RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (default_port, default_server) = start_default_http(&index, &gen).await;

    // After load, make one file's metadata reference a non-existent pack id:
    // query-time content lookup returns ContentMissing without breaking load.
    {
        let db = index.join("generations").join(&gen).join("index.sqlite");
        let conn = Connection::open(&db).unwrap();
        let changed = conn
            .execute(
                "UPDATE files SET content_pack=?1 WHERE path=?2",
                rusqlite::params!["missing_content_pack_probe", MISSING_PROBE],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let index_baseline = fingerprint_tree(&index);
    let repo_baseline = tree_snapshot(&repo);
    let root_text = root.to_string_lossy().to_string();
    let index_text = index.to_string_lossy().to_string();
    let (port, server) = start_router(new_file_find_router(Arc::clone(&service))).await;

    let mut messages = Vec::new();
    for (path, expected_fragment) in [
        (BINARY_PROBE, "binary"),
        (ENCODING_PROBE, "UTF-8"),
        (MISSING_PROBE, "unavailable in the loaded snapshot"),
    ] {
        let url = find_url(Some(&gen), Some(path), Some("needle"), None, "");
        let (status, payload, _body) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 409, "{path}: {payload}");
        assert_error_envelope(status, &payload, 409, "file_content_unavailable");
        let message = payload["error"].as_str().unwrap();
        assert!(message.contains(expected_fragment), "{path}: {message}");
        for forbidden in [
            "probe",
            "src/",
            "SELECT",
            "content_pack",
            root_text.as_str(),
            index_text.as_str(),
        ] {
            assert!(
                !message.contains(forbidden),
                "{path}: forbidden {forbidden:?} in {message}"
            );
        }
        assert!(payload.get("entries").is_none(), "{payload}");
        assert!(payload.get("outcome").is_none(), "{payload}");
        assert!(payload.get("work").is_none(), "{payload}");
        messages.push(message.to_string());
    }
    assert_ne!(messages[0], messages[1]);
    assert_ne!(messages[1], messages[2]);
    assert_ne!(messages[0], messages[2]);

    // Capture-skipped binary/invalid UTF-8 are 404 not_found (distinct from
    // loadable content 409 file_content_unavailable).
    for missing in [SKIP_BINARY_PATH, SKIP_BAD_UTF8_PATH, "src/absent.txt"] {
        let url = find_url(Some(&gen), Some(missing), Some("needle"), None, "");
        let (status, payload, _body) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 404, "{missing}: {payload}");
        assert_error_envelope(status, &payload, 404, "not_found");
        let message = payload["error"].as_str().unwrap();
        assert!(!message.contains(&root_text), "{message}");
        assert!(!message.contains(&index_text), "{message}");
        assert!(!message.contains("SELECT"), "{message}");
        assert_ne!(payload["code"], "file_content_unavailable");
    }

    let (status, ok_payload, ok_body) = parity_get(
        port,
        default_port,
        &find_url(Some(&gen), Some(OK_PATH), Some("needle"), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{ok_payload}");
    assert_find_shape(&ok_payload);
    let ok_blob = raw_git_blob(&repo, &commit, OK_PATH);
    let ok_expected = oracle_find(&gen, OK_PATH, &ok_blob, "needle", 20);
    assert_eq!(ok_payload, ok_expected);
    assert_eq!(ok_body, serde_json::to_vec(&ok_expected).unwrap());
    let (status, empty_payload, _body) = parity_get(
        port,
        default_port,
        &find_url(Some(&gen), Some(EMPTY_FILE), Some("x"), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{empty_payload}");
    assert_find_shape(&empty_payload);
    let empty_blob = raw_git_blob(&repo, &commit, EMPTY_FILE);
    let empty_expected = oracle_find(&gen, EMPTY_FILE, &empty_blob, "x", 20);
    assert_eq!(empty_payload, empty_expected);

    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(fingerprint_tree(&index), index_baseline);
    assert_eq!(tree_snapshot(&repo), repo_baseline);
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    stop_router(default_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_find_real_8mib_budget_states() {
    assert_eq!(SCAN_BUDGET, 8_388_608);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    let index = root.join("index");
    init_repo(&repo);
    const EXACT_BIG: &str = "big/exact_8mib.txt";
    const OVER_CUT: &str = "big/over_cut.txt";
    let head = b"head_marker\n";
    let tail = b"\ntail_marker";
    let filler = SCAN_BUDGET - head.len() - tail.len();
    let mut exact = Vec::with_capacity(SCAN_BUDGET);
    exact.extend_from_slice(head);
    exact.extend(std::iter::repeat_n(b'a', filler));
    exact.extend_from_slice(tail);
    assert_eq!(exact.len(), SCAN_BUDGET);
    write_bytes(&repo, EXACT_BIG, &exact);

    let head2 = b"prefix_marker\n";
    let tail2 = b"tail_beyond";
    let mut over = Vec::with_capacity(SCAN_BUDGET + 32);
    over.extend_from_slice(head2);
    over.extend(std::iter::repeat_n(b'b', SCAN_BUDGET - head2.len() - 1));
    over.extend_from_slice("é".as_bytes());
    over.extend_from_slice(tail2);
    assert_eq!(over.len(), SCAN_BUDGET + 12);
    write_bytes(&repo, OVER_CUT, &over);

    let commit = commit_all(&repo, "budget fixture");
    let gen = build_generation_with_limit(&repo, &index, Some((SCAN_BUDGET + 4096) as u64));
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let index_baseline = fingerprint_tree(&index);
    let repo_baseline = tree_snapshot(&repo);
    let service =
        RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (default_port, default_server) = start_default_http(&index, &gen).await;
    let (port, server) = start_router(new_file_find_router(Arc::clone(&service))).await;
    let blob_exact = raw_git_blob(&repo, &commit, EXACT_BIG);
    let blob_over = raw_git_blob(&repo, &commit, OVER_CUT);
    assert_eq!(blob_exact.len(), SCAN_BUDGET);
    assert_eq!(blob_over.len(), SCAN_BUDGET + 12);

    // Exactly 8 MiB reaches EOF and proves Complete (tail observed).
    let exact_tail = parity_budget_find(
        port,
        default_port,
        &gen,
        EXACT_BIG,
        &blob_exact,
        "tail_marker",
        None,
    )
    .await;
    assert_eq!(exact_tail["outcome"], "complete");
    assert_eq!(exact_tail["work"]["bytes_read"], SCAN_BUDGET);
    assert_eq!(exact_tail["work"]["bytes_scanned"], SCAN_BUDGET);
    assert_eq!(exact_tail["work"]["scan_budget_bytes"], SCAN_BUDGET);
    assert_eq!(exact_tail["entries"].as_array().unwrap().len(), 1);
    assert_eq!(exact_tail["entries"][0]["byte_end"], SCAN_BUDGET);
    let exact_head = parity_budget_find(
        port,
        default_port,
        &gen,
        EXACT_BIG,
        &blob_exact,
        "head_marker",
        None,
    )
    .await;
    assert_eq!(exact_head["outcome"], "complete");
    assert_eq!(exact_head["work"]["bytes_read"], SCAN_BUDGET);
    assert_eq!(exact_head["work"]["bytes_scanned"], SCAN_BUDGET);
    let exact_absent = parity_budget_find(
        port,
        default_port,
        &gen,
        EXACT_BIG,
        &blob_exact,
        "zz_absent",
        None,
    )
    .await;
    assert_eq!(exact_absent["outcome"], "complete");
    assert!(exact_absent["entries"].as_array().unwrap().is_empty());
    assert_eq!(exact_absent["work"]["bytes_read"], SCAN_BUDGET);
    assert_eq!(exact_absent["work"]["bytes_scanned"], SCAN_BUDGET);
    let exact_k1 = parity_budget_find(
        port,
        default_port,
        &gen,
        EXACT_BIG,
        &blob_exact,
        "tail_marker",
        Some("1"),
    )
    .await;
    assert_eq!(exact_k1["outcome"], "complete");
    assert_eq!(exact_k1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(exact_k1["work"]["matches_seen"], 1);

    // >8 MiB with a 2-byte character straddling the budget cut: validated
    // prefix stops at BUDGET-1 and empty budget_exhausted is NOT no-match.
    let over_empty = parity_budget_find(
        port,
        default_port,
        &gen,
        OVER_CUT,
        &blob_over,
        "zz_not_present",
        None,
    )
    .await;
    assert_eq!(over_empty["outcome"], "budget_exhausted");
    assert!(over_empty["entries"].as_array().unwrap().is_empty());
    assert_eq!(over_empty["work"]["bytes_read"], SCAN_BUDGET - 1);
    assert_eq!(over_empty["work"]["bytes_scanned"], SCAN_BUDGET - 1);
    assert_eq!(over_empty["work"]["scan_budget_bytes"], SCAN_BUDGET);
    assert_eq!(over_empty["work"]["matches_seen"], 0);
    assert_eq!(over_empty["work"]["entries_returned"], 0);
    let over_prefix = parity_budget_find(
        port,
        default_port,
        &gen,
        OVER_CUT,
        &blob_over,
        "prefix_marker",
        None,
    )
    .await;
    assert_eq!(over_prefix["outcome"], "budget_exhausted");
    assert_eq!(over_prefix["entries"].as_array().unwrap().len(), 1);
    assert_eq!(over_prefix["entries"][0]["line"], 0);
    assert_eq!(over_prefix["entries"][0]["character"], 0);
    assert_eq!(over_prefix["entries"][0]["byte_end"], 13);
    assert_eq!(over_prefix["work"]["bytes_read"], SCAN_BUDGET - 1);
    assert_eq!(over_prefix["work"]["bytes_scanned"], SCAN_BUDGET - 1);
    assert_eq!(over_prefix["work"]["matches_seen"], 1);
    let over_beyond = parity_budget_find(
        port,
        default_port,
        &gen,
        OVER_CUT,
        &blob_over,
        "tail_beyond",
        None,
    )
    .await;
    assert_eq!(over_beyond["outcome"], "budget_exhausted");
    assert!(over_beyond["entries"].as_array().unwrap().is_empty());
    assert_eq!(over_beyond["work"]["bytes_read"], SCAN_BUDGET - 1);
    let over_truncated = parity_budget_find(
        port,
        default_port,
        &gen,
        OVER_CUT,
        &blob_over,
        "b",
        Some("1"),
    )
    .await;
    assert_eq!(over_truncated["outcome"], "truncated");
    assert_eq!(over_truncated["entries"].as_array().unwrap().len(), 1);
    assert_eq!(over_truncated["work"]["matches_seen"], 2);
    assert!(over_truncated["work"]["bytes_scanned"].as_u64().unwrap() < SCAN_BUDGET as u64);
    let over_prefix_limit1 = parity_budget_find(
        port,
        default_port,
        &gen,
        OVER_CUT,
        &blob_over,
        "prefix_marker",
        Some("1"),
    )
    .await;
    assert_eq!(over_prefix_limit1["outcome"], "budget_exhausted");
    assert_eq!(over_prefix_limit1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(over_prefix_limit1["work"]["matches_seen"], 1);

    // Client budget override is not accepted (whitelist 400 parity).
    let override_url = format!(
        "{FILE_FIND_ROUTE}?snapshot_id={}&path={}&needle=tail_marker&budget=999999999",
        query_encode(&gen),
        query_encode(OVER_CUT)
    );
    let (status, payload, _body) = parity_get(port, default_port, &override_url).await;
    assert_eq!(status, 400, "{payload}");
    assert_error_envelope(status, &payload, 400, "bad_request");

    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(fingerprint_tree(&index), index_baseline);
    assert_eq!(tree_snapshot(&repo), repo_baseline);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(default_server).await;
}
