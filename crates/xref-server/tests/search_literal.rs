//! #315 HTTP contract tests for the opt-in
//! `GET /api/v1/search/literal` resumable single-literal endpoint.
//!
//! Real anonymous temporary Git A/B fixture over actual local TCP, independent
//! raw `git show` regex/byte oracle, page-by-page library parity, strict query
//! and cursor binding/error priority, old `/api/v1/search` cap comparison,
//! dirty live non-leak, Unicode/CRLF/cross-line phrase/overlap, and deep-page
//! work counters.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use regex::RegexBuilder;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    LiteralSearchOutcome, LiteralSearchPage, LiteralSearchRequest, SearcherPool,
    DEFAULT_LITERAL_SEARCH_BUDGET,
};
use xref_search::{parse_query, Query};

const ROUTE: &str = "/api/v1/search/literal";
const DENSE_LINES: usize = 1250;
const BULK_FILES: usize = 10;
const BULK_LINES: usize = 1000;
const DENSE_PATH: &str = "a_dense/dense.txt";
const BOUNDARY_FIRST_PATH: &str = "d_boundary/first.txt";
const BOUNDARY_SECOND_PATH: &str = "e_boundary/second.txt";
const UNICODE_PATH: &str = "f_unicode/unicode.txt";
const OVERLAP_PATH: &str = "g_overlap/overlap.txt";
const PHRASE_PATH: &str = "h_phrase/phrase.txt";
const CROSSLINE_PATH: &str = "j_crossline/cross.txt";
const SPARSE_ONE_PATH: &str = "c_sparse/one.txt";
const SPARSE_TWO_PATH: &str = "c_sparse/two.txt";
const SPECIAL_PATH: &str = "k_special/special.txt";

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

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    let output = Command::new("git")
        .current_dir(root)
        .args(["commit", "-q", "-m", message])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(root, &["rev-parse", "HEAD"])
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "literal-http@example.test"]);
    git(root, &["config", "user.name", "Literal HTTP Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn dense_content() -> String {
    let mut out = String::new();
    for index in 0..DENSE_LINES {
        out.push_str(&format!("line_{index:04} needle dense_needle\n"));
    }
    out
}

fn bulk_content(file: usize) -> String {
    let mut out = String::new();
    for index in 0..BULK_LINES {
        out.push_str(&format!(
            "bulk_{file:02}_line_{index:04} needle bulk_needle\n"
        ));
    }
    out
}

fn boundary_content(side: &str) -> String {
    let mut out = String::new();
    for index in 0..10 {
        out.push_str(&format!(
            "boundary_{side}_line_{index:02} boundary_needle\n"
        ));
    }
    out
}

fn unicode_content() -> String {
    [
        "const char *k1 = \"Kelvin\"; // unicode_case_marker",
        "const char *k2 = \"\u{212A}elvin\"; // unicode_case_marker",
        "const char *s1 = \"\u{017F}hared\"; // unicode_case_marker",
        "const char *s2 = \"Shared\"; // unicode_case_marker",
        "// 中文 😀 café unicode_phrase 标记",
        "// 中文 😀 CAFÉ unicode_phrase 标记",
        "const char *combining = \"cafe\u{0301}\"; // combining_marker",
    ]
    .join("\r\n")
        + "\r\n"
}

fn special_content() -> String {
    "token lit+plus%percent 中文 end\n".to_string()
}

fn crossline_content() -> String {
    "alpha\nbeta\n".to_string()
}

struct Fixture {
    _base: tempfile::TempDir,
    root: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    commit_a: String,
    commit_b: String,
}

fn build_fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("repo");
    let index = base.path().join("index");
    init_repo(&root);
    write(&root, DENSE_PATH, &dense_content());
    for file in 0..BULK_FILES {
        write(
            &root,
            &format!("b_bulk/bulk_{file:02}.txt"),
            &bulk_content(file),
        );
    }
    write(&root, "c_sparse/empty.txt", "nothing matching here\n");
    write(
        &root,
        SPARSE_ONE_PATH,
        "sparse needle A_MARKER generation_marker_alpha\n",
    );
    write(&root, BOUNDARY_FIRST_PATH, &boundary_content("first"));
    write(&root, BOUNDARY_SECOND_PATH, &boundary_content("second"));
    write(&root, UNICODE_PATH, &unicode_content());
    write(
        &root,
        "f_unicode/kelvin_only.txt",
        "\u{212A}elvin only case marker\n",
    );
    write(
        &root,
        "f_unicode/shared_only.txt",
        "\u{017F}hared only case marker\n",
    );
    write(&root, OVERLAP_PATH, "aaaaaaaa\n");
    write(
        &root,
        PHRASE_PATH,
        "alpha phrase_target one\nbeta phrase_target two\n",
    );
    write(
        &root,
        "i_long/long.txt",
        &format!("{}long_target{}\n", "x".repeat(260), "y".repeat(260)),
    );
    write(&root, CROSSLINE_PATH, &crossline_content());
    write(&root, SPECIAL_PATH, &special_content());
    let commit_a = commit_all(&root, "literal HTTP fixture A", 1720000000);
    let report_a = build_index(&IndexOptions::new(&root, &index)).unwrap();
    let gen_a = report_a.generation.clone();

    write(
        &root,
        SPARSE_ONE_PATH,
        "sparse needle B_MARKER generation_marker_beta\n",
    );
    write(
        &root,
        SPARSE_TWO_PATH,
        "second needle B_MARKER generation_marker_beta\n",
    );
    let commit_b = commit_all(&root, "literal HTTP fixture B", 1720000100);
    let report_b = build_index(&IndexOptions::new(&root, &index)).unwrap();
    assert_ne!(report_b.generation, gen_a);
    let gen_b = report_b.generation.clone();

    // Dirty live worktree after capture: fixed A/B pages must not leak it.
    let mut dirty_dense = fs::read_to_string(root.join(DENSE_PATH)).unwrap();
    dirty_dense.push_str("dirty_live_needle\n");
    fs::write(root.join(DENSE_PATH), dirty_dense).unwrap();
    let mut dirty_one = fs::read_to_string(root.join(SPARSE_ONE_PATH)).unwrap();
    dirty_one.push_str("dirty_live_needle\n");
    fs::write(root.join(SPARSE_ONE_PATH), dirty_one).unwrap();

    Fixture {
        _base: base,
        root,
        index,
        gen_a,
        gen_b,
        commit_a,
        commit_b,
    }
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
    tokio::time::timeout(Duration::from_secs(20), stream.read_to_end(&mut raw))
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

async fn get_json(port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = raw_http(port, "GET", path).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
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

fn literal_uri(snapshot: &str, q: &str, extra: &str) -> String {
    format!(
        "{ROUTE}?snapshot_id={}&q={}{extra}",
        query_encode(snapshot),
        query_encode(q)
    )
}

fn git_blob_bytes(root: &Path, commit: &str, path: &str) -> Vec<u8> {
    git_output(root, &["show", &format!("{commit}:{path}")])
}

fn git_tree_paths(root: &Path, commit: &str) -> Vec<String> {
    let output = git_output(root, &["ls-tree", "-r", "-z", "--name-only", commit]);
    let mut paths: Vec<String> = output
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8(part.to_vec()).unwrap())
        .collect();
    paths.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    paths
}

/// Independent snippet/coordinate oracle over raw `git show` bytes.
/// Mirrors the documented legacy hit contract (250 chars? no: fixed 200-byte
/// centered window with char-boundary snapping and UTF-16 highlight units).
fn oracle_snippet(
    line: &str,
    match_start: usize,
    match_end: usize,
    max: usize,
) -> (String, Option<(u32, u32)>) {
    let line = line.trim_end();
    let match_start = match_start.min(line.len());
    let match_end = match_end.min(line.len());
    if line.len() <= max {
        let text = line.to_string();
        let start = text[..match_start].encode_utf16().count() as u32;
        let end = text[..match_end].encode_utf16().count() as u32;
        return (text, (start < end).then_some((start, end)));
    }
    let mut start = match_start
        .saturating_sub(max / 2)
        .min(line.len().saturating_sub(1));
    while start > 0 && !line.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + max).min(line.len());
    while end < line.len() && !line.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::new();
    let prefix = if start > 0 { '…'.len_utf8() } else { 0 };
    if start > 0 {
        out.push('…');
    }
    out.push_str(&line[start..end]);
    if end < line.len() {
        out.push('…');
    }
    let visible_start = match_start.max(start);
    let visible_end = match_end.min(end);
    let highlight = if visible_start < visible_end {
        let rel_start = prefix + (visible_start - start);
        let rel_end = prefix + (visible_end - start);
        let start_utf16 = out[..rel_start].encode_utf16().count() as u32;
        let end_utf16 = out[..rel_end].encode_utf16().count() as u32;
        (start_utf16 < end_utf16).then_some((start_utf16, end_utf16))
    } else {
        None
    };
    (out, highlight)
}

fn oracle_hit(path: &str, text: &str, start: usize, end: usize) -> Value {
    let before = &text[..start];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let line_end = text[start..]
        .find('\n')
        .map(|index| start + index)
        .unwrap_or(text.len());
    let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
    let col = (start - line_start) as u32 + 1;
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let (snippet_text, highlight) =
        oracle_snippet(line_text, start - line_start, match_end_in_line, 200);
    json!({
        "path": path,
        "kind": "match",
        "text": snippet_text,
        "start_byte": start as u32,
        "end_byte": end as u32,
        "line": line,
        "col": col,
        "highlight_start": highlight.map(|(start, _)| start),
        "highlight_end": highlight.map(|(_, end)| end),
    })
}

fn oracle_regex_hits(root: &Path, commit: &str, literal: &str, case_sensitive: bool) -> Vec<Value> {
    let regex = RegexBuilder::new(&regex::escape(literal))
        .case_insensitive(!case_sensitive)
        .multi_line(true)
        .size_limit(10 * 1024 * 1024)
        .build()
        .unwrap();
    let mut hits = Vec::new();
    for path in git_tree_paths(root, commit) {
        let bytes = git_blob_bytes(root, commit, &path);
        let text = String::from_utf8(bytes).unwrap();
        for matched in regex.find_iter(&text) {
            hits.push(oracle_hit(&path, &text, matched.start(), matched.end()));
        }
    }
    hits
}

fn expected_library_json(page: &LiteralSearchPage, continuation: bool) -> Value {
    let budget_reason = page.work.budget_exhausted_kind.map(|kind| kind.as_str());
    let global_no_match =
        !continuation && page.outcome == LiteralSearchOutcome::Exhausted && page.hits.is_empty();
    let outcome = match page.outcome {
        LiteralSearchOutcome::Exhausted => "exhausted",
        LiteralSearchOutcome::HasMore => "has_more",
        LiteralSearchOutcome::BudgetExhausted => "budget_exhausted",
    };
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
    json!({
        "snapshot_id": &page.snapshot_id,
        "literal": &page.literal,
        "pattern_kind": page.pattern_kind.as_str(),
        "case_sensitive": page.case_sensitive,
        "limit": page.limit,
        "continuation": continuation,
        "global_no_match": global_no_match,
        "hits": hits,
        "outcome": outcome,
        "next_cursor": &page.next_cursor,
        "continuable": page.next_cursor.is_some(),
        "budget_exhausted_reason": budget_reason,
        "coordinates": {
            "byte_offset_unit": "utf8_bytes",
            "byte_offset_base": 0,
            "byte_range": "half_open",
            "line_base": 1,
            "column_unit": "utf8_bytes",
            "column_base": 1,
            "highlight_unit": "utf16_code_units",
            "highlight_base": 0,
        },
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

fn assert_literal_shape(page: &Value, limit: usize) {
    let obj = page.as_object().expect("object");
    let expected_keys: BTreeSet<&str> = [
        "snapshot_id",
        "literal",
        "pattern_kind",
        "case_sensitive",
        "limit",
        "continuation",
        "global_no_match",
        "hits",
        "outcome",
        "next_cursor",
        "continuable",
        "budget_exhausted_reason",
        "coordinates",
        "work",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        obj.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected_keys
    );
    assert_eq!(page["limit"], limit);
    assert!(page["hits"].as_array().unwrap().len() <= limit);
    assert_eq!(
        page["work"]["entries_returned"],
        page["hits"].as_array().unwrap().len()
    );
    assert_eq!(page["work"]["recomputed_previous_page_hits"], 0);
    assert_eq!(page["coordinates"]["column_unit"], "utf8_bytes");
    assert_eq!(page["coordinates"]["byte_range"], "half_open");
    assert_eq!(page["coordinates"]["highlight_unit"], "utf16_code_units");
    assert_eq!(page["continuable"], page["next_cursor"].is_string());
    if page["continuation"] == false
        && page["outcome"] == "exhausted"
        && page["hits"].as_array().unwrap().is_empty()
    {
        assert_eq!(page["global_no_match"], true);
    } else {
        assert_eq!(page["global_no_match"], false);
    }
    match page["outcome"].as_str().unwrap() {
        "exhausted" => {
            assert!(page["next_cursor"].is_null());
            assert!(page["budget_exhausted_reason"].is_null());
        }
        "has_more" => {
            assert_eq!(page["hits"].as_array().unwrap().len(), limit);
            assert!(page["next_cursor"].is_string());
            assert!(page["budget_exhausted_reason"].is_null());
        }
        "budget_exhausted" => {
            assert!(page["budget_exhausted_reason"].is_string());
            assert_eq!(
                page["budget_exhausted_reason"],
                page["work"]["budget_exhausted_kind"]
            );
            assert_eq!(
                page["continuable"],
                !page["hits"].as_array().unwrap().is_empty()
            );
        }
        other => panic!("unexpected outcome {other}"),
    }
}

async fn http_literal_page(
    port: u16,
    snapshot_id: &str,
    q: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> (u16, Vec<(String, String)>, Value) {
    let mut extra = String::new();
    if let Some(limit) = limit {
        extra.push_str(&format!("&limit={limit}"));
    }
    if let Some(cursor) = cursor {
        extra.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    get_json(port, &literal_uri(snapshot_id, q, &extra)).await
}

fn drain_library(
    searcher: &xref_index::search::Searcher,
    snapshot_id: &str,
    query: &Query,
    limit: usize,
) -> Vec<LiteralSearchPage> {
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = searcher
            .search_literal_fulltext_page(
                snapshot_id,
                query,
                LiteralSearchRequest {
                    limit,
                    cursor: cursor.take(),
                    budget: DEFAULT_LITERAL_SEARCH_BUDGET,
                },
            )
            .unwrap();
        if let Some(next) = page.next_cursor.clone() {
            cursor = Some(next);
        }
        pages.push(page);
        if cursor.is_none() {
            break;
        }
    }
    pages
}

fn forged_cursor(
    snapshot_id: &str,
    literal: &str,
    kind: &str,
    case_sensitive: bool,
    from: (usize, usize),
    next: (usize, usize),
) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut pin_hex = String::new();
    for byte in snapshot_id.as_bytes() {
        pin_hex.push(HEX[(byte >> 4) as usize] as char);
        pin_hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    let kind_code = if kind == "phrase" { "p" } else { "s" };
    let payload = format!(
        "lsf1.{pin_hex}.{}.{kind_code}.{}.{}.{}.{}.{}",
        blake3::hash(literal.as_bytes()).to_hex(),
        if case_sensitive { "1" } else { "0" },
        from.0,
        from.1,
        next.0,
        next.1,
    );
    let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    format!("{payload}.{checksum}")
}

#[tokio::test]
async fn literal_http_real_git_tcp_matches_oracle_and_library_and_preserves_old_search() {
    let fixture = build_fixture();
    let pool_b = SearcherPool::open_generation(&fixture.index, &fixture.gen_b, 4).unwrap();
    let library_pool = Arc::clone(&pool_b);
    let app_b = xref_server::router_with_workers(pool_b, None, 3, Vec::new());
    let server_b = TestServer::start(app_b).await;
    let searcher_b = library_pool.acquire().unwrap();

    // Capabilities: default endpoint/feature/detail; limits remain 76.
    let (status, headers, caps) = get_json(server_b.port, "/api/v1/capabilities").await;
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == ROUTE));
    assert_eq!(caps["features"]["literal_fulltext_cursor"], true);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    let detail = &caps["literal_fulltext_cursor"];
    assert_eq!(detail["enabled"], true);
    assert_eq!(detail["endpoint"], ROUTE);
    assert_eq!(detail["retained_router_supported"], false);
    assert_eq!(detail["http_only_opt_in"], true);
    assert_eq!(detail["limit_default"], 100);
    assert_eq!(detail["limit_max"], 200);
    assert_eq!(detail["literal_max_bytes"], 4096);
    assert_eq!(detail["cursor_max_bytes"], 4096);
    assert_eq!(detail["cursor_version"], 1);
    assert_eq!(detail["response_bytes_max"], 2 * 1024 * 1024);
    assert_eq!(detail["budgets_caller_adjustable"], false);
    assert_eq!(
        detail["budget"],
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
        detail["outcomes"],
        json!(["exhausted", "has_more", "budget_exhausted"])
    );
    assert_eq!(
        detail["cursor_binding"],
        json!([
            "snapshot_id",
            "literal",
            "pattern_kind",
            "case_sensitive",
            "cursor_version"
        ])
    );
    let limitation = detail["limitation"].as_str().unwrap();
    assert!(limitation.contains("global no-match"));
    assert!(limitation.contains("continuation"));
    assert!(limitation.contains("budget_exhausted"));
    assert!(limitation.contains("must not be retried"));
    assert!(limitation.contains("retained"));

    // HEAD 405 + Allow GET, empty body; POST 405. No work/JSON.
    for method in ["HEAD", "POST"] {
        let (method_status, method_headers, method_body) = raw_http(
            server_b.port,
            method,
            &literal_uri(&fixture.gen_b, "needle", ""),
        )
        .await;
        assert_eq!(method_status, 405, "{method}");
        if method == "HEAD" {
            assert_eq!(header_value(&method_headers, "allow"), Some("GET"));
        }
        assert!(method_body.is_empty(), "{method}");
    }

    // Full global >10000 traversal at limit=200 over real TCP, exact library
    // parity and independent raw-Git regex oracle.
    // HEAD with malformed query/unknown params is still zero-work 405.
    let (status, headers, body) = raw_http(
        server_b.port,
        "HEAD",
        &format!("{ROUTE}?snapshot_id=wrong&q=%ZZ&limit=999&offset=1"),
    )
    .await;
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());

    let needle_oracle = oracle_regex_hits(&fixture.root, &fixture.commit_b, "needle", false);
    assert!(needle_oracle.len() > 10_000);
    assert_eq!(
        needle_oracle
            .iter()
            .filter(|hit| hit["path"] == DENSE_PATH)
            .count(),
        2 * DENSE_LINES
    );
    let library_pages = drain_library(&searcher_b, &fixture.gen_b, &parse_query("needle"), 200);
    let mut http_hits = Vec::new();
    let mut cursor: Option<String> = None;
    let mut http_pages = Vec::new();
    loop {
        let (status, headers, page) = http_literal_page(
            server_b.port,
            &fixture.gen_b,
            "needle",
            Some(200),
            cursor.as_deref(),
        )
        .await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        assert_literal_shape(&page, 200);
        let continuation = cursor.is_some();
        let index = http_pages.len();
        assert_eq!(
            &page,
            &expected_library_json(&library_pages[index], continuation)
        );
        http_hits.extend(page["hits"].as_array().unwrap().iter().cloned());
        http_pages.push(page.clone());
        cursor = page["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(&http_hits, &needle_oracle);
    assert_eq!(http_pages.len(), library_pages.len());
    assert!(http_pages.len() > 1);
    let unique_hits: BTreeSet<String> = http_hits
        .iter()
        .map(|hit| serde_json::to_string(hit).unwrap())
        .collect();
    assert_eq!(unique_hits.len(), http_hits.len());
    assert_eq!(http_pages.last().unwrap()["outcome"], "exhausted");
    assert_eq!(http_pages.last().unwrap()["global_no_match"], false);

    // Deep pages limit=7: page1/10/100 counters stay same-order; no prior
    // returned hit recomputation.
    let dense_oracle = oracle_regex_hits(&fixture.root, &fixture.commit_b, "dense_needle", false);
    assert_eq!(dense_oracle.len(), DENSE_LINES);
    let mut dense_hits = Vec::new();
    let mut dense_cursor: Option<String> = None;
    let mut dense_pages = Vec::new();
    loop {
        let (status, _, page) = http_literal_page(
            server_b.port,
            &fixture.gen_b,
            "dense_needle",
            Some(7),
            dense_cursor.as_deref(),
        )
        .await;
        assert_eq!(status, 200, "{page}");
        assert_literal_shape(&page, 7);
        dense_hits.extend(page["hits"].as_array().unwrap().iter().cloned());
        dense_cursor = page["next_cursor"].as_str().map(str::to_string);
        dense_pages.push(page);
        if dense_cursor.is_none() {
            break;
        }
    }
    assert_eq!(dense_hits, dense_oracle);
    assert_eq!(dense_pages.len(), DENSE_LINES.div_ceil(7));
    let p1 = &dense_pages[0]["work"];
    let p10 = &dense_pages[9]["work"];
    let p100 = &dense_pages[99]["work"];
    for work in [p1, p10, p100] {
        assert_eq!(work["candidate_files"], p1["candidate_files"]);
        assert_eq!(work["content_read_bytes"], p1["content_read_bytes"]);
        assert_eq!(work["line_table_bytes"], p1["line_table_bytes"]);
        assert_eq!(work["matches_generated"], 8);
        assert_eq!(work["position_conversions"], 7);
        assert_eq!(work["entries_returned"], 7);
        assert_eq!(work["recomputed_previous_page_hits"], 0);
    }
    assert!(
        p100["regex_evaluated_bytes"].as_u64().unwrap()
            <= p1["regex_evaluated_bytes"].as_u64().unwrap()
    );
    // Public sanitized per-page work evidence (no local paths/user info);
    // deterministic counters for the synthetic dense fixture, wall/RSS are
    // intentionally not response fields.
    println!(
        "SEARCH_LITERAL_HTTP_EVIDENCE {}",
        json!({
            "commit_a": fixture.commit_a,
            "commit_b": fixture.commit_b,
            "dense_query": "dense_needle",
            "limit": 7,
            "pages": dense_pages.len(),
            "page_1_work": dense_pages[0]["work"],
            "page_10_work": dense_pages[9]["work"],
            "page_100_work": dense_pages[99]["work"],
            "recomputed_previous_page_hits": 0,
        })
    );

    // Cross-file exact-boundary + limit=1 representative traversal.
    let boundary_oracle =
        oracle_regex_hits(&fixture.root, &fixture.commit_b, "boundary_needle", false);
    let boundary_library = drain_library(
        &searcher_b,
        &fixture.gen_b,
        &parse_query("boundary_needle"),
        1,
    );
    let mut boundary_cursor: Option<String> = None;
    let mut boundary_pages = 0usize;
    loop {
        let (status, _, page) = http_literal_page(
            server_b.port,
            &fixture.gen_b,
            "boundary_needle",
            Some(1),
            boundary_cursor.as_deref(),
        )
        .await;
        assert_eq!(status, 200, "{page}");
        assert_literal_shape(&page, 1);
        assert_eq!(
            &page,
            &expected_library_json(&boundary_library[boundary_pages], boundary_cursor.is_some())
        );
        boundary_cursor = page["next_cursor"].as_str().map(str::to_string);
        boundary_pages += 1;
        if boundary_cursor.is_none() {
            break;
        }
    }
    assert_eq!(boundary_pages, 20);
    assert_eq!(boundary_oracle.len(), 20);
    assert_eq!(boundary_library[0].hits[0].path, BOUNDARY_FIRST_PATH);
    assert_eq!(boundary_library[9].hits[0].path, BOUNDARY_FIRST_PATH);
    assert_eq!(boundary_library[10].hits[0].path, BOUNDARY_SECOND_PATH);

    // Unicode simple case-fold recall (Kelvin/long s), emoji/CRLF phrase,
    // cross-line phrase, overlap non-duplication, and special-char once decode.
    let unicode_cases: Vec<(Query, &str, bool, Vec<Value>)> = vec![
        (
            parse_query("kelvin"),
            "kelvin",
            false,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "kelvin", false),
        ),
        (
            parse_query("shared"),
            "shared",
            false,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "shared", false),
        ),
        (
            parse_query("\"中文 😀 café\""),
            "\"中文 😀 café\"",
            false,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "中文 😀 café", false),
        ),
        (
            parse_query("\"alpha\nbeta\""),
            "\"alpha\nbeta\"",
            false,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "alpha\nbeta", false),
        ),
        (
            parse_query("case:yes aaaa"),
            "case:yes aaaa",
            true,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "aaaa", true),
        ),
        (
            parse_query("case:yes Kelvin"),
            "case:yes Kelvin",
            true,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "Kelvin", true),
        ),
        (
            parse_query("case:yes \"caf\u{00e9}\""),
            "case:yes \"café\"",
            true,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "café", true),
        ),
        (
            parse_query("case:yes \"cafe\u{0301}\""),
            "case:yes \"cafe\u{0301}\"",
            true,
            oracle_regex_hits(&fixture.root, &fixture.commit_b, "cafe\u{0301}", true),
        ),
    ];
    for (query, raw_q, _, oracle) in unicode_cases {
        let library_pages = drain_library(&searcher_b, &fixture.gen_b, &query, 1);
        let mut cursor: Option<String> = None;
        let mut hits = Vec::new();
        let mut page_index = 0usize;
        loop {
            let (status, _, page) = http_literal_page(
                server_b.port,
                &fixture.gen_b,
                raw_q,
                Some(1),
                cursor.as_deref(),
            )
            .await;
            assert_eq!(status, 200, "{raw_q}: {page}");
            assert_literal_shape(&page, 1);
            assert_eq!(
                &page,
                &expected_library_json(&library_pages[page_index], cursor.is_some()),
                "{raw_q}"
            );
            hits.extend(page["hits"].as_array().unwrap().iter().cloned());
            cursor = page["next_cursor"].as_str().map(str::to_string);
            page_index += 1;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(hits, oracle, "{raw_q}");
    }
    // Exact once-decoded special-char phrase: q decodes to "lit+plus%percent 中文".
    let special_q = "\"lit+plus%percent 中文\"";
    let (status, _, special_page) =
        http_literal_page(server_b.port, &fixture.gen_b, special_q, Some(7), None).await;
    assert_eq!(status, 200, "{special_page}");
    assert_eq!(special_page["literal"], "lit+plus%percent 中文");
    assert_eq!(special_page["pattern_kind"], "phrase");
    assert_eq!(special_page["hits"].as_array().unwrap().len(), 1);
    assert_eq!(special_page["hits"][0]["path"], SPECIAL_PATH);
    // Raw + is a space: two unquoted patterns -> unsupported shape 400.
    let (status, _, plus_error) = get_json(
        server_b.port,
        &format!(
            "{ROUTE}?snapshot_id={}&q=foo+bar",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 400, "{plus_error}");
    assert_eq!(plus_error["code"], "bad_request");

    // Raw + decodes to space inside a quoted phrase (once form decode).
    let (status, _, plus_phrase) = get_json(
        server_b.port,
        &format!(
            "{ROUTE}?snapshot_id={}&q=%22%E4%B8%AD%E6%96%87+%F0%9F%98%80+caf%C3%A9%22",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{plus_phrase}");
    assert_eq!(plus_phrase["literal"], "中文 😀 café");
    assert_eq!(plus_phrase["hits"].as_array().unwrap().len(), 2);
    // A second decode would turn %2520 into a space; strict once decoding
    // searches literal "%20" and yields a proven empty no-match.
    let (status, _, double_encoded) = get_json(
        server_b.port,
        &format!(
            "{ROUTE}?snapshot_id={}&q=%2520",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{double_encoded}");
    assert_eq!(double_encoded["literal"], "%20");
    assert_eq!(double_encoded["outcome"], "exhausted");
    assert_eq!(double_encoded["global_no_match"], true);
    assert!(double_encoded["hits"].as_array().unwrap().is_empty());

    // Percent-encoded snapshot_id letter decodes once to the exact loaded pin.
    let raw_pin = fixture.gen_b.as_bytes();
    let encoded_pin = format!("%{:02X}{}", raw_pin[0], &fixture.gen_b[1..]);
    let (status, _, encoded_page) = get_json(
        server_b.port,
        &format!("{ROUTE}?snapshot_id={encoded_pin}&q=needle&limit=7"),
    )
    .await;
    assert_eq!(status, 200, "{encoded_page}");
    assert_eq!(encoded_page["snapshot_id"], fixture.gen_b.as_str());
    assert_eq!(encoded_page["limit"], 7);
    assert_eq!(encoded_page["hits"].as_array().unwrap().len(), 7);

    // Omitted limit defaults to 100 and is never silently clamped.
    let (status, _, default_limit_page) = get_json(
        server_b.port,
        &format!(
            "{ROUTE}?snapshot_id={}&q=needle",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{default_limit_page}");
    assert_literal_shape(&default_limit_page, 100);
    assert_eq!(default_limit_page["limit"], 100);
    assert_eq!(default_limit_page["work"]["limit"], 100);
    assert_eq!(default_limit_page["hits"].as_array().unwrap().len(), 100);
    assert_eq!(default_limit_page["outcome"], "has_more");

    // Old /api/v1/search caps remain unchanged on the same fixture.
    let (status, _, old_big) = get_json(
        server_b.port,
        &format!(
            "/api/v1/search?snapshot_id={}&q=dense_needle&limit=200&offset=400",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{old_big}");
    let old_keys: BTreeSet<&str> = old_big
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        old_keys,
        [
            "snapshot_id",
            "hits",
            "next_offset",
            "complete",
            "truncated",
            "candidate_files",
            "scanned_files",
            "full_scan",
        ]
        .into_iter()
        .collect()
    );
    let old_hits = old_big["hits"].as_array().unwrap();
    assert_eq!(old_hits.len(), 100);
    assert_eq!(old_big["truncated"], true);
    for (old_index, oracle_index) in [(0usize, 400usize), (99usize, 499usize)] {
        let old = &old_hits[old_index];
        let oracle = &dense_oracle[oracle_index];
        for key in [
            "path",
            "kind",
            "text",
            "start_byte",
            "end_byte",
            "highlight_start",
            "highlight_end",
        ] {
            assert_eq!(old[key], oracle[key], "old hit {old_index} field {key}");
        }
        assert_eq!(
            old["start_line"].as_u64().unwrap() + 1,
            oracle["line"].as_u64().unwrap()
        );
        assert_eq!(
            old["end_line"].as_u64().unwrap() + 1,
            oracle["line"].as_u64().unwrap()
        );
        assert_eq!(
            old["start_character"].as_u64().unwrap() + 1,
            oracle["col"].as_u64().unwrap()
        );
        assert_eq!(
            old["end_character"].as_u64().unwrap(),
            old["start_character"].as_u64().unwrap() + "dense_needle".len() as u64
        );
    }
    let (status, _, old_offset_cap) = get_json(
        server_b.port,
        &format!(
            "/api/v1/search?snapshot_id={}&q=dense_needle&limit=1&offset=10001",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 400, "{old_offset_cap}");
    assert_eq!(old_offset_cap["code"], "bad_request");
    assert!(old_offset_cap["error"].as_str().unwrap().contains("10000"));
    // New endpoint goes past old 500 cap; already proven by dense_pages (1250).
    assert!(dense_hits.len() > 500);
    // Legacy /api/v1/search/ast stays available with its closed shape.
    let (status, _, ast) = get_json(
        server_b.port,
        &format!(
            "/api/v1/search/ast?snapshot_id={}&q=needle&limit=1",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{ast}");
    let ast_keys: BTreeSet<&str> = ast
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        ast_keys,
        [
            "snapshot_id",
            "files",
            "next_cursor",
            "partial",
            "exhausted",
            "complete",
            "truncated",
            "partial_reason",
            "candidate_files",
            "scanned_files",
            "full_scan",
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(ast["snapshot_id"], fixture.gen_b.as_str());

    // A/B fixed generation + dirty live non-leak over real TCP.
    let pool_a = SearcherPool::open_generation(&fixture.index, &fixture.gen_a, 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let server_a = TestServer::start(app_a).await;
    let (status, _, alpha_a) = http_literal_page(
        server_a.port,
        &fixture.gen_a,
        "generation_marker_alpha",
        Some(7),
        None,
    )
    .await;
    assert_eq!(status, 200, "{alpha_a}");
    assert_eq!(alpha_a["hits"].as_array().unwrap().len(), 1);
    let (status, _, alpha_b) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "generation_marker_alpha",
        Some(7),
        None,
    )
    .await;
    assert_eq!(status, 200, "{alpha_b}");
    assert_eq!(alpha_b["outcome"], "exhausted");
    assert_eq!(alpha_b["global_no_match"], true);
    assert!(alpha_b["hits"].as_array().unwrap().is_empty());
    for (port, pin) in [
        (server_a.port, fixture.gen_a.as_str()),
        (server_b.port, fixture.gen_b.as_str()),
    ] {
        let (status, _, dirty) =
            http_literal_page(port, pin, "dirty_live_needle", Some(7), None).await;
        assert_eq!(status, 200, "{dirty}");
        assert_eq!(dirty["outcome"], "exhausted");
        assert_eq!(dirty["global_no_match"], true);
        assert!(dirty["hits"].as_array().unwrap().is_empty());
    }
}

#[tokio::test]
async fn literal_http_validation_cursor_binding_errors_priority_and_continuation_tail() {
    let fixture = build_fixture();
    let pool_b = SearcherPool::open_generation(&fixture.index, &fixture.gen_b, 2).unwrap();
    let app_b = xref_server::router_with_workers(pool_b, None, 2, Vec::new());
    let server_b = TestServer::start(app_b).await;
    let pool_a = SearcherPool::open_generation(&fixture.index, &fixture.gen_a, 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let server_a = TestServer::start(app_a).await;

    // Strict once-decoded raw whitelist / duplicates / malformed / invalid UTF8.
    let pin = query_encode(&fixture.gen_b);
    let raw_reject_cases: Vec<(&str, String)> = vec![
        (
            "unknown offset",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&offset=1"),
        ),
        (
            "unknown mount",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&mount=a"),
        ),
        (
            "unknown scope_evidence",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&scope_evidence=1"),
        ),
        (
            "unknown budget raise",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&max_content_read_bytes=999999999"),
        ),
        (
            "unknown budget alias",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&budget=1"),
        ),
        (
            "unknown page_size",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&page_size=1"),
        ),
        (
            "unknown future",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&future=1"),
        ),
        (
            "unknown uppercase key",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&Q=needle"),
        ),
        (
            "duplicate q",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&q=needle"),
        ),
        (
            "duplicate encoded key",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&%71=needle"),
        ),
        (
            "duplicate snapshot_id",
            format!("{ROUTE}?snapshot_id={pin}&snapshot_id={pin}&q=needle"),
        ),
        (
            "duplicate limit",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&limit=7&limit=7"),
        ),
        (
            "duplicate cursor",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&cursor=a&cursor=b"),
        ),
        (
            "malformed value percent",
            format!("{ROUTE}?snapshot_id={pin}&q=%ZZ"),
        ),
        (
            "truncated value percent",
            format!("{ROUTE}?snapshot_id={pin}&q=%2"),
        ),
        (
            "malformed key percent",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&%ZZ=1"),
        ),
        (
            "invalid UTF-8 q",
            format!("{ROUTE}?snapshot_id={pin}&q=%FF"),
        ),
        (
            "invalid UTF-8 cursor",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&cursor=%FF"),
        ),
        (
            "invalid UTF-8 snapshot_id",
            format!("{ROUTE}?snapshot_id=%FF&q=needle"),
        ),
    ];
    for (label, uri) in raw_reject_cases {
        let (status, _, error) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 400, "{label}: {error}");
        assert_eq!(error["code"], "bad_request", "{label}: {error}");
        assert_eq!(error["retryable"], false, "{label}: {error}");
    }
    // Missing/empty q and limit/cursor empty values are handler-typed 400.
    for (label, uri) in [
        ("missing q", format!("{ROUTE}?snapshot_id={pin}")),
        ("empty q", format!("{ROUTE}?snapshot_id={pin}&q=")),
        (
            "empty limit",
            format!("{ROUTE}?snapshot_id={pin}&q=needle&limit="),
        ),
    ] {
        let (status, _, error) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 400, "{label}: {error}");
        assert_eq!(error["code"], "bad_request", "{label}: {error}");
    }

    // Missing/empty pin and wrong pin (no CURRENT fallback).
    for uri in [
        literal_uri(&fixture.gen_b, "needle", "").replace(
            &format!("snapshot_id={}&", query_encode(&fixture.gen_b)),
            "",
        ),
        format!("{ROUTE}?q=needle"),
        format!("{ROUTE}?snapshot_id=&q=needle"),
    ] {
        let (status, _, error) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 400, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(error["error"].as_str().unwrap().contains("snapshot_id"));
    }
    let (status, _, error) = get_json(
        server_b.port,
        &format!("{ROUTE}?snapshot_id=wrong-pin&q=needle&limit=0&cursor=%ZZ"),
    )
    .await;
    // Raw syntax/once-decode precedes handler pin validation; use valid raw syntax.
    assert_eq!(status, 400);
    assert_eq!(error["code"], "bad_request");
    let (status, _, error) = get_json(
        server_b.port,
        &format!("{ROUTE}?snapshot_id=wrong-pin&q=needle&limit=0"),
    )
    .await;
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
    let (status, _, error) = get_json(
        server_b.port,
        &format!("{ROUTE}?snapshot_id=wrong-pin&q=%2Fneedle%2F&limit=0&cursor=bad"),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(error["code"], "snapshot_mismatch");

    // Missing/empty pin wins over limit/query/cursor validation.
    for uri in [
        format!("{ROUTE}?snapshot_id=&q=%2Fbad%2F&limit=0&cursor=bad"),
        format!("{ROUTE}?q=%2Fbad%2F&limit=0&cursor=bad"),
    ] {
        let (status, _, error) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 400, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(error["error"].as_str().unwrap().contains("snapshot_id"));
    }
    // Non-empty wrong pins (padded, CURRENT, old) are exact mismatches 409.
    for wrong_pin in [
        format!(" {} ", fixture.gen_b),
        "CURRENT".to_string(),
        fixture.gen_a.clone(),
    ] {
        let uri = format!(
            "{ROUTE}?snapshot_id={}&q=needle&limit=0&cursor=bad",
            query_encode(&wrong_pin)
        );
        let (status, _, error) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 409, "pin {wrong_pin:?}: {error}");
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    // Limit validation before query/cursor, no clamp.
    for bad_limit in [
        "0",
        "201",
        "-1",
        "+1",
        "1.0",
        "",
        "abc",
        "999999999999999999999999999",
    ] {
        let uri = format!(
            "{ROUTE}?snapshot_id={}&q=needle&limit={}",
            query_encode(&fixture.gen_b),
            query_encode(bad_limit)
        );
        let (status, _, error) = get_json(server_b.port, &uri).await;
        assert_eq!(status, 400, "limit {bad_limit:?}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(
            error["error"].as_str().unwrap().contains("limit"),
            "limit {bad_limit:?}: {error}"
        );
    }
    let (status, _, error) = get_json(
        server_b.port,
        &format!(
            "{ROUTE}?snapshot_id={}&q=%2Fneedle%2F&limit=0&cursor=bad",
            query_encode(&fixture.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 400);
    assert!(error["error"].as_str().unwrap().contains("limit"));

    // Unsupported query shapes after valid pin+limit; query precedes cursor.
    for bad_q in [
        "/needle/",
        "needle extra",
        "file:a needle",
        "lang:c needle",
        "sym:foo needle",
        "-path:x needle",
        "",
    ] {
        let (status, _, error) =
            http_literal_page(server_b.port, &fixture.gen_b, bad_q, Some(0), None).await;
        // limit=0 takes precedence, proving limit before query.
        assert_eq!(status, 400);
        assert!(error["error"].as_str().unwrap().contains("limit"));
        let (status, _, error) = http_literal_page(
            server_b.port,
            &fixture.gen_b,
            bad_q,
            Some(7),
            Some("bad-cursor"),
        )
        .await;
        assert_eq!(status, 400, "{bad_q}: {error}");
        assert_eq!(error["code"], "bad_request", "{bad_q}: {error}");
        assert!(
            !error["error"].as_str().unwrap().contains("cursor"),
            "{bad_q}: query error must precede cursor: {error}"
        );
    }

    // Empty phrase and oversized literal are typed query 400 before cursor.
    for bad_q in ["\"\"".to_string(), "x".repeat(4097)] {
        let (status, _, error) = http_literal_page(
            server_b.port,
            &fixture.gen_b,
            &bad_q,
            Some(7),
            Some("bad-cursor"),
        )
        .await;
        assert_eq!(status, 400, "{}: {error}", &bad_q[..bad_q.len().min(16)]);
        assert_eq!(error["code"], "bad_request");
        assert!(
            !error["error"].as_str().unwrap().contains("cursor"),
            "query literal error must precede cursor: {error}"
        );
    }

    // First page / cursor generation and binding errors.
    let (status, _, first) =
        http_literal_page(server_b.port, &fixture.gen_b, "dense_needle", Some(7), None).await;
    assert_eq!(status, 200);
    assert_eq!(first["outcome"], "has_more");
    let cursor = first["next_cursor"].as_str().unwrap().to_string();
    assert!(cursor.starts_with("lsf1."));
    assert!(cursor.len() <= 4096);
    // Replaying the same continuation cursor is deterministic/stable and never
    // mutates server state (stateless token continuation, no session).
    let (status, _, replay_one) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some(&cursor),
    )
    .await;
    assert_eq!(status, 200, "{replay_one}");
    assert_literal_shape(&replay_one, 7);
    assert_eq!(replay_one["continuation"], true);
    let (status, _, replay_two) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some(&cursor),
    )
    .await;
    assert_eq!(status, 200, "{replay_two}");
    assert_eq!(replay_one, replay_two);

    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some(""),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["code"], "invalid_cursor");
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some("not-a-token"),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["code"], "invalid_cursor");
    let wrong_version = format!("lsf2{}", &cursor[4..]);
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some(&wrong_version),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["code"], "unsupported_cursor_version");
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "bulk_needle",
        Some(7),
        Some(&cursor),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(error["code"], "cursor_query_mismatch");
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "\"dense_needle\"",
        Some(7),
        Some(&cursor),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(error["code"], "cursor_query_mismatch");
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "case:yes dense_needle",
        Some(7),
        Some(&cursor),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(error["code"], "cursor_case_mismatch");
    let (status, _, error) = http_literal_page(
        server_a.port,
        &fixture.gen_a,
        "dense_needle",
        Some(7),
        Some(&cursor),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(error["code"], "snapshot_mismatch");

    // Tampered checksum and oversized token are 400 invalid_cursor.
    let mut tampered = cursor.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == '0' { '1' } else { '0' });
    for bad_token in [tampered, format!("lsf1.{}", "0".repeat(5000))] {
        let (status, _, error) = http_literal_page(
            server_b.port,
            &fixture.gen_b,
            "dense_needle",
            Some(7),
            Some(&bad_token),
        )
        .await;
        assert_eq!(status, 400, "{error}");
        assert_eq!(error["code"], "invalid_cursor");
    }

    // Forged valid-checksum cursor pointing mid-UTF-8-character is rejected.
    let unicode_rank = git_tree_paths(&fixture.root, &fixture.commit_a)
        .iter()
        .position(|candidate| candidate == UNICODE_PATH)
        .unwrap();
    let unicode_bytes = git_blob_bytes(&fixture.root, &fixture.commit_a, UNICODE_PATH);
    let first_non_ascii = unicode_bytes
        .iter()
        .position(|byte| *byte >= 0x80)
        .expect("unicode fixture has non-ASCII bytes");
    let mid_char = first_non_ascii + 1;
    assert!(!std::str::from_utf8(&unicode_bytes)
        .unwrap()
        .is_char_boundary(mid_char));
    let boundary_cursor = forged_cursor(
        &fixture.gen_a,
        "中文 😀 café",
        "phrase",
        false,
        (0, 0),
        (unicode_rank, mid_char),
    );
    let (status, _, error) = http_literal_page(
        server_a.port,
        &fixture.gen_a,
        "\"中文 😀 café\"",
        Some(7),
        Some(&boundary_cursor),
    )
    .await;
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], "invalid_cursor");

    // Forged valid-checksum non-advancing and invalid positions.
    let non_advancing = forged_cursor(
        &fixture.gen_b,
        "dense_needle",
        "substring",
        false,
        (0, 0),
        (0, 0),
    );
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some(&non_advancing),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["code"], "non_advancing_cursor");
    let bad_position = forged_cursor(
        &fixture.gen_b,
        "dense_needle",
        "substring",
        false,
        (0, 0),
        (9999, 0),
    );
    let (status, _, error) = http_literal_page(
        server_b.port,
        &fixture.gen_b,
        "dense_needle",
        Some(7),
        Some(&bad_position),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["code"], "invalid_cursor");

    // Empty first-page exhausted is global no-match; a valid cursor pointing
    // after the single hit yields an empty continuation exhausted tail with
    // continuation=true and global_no_match=false.
    let single_oracle = oracle_regex_hits(
        &fixture.root,
        &fixture.commit_a,
        "generation_marker_alpha",
        false,
    );
    let path = single_oracle[0]["path"].as_str().unwrap();
    let end_byte = single_oracle[0]["end_byte"].as_u64().unwrap() as usize;
    let rank = git_tree_paths(&fixture.root, &fixture.commit_a)
        .iter()
        .position(|candidate| candidate == path)
        .unwrap();
    let tail_cursor = forged_cursor(
        &fixture.gen_a,
        "generation_marker_alpha",
        "substring",
        false,
        (0, 0),
        (rank, end_byte),
    );
    let (status, _, tail_page) = http_literal_page(
        server_a.port,
        &fixture.gen_a,
        "generation_marker_alpha",
        Some(7),
        Some(&tail_cursor),
    )
    .await;
    assert_eq!(status, 200, "{tail_page}");
    assert_eq!(tail_page["continuation"], true);
    assert_eq!(tail_page["outcome"], "exhausted");
    assert_eq!(tail_page["hits"], json!([]));
    assert_eq!(tail_page["global_no_match"], false);
    assert_eq!(tail_page["next_cursor"], Value::Null);
    assert_eq!(tail_page["continuable"], false);

    let absent_q = "generation_marker_absent_unique_xyz";
    let (status, _, absent_page) =
        http_literal_page(server_a.port, &fixture.gen_a, absent_q, Some(7), None).await;
    assert_eq!(status, 200, "{absent_page}");
    assert_eq!(absent_page["continuation"], false);
    assert_eq!(absent_page["outcome"], "exhausted");
    assert_eq!(absent_page["hits"], json!([]));
    assert_eq!(absent_page["global_no_match"], true);
    assert_eq!(absent_page["next_cursor"], Value::Null);
    assert_eq!(absent_page["continuable"], false);

    // Cooperative deadline with Duration::ZERO: valid -> 504, while pin/query
    // errors keep precedence over deadline.
    let pool_zero = SearcherPool::open_generation(&fixture.index, &fixture.gen_b, 2).unwrap();
    let app_zero = xref_server::router_with_workers_and_limits(
        pool_zero,
        None,
        2,
        Vec::new(),
        None,
        Some(Duration::ZERO),
    );
    let server_zero = TestServer::start(app_zero).await;
    let (status, _, error) =
        http_literal_page(server_zero.port, &fixture.gen_b, "needle", Some(7), None).await;
    assert_eq!(status, 504, "{error}");
    assert_eq!(error["code"], "search_deadline_exceeded");
    assert_eq!(error["retryable"], false);
    // Empty finite candidate also hits deadline gate (no Ok Exhausted).
    let (status, _, error) =
        http_literal_page(server_zero.port, &fixture.gen_b, absent_q, Some(7), None).await;
    assert_eq!(status, 504, "{error}");
    assert_eq!(error["code"], "search_deadline_exceeded");
    let (status, _, error) =
        http_literal_page(server_zero.port, "wrong-pin", "needle", Some(7), None).await;
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
    let (status, _, error) =
        http_literal_page(server_zero.port, &fixture.gen_b, "/regex/", Some(7), None).await;
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], "bad_request");
    let (status, _, error) = http_literal_page(
        server_zero.port,
        &fixture.gen_b,
        "needle",
        Some(7),
        Some("bad"),
    )
    .await;
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], "invalid_cursor");
}
