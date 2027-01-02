//! #319 HTTP contract tests for the opt-in resumable
//! `GET /api/v1/symbols/name-prefix/pages` endpoint.
//!
//! Real anonymous temporary Git A/B and committed anonymous SCIP cpp-dual A/B
//! fixtures over actual local TCP, independent unpaged SQLite identity oracle,
//! page-by-page #318 library parity, strict once-decoded query validation and
//! error priority, cursor binding/replay/page-size/empty-tail behavior, signed
//! i64 (>2^53 / i64 extremes) wire precision and high->low-ID bucket crossing,
//! dense 10k/100k same-name deep pages with real output cursors, response-size
//! cap, HEAD/no-write behavior, capabilities and legacy route regressions.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use protobuf::Message;
use rusqlite::params;
use scip::types::Index;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::{
    Searcher, SearcherPool, SymbolPrefixEntry, SymbolPrefixPage, SymbolPrefixPageOutcome,
    SymbolPrefixPageRequest, DEFAULT_SYMBOL_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_BYTES,
    MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES, SYMBOL_PREFIX_PAGE_ALGORITHM,
    SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
};
use xref_index::store::Store;

const ROUTE: &str = "/api/v1/symbols/name-prefix/pages";
const RESPONSE_BYTES_MAX: usize = 2 * 1024 * 1024;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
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

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "prefix-pages@example.test"]);
    git(root, &["config", "user.name", "Prefix Pages Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn page_uri(
    snapshot_id: Option<&str>,
    prefix: Option<&str>,
    limit: Option<&str>,
    cursor: Option<&str>,
    extra: &str,
) -> String {
    let mut parts = Vec::new();
    if let Some(pin) = snapshot_id {
        parts.push(format!("snapshot_id={}", query_encode(pin)));
    }
    if let Some(prefix) = prefix {
        parts.push(format!("prefix={}", query_encode(prefix)));
    }
    if let Some(limit) = limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(cursor) = cursor {
        parts.push(format!("cursor={}", query_encode(cursor)));
    }
    format!("{ROUTE}?{}{extra}", parts.join("&"))
}

struct TestServer {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(app: axum::Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { port, task }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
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

async fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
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

async fn get_bytes(port: u16, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    raw_http(port, "GET", path).await
}

async fn get_json(port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = get_bytes(port, path).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!("invalid JSON ({error}): {}", String::from_utf8_lossy(&body))
        })
    };
    (status, headers, value)
}

#[allow(clippy::too_many_arguments)]
fn insert_symbol(
    conn: &rusqlite::Connection,
    id: i64,
    key: &str,
    scheme: &str,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
) {
    conn.execute(
        "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
         VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, 'l1', 'exact')",
        params![id, scheme, key, lang, name, kind, container],
    )
    .unwrap();
}

fn inject_rich_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let store = Store::open_rw(&db).unwrap();
    store.conn().execute_batch("BEGIN").unwrap();
    {
        let conn = store.conn();
        for index in 0..25 {
            let (scheme, lang, kind, container) = match index {
                0 => ("scip", "c", "external", Some("ns")),
                1 => ("l1", "cpp", "method", Some("ClassDup")),
                _ => ("l1", "c", "function", None),
            };
            insert_symbol(
                conn,
                100_000 + index as i64,
                &format!("syn_dup_{index:02}"),
                scheme,
                lang,
                "dup",
                kind,
                container,
            );
        }
        let extras = [
            "alpha",
            "alpha_beta",
            "Alpha",
            "ALPHA",
            "alph",
            "alphb",
            "alpha%_lit",
            "alphaX",
            "%_literal",
            "%_next",
            "a_b",
            "a%b",
            "axb",
            "star*name",
            "starXname",
            "foo+bar",
            "foo+bar2",
            "operator++",
            "caf\u{e9}",
            "cafe\u{0301}",
            "cafeteria",
            "中文名字",
            "中文名",
            "中文 空格",
            "中文%_字面",
            "  spaces  ",
            "space name",
            "plus+name",
            "percent%lit",
            "double%",
            "double%25",
            "emoji\u{1f600}",
            "emoji\u{1f600}2",
            "emoji\u{1f601}",
            "max\u{10fffe}",
            "max\u{10ffff}",
            "max\u{10ffff}x",
            "max\u{10ffff}\u{10ffff}",
            "\u{10fffe}",
            "\u{10ffff}",
            "\u{10ffff}x",
            "\u{10ffff}\u{10ffff}",
            "reload_name",
        ];
        for (offset, name) in extras.iter().enumerate() {
            let id = 101_000 + offset as i64;
            insert_symbol(
                store.conn(),
                id,
                &format!("syn_extra_{offset:02}"),
                "l1",
                "c",
                name,
                "function",
                None,
            );
        }
        // External orphan with no symbol_locations row and empty container.
        insert_symbol(
            store.conn(),
            101_900,
            "syn_orphan",
            "scip",
            "",
            "ext_orphan",
            "external",
            None,
        );
        // Long >5000-byte names under a <=4096-byte prefix: valid page with
        // bounded cursor token, plus >2 MiB name for the fixed response cap.
        let long_a = format!("long_ok_{}", "y".repeat(5000));
        let long_b = format!("long_ok_{}", "z".repeat(5000));
        insert_symbol(
            store.conn(),
            101_910,
            "syn_long_a",
            "l1",
            "c",
            &long_a,
            "function",
            None,
        );
        insert_symbol(
            store.conn(),
            101_911,
            "syn_long_b",
            "l1",
            "c",
            &long_b,
            "function",
            None,
        );
        let huge = format!("hugecap_{}", "H".repeat(2_200_000));
        insert_symbol(
            store.conn(),
            101_912,
            "syn_huge",
            "l1",
            "c",
            &huge,
            "function",
            None,
        );
        // A second matching identity makes the oversized page Truncated with a
        // would-be next_cursor, proving 413 emits neither partial page nor cursor.
        insert_symbol(
            store.conn(),
            101_913,
            "syn_huge_next",
            "l1",
            "c",
            "hugecap_zzz",
            "function",
            None,
        );
        // Signed i64 wire precision: negative/zero/2^53+1/2^53+3/i64::MAX.
        let edge_ids = [
            i64::MIN,
            -2,
            0,
            9_007_199_254_740_993,
            9_007_199_254_740_995,
            i64::MAX,
        ];
        for (offset, id) in edge_ids.into_iter().enumerate() {
            insert_symbol(
                store.conn(),
                id,
                &format!("syn_edge_{offset}"),
                "l1",
                "c",
                "edge_ids",
                "function",
                None,
            );
        }
        // Same-name high i64 IDs followed by a lexicographically next-name
        // bucket with low IDs: continuation must cross buckets without carrying
        // the previous name's id lower bound.
        let high_base = i64::MAX - 1_000;
        for offset in 0..10 {
            insert_symbol(
                store.conn(),
                high_base + offset,
                &format!("syn_cross_high_{offset}"),
                "l1",
                "c",
                "cross_hi",
                "function",
                Some("high bucket"),
            );
        }
        for offset in 0..10 {
            insert_symbol(
                store.conn(),
                500_000 + offset,
                &format!("syn_cross_low_{offset}"),
                "l1",
                "c",
                "cross_hi_next",
                "function",
                Some("low bucket"),
            );
        }
        // A second orphan-like row with zero/negative ids under a normal name.
        insert_symbol(
            store.conn(),
            101_999,
            "syn_empty_container",
            "scip",
            "",
            "empty_container",
            "external",
            Some(""),
        );
    }
    store.conn().execute_batch("COMMIT").unwrap();
}

fn all_symbol_entries(store: &Store) -> Vec<SymbolPrefixEntry> {
    let mut stmt = store
        .conn()
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok(SymbolPrefixEntry {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                scheme: row.get(2)?,
                kind: row.get(3)?,
                lang: row.get(4)?,
                container: row.get(5)?,
            })
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

fn oracle_matching(all: &[SymbolPrefixEntry], prefix: &str) -> Vec<SymbolPrefixEntry> {
    let mut matches: Vec<SymbolPrefixEntry> = all
        .iter()
        .filter(|entry| entry.name.as_bytes().starts_with(prefix.as_bytes()))
        .cloned()
        .collect();
    matches.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    matches
}

fn entries_json(entries: &[SymbolPrefixEntry]) -> Vec<Value> {
    entries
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
        .collect()
}

fn outcome_str(outcome: SymbolPrefixPageOutcome) -> &'static str {
    match outcome {
        SymbolPrefixPageOutcome::Exhausted => "exhausted",
        SymbolPrefixPageOutcome::Truncated => "truncated",
    }
}

fn expected_library_json(page: &SymbolPrefixPage, continuation: bool) -> Value {
    let global_no_match = !continuation
        && page.outcome == SymbolPrefixPageOutcome::Exhausted
        && page.entries.is_empty();
    json!({
        "snapshot_id": &page.snapshot_id,
        "prefix": &page.prefix,
        "limit": page.limit,
        "continuation": continuation,
        "entries": entries_json(&page.entries),
        "outcome": outcome_str(page.outcome),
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

fn assert_page_shape_and_work(page: &Value, limit: usize, continuation: bool, label: &str) {
    let top_keys: BTreeSet<&str> = [
        "snapshot_id",
        "prefix",
        "limit",
        "continuation",
        "entries",
        "outcome",
        "next_cursor",
        "global_no_match",
        "work",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        page.as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        top_keys,
        "{label}"
    );
    assert_eq!(page["limit"], limit, "{label}");
    assert_eq!(page["continuation"], continuation, "{label}");
    let entries = page["entries"].as_array().unwrap();
    let outcome = page["outcome"].as_str().unwrap();
    let next_cursor = &page["next_cursor"];
    let expected_truncated = outcome == "truncated";
    match outcome {
        "truncated" => {
            assert_eq!(entries.len(), limit, "{label}");
            assert!(next_cursor.is_string(), "{label}");
        }
        "exhausted" => {
            assert!(entries.len() <= limit, "{label}");
            assert!(next_cursor.is_null(), "{label}");
        }
        other => panic!("unexpected outcome {other:?} in {label}"),
    }
    assert_eq!(next_cursor.is_string(), expected_truncated, "{label}");
    if let Some(token) = next_cursor.as_str() {
        assert!(token.is_ascii(), "{label}");
        assert!(!token.is_empty(), "{label}");
        assert!(
            token.len() <= MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES,
            "{label}"
        );
        assert!(token.starts_with("spp1."), "{label}");
    }
    let expected_global_no_match = !continuation && outcome == "exhausted" && entries.is_empty();
    assert_eq!(page["global_no_match"], expected_global_no_match, "{label}");

    let work = page["work"].as_object().unwrap();
    let work_keys: BTreeSet<&str> = [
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
    ]
    .into_iter()
    .collect();
    assert_eq!(
        work.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        work_keys,
        "{label}"
    );
    assert_eq!(work["algorithm"], SYMBOL_PREFIX_PAGE_ALGORITHM, "{label}");
    assert_eq!(
        work["cursor_version"], SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
        "{label}"
    );
    assert_eq!(work["limit"], limit, "{label}");
    assert_eq!(work["continuation"], continuation, "{label}");
    assert_eq!(work["entries_returned"], entries.len(), "{label}");
    let candidate = work["candidate_rows_accessed"].as_u64().unwrap() as usize;
    assert_eq!(
        candidate,
        entries.len() + usize::from(expected_truncated),
        "{label}"
    );
    assert!(candidate <= limit + 1, "{label}");
    let same_rows = work["same_name_rows_accessed"].as_u64().unwrap() as usize;
    let range_rows = work["range_rows_accessed"].as_u64().unwrap() as usize;
    assert_eq!(same_rows + range_rows, candidate, "{label}");
    assert!(same_rows <= limit + 1, "{label}");
    assert!(range_rows <= limit + 1, "{label}");
    let key_steps = work["cursor_key_lookup_sqlite_vm_steps"].as_u64().unwrap();
    let same_steps = work["same_name_sqlite_vm_steps"].as_u64().unwrap();
    let range_steps = work["range_sqlite_vm_steps"].as_u64().unwrap();
    let total_steps = work["sqlite_vm_steps"].as_u64().unwrap();
    assert_eq!(total_steps, key_steps + same_steps + range_steps, "{label}");
    assert!(total_steps > 0, "{label}");
    if continuation {
        assert_eq!(work["cursor_key_lookup_probes"], 1, "{label}");
        assert_eq!(work["cursor_key_lookup_rows_accessed"], 1, "{label}");
        assert!(key_steps > 0, "{label}");
        assert_eq!(work["same_name_seek_probes"], 1, "{label}");
        assert!(same_steps > 0, "{label}");
        let range_probes = work["range_seek_probes"].as_u64().unwrap();
        let expected_range = u64::from(!(expected_truncated && same_rows == limit + 1));
        assert_eq!(range_probes, expected_range, "{label}");
    } else {
        assert_eq!(work["cursor_key_lookup_probes"], 0, "{label}");
        assert_eq!(work["cursor_key_lookup_rows_accessed"], 0, "{label}");
        assert_eq!(key_steps, 0, "{label}");
        assert_eq!(work["same_name_seek_probes"], 0, "{label}");
        assert_eq!(same_rows, 0, "{label}");
        assert_eq!(same_steps, 0, "{label}");
        assert_eq!(work["range_seek_probes"], 1, "{label}");
        assert_eq!(range_rows, candidate, "{label}");
    }
    if work["range_seek_probes"] == 0 {
        assert_eq!(range_rows, 0, "{label}");
        assert_eq!(range_steps, 0, "{label}");
    } else {
        assert!(range_steps > 0, "{label}");
    }
}

async fn assert_http_matches_library(
    port: u16,
    searcher: &Searcher,
    snapshot: &str,
    prefix: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
    label: &str,
) -> Value {
    let requested_limit = limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
    let request = SymbolPrefixPageRequest {
        limit: requested_limit,
        cursor: cursor.map(str::to_string),
    };
    let page = searcher
        .symbol_name_prefix_page(snapshot, prefix, request)
        .unwrap_or_else(|error| panic!("{label}: library oracle failed: {error}"));
    let expected = expected_library_json(&page, cursor.is_some());
    let uri = page_uri(
        Some(snapshot),
        Some(prefix),
        limit.map(|value| value.to_string()).as_deref(),
        cursor,
        "",
    );
    let (status, headers, bytes) = get_bytes(port, &uri).await;
    assert_eq!(status, 200, "{label}: {}", String::from_utf8_lossy(&bytes));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json"),
        "{label}"
    );
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body, expected, "{label}: HTTP vs #318 library oracle");
    assert_eq!(
        bytes,
        serde_json::to_vec(&expected).unwrap(),
        "{label}: exact serialized bytes"
    );
    assert_page_shape_and_work(&body, requested_limit, cursor.is_some(), label);
    body
}

async fn traverse_http(
    port: u16,
    searcher: &Searcher,
    snapshot: &str,
    all: &[SymbolPrefixEntry],
    prefix: &str,
    limit: usize,
    label: &str,
) -> Vec<Value> {
    let oracle = oracle_matching(all, prefix);
    let mut collected = Vec::with_capacity(oracle.len());
    let mut cursor: Option<String> = None;
    let mut seen_cursors = HashSet::new();
    let mut previous_last: Option<(Vec<u8>, i64)> = None;
    let mut pages = Vec::new();
    loop {
        assert!(pages.len() < 3000, "{label}: page loop runaway");
        let page = assert_http_matches_library(
            port,
            searcher,
            snapshot,
            prefix,
            Some(limit),
            cursor.as_deref(),
            label,
        )
        .await;
        let start = collected.len();
        let remaining = oracle.len() - collected.len();
        let expected_len = remaining.min(limit);
        let expected_truncated = remaining > limit;
        assert_eq!(
            page["entries"],
            Value::Array(entries_json(&oracle[start..start + expected_len])),
            "{label}: independent SQLite oracle prefix={prefix:?} page={}",
            pages.len()
        );
        assert_eq!(
            page["outcome"],
            if expected_truncated {
                "truncated"
            } else {
                "exhausted"
            },
            "{label}"
        );
        if let Some(last) = page["entries"].as_array().unwrap().last() {
            assert_eq!(last["name"], last["name"].as_str().unwrap());
            let last_name = last["name"].as_str().unwrap().as_bytes().to_vec();
            let last_id = last["symbol_id"].as_i64().unwrap();
            if let Some((previous_name, previous_id)) = &previous_last {
                let ordering = previous_name
                    .cmp(&last_name)
                    .then(previous_id.cmp(&last_id));
                assert_eq!(
                    ordering,
                    std::cmp::Ordering::Less,
                    "{label}: page boundary key must strictly advance"
                );
            }
            previous_last = Some((last_name, last_id));
        }
        for pair in page["entries"].as_array().unwrap().windows(2) {
            let a_name = pair[0]["name"].as_str().unwrap().as_bytes();
            let b_name = pair[1]["name"].as_str().unwrap().as_bytes();
            let a_id = pair[0]["symbol_id"].as_i64().unwrap();
            let b_id = pair[1]["symbol_id"].as_i64().unwrap();
            assert_eq!(
                a_name.cmp(b_name).then(a_id.cmp(&b_id)),
                std::cmp::Ordering::Less,
                "{label}: entries must strictly increase by (name bytes, symbol_id)"
            );
            assert_ne!(a_id, b_id, "{label}: duplicate symbol_id in page");
        }
        if let Some(token) = page["next_cursor"].as_str() {
            if let Some(input) = cursor.as_deref() {
                assert_ne!(
                    input, token,
                    "{label}: next_cursor must not echo input cursor"
                );
            }
            assert!(
                seen_cursors.insert(token.to_string()),
                "{label}: cursor cycle"
            );
        }
        collected.extend_from_slice(&oracle[start..start + expected_len]);
        pages.push(page.clone());
        if expected_truncated {
            cursor = page["next_cursor"].as_str().map(str::to_string);
            assert!(cursor.is_some(), "{label}");
        } else {
            assert!(page["next_cursor"].is_null(), "{label}");
            break;
        }
    }
    assert_eq!(collected, oracle, "{label}: full traversal vs oracle");
    pages
}

async fn assert_typed_error(
    port: u16,
    target: &str,
    expected_status: u16,
    expected_code: &str,
    label: &str,
) -> Value {
    let (status, headers, bytes) = get_bytes(port, target).await;
    assert_eq!(
        status,
        expected_status,
        "{label}: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json"),
        "{label}"
    );
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        ["code", "error", "retryable"]
            .into_iter()
            .collect::<BTreeSet<_>>(),
        "{label}: closed error envelope"
    );
    assert_eq!(body["code"], expected_code, "{label}: {body}");
    assert_eq!(body["retryable"], false, "{label}: {body}");
    assert!(!body["error"].as_str().unwrap().is_empty(), "{label}");
    body
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::new();
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn forge_cursor_raw_parts(
    pin_hex: &str,
    prefix_hash_hex: &str,
    sort_code: &str,
    id_field: &str,
    name_hash_hex: &str,
) -> String {
    let payload =
        format!("spp1.{pin_hex}.{prefix_hash_hex}.{sort_code}.{id_field}.{name_hash_hex}");
    let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    format!("{payload}.{checksum}")
}

fn forge_cursor(snapshot: &str, prefix: &str, id: i64, name: &str) -> String {
    forge_cursor_raw_parts(
        &encode_hex(snapshot.as_bytes()),
        blake3::hash(prefix.as_bytes()).to_hex().as_ref(),
        "nid1",
        &id.to_string(),
        blake3::hash(name.as_bytes()).to_hex().as_ref(),
    )
}

fn generation_dirs(index: &Path) -> BTreeSet<String> {
    fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

struct HttpFixture {
    _base: tempfile::TempDir,
    root: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    searcher_a: Searcher,
    searcher_b: Searcher,
    all_a: Vec<SymbolPrefixEntry>,
    all_b: Vec<SymbolPrefixEntry>,
    current_before: Vec<u8>,
    generations_before: BTreeSet<String>,
}

fn build_http_fixture() -> HttpFixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("repo");
    let index = base.path().join("index");
    init_git_repo(&root);
    write(
        &root,
        "src/a.c",
        "int page_alpha_keep(void) { return 1; }\nint page_alpha_old(void) { return 2; }\n",
    );
    write(
        &root,
        "src/b.c",
        "int page_alpha_remove(void) { return 3; }\n",
    );
    write(
        &root,
        "src/c.c",
        "int Alpha_case(void) { return 4; }\nint page_alpha_extra(void) { return 5; }\n",
    );
    for offset in 0..5 {
        write(
            &root,
            &format!("src/dup_{offset}.c"),
            &format!("int page_alpha_dup(void) {{ return {offset}; }}\n"),
        );
    }
    commit_all(&root, "http pages A");
    let gen_a = build_index(&IndexOptions::new(&root, &index))
        .unwrap()
        .generation;
    let searcher_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let all_a = all_symbol_entries(searcher_a.store());

    write(
        &root,
        "src/a.c",
        "int page_alpha_new(void) { return 1; }\nint page_alpha_keep(void) { return 2; }\n",
    );
    write(&root, "src/b.c", "int beta_only(void) { return 3; }\n");
    write(
        &root,
        "src/c.c",
        "int Alpha_case(void) { return 4; }\nint page_alpha_extra(void) { return 5; }\nint page_alpha_added(void) { return 6; }\n",
    );
    write(
        &root,
        "src/dup_5.c",
        "int page_alpha_dup(void) { return 5; }\n",
    );
    commit_all(&root, "http pages B");
    let gen_b = build_index(&IndexOptions::new(&root, &index))
        .unwrap()
        .generation;
    assert_ne!(gen_a, gen_b);
    inject_rich_symbols(&index, &gen_b);
    let searcher_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let all_b = all_symbol_entries(searcher_b.store());
    // Dirty live worktree after B: fixed A/B must not leak it.
    write(
        &root,
        "src/dirty.c",
        "int page_alpha_dirty(void) { return 9; }\n",
    );
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let generations_before = generation_dirs(&index);
    HttpFixture {
        _base: base,
        root,
        index,
        gen_a,
        gen_b,
        searcher_a,
        searcher_b,
        all_a,
        all_b,
        current_before,
        generations_before,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_name_prefix_pages_http_real_git_oracle_contract_errors_and_legacy_regression() {
    let fixture = build_http_fixture();
    let pool_b = SearcherPool::open_generation(&fixture.index, &fixture.gen_b, 4).unwrap();
    let app_b = xref_server::router_with_workers(pool_b, None, 4, Vec::new());
    let server_b = TestServer::start(app_b).await;
    let pool_a = SearcherPool::open_generation(&fixture.index, &fixture.gen_a, 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let server_a = TestServer::start(app_a).await;

    // Capabilities: new endpoint/feature/detail; existing limits unchanged.
    let (status, headers, caps) = get_json(server_b.port, "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints.iter().any(|endpoint| endpoint == ROUTE));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert_eq!(endpoints.len(), 37);
    assert_eq!(caps["features"].as_object().unwrap().len(), 35);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_name_prefix_pages"], true);
    assert_eq!(
        caps["limits"]["symbol_name_prefix_limit_default"],
        DEFAULT_SYMBOL_PREFIX_LIMIT
    );
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_max"], 100);
    let detail = &caps["symbol_name_prefix_pages"];
    assert_eq!(detail["enabled"], true);
    assert_eq!(detail["endpoint"], ROUTE);
    assert_eq!(detail["http_only_opt_in"], true);
    assert_eq!(detail["retained_router_supported"], false);
    assert_eq!(detail["limit_default"], 20);
    assert_eq!(detail["limit_max"], 100);
    assert_eq!(detail["prefix_max_bytes"], MAX_SYMBOL_PREFIX_BYTES);
    assert_eq!(
        detail["cursor_max_bytes"],
        MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES
    );
    assert_eq!(detail["cursor_version"], SYMBOL_PREFIX_PAGE_CURSOR_VERSION);
    assert_eq!(detail["response_bytes_max"], RESPONSE_BYTES_MAX);
    assert_eq!(detail["outcomes"], json!(["exhausted", "truncated"]));
    assert_eq!(
        detail["cursor_binding"],
        json!([
            "snapshot_id",
            "prefix",
            "sort_order",
            "last_key",
            "cursor_version"
        ])
    );
    assert_eq!(detail["candidate_rows_max_formula"], "limit+1");
    assert_eq!(detail["work_fields"].as_array().unwrap().len(), 16);
    assert!(detail["limitation"].as_str().unwrap().contains("retained"));

    // Full rich traversal at limits 1/7/100/default against #318 library and
    // independent SQLite oracle (Unicode, NFC/NFD, punctuation, boundaries,
    // same-name identities, NULL/empty container, signed i64 IDs).
    let prefixes = [
        "dup",
        "page_alpha",
        "alpha",
        "alph",
        "alphb",
        "caf\u{e9}",
        "cafe\u{0301}",
        "cafe",
        "中文",
        "中文名",
        "emoji\u{1f600}",
        "emoji\u{1f601}",
        "emoji",
        "max\u{10fffe}",
        "max\u{10ffff}",
        "max\u{10ffff}\u{10ffff}",
        "\u{10fffe}",
        "\u{10ffff}",
        "\u{10ffff}x",
        "\u{10ffff}\u{10ffff}",
        "%_",
        "a_b",
        "a%b",
        "star*",
        "  spaces  ",
        "space name",
        "plus+name",
        "percent%",
        "double%",
        "double%25",
        "reload",
        "ext_orphan",
        "empty_container",
        "no_such_prefix",
        "cross_hi",
        "edge_ids",
        "long_ok_",
    ];
    for prefix in prefixes {
        for limit in [None, Some(1), Some(7), Some(20), Some(100)] {
            traverse_http(
                server_b.port,
                &fixture.searcher_b,
                &fixture.gen_b,
                &fixture.all_b,
                prefix,
                limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT),
                &format!("rich prefix={prefix:?} limit={limit:?}"),
            )
            .await;
        }
    }

    // Rich page exact default/values and 4096-byte prefix boundary (ASCII and
    // multi-byte legal; 4097/NUL/empty typed 400).
    let dup_default = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        None,
        None,
        "dup default",
    )
    .await;
    assert_eq!(dup_default["limit"], 20);
    assert_eq!(dup_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(dup_default["outcome"], "truncated");
    assert_eq!(dup_default["global_no_match"], false);

    let ascii_4096 = "x".repeat(MAX_SYMBOL_PREFIX_BYTES);
    let multibyte_4096 = format!("{}a", "中".repeat(1365));
    assert_eq!(multibyte_4096.len(), MAX_SYMBOL_PREFIX_BYTES);
    for prefix in [ascii_4096.as_str(), multibyte_4096.as_str()] {
        let page = assert_http_matches_library(
            server_b.port,
            &fixture.searcher_b,
            &fixture.gen_b,
            prefix,
            Some(10),
            None,
            "4096 boundary",
        )
        .await;
        assert_eq!(page["outcome"], "exhausted");
    }
    assert_typed_error(
        server_b.port,
        &page_uri(
            Some(&fixture.gen_b),
            Some(&"x".repeat(4097)),
            None,
            None,
            "",
        ),
        400,
        "bad_request",
        "4097 prefix",
    )
    .await;
    assert_typed_error(
        server_b.port,
        &format!("{ROUTE}?snapshot_id={}&prefix=a%00b", fixture.gen_b),
        400,
        "bad_request",
        "NUL prefix",
    )
    .await;

    // Signed i64 wire precision: raw JSON contains exact i64 decimal strings
    // for |ID| > 2^53, i64::MIN/MAX, negative/zero; parsed values exact; high-ID
    // same-name bucket followed by low-ID successor bucket crosses K/K+1
    // correctly under real output cursors.
    let edge_page = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "edge_ids",
        Some(100),
        None,
        "edge i64 ids",
    )
    .await;
    let edge_entries = edge_page["entries"].as_array().unwrap();
    assert_eq!(edge_entries.len(), 6);
    let edge_ids: Vec<i64> = edge_entries
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert_eq!(
        edge_ids,
        vec![
            i64::MIN,
            -2,
            0,
            9_007_199_254_740_993,
            9_007_199_254_740_995,
            i64::MAX
        ]
    );
    let edge_uri = page_uri(
        Some(&fixture.gen_b),
        Some("edge_ids"),
        Some("100"),
        None,
        "",
    );
    let (status, _, edge_body) = get_bytes(server_b.port, &edge_uri).await;
    assert_eq!(status, 200);
    let edge_text = String::from_utf8(edge_body).unwrap();
    for id in &edge_ids {
        assert!(
            edge_text.contains(&format!("\"symbol_id\":{id}")),
            "raw body must preserve exact signed i64 decimal {id}: {edge_text:?}"
        );
    }

    let cross_pages = traverse_http(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        &fixture.all_b,
        "cross_hi",
        7,
        "cross high->low bucket",
    )
    .await;
    assert_eq!(cross_pages.len(), 3);
    let high_ids: Vec<i64> = cross_pages[0]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert_eq!(high_ids.len(), 7);
    assert!(high_ids.iter().all(|id| *id > 9_007_199_254_740_992));
    let page2 = cross_pages[1]["entries"].as_array().unwrap();
    assert_eq!(page2.len(), 7);
    let page2_names: Vec<&str> = page2
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        page2_names,
        vec![
            "cross_hi",
            "cross_hi",
            "cross_hi",
            "cross_hi_next",
            "cross_hi_next",
            "cross_hi_next",
            "cross_hi_next"
        ]
    );
    let page2_ids: Vec<i64> = page2
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert!(page2_ids[..3].iter().all(|id| *id > 9_007_199_254_740_992));
    assert!(page2_ids[3..]
        .iter()
        .all(|id| *id >= 500_000 && *id < 500_010));
    assert_eq!(cross_pages[1]["outcome"], "truncated");
    assert_eq!(cross_pages[1]["work"]["candidate_rows_accessed"], 8);
    assert_eq!(cross_pages[1]["work"]["same_name_rows_accessed"], 3);
    assert_eq!(cross_pages[1]["work"]["range_rows_accessed"], 5);
    assert_eq!(cross_pages[2]["outcome"], "exhausted");
    assert_eq!(cross_pages[2]["entries"].as_array().unwrap().len(), 6);
    assert!(cross_pages[2]["next_cursor"].is_null());

    // Long name (>5000 bytes) returns a bounded ASCII cursor and continues.
    let long_first = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "long_ok_",
        Some(1),
        None,
        "long name first",
    )
    .await;
    assert_eq!(long_first["outcome"], "truncated");
    let long_cursor = long_first["next_cursor"].as_str().unwrap();
    assert!(long_cursor.is_ascii());
    assert!(long_cursor.len() <= MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES);
    assert_eq!(
        long_first["entries"][0]["name"].as_str().unwrap().len(),
        "long_ok_".len() + 5000
    );
    let long_second = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "long_ok_",
        Some(1),
        Some(long_cursor),
        "long name second",
    )
    .await;
    assert_eq!(long_second["outcome"], "exhausted");
    assert_eq!(long_second["work"]["cursor_key_lookup_rows_accessed"], 1);

    // 2 MiB response cap: huge matching name yields typed 413 sanitized error
    // envelope only (no partial entries/work/next_cursor); subsequent normal
    // request is unaffected.
    let huge_uri = page_uri(Some(&fixture.gen_b), Some("hugecap_"), Some("1"), None, "");
    let huge_error = assert_typed_error(
        server_b.port,
        &huge_uri,
        413,
        "response_too_large",
        "response cap",
    )
    .await;
    assert!(huge_error["error"]
        .as_str()
        .unwrap()
        .contains("fixed limit of 2097152 bytes"));
    assert_eq!(
        assert_http_matches_library(
            server_b.port,
            &fixture.searcher_b,
            &fixture.gen_b,
            "dup",
            Some(1),
            None,
            "after cap error",
        )
        .await["outcome"],
        "truncated"
    );

    // Cursor replay, page-size changes, empty tail vs first-page no-match and
    // validation priority.
    let first_limit7 = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        Some(7),
        None,
        "dup first limit7",
    )
    .await;
    let cursor7 = first_limit7["next_cursor"].as_str().unwrap().to_string();
    let second7 = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        Some(7),
        Some(&cursor7),
        "dup second limit7",
    )
    .await;
    let replay7 = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        Some(7),
        Some(&cursor7),
        "dup replay limit7",
    )
    .await;
    assert_eq!(second7, replay7);
    let smaller = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        Some(5),
        Some(&cursor7),
        "dup page size 5 same cursor",
    )
    .await;
    assert_eq!(smaller["limit"], 5);
    assert_eq!(smaller["entries"].as_array().unwrap().len(), 5);
    assert_ne!(smaller["next_cursor"].as_str().unwrap(), cursor7);
    let larger_default = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        None,
        Some(&cursor7),
        "dup default page size same cursor",
    )
    .await;
    assert_eq!(larger_default["limit"], 20);
    assert_eq!(larger_default["outcome"], "exhausted");
    assert!(larger_default["next_cursor"].is_null());
    // Replaying old cursor after later pages still returns the same page.
    assert_eq!(
        assert_http_matches_library(
            server_b.port,
            &fixture.searcher_b,
            &fixture.gen_b,
            "dup",
            Some(7),
            Some(&cursor7),
            "dup replay after progress",
        )
        .await,
        second7
    );

    let oracle_dup = oracle_matching(&fixture.all_b, "dup");
    let last_dup = oracle_dup.last().unwrap();
    let tail_token = forge_cursor(&fixture.gen_b, "dup", last_dup.symbol_id, &last_dup.name);
    let tail = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "dup",
        Some(7),
        Some(&tail_token),
        "empty continuation tail",
    )
    .await;
    assert_eq!(tail["continuation"], true);
    assert_eq!(tail["outcome"], "exhausted");
    assert!(tail["entries"].as_array().unwrap().is_empty());
    assert!(tail["next_cursor"].is_null());
    assert_eq!(tail["global_no_match"], false);
    let empty_first = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "no_such_prefix",
        None,
        None,
        "empty first page",
    )
    .await;
    assert_eq!(empty_first["continuation"], false);
    assert_eq!(empty_first["outcome"], "exhausted");
    assert_eq!(empty_first["global_no_match"], true);
    assert!(empty_first["next_cursor"].is_null());

    // Strict raw query syntax/unknown/duplicate/encoded variants/malformed
    // percent/invalid UTF-8 are 400 before pin and admission.
    for (label, uri) in [
        (
            "unknown offset",
            format!("{ROUTE}?snapshot_id={}&prefix=dup&offset=1", fixture.gen_b),
        ),
        (
            "unknown mount",
            format!("{ROUTE}?snapshot_id={}&prefix=dup&mount=x", fixture.gen_b),
        ),
        (
            "unknown page_size",
            format!(
                "{ROUTE}?snapshot_id={}&prefix=dup&page_size=1",
                fixture.gen_b
            ),
        ),
        (
            "unknown encoded offset",
            format!("{ROUTE}?snapshot_id={}&prefix=dup&%6ffset=1", fixture.gen_b),
        ),
        (
            "duplicate prefix encoded",
            format!(
                "{ROUTE}?snapshot_id={}&prefix=dup&%70refix=dup",
                fixture.gen_b
            ),
        ),
        (
            "duplicate snapshot encoded",
            format!(
                "{ROUTE}?snapshot_id={}&snapshot%5Fid={}&prefix=dup",
                fixture.gen_b, fixture.gen_b
            ),
        ),
        (
            "malformed percent key",
            format!("{ROUTE}?snapshot_id={}&prefix=dup&%ZZ=1", fixture.gen_b),
        ),
        (
            "malformed percent value",
            format!("{ROUTE}?snapshot_id={}&prefix=%ZZ", fixture.gen_b),
        ),
        (
            "truncated percent value",
            format!("{ROUTE}?snapshot_id={}&prefix=%2", fixture.gen_b),
        ),
        (
            "invalid utf8 value",
            format!("{ROUTE}?snapshot_id={}&prefix=%FF", fixture.gen_b),
        ),
        (
            "invalid utf8 key",
            format!("{ROUTE}?snapshot_id={}&prefix=dup&%FF=1", fixture.gen_b),
        ),
        (
            "malformed percent wrong pin",
            format!("{ROUTE}?snapshot_id=wrong&prefix=%ZZ"),
        ),
    ] {
        assert_typed_error(server_b.port, &uri, 400, "bad_request", label).await;
    }

    // Pin presence/priority: missing/empty pin 400; any non-empty wrong pin 409
    // before limit/prefix/cursor semantics; leading/trailing whitespace and
    // CURRENT are not trimmed or resolved.
    assert_typed_error(
        server_b.port,
        &format!("{ROUTE}?prefix=dup&limit=0&cursor=bad"),
        400,
        "bad_request",
        "missing pin before others",
    )
    .await;
    assert_typed_error(
        server_b.port,
        &format!("{ROUTE}?snapshot_id=&prefix=dup&limit=0&cursor=bad"),
        400,
        "bad_request",
        "empty pin before others",
    )
    .await;
    for wrong in [
        "wrong-pin".to_string(),
        "CURRENT".to_string(),
        format!(" {}", fixture.gen_b),
        format!("{} ", fixture.gen_b),
        fixture.gen_a.clone(),
    ] {
        let uri = page_uri(Some(&wrong), Some(""), Some("0"), Some("bad"), "");
        let error = assert_typed_error(
            server_b.port,
            &uri,
            409,
            "snapshot_mismatch",
            "wrong pin before limit/prefix/cursor",
        )
        .await;
        assert!(
            !error["error"].as_str().unwrap().contains("cursor"),
            "request snapshot pin mismatch must be distinct from cursor pin mismatch: {error}"
        );
    }

    // Limit strict decimal 1..=100 default 20, leading zeros numeric, never
    // clamp; invalid limit 400 before prefix/cursor.
    for (label, limit) in [
        ("zero", "0"),
        ("101", "101"),
        ("negative", "-1"),
        ("plus", "+1"),
        ("fraction", "1.0"),
        ("exponent", "1e2"),
        ("empty", ""),
        ("space", "%201"),
        ("fullwidth", "%EF%BC%91"),
        ("overflow", "999999999999999999999999999999"),
    ] {
        let uri = page_uri(
            Some(&fixture.gen_b),
            Some(""),
            Some(limit),
            Some("bad-cursor"),
            "",
        );
        assert_typed_error(server_b.port, &uri, 400, "bad_request", label).await;
    }
    for (label, limit_raw, expected_limit) in [
        ("leading zeros", "00020", 20),
        (
            "long zero padded",
            "00000000000000000000000000000000000000000000000000000000000000000020",
            20,
        ),
        ("one", "1", 1),
        ("seven", "7", 7),
        ("hundred", "100", 100),
    ] {
        let uri = page_uri(Some(&fixture.gen_b), Some("dup"), Some(limit_raw), None, "");
        let (status, _, body) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 200, "{label}: {body}");
        assert_eq!(body["limit"], expected_limit, "{label}");
        assert_page_shape_and_work(&body, expected_limit, false, label);
    }

    // Prefix missing/empty/NUL/overlong is 400 before cursor; valid encoded
    // literal percent/plus/space/NFC/NFD roundtrip is handled by traversal.
    for (label, uri) in [
        (
            "missing prefix",
            format!("{ROUTE}?snapshot_id={}&limit=7&cursor=bad", fixture.gen_b),
        ),
        (
            "empty prefix",
            format!(
                "{ROUTE}?snapshot_id={}&prefix=&limit=7&cursor=bad",
                fixture.gen_b
            ),
        ),
        (
            "NUL prefix before cursor",
            format!(
                "{ROUTE}?snapshot_id={}&prefix=a%00b&limit=7&cursor=bad",
                fixture.gen_b
            ),
        ),
        (
            "overlong prefix before cursor",
            format!(
                "{ROUTE}?snapshot_id={}&prefix={}&limit=7&cursor=bad",
                fixture.gen_b,
                "x".repeat(4097)
            ),
        ),
    ] {
        assert_typed_error(server_b.port, &uri, 400, "bad_request", label).await;
    }
    // Raw form decoding once: '+' becomes space, %2B/plus and %25 percent,
    // %2525 leaves literal %25 (no second decode).
    let raw_space = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "space name",
        Some(10),
        None,
        "space name library",
    )
    .await;
    assert!(!raw_space["entries"].as_array().unwrap().is_empty());
    let raw_form_uri = format!(
        "{ROUTE}?snapshot_id={}&prefix=space+name&limit=10",
        fixture.gen_b
    );
    let (status, _, raw_form_body) = get_json(server_b.port, &raw_form_uri).await;
    assert_eq!(status, 200, "{raw_form_body}");
    assert_eq!(raw_form_body, raw_space);
    let plus_form_uri = format!(
        "{ROUTE}?snapshot_id={}&prefix=plus%2Bname&limit=10",
        fixture.gen_b
    );
    let (status, _, plus_body) = get_json(server_b.port, &plus_form_uri).await;
    assert_eq!(status, 200, "{plus_body}");
    assert_eq!(plus_body["prefix"], "plus+name");
    let double_pct_uri = format!(
        "{ROUTE}?snapshot_id={}&prefix=double%2525&limit=10",
        fixture.gen_b
    );
    let (status, _, double_pct_body) = get_json(server_b.port, &double_pct_uri).await;
    assert_eq!(status, 200, "{double_pct_body}");
    assert_eq!(double_pct_body["prefix"], "double%25");
    assert_eq!(
        double_pct_body["entries"][0]["name"], "double%25",
        "percent/form decoding must happen exactly once"
    );

    // Cursor errors: empty/malformed/checksum/oversized -> 400 invalid_cursor;
    // version -> 400 unsupported_cursor_version; cursor cross-pin -> 409
    // snapshot_mismatch (cursor message); cross-prefix -> 409
    // cursor_prefix_mismatch; valid-checksum invalid keys -> 400 invalid_cursor.
    let dup_token = cursor7.clone();
    assert_typed_error(
        server_b.port,
        &page_uri(Some(&fixture.gen_b), Some("dup"), Some("7"), Some(""), ""),
        400,
        "invalid_cursor",
        "empty cursor",
    )
    .await;
    let mut tampered = dup_token.clone();
    let last_char = tampered.pop().unwrap();
    tampered.push(if last_char == '0' { '1' } else { '0' });
    for (label, bad_cursor) in [
        ("malformed", "not-a-cursor".to_string()),
        ("tampered checksum", tampered),
        ("oversized", "spp1.".to_string() + &"0".repeat(4096)),
        (
            "valid checksum nonexistent id",
            forge_cursor(&fixture.gen_b, "dup", 9_999_999_999, "dup"),
        ),
        (
            "valid checksum wrong name hash",
            forge_cursor(&fixture.gen_b, "dup", 100_000, "wrong-name"),
        ),
        (
            "valid checksum key outside prefix",
            forge_cursor(&fixture.gen_b, "dup", 101_000, "alpha"),
        ),
        (
            "valid checksum bad canonical id",
            forge_cursor_raw_parts(
                &encode_hex(fixture.gen_b.as_bytes()),
                blake3::hash(b"dup").to_hex().as_ref(),
                "nid1",
                "007",
                &"0".repeat(64),
            ),
        ),
        (
            "valid checksum bad sort",
            forge_cursor_raw_parts(
                &encode_hex(fixture.gen_b.as_bytes()),
                blake3::hash(b"dup").to_hex().as_ref(),
                "nid2",
                "100000",
                blake3::hash(b"dup").to_hex().as_ref(),
            ),
        ),
    ] {
        let uri = page_uri(
            Some(&fixture.gen_b),
            Some("dup"),
            Some("7"),
            Some(&bad_cursor),
            "",
        );
        assert_typed_error(server_b.port, &uri, 400, "invalid_cursor", label).await;
    }
    let wrong_version = format!("spp2{}", &dup_token[4..]);
    assert_typed_error(
        server_b.port,
        &page_uri(
            Some(&fixture.gen_b),
            Some("dup"),
            Some("7"),
            Some(&wrong_version),
            "",
        ),
        400,
        "unsupported_cursor_version",
        "cursor version",
    )
    .await;
    let cross_prefix_error = assert_typed_error(
        server_b.port,
        &page_uri(
            Some(&fixture.gen_b),
            Some("alpha"),
            Some("7"),
            Some(&dup_token),
            "",
        ),
        409,
        "cursor_prefix_mismatch",
        "cursor prefix mismatch",
    )
    .await;
    assert!(cross_prefix_error["error"]
        .as_str()
        .unwrap()
        .contains("different literal prefix"));

    // Real Git A/B: server A pinned gen_a and default B. Old A stays fixed after
    // B published; old pin/cursor never re-pin or fall back; dirty worktree is
    // not visible; existing routes/schema remain unchanged.
    let a_before = assert_http_matches_library(
        server_a.port,
        &fixture.searcher_a,
        &fixture.gen_a,
        "page_alpha",
        Some(1),
        None,
        "git A initial",
    )
    .await;
    let a_traverse = traverse_http(
        server_a.port,
        &fixture.searcher_a,
        &fixture.gen_a,
        &fixture.all_a,
        "page_alpha",
        1,
        "git A full traversal",
    )
    .await;
    assert!(a_traverse.len() > 1);
    let a_token = a_before["next_cursor"].as_str().unwrap().to_string();
    assert_eq!(
        assert_http_matches_library(
            server_a.port,
            &fixture.searcher_a,
            &fixture.gen_a,
            "page_alpha",
            Some(1),
            Some(&a_token),
            "git A replay after B",
        )
        .await,
        assert_http_matches_library(
            server_a.port,
            &fixture.searcher_a,
            &fixture.gen_a,
            "page_alpha",
            Some(1),
            Some(&a_token),
            "git A second page",
        )
        .await
    );
    let b_traverse = traverse_http(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        &fixture.all_b,
        "page_alpha",
        7,
        "git B full traversal",
    )
    .await;
    assert!(b_traverse.len() >= 2);
    // Wrong pinned generation / old cursor on B.
    let b_wrong_pin = assert_typed_error(
        server_b.port,
        &page_uri(Some(&fixture.gen_a), Some("page_alpha"), None, None, ""),
        409,
        "snapshot_mismatch",
        "git B old pin",
    )
    .await;
    assert!(!b_wrong_pin["error"].as_str().unwrap().contains("cursor"));
    let b_cursor_pin = assert_typed_error(
        server_b.port,
        &page_uri(
            Some(&fixture.gen_b),
            Some("page_alpha"),
            None,
            Some(&a_token),
            "",
        ),
        409,
        "snapshot_mismatch",
        "git B old A cursor",
    )
    .await;
    assert!(b_cursor_pin["error"].as_str().unwrap().contains("cursor"));
    let dirty = assert_http_matches_library(
        server_b.port,
        &fixture.searcher_b,
        &fixture.gen_b,
        "page_alpha_dirty",
        None,
        None,
        "dirty worktree hidden",
    )
    .await;
    assert!(dirty["entries"].as_array().unwrap().is_empty());
    assert_eq!(dirty["global_no_match"], true);

    // HEAD explicit 405 + Allow GET empty body (even malformed query) and
    // other non-GET methods 405; no state side effects.
    for target in [
        page_uri(Some(&fixture.gen_b), Some("dup"), Some("7"), None, ""),
        format!("{ROUTE}?snapshot_id=wrong&prefix=%ZZ&limit=999&offset=1"),
    ] {
        let (status, headers, body) = raw_http(server_b.port, "HEAD", &target).await;
        assert_eq!(status, 405);
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty());
    }
    for method in ["POST", "PUT", "DELETE"] {
        let (status, _, body) = raw_http(
            server_b.port,
            method,
            &page_uri(Some(&fixture.gen_b), Some("dup"), None, None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
        assert!(body.is_empty(), "{method}");
    }

    // Legacy routes: old /symbols/name-prefix Top-K response exactly unchanged
    // and no cursor accepted; new page route rejects offset; /symbols unchanged.
    let (status, _, old_prefix) = get_json(
        server_b.port,
        &format!(
            "/api/v1/symbols/name-prefix?snapshot_id={}&prefix=dup&limit=10",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{old_prefix}");
    assert_eq!(
        old_prefix
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        ["entries", "limit", "prefix", "snapshot_id", "truncated"]
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
    );
    assert_eq!(old_prefix["truncated"], true);
    assert!(old_prefix.get("outcome").is_none());
    assert!(old_prefix.get("next_cursor").is_none());
    assert!(old_prefix.get("work").is_none());
    assert_typed_error(
        server_b.port,
        &format!(
            "/api/v1/symbols/name-prefix?snapshot_id={}&prefix=dup&cursor=x",
            query_encode(&fixture.gen_b)
        ),
        400,
        "bad_request",
        "old prefix route strict whitelist unchanged",
    )
    .await;
    let (status, _, old_symbols) = get_json(
        server_b.port,
        &format!(
            "/api/v1/symbols?name=seed_symbol&snapshot_id={}",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{old_symbols}");
    assert_eq!(old_symbols["snapshot_id"], fixture.gen_b);
    let (status, _, old_offset) = get_json(
        server_b.port,
        &format!(
            "/api/v1/symbols?name=page_alpha_keep&offset=0&limit=10&snapshot_id={}",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{old_offset}");
    assert!(old_offset["symbols"].is_array());

    // No request (including invalid/wrong-pin/HEAD/cap error) wrote CURRENT or
    // generations/index/repo.
    assert_eq!(
        fs::read(fixture.index.join("CURRENT")).unwrap(),
        fixture.current_before
    );
    assert_eq!(generation_dirs(&fixture.index), fixture.generations_before);
    assert_eq!(
        git(&fixture.root, &["status", "--porcelain"]),
        "?? src/dirty.c"
    );
    assert!(!fs::read_to_string(
        fixture
            .index
            .join("generations")
            .join(&fixture.gen_b)
            .join("manifest.json")
    )
    .unwrap()
    .is_empty());
}

// --- Real committed anonymous SCIP A/B fixture (scip-fixture-cpp-dual) -------

const SCIP_FIXTURE_ROOT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/scip-fixture-cpp-dual"
);
const SCIP_ORIGIN_ALPHA: &str = "scip-clang@0.4.3+clang18.1.3+USE_ALPHA";
const SCIP_ORIGIN_BETA: &str = "scip-clang@0.4.3+clang18.1.3+USE_BETA";

fn scip_stage_sources(stage: &Path) {
    for rel in ["include/dual.hpp", "src/impl.cpp", "src/entry.cpp"] {
        let src = PathBuf::from(SCIP_FIXTURE_ROOT).join(rel);
        let text = fs::read_to_string(&src)
            .unwrap_or_else(|error| panic!("read {rel}: {error}"))
            .replace("\r\n", "\n");
        let dst = stage.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(dst, text).unwrap();
    }
}

fn scip_patched_artifact(name: &str, stage: &Path) -> Vec<u8> {
    let bytes = fs::read(PathBuf::from(SCIP_FIXTURE_ROOT).join(name))
        .unwrap_or_else(|error| panic!("read committed artifact {name}: {error}"));
    let mut index = Index::parse_from_bytes(&bytes).expect("committed SCIP artifact decodes");
    index
        .metadata
        .as_mut()
        .expect("fixture metadata")
        .project_root = format!("file://{}", stage.display());
    index.write_to_bytes().unwrap()
}

fn scip_import_origin(index: &Path, scip_path: &Path, manifest_name: &str, origin: &str) -> String {
    let manifest = PathBuf::from(SCIP_FIXTURE_ROOT).join(manifest_name);
    let report = import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path: scip_path.to_path_buf(),
        origin: origin.to_string(),
        strict: true,
        trusted: true,
        source_manifest: Some(manifest),
    })
    .unwrap();
    assert_eq!((report.covered, report.mismatched), (3, 0));
    report.generation
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_name_prefix_pages_http_real_scip_ab_snapshots_and_pins() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("stage");
    let index = base.path().join("index");
    scip_stage_sources(&root);
    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let alpha_scip = base.path().join("index-alpha.scip");
    let beta_scip = base.path().join("index-beta.scip");
    fs::write(
        &alpha_scip,
        scip_patched_artifact("index-alpha.scip", &root),
    )
    .unwrap();
    fs::write(&beta_scip, scip_patched_artifact("index-beta.scip", &root)).unwrap();
    let gen_a = scip_import_origin(
        &index,
        &alpha_scip,
        "index-alpha.scip.source.json",
        SCIP_ORIGIN_ALPHA,
    );
    let searcher_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let all_a = all_symbol_entries(searcher_a.store());
    let pool_a = SearcherPool::open_generation(&index, &gen_a, 2).unwrap();
    let server_a = TestServer::start(xref_server::router_with_workers(
        pool_a,
        None,
        2,
        Vec::new(),
    ))
    .await;

    let gen_b = scip_import_origin(
        &index,
        &beta_scip,
        "index-beta.scip.source.json",
        SCIP_ORIGIN_BETA,
    );
    assert_ne!(gen_a, gen_b);
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let generations_before = generation_dirs(&index);
    let searcher_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let all_b = all_symbol_entries(searcher_b.store());
    let scip_choose: Vec<SymbolPrefixEntry> = oracle_matching(&all_b, "choose")
        .into_iter()
        .filter(|entry| entry.scheme == "scip")
        .collect();
    assert_eq!(scip_choose.len(), 2);
    assert_ne!(scip_choose[0].symbol_id, scip_choose[1].symbol_id);
    let pool_b = SearcherPool::open_generation(&index, &gen_b, 2).unwrap();
    let server_b = TestServer::start(xref_server::router_with_workers(
        pool_b,
        None,
        2,
        Vec::new(),
    ))
    .await;

    let a_before = assert_http_matches_library(
        server_a.port,
        &searcher_a,
        &gen_a,
        "choose",
        Some(1),
        None,
        "scip A before B",
    )
    .await;
    let _ = traverse_http(
        server_a.port,
        &searcher_a,
        &gen_a,
        &all_a,
        "choose",
        7,
        "scip A choose limit7",
    )
    .await;
    let b_first = traverse_http(
        server_b.port,
        &searcher_b,
        &gen_b,
        &all_b,
        "choose",
        1,
        "scip B choose limit1",
    )
    .await;
    assert!(b_first.len() >= 2);
    let b_first_page = &b_first[0];
    let b_token = b_first_page["next_cursor"].as_str().unwrap().to_string();
    let b_replay = assert_http_matches_library(
        server_b.port,
        &searcher_b,
        &gen_b,
        "choose",
        Some(1),
        Some(&b_token),
        "scip B replay",
    )
    .await;
    assert_eq!(
        b_replay,
        assert_http_matches_library(
            server_b.port,
            &searcher_b,
            &gen_b,
            "choose",
            Some(1),
            Some(&b_token),
            "scip B replay 2",
        )
        .await
    );
    assert_ne!(
        b_first_page["entries"][0]["symbol_id"],
        b_replay["entries"][0]["symbol_id"]
    );
    let a_after = assert_http_matches_library(
        server_a.port,
        &searcher_a,
        &gen_a,
        "choose",
        Some(1),
        None,
        "scip A after B",
    )
    .await;
    assert_eq!(a_before, a_after);
    let b_cross_pin = assert_typed_error(
        server_a.port,
        &page_uri(Some(&gen_a), Some("choose"), Some("1"), Some(&b_token), ""),
        409,
        "snapshot_mismatch",
        "scip A cursor pin B",
    )
    .await;
    assert!(b_cross_pin["error"].as_str().unwrap().contains("cursor"));
    assert_typed_error(
        server_b.port,
        &page_uri(Some(&gen_a), Some("choose"), Some("1"), Some(&b_token), ""),
        409,
        "snapshot_mismatch",
        "scip B old pin",
    )
    .await;
    assert_typed_error(
        server_b.port,
        &page_uri(Some(&gen_b), Some("other"), Some("1"), Some(&b_token), ""),
        409,
        "cursor_prefix_mismatch",
        "scip B wrong prefix cursor",
    )
    .await;
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(generation_dirs(&index), generations_before);
}

// --- Dense synthetic same-name 10k/100k real HTTP output-cursor traversal ----

struct DenseFixture {
    _base: tempfile::TempDir,
    index: PathBuf,
    pin: String,
    searcher: Searcher,
    all: Vec<SymbolPrefixEntry>,
}

fn build_dense_fixture(count: usize) -> DenseFixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("repo");
    let index = base.path().join("index");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("seed.c"), "int seed_dense(void) { return 0; }\n").unwrap();
    let pin = build_index(&IndexOptions::new(&root, &index))
        .unwrap()
        .generation;
    let db = index.join("generations").join(&pin).join("index.sqlite");
    let store = Store::open_rw(&db).unwrap();
    let max_seed: i64 = store
        .conn()
        .query_row("SELECT COALESCE(MAX(id), 0) FROM symbols", [], |row| {
            row.get(0)
        })
        .unwrap();
    let mut next_id = max_seed + 1;
    store.conn().execute_batch("BEGIN").unwrap();
    {
        let mut stmt = store
            .conn()
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
            )
            .unwrap();
        for offset in 0..count {
            stmt.execute(params![
                next_id,
                format!("dense_key_{offset:06}"),
                "dense_dup"
            ])
            .unwrap();
            next_id += 1;
        }
        // Lexicographically-next bucket after the dense same-name bucket.
        for offset in 0..20 {
            stmt.execute(params![
                next_id,
                format!("dense_next_key_{offset:03}"),
                "dense_dup_next"
            ])
            .unwrap();
            next_id += 1;
        }
    }
    store.conn().execute_batch("COMMIT").unwrap();
    drop(store);
    let searcher = Searcher::open_generation(Path::new(""), &index, &pin).unwrap();
    let all = all_symbol_entries(searcher.store());
    DenseFixture {
        _base: base,
        index,
        pin,
        searcher,
        all,
    }
}

async fn dense_http_full_traversal(count: usize) {
    let fixture = build_dense_fixture(count);
    let pool = SearcherPool::open_generation(&fixture.index, &fixture.pin, 4).unwrap();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    let server = TestServer::start(app).await;
    let oracle = oracle_matching(&fixture.all, "dense_dup");
    assert_eq!(oracle.len(), count + 20);
    let limit = 100usize;
    let mut cursor: Option<String> = None;
    let mut index = 0usize;
    let mut pages = 0usize;
    // page, steps, candidate, range_probes, same_rows, range_rows
    let mut continuation_steps: Vec<(usize, u64, u64, u64, u64, u64)> = Vec::new();
    let mut first_steps = 0u64;
    let mut seen_ids = HashSet::new();
    // Full traversal through real HTTP output cursors only (10k -> 101 pages,
    // 100k -> 1001 pages); each page entries match the independent SQLite
    // oracle slice field-for-field and library parity on selected deep pages.
    loop {
        pages += 1;
        assert!(pages <= 1500, "dense page loop runaway");
        let uri = page_uri(
            Some(&fixture.pin),
            Some("dense_dup"),
            Some(&limit.to_string()),
            cursor.as_deref(),
            "",
        );
        let (status, headers, bytes) = get_bytes(server.port, &uri).await;
        assert_eq!(status, 200, "dense page {pages}");
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_page_shape_and_work(&body, limit, cursor.is_some(), "dense traversal");
        let entries = body["entries"].as_array().unwrap();
        let remaining = oracle.len() - index;
        let expected_len = remaining.min(limit);
        let expected_truncated = remaining > limit;
        assert_eq!(
            body["entries"],
            Value::Array(entries_json(&oracle[index..index + expected_len])),
            "dense page {pages} oracle mismatch"
        );
        assert_eq!(
            body["outcome"],
            if expected_truncated {
                "truncated"
            } else {
                "exhausted"
            }
        );
        for entry in entries {
            let id = entry["symbol_id"].as_i64().unwrap();
            assert!(seen_ids.insert(id), "duplicate dense id {id}");
        }
        let steps = body["work"]["sqlite_vm_steps"].as_u64().unwrap();
        let candidate = body["work"]["candidate_rows_accessed"].as_u64().unwrap();
        if pages == 1 {
            first_steps = steps;
        } else if expected_truncated {
            continuation_steps.push((
                pages,
                steps,
                candidate,
                body["work"]["range_seek_probes"].as_u64().unwrap(),
                body["work"]["same_name_rows_accessed"].as_u64().unwrap(),
                body["work"]["range_rows_accessed"].as_u64().unwrap(),
            ));
        }
        // Library parity at selected pages (first/mid/deep) against genuine
        // output cursor; every page is also checked by oracle/work above.
        if matches!(pages, 1 | 10 | 100 | 900) {
            let _ = assert_http_matches_library(
                server.port,
                &fixture.searcher,
                &fixture.pin,
                "dense_dup",
                Some(limit),
                cursor.as_deref(),
                &format!("dense library parity page {pages}"),
            )
            .await;
        }
        index += expected_len;
        if expected_truncated {
            let next = body["next_cursor"].as_str().map(str::to_string);
            if let (Some(input), Some(next_token)) = (cursor.as_deref(), next.as_deref()) {
                assert_ne!(
                    input, next_token,
                    "dense next_cursor must not echo input cursor"
                );
            }
            cursor = next;
            assert!(cursor.is_some());
        } else {
            assert!(body["next_cursor"].is_null());
            assert_eq!(body["outcome"], "exhausted");
            assert_eq!(body["global_no_match"], false);
            break;
        }
    }
    assert_eq!(seen_ids.len(), oracle.len());
    assert_eq!(index, oracle.len());
    assert_eq!(pages, oracle.len().div_ceil(limit));
    assert_eq!(
        continuation_steps.len(),
        pages.saturating_sub(2),
        "all middle truncated continuation pages accounted"
    );
    let pure_same_name: Vec<_> = continuation_steps
        .iter()
        .filter(|(_, _, _, range_probes, _, _)| *range_probes == 0)
        .collect();
    assert!(!pure_same_name.is_empty());
    for (page, steps, candidate, range_probes, same_rows, range_rows) in &continuation_steps {
        assert_eq!(*candidate, (limit + 1) as u64, "dense candidate K+1");
        if *range_probes == 0 {
            assert_eq!(*same_rows, (limit + 1) as u64, "dense same-name rows");
            assert_eq!(*range_rows, 0, "dense range rows");
            assert_eq!(
                *steps, pure_same_name[0].1,
                "dense same-name continuation VM steps must stay constant across deep pages (page {page})"
            );
        } else {
            // Only the one truncated page at the same-name bucket end uses the
            // second segment; its work remains bounded (1 lookahead range row).
            assert_eq!(*range_probes, 1);
            assert_eq!(*same_rows + *range_rows, (limit + 1) as u64);
            assert!(*range_rows >= 1);
        }
        assert!(
            *steps < 20_000,
            "dense continuation VM steps must not grow with visited prefix: {steps}"
        );
    }
    let boundary = continuation_steps
        .iter()
        .find(|(_, _, _, range_probes, _, _)| *range_probes == 1)
        .copied();
    if let Some((_, boundary_steps, _, _, _, _)) = boundary {
        assert!(
            boundary_steps <= pure_same_name[0].1 + 200,
            "bucket-end continuation steps remain bounded: {} -> {boundary_steps}",
            pure_same_name[0].1
        );
    }
    let deep = continuation_steps.last().unwrap();
    assert!(
        deep.1 <= first_steps + 200,
        "first-page vs deepest continuation VM steps: {first_steps} -> {}",
        deep.1
    );
    eprintln!(
        "[symbol-prefix-pages-http] dense count={count} prefix=dense_dup limit={limit} pages={pages} entries={} first_page_steps={first_steps} pure_continuation_steps={} boundary_steps={:?} deep_steps={} deep_candidate_rows={} continuation_pages={}",
        oracle.len(),
        pure_same_name[0].1,
        boundary.map(|entry| entry.1),
        deep.1,
        deep.2,
        continuation_steps.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn symbol_name_prefix_pages_http_dense_10k_100k_real_output_cursor_deep_pages_and_steps() {
    for count in [10_000usize, 100_000usize] {
        dense_http_full_traversal(count).await;
    }
}
