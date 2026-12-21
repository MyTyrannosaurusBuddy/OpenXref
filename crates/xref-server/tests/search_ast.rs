//! HTTP tests for the opt-in text/path AST search entry (#59).

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{AstPlannerBudget, SearcherPool};
use xref_search::{parse_query_ast, Expr, QueryAst};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn uri_component(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect::<String>()
}

fn query_uri(base: &str, q: &str, snapshot: &str) -> String {
    format!("{base}?q={}&snapshot_id={snapshot}", uri_component(q))
}

fn query_uri_paged(
    base: &str,
    q: &str,
    snapshot: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut uri = query_uri(base, q, snapshot);
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", uri_component(cursor)));
    }
    uri
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(raw: &str) -> Vec<u8> {
    (0..raw.len() / 2)
        .map(|index| u8::from_str_radix(&raw[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

const CORPUS: &[(&str, &str)] = &[
    ("src/a.c", "alpha 猫 beta\n猫猫 alpha\n"),
    ("src/b.c", "beta only\n"),
    ("docs/note.md", "alpha\n"),
    ("other/c.txt", "猫 狗 alpha beta\n"),
    ("src/neg.c", "forbidden alpha\n"),
];

fn fixture(corpus: &[(&str, &str)]) -> (tempfile::TempDir, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in corpus {
        write(root.path(), rel, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    (root, idx)
}

fn utf16_position(text: &str, byte_offset: usize) -> (u32, u32) {
    let mut line = 0u32;
    let mut character = 0u32;
    for (index, ch) in text.char_indices() {
        if index >= byte_offset {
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

/// Independent recursive oracle for the small text/path corpus. It does not
/// call the production evaluator or planner; path values in this fixture are
/// plain lowercase substrings so regex equivalence is trivial.
fn oracle_expr(expr: &Expr, path: &str, text: &str) -> (bool, Vec<(usize, usize)>) {
    match expr {
        Expr::Text { value, .. } => {
            let hits: Vec<(usize, usize)> = text
                .match_indices(value)
                .map(|(start, matched)| (start, start + matched.len()))
                .collect();
            (!hits.is_empty(), hits)
        }
        Expr::File { value, .. } => (
            path.to_ascii_lowercase()
                .contains(&value.to_ascii_lowercase()),
            Vec::new(),
        ),
        Expr::Not { inner } => {
            let (matched, _) = oracle_expr(inner, path, text);
            (!matched, Vec::new())
        }
        Expr::And { left, right } => {
            let (lm, mut lh) = oracle_expr(left, path, text);
            let (rm, mut rh) = oracle_expr(right, path, text);
            if lm && rm {
                lh.append(&mut rh);
                lh.sort();
                lh.dedup();
                (true, lh)
            } else {
                (false, Vec::new())
            }
        }
        Expr::Or { left, right } => {
            let (lm, mut lh) = oracle_expr(left, path, text);
            let (rm, mut rh) = oracle_expr(right, path, text);
            if lm || rm {
                if !lm {
                    lh.clear();
                }
                if rm {
                    lh.append(&mut rh);
                }
                lh.sort();
                lh.dedup();
                (true, lh)
            } else {
                (false, Vec::new())
            }
        }
    }
}

fn oracle_files(ast: &QueryAst, corpus: &[(&str, &str)]) -> Vec<Value> {
    let mut files = Vec::new();
    for (path, text) in corpus {
        let (matched, hits) = oracle_expr(&ast.root, path, text);
        if !matched {
            continue;
        }
        let hits: Vec<Value> = hits
            .into_iter()
            .map(|(start, end)| {
                let (sl, sc) = utf16_position(text, start);
                let (el, ec) = utf16_position(text, end);
                json!({
                    "start_byte": start,
                    "end_byte": end,
                    "start_line": sl,
                    "start_character": sc,
                    "end_line": el,
                    "end_character": ec,
                })
            })
            .collect();
        files.push(json!({"path": path, "hits": hits}));
    }
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    files
}

#[tokio::test]
async fn search_ast_http_matches_independent_exact_oracle_and_keeps_legacy_search() {
    let (_root, idx) = fixture(CORPUS);
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let queries = [
        "alpha AND beta",
        "alpha OR 猫",
        "NOT forbidden",
        "alpha AND NOT forbidden",
        "file:src/ AND 猫",
        "path:docs/ OR file:src/",
        "file:src/",
        "NOT file:docs/",
        "(alpha OR beta) AND NOT 猫",
        "NOT NOT 猫",
        "alpha OR beta AND NOT forbidden",
    ];
    for query in queries {
        let ast = parse_query_ast(query).unwrap();
        let expected = oracle_files(&ast, CORPUS);
        let (status, response) =
            get(&app, &query_uri("/api/v1/search/ast", query, &snapshot)).await;
        assert_eq!(status, StatusCode::OK, "{query}: {response}");
        assert_eq!(response["snapshot_id"], snapshot, "{query}");
        assert_eq!(response["files"], json!(expected), "{query}");
        assert_eq!(response["complete"], true, "{query}: {response}");
        assert_eq!(response["truncated"], false, "{query}: {response}");
        assert!(response["partial_reason"].is_null(), "{query}: {response}");
        assert_eq!(
            response["scanned_files"], response["candidate_files"],
            "{query}: small fixture evaluates all candidates"
        );
    }

    // Unicode exact byte and UTF-16 ranges for `猫` (3 UTF-8 bytes, 1 UTF-16
    // code unit), including multiple non-overlapping occurrences.
    let (status, response) = get(&app, &query_uri("/api/v1/search/ast", "猫", &snapshot)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let a = response["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "src/a.c")
        .unwrap();
    assert_eq!(
        a["hits"],
        json!([
            {
                "start_byte": 6, "end_byte": 9,
                "start_line": 0, "start_character": 6,
                "end_line": 0, "end_character": 7
            },
            {
                "start_byte": 15, "end_byte": 18,
                "start_line": 1, "start_character": 0,
                "end_line": 1, "end_character": 1
            },
            {
                "start_byte": 18, "end_byte": 21,
                "start_line": 1, "start_character": 1,
                "end_line": 1, "end_character": 2
            }
        ]),
        "{a}"
    );

    // Path-only branches match files with empty hit evidence, never errors.
    let (status, only_src) = get(
        &app,
        &query_uri("/api/v1/search/ast", "file:src/", &snapshot),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{only_src}");
    let paths: Vec<&str> = only_src["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["src/a.c", "src/b.c", "src/neg.c"]);
    assert!(only_src["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|file| file["hits"] == json!([])));

    // Unsupported fields/patterns are typed 400 errors with the stable parser
    // kind in the body, never silently ignored.
    for (query, kind) in [
        ("lang:c", "unsupported_field"),
        ("sym:main", "unsupported_field"),
        ("repo:platform", "unsupported_field"),
        ("case:yes", "unsupported_field"),
        ("/alpha/", "unsupported_pattern"),
        ("alpha AND lang:c", "unsupported_field"),
    ] {
        let (status, error) = get(&app, &query_uri("/api/v1/search/ast", query, &snapshot)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains(&format!("invalid query AST ({kind}):")),
            "{query}: {error}"
        );
    }

    // A syntactically accepted `file:` value that is not a valid regex is still
    // rejected as typed 400 rather than being treated as a literal or ignored.
    let (status, invalid_pattern) =
        get(&app, &query_uri("/api/v1/search/ast", "file:[", &snapshot)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid_pattern}");
    assert_eq!(invalid_pattern["code"], "bad_request");
    assert_eq!(invalid_pattern["retryable"], false);
    assert!(
        invalid_pattern["error"]
            .as_str()
            .unwrap()
            .contains("invalid path pattern"),
        "{invalid_pattern}"
    );

    // A stale/wrong snapshot pin is the same typed 409 contract as old routes.
    let (status, mismatch) = get(
        &app,
        &query_uri("/api/v1/search/ast", "alpha", "gen-not-loaded"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{mismatch}");
    assert_eq!(mismatch["code"], "snapshot_mismatch");

    // Existing /search route keeps its legacy case-insensitive semantics and
    // response shape (no `files` key); the AST path is strictly case-sensitive.
    let (status, legacy) = get(&app, &query_uri("/api/v1/search", "ALPHA", &snapshot)).await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert!(legacy.get("files").is_none(), "{legacy}");
    assert!(legacy.get("partial_reason").is_none(), "{legacy}");
    assert!(!legacy["hits"].as_array().unwrap().is_empty(), "{legacy}");
    assert_eq!(legacy["complete"], true, "{legacy}");
    let (status, ast_upper) = get(&app, &query_uri("/api/v1/search/ast", "ALPHA", &snapshot)).await;
    assert_eq!(status, StatusCode::OK, "{ast_upper}");
    assert_eq!(ast_upper["files"], json!([]), "{ast_upper}");

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/search/ast"));
    assert_eq!(caps["features"]["query_ast_text_path"], true);
}

fn flatten_hit_items(response: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for file in response["files"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap().to_string();
        for hit in file["hits"].as_array().unwrap() {
            out.push((path.clone(), hit.clone()));
        }
    }
    out
}

fn oracle_hit_items(ast: &QueryAst, corpus: &[(String, String)]) -> Vec<(String, Value)> {
    let mut sorted = corpus.to_vec();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));
    let mut out = Vec::new();
    for (path, text) in sorted {
        let (matched, hits) = oracle_expr(&ast.root, &path, &text);
        if !matched {
            continue;
        }
        for (start, end) in hits {
            let (sl, sc) = utf16_position(&text, start);
            let (el, ec) = utf16_position(&text, end);
            out.push((
                path.clone(),
                json!({
                    "start_byte": start,
                    "end_byte": end,
                    "start_line": sl,
                    "start_character": sc,
                    "end_line": el,
                    "end_character": ec,
                }),
            ));
        }
    }
    out
}

#[tokio::test]
async fn search_ast_cursor_pages_match_full_oracle_including_over_500_hits_and_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let big = "tok ".repeat(1200);
    let corpus = vec![
        ("a.c".to_string(), "tok tok tok\n".to_string()),
        ("big.c".to_string(), big),
        ("z.c".to_string(), "tok".to_string()),
        ("empty.c".to_string(), "no match here".to_string()),
    ];
    for (path, content) in &corpus {
        write(root.path(), path, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    // Text query: 3 hits in a.c + 1200 in big.c + 1 in z.c = 1204 items.
    // limit=500 yields 3 pages; page 1 crosses the a.c -> big.c boundary and
    // splits big.c mid-file, page 3 crosses big.c -> z.c.
    let ast = parse_query_ast("tok").unwrap();
    let expected = oracle_hit_items(&ast, &corpus);
    assert_eq!(expected.len(), 1204);
    let mut cursor: Option<String> = None;
    let mut collected: Vec<(String, Value)> = Vec::new();
    let mut pages = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    loop {
        let uri = query_uri_paged(
            "/api/v1/search/ast",
            "tok",
            &snapshot,
            Some(500),
            cursor.as_deref(),
        );
        let (status, page) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        pages += 1;
        assert_eq!(page["exhausted"], false, "{page}");
        assert_eq!(page["truncated"], false, "{page}");
        assert_eq!(page["full_scan"], false, "{page}");
        let items = flatten_hit_items(&page);
        assert!(items.len() <= 500);
        for (path, hit) in &items {
            let key = format!("{path}:{hit}");
            assert!(
                seen.insert(key),
                "duplicate item across pages: {path} {hit}"
            );
            collected.push((path.clone(), hit.clone()));
        }
        cursor = page["next_cursor"].as_str().map(str::to_string);
        assert_eq!(page["partial"], cursor.is_some(), "{page}");
        assert_eq!(
            page["complete"],
            cursor.is_none(),
            "non-final page must not report complete: {page}"
        );
        if cursor.is_none() {
            break;
        }
        assert!(pages < 10, "cursor pagination did not terminate");
    }
    assert_eq!(pages, 3);
    assert_eq!(collected, expected);
    let big_hits = collected.iter().filter(|(path, _)| path == "big.c").count();
    assert_eq!(big_hits, 1200, "single file >500 hits must span pages");

    // Path-only query: every matched file is one empty-hit file item, so
    // limit=1 walks each multi-file boundary in order without loss/dup.
    // (`file:c` is a plain substring/regex used by the independent oracle too.)
    let ast = parse_query_ast("file:c").unwrap();
    let mut expected_files = Vec::new();
    for (path, text) in &corpus {
        let (matched, hits) = oracle_expr(&ast.root, path, text);
        if matched {
            assert!(hits.is_empty());
            expected_files.push((path.clone(), json!([])));
        }
    }
    expected_files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut cursor: Option<String> = None;
    let mut files_collected = Vec::new();
    let mut pages = 0usize;
    loop {
        let uri = query_uri_paged(
            "/api/v1/search/ast",
            "file:c",
            &snapshot,
            Some(1),
            cursor.as_deref(),
        );
        let (status, page) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        pages += 1;
        let files = page["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "{page}");
        files_collected.push((
            files[0]["path"].as_str().unwrap().to_string(),
            files[0]["hits"].clone(),
        ));
        cursor = page["next_cursor"].as_str().map(str::to_string);
        assert_eq!(page["partial"], cursor.is_some(), "{page}");
        assert_eq!(page["complete"], cursor.is_none(), "{page}");
        if cursor.is_none() {
            break;
        }
        assert!(pages < 10, "path-only cursor did not terminate");
    }
    assert_eq!(pages, 4);
    assert_eq!(files_collected, expected_files);
}

#[tokio::test]
async fn search_ast_cursor_rejects_wrong_query_pin_plan_and_corrupt_versions() {
    let (_root, idx) = fixture(CORPUS);
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 1, Vec::new());

    let (status, first) = get(
        &app,
        &query_uri_paged("/api/v1/search/ast", "alpha", &snapshot, Some(1), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["partial"], true, "{first}");
    let cursor = first["next_cursor"].as_str().unwrap().to_string();

    // Equivalent AST spelling (extra whitespace) is accepted: the cursor
    // binds the normalized AST digest, not the raw query string.
    let (status, continued) = get(
        &app,
        &query_uri_paged(
            "/api/v1/search/ast",
            "  alpha  ",
            &snapshot,
            Some(1),
            Some(&cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{continued}");

    let (status, wrong_query) = get(
        &app,
        &query_uri_paged(
            "/api/v1/search/ast",
            "beta",
            &snapshot,
            Some(1),
            Some(&cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_query}");
    assert_eq!(wrong_query["code"], "cursor_query_mismatch");

    let (status, wrong_pin) = get(
        &app,
        &query_uri_paged(
            "/api/v1/search/ast",
            "alpha",
            "gen-not-loaded",
            Some(1),
            Some(&cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_pin}");
    assert_eq!(wrong_pin["code"], "snapshot_mismatch");

    let (status, malformed) = get(
        &app,
        &query_uri_paged(
            "/api/v1/search/ast",
            "alpha",
            &snapshot,
            Some(1),
            Some("deadbeef"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{malformed}");
    assert_eq!(malformed["code"], "invalid_cursor");

    let (status, non_hex) = get(
        &app,
        &query_uri_paged(
            "/api/v1/search/ast",
            "alpha",
            &snapshot,
            Some(1),
            Some("zz"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{non_hex}");
    assert_eq!(non_hex["code"], "invalid_cursor");

    let mut cursor_value: Value =
        serde_json::from_slice(&hex_decode(&cursor)).expect("cursor JSON");
    cursor_value["v"] = json!(999);
    let bad_version_cursor = hex_encode(&serde_json::to_vec(&cursor_value).unwrap());
    let (status, bad_version) = get(
        &app,
        &query_uri_paged(
            "/api/v1/search/ast",
            "alpha",
            &snapshot,
            Some(1),
            Some(&bad_version_cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_version}");
    assert_eq!(bad_version["code"], "unsupported_cursor_version");

    // Same snapshot/query with a degraded planner budget changes the plan
    // mode; a cursor minted under exact candidates must not continue there.
    let low_pool = SearcherPool::open(idx.path(), 1).unwrap();
    let low_budget = xref_server::router_with_workers_and_ast_budget(
        low_pool,
        None,
        1,
        Vec::new(),
        AstPlannerBudget {
            max_universe_files: 1,
            ..AstPlannerBudget::default()
        },
    );
    let (status, plan_mismatch) = get(
        &low_budget,
        &query_uri_paged(
            "/api/v1/search/ast",
            "alpha",
            &snapshot,
            Some(1),
            Some(&cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{plan_mismatch}");
    assert_eq!(plan_mismatch["code"], "cursor_plan_mismatch");

    for limit in [0usize, 501] {
        let (status, invalid_limit) = get(
            &app,
            &query_uri_paged("/api/v1/search/ast", "alpha", &snapshot, Some(limit), None),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid_limit}");
        assert_eq!(invalid_limit["code"], "bad_request");
    }
}

#[tokio::test]
async fn search_ast_budget_exhausted_is_distinct_from_partial_and_resumable() {
    let (_root, idx) = fixture(CORPUS);
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let low_budget = xref_server::router_with_workers_and_ast_budget(
        pool,
        None,
        1,
        Vec::new(),
        AstPlannerBudget {
            max_universe_files: 1,
            ..AstPlannerBudget::default()
        },
    );
    let ast = parse_query_ast("alpha").unwrap();
    let corpus: Vec<(String, String)> = CORPUS
        .iter()
        .map(|(path, text)| (path.to_string(), text.to_string()))
        .collect();
    let expected: Vec<(String, Value)> = oracle_hit_items(&ast, &corpus)
        .into_iter()
        .filter(|(_, hit)| hit.get("start_byte").is_some())
        .collect();
    assert!(expected.len() > 2, "{expected:?}");

    // Budget exhausted but all hits fit one page: exhausted=true, partial=false,
    // next_cursor=null, complete=false.
    let (status, single) = get(
        &low_budget,
        &query_uri_paged("/api/v1/search/ast", "alpha", &snapshot, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{single}");
    assert_eq!(single["exhausted"], true, "{single}");
    assert_eq!(single["partial"], false, "{single}");
    assert_eq!(single["truncated"], true, "{single}");
    assert_eq!(single["complete"], false, "{single}");
    assert!(single["next_cursor"].is_null(), "{single}");
    assert_eq!(
        single["partial_reason"],
        "candidate_planner_budget_exhausted"
    );

    // Limit=2 splits the 5 hits into 3 pages: exhausted=true and partial=true
    // together; continuation stays in degraded mode (same budget) and returns
    // all hits.
    let mut cursor: Option<String> = None;
    let mut collected = Vec::new();
    let mut pages = 0usize;
    loop {
        let uri = query_uri_paged(
            "/api/v1/search/ast",
            "alpha",
            &snapshot,
            Some(2),
            cursor.as_deref(),
        );
        let (status, page) = get(&low_budget, &uri).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        pages += 1;
        assert_eq!(page["exhausted"], true, "{page}");
        assert_eq!(page["full_scan"], true, "{page}");
        assert_eq!(page["truncated"], true, "{page}");
        assert_eq!(page["partial_reason"], "candidate_planner_budget_exhausted");
        assert_eq!(page["complete"], false, "{page}");
        collected.extend(flatten_hit_items(&page));
        cursor = page["next_cursor"].as_str().map(str::to_string);
        assert_eq!(page["partial"], cursor.is_some(), "{page}");
        if cursor.is_none() {
            break;
        }
        assert!(pages < 10, "degraded cursor did not terminate");
    }
    assert_eq!(pages, 3);
    assert_eq!(collected, expected);
}

#[tokio::test]
async fn search_ast_empty_candidates_do_not_touch_files_table() {
    let (_root, idx) = fixture(CORPUS);
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 1, Vec::new());

    // Deterministic canary: after the snapshot is loaded, rename the SQLite
    // `files` table in a separate connection. Empty candidate planning works
    // from the loaded snapshot; if the handler ran all_files()/any files
    // table query it would now fail with "no such table: files".
    let sqlite = idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("index.sqlite");
    let conn = rusqlite::Connection::open(&sqlite).unwrap();
    conn.execute_batch("ALTER TABLE files RENAME TO files_unavailable")
        .unwrap();
    drop(conn);

    let (status, response) = get(
        &app,
        &query_uri("/api/v1/search/ast", "file:no-such-dir/", &snapshot),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["files"], json!([]));
    assert_eq!(response["candidate_files"], 0);
    assert_eq!(response["scanned_files"], 0);
    assert_eq!(response["full_scan"], false);
    assert_eq!(response["complete"], true);
    assert_eq!(response["truncated"], false);
    assert!(response["partial_reason"].is_null());
}

#[tokio::test]
async fn search_ast_candidate_budget_degradation_is_complete_false_but_never_misses() {
    let (_root, idx) = fixture(CORPUS);
    let query = "alpha AND NOT forbidden";
    let ast = parse_query_ast(query).unwrap();
    let expected = oracle_files(&ast, CORPUS);

    // Normal budget: finite candidates, complete true.
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let normal = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, response) = get(&normal, &query_uri("/api/v1/search/ast", query, &snapshot)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["files"], json!(expected));
    assert_eq!(response["complete"], true);
    assert_eq!(response["truncated"], false);
    assert_eq!(response["full_scan"], false);
    assert!(response["candidate_files"].as_u64().unwrap() < CORPUS.len() as u64);

    // Exhaust planner universe budget: full-scan fallback still evaluates every
    // file and returns all actual matches, but cannot report complete.
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let budget = AstPlannerBudget {
        max_universe_files: 1,
        ..AstPlannerBudget::default()
    };
    let degraded =
        xref_server::router_with_workers_and_ast_budget(pool, None, 2, Vec::new(), budget);
    let (status, response) = get(
        &degraded,
        &query_uri("/api/v1/search/ast", query, &snapshot),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["files"],
        json!(expected),
        "degraded plan must not miss"
    );
    assert_eq!(response["full_scan"], true);
    assert_eq!(response["complete"], false);
    assert_eq!(response["truncated"], true);
    assert_eq!(
        response["partial_reason"],
        "candidate_planner_budget_exhausted"
    );
    assert_eq!(response["candidate_files"], CORPUS.len());
    assert_eq!(response["scanned_files"], CORPUS.len());
}
