//! #193: existing GET /api/v1/capabilities machine-verifiable discovery and
//! effective-limit HTTP contract over real Git A/B/C fixtures and real TCP.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use xref_index::pipeline::{build_index, IndexOptions, INDEX_FORMAT};
use xref_index::search::SearcherPool;
use xref_server::{DirectoryHistoryPagesOptions, FileHistoryPagesOptions};

const TARGET: &str = "src/a.c";

const EXPECTED_ENDPOINTS: [&str; 37] = [
    "/api/v1/capabilities",
    "/api/v1/health",
    "/api/v1/stats",
    "/api/v1/search",
    "/api/v1/search/ast",
    "/api/v1/search/literal",
    "/api/v1/file",
    "/api/v1/file/find",
    "/api/v1/file/history",
    "/api/v1/directory/history",
    "/api/v1/file/history/pages",
    "/api/v1/directory/history/pages",
    "/api/v1/file/blame",
    "/api/v1/file/diff",
    "/api/v1/file/symbols",
    "/api/v1/tree",
    "/api/v1/tree/descendants",
    "/api/v1/include",
    "/api/v1/xref",
    "/api/v1/xref/spans",
    "/api/v1/context",
    "/api/v1/symbols",
    "/api/v1/symbols/name-prefix",
    "/api/v1/symbols/name-prefix/pages",
    "/api/v1/symbols/location",
    "/api/v1/symbols/details",
    "/api/v1/symbols/relationship-neighborhood",
    "/api/v1/symbols/name-substring",
    "/api/v1/symbols/name-qualified",
    "/api/v1/files",
    "/api/v1/files/prefix",
    "/api/v1/files/basename",
    "/api/v1/files/basename-prefix",
    "/api/v1/refs",
    "/api/v1/relationships",
    "/api/v1/workspace",
    "/api/v1/snapshots",
];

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
    git(root, &["config", "user.email", "capabilities@example.com"]);
    git(root, &["config", "user.name", "Capabilities Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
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

fn target_content(prelude: &str, value: i32) -> String {
    format!(
        "{prelude}\nint shared_name(void) {{ return {value}; }}\nint caller_{value}(void) {{ return shared_name(); }}\n"
    )
}

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a new generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn fingerprint_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            // A recursively walked directory can be removed by a dropping
            // reader lease only if a server task is still unwinding.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            // Skip advisory reader leases by name before any metadata check:
            // an aborted server's ReaderLease::drop removes .reader-leases
            // concurrently with this snapshot walk.
            if name == ".reader-leases" {
                continue;
            }
            let name = name.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let path = entry.path();
            let file_type = entry
                .file_type()
                .unwrap_or_else(|error| panic!("file_type {}: {error}", path.display()));
            if file_type.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes =
                fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

async fn stop_router(server: tokio::task::JoinHandle<()>) {
    server.abort();
    let _ = server.await;
}

struct Fixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_c: String,
    current_before: Vec<u8>,
    baseline_fingerprint: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, "src/keep.txt", "stable content\n");
        write(&repo, "src/sub/b.c", "int nested(void) { return 9; }\n");
        write(&repo, TARGET, &target_content("// A", 1));
        let commit_a = commit_all(&repo, "A");
        let gen_a = build_generation(&repo, &index);
        std::thread::sleep(Duration::from_millis(15));
        write(&repo, TARGET, &target_content("// B", 2));
        commit_all(&repo, "B");
        let gen_b = build_generation(&repo, &index);
        std::thread::sleep(Duration::from_millis(15));
        write(&repo, TARGET, &target_content("// C", 3));
        let commit_c = commit_all(&repo, "C");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let baseline_fingerprint = fingerprint_tree(&index);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_a,
            commit_c,
            current_before,
            baseline_fingerprint,
        }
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
        parse_http_response(method, &raw)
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
    assert!(body["error"].as_str().is_some_and(|text| !text.is_empty()));
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], expected_code == "busy", "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_report_effective_injected_search_deadline() {
    let fx = Fixture::new();
    // Sub-millisecond durations floor to 0 whole milliseconds; Duration::ZERO
    // is legal; u64::MAX milliseconds is the exact representable boundary;
    // one millisecond beyond that exercises actual u64 saturation (not a
    // silently truncated value).
    let overflowing = Duration::from_millis(u64::MAX)
        .checked_add(Duration::from_millis(1))
        .unwrap();
    for (deadline, expected) in [
        (Duration::from_millis(321), 321u64),
        (Duration::from_micros(999), 0),
        (Duration::ZERO, 0),
        (Duration::from_millis(u64::MAX), u64::MAX),
        (overflowing, u64::MAX),
    ] {
        let pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 1).unwrap();
        let app = xref_server::router_with_workers_and_limits(
            pool,
            None,
            1,
            Vec::new(),
            None,
            Some(deadline),
        );
        let (port, server) = start_router(app).await;
        let (status, _, caps, _) = http_json(port, "GET", "/api/v1/capabilities").await;
        assert_eq!(status, 200, "{caps}");
        assert_eq!(
            caps["limits"]["search_execution_deadline_ms"],
            json!(expected),
            "injected {deadline:?}: {caps}"
        );
        stop_router(server).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_default_fixed_generation_tcp_contract_build_query_head_and_no_write() {
    let fx = Fixture::new();
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 1).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (port, server) = start_router(app).await;

    let (status, headers, caps, caps_body) = http_json(port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(caps["api_version"], "v1");
    assert_eq!(caps["snapshot_id"], fx.gen_a.as_str());
    assert_eq!(caps["index_format"], INDEX_FORMAT);
    assert_eq!(
        caps["endpoints"],
        serde_json::to_value(EXPECTED_ENDPOINTS.as_slice()).unwrap()
    );
    assert!(caps.get("file_diff_pair").is_none());
    assert_eq!(caps["features"]["file_diff"], false);
    assert_eq!(caps["features"]["file_history_pages"], false);
    assert_eq!(caps["features"]["directory_history_pages"], false);
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], false);
    assert_eq!(caps["features"]["symbol_name_qualified_top_k"], false);
    assert_eq!(caps["features"]["tree_descendant_top_k"], false);
    assert_eq!(caps["features"]["cors"], false);
    assert_eq!(caps["features"]["relationships"], true);
    assert_eq!(caps["features"]["relationship_neighborhood"], true);
    assert_eq!(caps["features"]["literal_fulltext_cursor"], true);
    assert_eq!(caps["literal_fulltext_cursor"]["enabled"], true);
    assert_eq!(
        caps["literal_fulltext_cursor"]["endpoint"],
        "/api/v1/search/literal"
    );
    assert_eq!(caps["literal_fulltext_cursor"]["http_only_opt_in"], true);
    assert_eq!(
        caps["literal_fulltext_cursor"]["retained_router_supported"],
        false
    );
    assert_eq!(caps["literal_fulltext_cursor"]["limit_default"], 100);
    assert_eq!(caps["literal_fulltext_cursor"]["limit_max"], 200);
    assert_eq!(caps["literal_fulltext_cursor"]["literal_max_bytes"], 4096);
    assert_eq!(caps["literal_fulltext_cursor"]["cursor_max_bytes"], 4096);
    assert_eq!(caps["literal_fulltext_cursor"]["cursor_version"], 1);
    assert_eq!(
        caps["literal_fulltext_cursor"]["response_bytes_max"],
        2_097_152
    );
    assert_eq!(
        caps["literal_fulltext_cursor"]["budgets_caller_adjustable"],
        false
    );
    assert_eq!(
        caps["literal_fulltext_cursor"]["budget"],
        json!({
            "max_candidate_metadata_files": 100_000,
            "max_candidate_metadata_bytes": 67_108_864,
            "max_content_read_bytes": 536_870_912,
            "max_regex_evaluated_bytes": 536_870_912,
            "max_matches_generated": 1_000_000,
            "max_position_conversions": 200,
            "max_line_table_bytes": 536_870_912,
        })
    );
    assert_eq!(
        caps["literal_fulltext_cursor"]["outcomes"],
        json!(["exhausted", "has_more", "budget_exhausted"])
    );
    assert_eq!(
        caps["literal_fulltext_cursor"]["cursor_binding"],
        json!([
            "snapshot_id",
            "literal",
            "pattern_kind",
            "case_sensitive",
            "cursor_version"
        ])
    );
    assert!(caps["literal_fulltext_cursor"]["limitation"]
        .as_str()
        .unwrap()
        .contains("retained"));
    assert_eq!(caps["features"]["symbol_name_prefix_pages"], true);
    assert_eq!(caps["symbol_name_prefix_pages"]["enabled"], true);
    assert_eq!(
        caps["symbol_name_prefix_pages"]["endpoint"],
        "/api/v1/symbols/name-prefix/pages"
    );
    assert_eq!(
        caps["symbol_name_prefix_pages"]["retained_router_supported"],
        false
    );
    assert_eq!(caps["symbol_name_prefix_pages"]["limit_default"], 20);
    assert_eq!(caps["symbol_name_prefix_pages"]["limit_max"], 100);
    assert_eq!(caps["symbol_name_prefix_pages"]["prefix_max_bytes"], 4096);
    assert_eq!(caps["symbol_name_prefix_pages"]["cursor_max_bytes"], 4096);
    assert_eq!(caps["symbol_name_prefix_pages"]["cursor_version"], 1);
    assert_eq!(
        caps["symbol_name_prefix_pages"]["response_bytes_max"],
        2_097_152
    );
    assert_eq!(
        caps["symbol_name_prefix_pages"]["outcomes"],
        json!(["exhausted", "truncated"])
    );
    assert_eq!(
        caps["symbol_name_prefix_pages"]["cursor_binding"],
        json!([
            "snapshot_id",
            "prefix",
            "sort_order",
            "last_key",
            "cursor_version"
        ])
    );
    assert_eq!(
        caps["symbol_name_prefix_pages"]["work_fields"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
    assert_eq!(
        caps["symbol_name_prefix_pages"]["candidate_rows_max_formula"],
        "limit+1"
    );
    assert_eq!(caps["symbol_name_substring"]["enabled"], false);
    assert_eq!(caps["symbol_name_qualified"]["enabled"], false);
    assert_eq!(caps["tree_descendant"]["enabled"], false);
    assert_eq!(caps["symbol_name_substring"]["loopback_only"], true);
    assert_eq!(caps["symbol_name_substring"]["scan_row_budget"], 4096);
    assert_eq!(
        caps["symbol_name_substring"]["covers_large_index_full_scan"],
        false
    );
    assert_eq!(caps["symbol_name_qualified"]["loopback_only"], true);
    assert_eq!(caps["symbol_name_qualified"]["scan_row_budget"], 4096);
    assert_eq!(
        caps["symbol_name_qualified"]["outcome_after_budget_exhausted"],
        "unknown"
    );
    assert_eq!(caps["tree_descendant"]["loopback_only"], true);
    assert_eq!(caps["file_literal_find"]["enabled"], true);
    assert_eq!(
        caps["file_literal_find"]["outcomes"],
        json!(["complete", "truncated", "budget_exhausted"])
    );
    assert_eq!(caps["refs_exact_path"]["enabled"], true);
    assert_eq!(caps["refs_exact_path"]["cursor_version"], 2);
    assert_eq!(
        caps["refs_exact_path"]["cursor_bound_conditions"],
        json!(["snapshot_id", "symbol_id", "origin", "exact_path"])
    );
    assert_eq!(caps["limits"]["search_execution_deadline_ms"], 5000);
    assert_eq!(caps["limits"]["search_limit_max"], 200);
    assert_eq!(caps["limits"]["offset_max"], 10000);
    assert_eq!(caps["limits"]["file_lines_max"], 5000);
    assert_eq!(caps["limits"]["file_find_limit_default"], 20);
    assert_eq!(caps["limits"]["file_find_limit_max"], 200);
    assert_eq!(caps["limits"]["file_find_scan_budget_bytes"], 8388608);
    assert_eq!(caps["limits"]["file_symbols_max"], 2000);
    assert_eq!(caps["limits"]["refs_limit_max"], 1000);
    assert_eq!(caps["limits"]["relationship_limit_default"], 20);
    assert_eq!(caps["limits"]["relationship_limit_max"], 100);
    assert_eq!(caps["limits"]["relationship_neighborhood_depth_default"], 1);
    assert_eq!(caps["limits"]["relationship_neighborhood_depth_max"], 2);
    assert_eq!(caps["limits"]["relationship_neighborhood_nodes_max"], 64);
    assert_eq!(caps["limits"]["relationship_neighborhood_edges_max"], 100);
    assert_eq!(
        caps["limits"]["relationship_neighborhood_output_bytes_max"],
        262144
    );
    assert_eq!(caps["limits"]["history_limit_default"], 20);
    assert_eq!(caps["limits"]["history_limit_max"], 100);
    assert_eq!(caps["limits"]["blame_max_lines"], 200);
    assert_eq!(caps["limits"]["diff_context_lines"], 3);
    assert_eq!(caps["limits"]["spans_max"], 20000);
    assert_eq!(caps["limits"]["context_items_max"], 16);
    assert_eq!(caps["limits"]["tree_page_size_max"], 500);

    // Compiled language capability matrix, not corpus languages.
    let languages = caps["languages"].as_array().unwrap();
    assert_eq!(languages.len(), 18);
    let ids: Vec<&str> = languages
        .iter()
        .map(|language| language["id"].as_str().unwrap())
        .collect();
    let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len());
    let c = languages.iter().find(|l| l["id"] == "c").unwrap();
    assert_eq!(c["l1_parse"], true);
    assert_eq!(c["l1_xref"], true);
    assert_eq!(c["l2_import"], "external-scip");
    assert_eq!(c["l2_verified_producer"], false);
    let kotlin = languages.iter().find(|l| l["id"] == "kotlin").unwrap();
    assert_eq!(kotlin["l1_parse"], false);
    assert_eq!(kotlin["l1_xref"], false);
    let ts = languages.iter().find(|l| l["id"] == "typescript").unwrap();
    assert!(ts["notes"].as_str().unwrap().contains("angle-bracket"));
    let make = languages.iter().find(|l| l["id"] == "make").unwrap();
    assert!(make["filenames"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name == "Android.mk"));
    for language in languages {
        assert_eq!(language["l2_verified_producer"], false, "{language}");
        assert_eq!(language["l2_import"], "external-scip", "{language}");
        if language["l1_xref"] == true {
            assert_eq!(language["l1_parse"], true, "{language}");
        }
    }

    // Same-process cross-endpoint build/snapshot parity: capabilities.build is
    // the running binary, never the corpus source commit.
    let (status, _, stats, _) = http_json(port, "GET", "/api/v1/stats").await;
    assert_eq!(status, 200, "{stats}");
    let (status, _, workspace, _) = http_json(port, "GET", "/api/v1/workspace").await;
    assert_eq!(status, 200, "{workspace}");
    let build = xref_index::build_info();
    assert_eq!(caps["build"]["version"], build.version);
    assert_eq!(caps["build"]["commit"], build.commit);
    assert_eq!(caps["build"]["dirty"], build.dirty);
    assert_eq!(caps["build"].as_object().unwrap().len(), 3);
    assert_eq!(stats["build"]["version"], caps["build"]["version"]);
    assert_eq!(stats["build"]["commit"], caps["build"]["commit"]);
    assert_eq!(stats["build"]["dirty"], caps["build"]["dirty"]);
    assert_eq!(
        workspace["runtime_build"]["version"],
        caps["build"]["version"]
    );
    assert_eq!(
        workspace["runtime_build"]["commit"],
        caps["build"]["commit"]
    );
    assert_eq!(workspace["runtime_build"]["dirty"], caps["build"]["dirty"]);
    assert_eq!(stats["build"]["index_format"], INDEX_FORMAT);
    assert_eq!(
        workspace["runtime_build"]["index_format"],
        INDEX_FORMAT as u64
    );
    assert_eq!(caps["index_format"], INDEX_FORMAT as u64);
    assert_eq!(stats["snapshot_id"], fx.gen_a.as_str());
    assert_eq!(workspace["snapshot_id"], fx.gen_a.as_str());
    assert_ne!(caps["build"]["commit"], fx.commit_a.as_str());
    assert_eq!(workspace["source_revision"]["commit"], fx.commit_a.as_str());

    // No query/pin discovery: query strings are ignored by the no-query handler.
    for target in [
        "/api/v1/capabilities?snapshot_id=wrong",
        "/api/v1/capabilities?snapshot_id=",
        "/api/v1/capabilities?unexpected=%ZZ&foo=bar",
    ] {
        let (query_status, query_headers, query_caps, query_body) =
            http_json(port, "GET", target).await;
        assert_eq!(query_status, 200, "{target}: {query_caps}");
        assert_eq!(query_caps, caps, "{target}");
        assert_eq!(query_body, caps_body, "{target}");
        assert_eq!(
            header_value(&query_headers, "content-type"),
            header_value(&headers, "content-type")
        );
    }
    // GET-only route has axum default HEAD handling, not explicit 405.
    let length = caps_body.len().to_string();
    let (head_status, head_headers, head_body) =
        http_raw(port, "HEAD", "/api/v1/capabilities").await;
    assert_eq!(head_status, 200);
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(length.as_str())
    );
    let (head_query_status, _, head_query_body) =
        http_raw(port, "HEAD", "/api/v1/capabilities?snapshot_id=wrong").await;
    assert_eq!(head_query_status, 200);
    assert!(head_query_body.is_empty());
    // Other methods are not routed and return 405 with empty body.
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (method_status, _, method_body) = http_raw(port, method, "/api/v1/capabilities").await;
        assert_eq!(method_status, 405, "{method}");
        assert!(method_body.is_empty(), "{method}");
    }

    // No local root/path leaks.
    let text = String::from_utf8(caps_body).unwrap();
    for forbidden in [
        fx.repo.to_string_lossy().as_ref(),
        fx.index.to_string_lossy().as_ref(),
    ] {
        assert!(!text.contains(forbidden), "capabilities leaked {forbidden}");
    }

    // Disabled opt-in routes remain typed unavailable and align with flags.
    for (target, code) in [
        (
            format!(
                "/api/v1/file/diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c",
                fx.gen_a, fx.gen_a
            ),
            "file_diff_unavailable",
        ),
        (
            format!(
                "/api/v1/file/history/pages?snapshot_id={}&path=src/a.c",
                fx.gen_a
            ),
            "file_history_pages_unavailable",
        ),
        (
            format!(
                "/api/v1/directory/history/pages?snapshot_id={}&path=src",
                fx.gen_a
            ),
            "directory_history_pages_unavailable",
        ),
        (
            format!(
                "/api/v1/symbols/name-substring?snapshot_id={}&substring=shared",
                fx.gen_a
            ),
            "symbol_name_substring_unavailable",
        ),
        (
            format!(
                "/api/v1/symbols/name-qualified?snapshot_id={}&container=src/a.c&name=shared_name",
                fx.gen_a
            ),
            "symbol_name_qualified_unavailable",
        ),
        (
            format!(
                "/api/v1/tree/descendants?snapshot_id={}&directory=src",
                fx.gen_a
            ),
            "tree_descendant_unavailable",
        ),
    ] {
        let (status, _, error, _) = http_json(port, "GET", &target).await;
        assert_error_envelope(status, &error, 409, code);
    }

    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
    stop_router(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_optin_details_pairs_flags_and_effective_programmatic_limits() {
    let fx = Fixture::new();

    // Programmatically injected paged-history limits are reported as the
    // effective clamped values and enforced by the real routes.
    let file_options = FileHistoryPagesOptions {
        max_active_sessions: 3,
        idle_timeout_ms: 1111,
        max_lifetime_ms: 2222,
        page_size_default: 7,
        page_size_max: 9,
        max_commits_scanned: 33,
        max_output_bytes: 12_345,
        now_ms: None,
    };
    let directory_options = DirectoryHistoryPagesOptions {
        max_active_sessions: 4,
        idle_timeout_ms: 1211,
        max_lifetime_ms: 2322,
        page_size_default: 8,
        page_size_max: 11,
        max_commits_scanned: 44,
        max_output_bytes: 23_456,
        now_ms: None,
    };
    let paged_pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 2).unwrap();
    let paged_app = xref_server::router_with_workers_and_paged_histories(
        paged_pool,
        None,
        2,
        Vec::new(),
        Some(fx.repo.clone()),
        Some(file_options),
        Some(directory_options),
    );
    let (paged_port, paged_server) = start_router(paged_app).await;
    let (status, _, paged_caps, _) = http_json(paged_port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{paged_caps}");
    assert_eq!(paged_caps["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(paged_caps["features"]["file_history_pages"], true);
    assert_eq!(paged_caps["features"]["directory_history_pages"], true);
    assert_eq!(paged_caps["features"]["file_diff"], false);
    assert!(paged_caps.get("file_diff_pair").is_none());
    assert_eq!(paged_caps["limits"]["history_pages_page_size_default"], 7);
    assert_eq!(paged_caps["limits"]["history_pages_page_size_max"], 9);
    assert_eq!(paged_caps["limits"]["history_pages_max_active_sessions"], 3);
    assert_eq!(paged_caps["limits"]["history_pages_idle_timeout_ms"], 1111);
    assert_eq!(paged_caps["limits"]["history_pages_max_lifetime_ms"], 2222);
    assert_eq!(paged_caps["limits"]["history_pages_commit_scan_limit"], 33);
    assert_eq!(
        paged_caps["limits"]["history_pages_output_bytes_limit"],
        12_345
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_page_size_default"],
        8
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_page_size_max"],
        11
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_max_active_sessions"],
        4
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_idle_timeout_ms"],
        1211
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_max_lifetime_ms"],
        2322
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_commit_scan_limit"],
        44
    );
    assert_eq!(
        paged_caps["limits"]["directory_history_pages_output_bytes_limit"],
        23_456
    );
    let (status, _, error, _) = http_json(
        paged_port,
        "GET",
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path=src/a.c&page_size=10",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, _, page, _) = http_json(
        paged_port,
        "GET",
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path=src/a.c",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(page["page_size"], 7);
    assert_eq!(page["max_commits_scanned"], 33);
    assert_eq!(page["max_output_bytes"], 12_345);
    // Effective page_size_max boundary is accepted (9), just above rejected.
    let (status, _, page, _) = http_json(
        paged_port,
        "GET",
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path=src/a.c&page_size=9",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["page_size"], 9);
    let (status, _, error, _) = http_json(
        paged_port,
        "GET",
        &format!(
            "/api/v1/directory/history/pages?snapshot_id={}&path=src&page_size=12",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, _, page, _) = http_json(
        paged_port,
        "GET",
        &format!(
            "/api/v1/directory/history/pages?snapshot_id={}&path=src",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(page["page_size"], 8);
    assert_eq!(page["max_commits_scanned"], 44);
    assert_eq!(page["max_output_bytes"], 23_456);
    let (status, _, page, _) = http_json(
        paged_port,
        "GET",
        &format!(
            "/api/v1/directory/history/pages?snapshot_id={}&path=src&page_size=11",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["page_size"], 11);
    let (status, _, error, _) = http_json(
        paged_port,
        "GET",
        "/api/v1/file/history/pages?snapshot_id=wrong&path=src/a.c",
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    stop_router(paged_server).await;

    // Programmatic options outside their allowed ranges are clamped by
    // effective(); capabilities reports those effective values (including
    // page_size_default > page_size_max and hard default/maximum ceilings)
    // and the real routes enforce them.
    let clamped_file_options = FileHistoryPagesOptions {
        max_active_sessions: 0,
        idle_timeout_ms: 0,
        max_lifetime_ms: 0,
        page_size_default: 500,
        page_size_max: 500,
        max_commits_scanned: 100_000,
        max_output_bytes: 100_000_000,
        now_ms: None,
    };
    let clamped_directory_options = DirectoryHistoryPagesOptions {
        max_active_sessions: 0,
        idle_timeout_ms: 0,
        max_lifetime_ms: 0,
        page_size_default: 50,
        page_size_max: 10,
        max_commits_scanned: 100_000,
        max_output_bytes: 100_000_000,
        now_ms: None,
    };
    let clamped_pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 2).unwrap();
    let clamped_app = xref_server::router_with_workers_and_paged_histories(
        clamped_pool,
        None,
        2,
        Vec::new(),
        Some(fx.repo.clone()),
        Some(clamped_file_options),
        Some(clamped_directory_options),
    );
    let (clamped_port, clamped_server) = start_router(clamped_app).await;
    let (status, _, clamped_caps, _) = http_json(clamped_port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{clamped_caps}");
    assert_eq!(clamped_caps["limits"]["history_pages_page_size_max"], 100);
    assert_eq!(
        clamped_caps["limits"]["history_pages_page_size_default"],
        100
    );
    assert_eq!(
        clamped_caps["limits"]["history_pages_max_active_sessions"],
        1
    );
    assert_eq!(clamped_caps["limits"]["history_pages_idle_timeout_ms"], 1);
    assert_eq!(clamped_caps["limits"]["history_pages_max_lifetime_ms"], 1);
    assert_eq!(
        clamped_caps["limits"]["history_pages_commit_scan_limit"],
        256
    );
    assert_eq!(
        clamped_caps["limits"]["history_pages_output_bytes_limit"],
        262_144
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_page_size_max"],
        10
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_page_size_default"],
        10
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_max_active_sessions"],
        1
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_idle_timeout_ms"],
        1
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_max_lifetime_ms"],
        1
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_commit_scan_limit"],
        256
    );
    assert_eq!(
        clamped_caps["limits"]["directory_history_pages_output_bytes_limit"],
        262_144
    );
    let (status, _, page, _) = http_json(
        clamped_port,
        "GET",
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path=src/a.c",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["page_size"], 100);
    assert_eq!(page["max_commits_scanned"], 256);
    assert_eq!(page["max_output_bytes"], 262_144);
    let (status, _, error, _) = http_json(
        clamped_port,
        "GET",
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path=src/a.c&page_size=101",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, _, page, _) = http_json(
        clamped_port,
        "GET",
        &format!(
            "/api/v1/directory/history/pages?snapshot_id={}&path=src",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["page_size"], 10);
    let (status, _, error, _) = http_json(
        clamped_port,
        "GET",
        &format!(
            "/api/v1/directory/history/pages?snapshot_id={}&path=src&page_size=11",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    stop_router(clamped_server).await;

    // Explicit fixed diff pair + CORS.
    let new_pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 1).unwrap();
    let old_pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 1).unwrap();
    let diff_app = xref_server::router_with_workers_and_file_diff_pair(
        new_pool,
        Some(old_pool),
        None,
        1,
        vec!["http://trusted.example".to_string()],
        Some(fx.repo.clone()),
    );
    let (diff_port, diff_server) = start_router(diff_app).await;
    let (status, _, diff_caps, diff_body) =
        http_json(diff_port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{diff_caps}");
    assert_eq!(diff_caps["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(diff_caps["features"]["file_diff"], true);
    assert_eq!(diff_caps["features"]["cors"], true);
    assert_eq!(
        diff_caps["file_diff_pair"],
        json!({"old_snapshot_id": fx.gen_a, "new_snapshot_id": fx.gen_c})
    );
    assert_eq!(diff_caps["limits"]["diff_context_lines"], 3);
    assert_eq!(diff_caps["limits"]["diff_max_output_bytes"], 262_144);
    assert_eq!(diff_caps["limits"]["diff_max_lines"], 2000);
    assert_eq!(diff_caps["limits"]["diff_timeout_ms"], 5000);
    let diff_text = String::from_utf8(diff_body).unwrap();
    for forbidden in [
        fx.repo.to_string_lossy().as_ref(),
        fx.index.to_string_lossy().as_ref(),
        "trusted.example",
    ] {
        assert!(!diff_text.contains(forbidden), "leaked {forbidden}");
    }
    let diff_target = format!(
        "/api/v1/file/diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c",
        fx.gen_a, fx.gen_c
    );
    let (status, _, diff, _) = http_json(diff_port, "GET", &diff_target).await;
    assert_eq!(status, 200, "{diff}");
    assert_eq!(diff["old_snapshot_id"], fx.gen_a.as_str());
    assert_eq!(diff["new_snapshot_id"], fx.gen_c.as_str());
    assert_eq!(diff["old_commit"], fx.commit_a.as_str());
    assert_eq!(diff["new_commit"], fx.commit_c.as_str());
    assert_eq!(diff["same_blob"], false);
    assert_ne!(diff["old_blob"], diff["new_blob"]);
    for (old, new) in [
        (fx.gen_c.as_str(), fx.gen_a.as_str()),
        (fx.gen_b.as_str(), fx.gen_c.as_str()),
    ] {
        let (status, _, error, _) = http_json(
            diff_port,
            "GET",
            &format!("/api/v1/file/diff?old_snapshot_id={old}&new_snapshot_id={new}&path=src/a.c"),
        )
        .await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    }
    let (status, _, error, _) = http_json(
        diff_port,
        "GET",
        &format!(
            "/api/v1/file/diff?old_snapshot_id={}&new_snapshot_id={}&path=%ZZ",
            fx.gen_a, fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (_, _, diff_caps_again, _) = http_json(diff_port, "GET", "/api/v1/capabilities").await;
    assert_eq!(diff_caps_again, diff_caps);
    stop_router(diff_server).await;

    // Explicit symbol substring flag.
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 1).unwrap();
    let substring_app = xref_server::router_with_workers_and_symbol_name_substring(
        pool,
        None,
        1,
        Vec::new(),
        Some(fx.repo.clone()),
        true,
    );
    let (port, server) = start_router(substring_app).await;
    let (status, _, caps, _) = http_json(port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], true);
    assert_eq!(caps["symbol_name_substring"]["enabled"], true);
    assert_eq!(caps["limits"]["symbol_name_substring_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_substring_limit_max"], 100);
    assert_eq!(caps["limits"]["symbol_name_substring_max_bytes"], 4096);
    assert_eq!(caps["limits"]["symbol_name_substring_scan_rows"], 4096);
    let (status, _, result, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/symbols/name-substring?snapshot_id={}&substring=shared&limit=1",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(result["limit"], 1);
    let (status, _, error, _) = http_json(
        port,
        "GET",
        "/api/v1/symbols/name-substring?snapshot_id=wrong&substring=shared",
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/symbols/name-substring?snapshot_id={}&substring=%ZZ",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    stop_router(server).await;

    // Explicit symbol qualified flag.
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 1).unwrap();
    let qualified_app = xref_server::router_with_workers_and_symbol_name_qualified(
        pool,
        None,
        1,
        Vec::new(),
        Some(fx.repo.clone()),
        true,
    );
    let (port, server) = start_router(qualified_app).await;
    let (status, _, caps, _) = http_json(port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["symbol_name_qualified_top_k"], true);
    assert_eq!(caps["symbol_name_qualified"]["enabled"], true);
    assert_eq!(caps["limits"]["symbol_name_qualified_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_qualified_limit_max"], 100);
    assert_eq!(caps["limits"]["symbol_name_qualified_max_bytes"], 4096);
    assert_eq!(caps["limits"]["symbol_name_qualified_scan_rows"], 4096);
    let (status, _, result, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/symbols/name-qualified?snapshot_id={}&container=src/a.c&name=shared_name&limit=1",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(result["limit"], 1);
    let (status, _, error, _) = http_json(
        port,
        "GET",
        "/api/v1/symbols/name-qualified?snapshot_id=wrong&container=src/a.c&name=shared_name",
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/symbols/name-qualified?snapshot_id={}&container=%ZZ&name=shared_name",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    stop_router(server).await;

    // Explicit tree descendant flag.
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen_c, 1).unwrap();
    let tree_app = xref_server::router_with_workers_and_tree_descendants(
        pool,
        None,
        1,
        Vec::new(),
        Some(fx.repo.clone()),
        true,
    );
    let (port, server) = start_router(tree_app).await;
    let (status, _, caps, _) = http_json(port, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["tree_descendant_top_k"], true);
    assert_eq!(caps["tree_descendant"]["enabled"], true);
    assert_eq!(caps["limits"]["tree_descendant_limit_default"], 20);
    assert_eq!(caps["limits"]["tree_descendant_limit_max"], 100);
    assert_eq!(caps["limits"]["tree_descendant_max_bytes"], 4096);
    let (status, _, result, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/tree/descendants?snapshot_id={}&directory=src&limit=1",
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["snapshot_id"], fx.gen_c.as_str());
    assert_eq!(result["entries"][0]["path"], "src/sub");
    let (status, _, error, _) = http_json(
        port,
        "GET",
        "/api/v1/tree/descendants?snapshot_id=wrong&directory=src",
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/tree/descendants?snapshot_id={}&directory=%ZZ",
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    stop_router(server).await;

    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
}
