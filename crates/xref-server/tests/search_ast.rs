//! HTTP tests for the opt-in text/path AST search entry (#59).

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

fn query_uri(base: &str, q: &str, snapshot: &str) -> String {
    let encoded = q
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect::<String>();
    format!("{base}?q={encoded}&snapshot_id={snapshot}")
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
