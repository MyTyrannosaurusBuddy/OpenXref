//! HTTP contract tests for `GET /api/v1/files/basename` (#87).
//!
//! The route is a thin adapter over the accepted #86
//! `Searcher::file_basename_top_k` library query. These tests exercise the real
//! router with an immutable snapshot, per-case oracle parity, strict query
//! key/value encoding, typed errors, capability advertisement, HEAD handling,
//! legacy-route regression and bounded library work on a high-duplicate corpus.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    BasenameTopKWork, Searcher, SearcherPool, DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT,
};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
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

fn basename_uri(snapshot: Option<&str>, basename: Option<&str>, limit: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(snapshot) = snapshot {
        parts.push(format!("snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(basename) = basename {
        parts.push(format!("basename={}", query_encode(basename)));
    }
    if let Some(limit) = limit {
        parts.push(format!("limit={limit}"));
    }
    format!("/api/v1/files/basename?{}", parts.join("&"))
}

async fn request(
    app: &axum::Router,
    method: Method,
    uri: &str,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, _, bytes) = request(app, Method::GET, uri).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn files_json(entries: &[xref_index::search::BasenameEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            })
        })
        .collect()
}

fn assert_bounded_library_work(work: BasenameTopKWork, limit: usize, label: &str) {
    assert_eq!(work.algorithm, "sorted_basename_bucket_lookup", "{label}");
    assert_eq!(work.bucket_lookups, 1, "{label}");
    assert_eq!(work.path_comparisons, 0, "{label}");
    assert!(
        work.candidate_entries_accessed <= limit + 1,
        "{label}: candidate access must be at most K+1: {work:?}"
    );
}

async fn assert_page_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    basename: &str,
    limit: Option<usize>,
    label: &str,
) -> (Value, BasenameTopKWork) {
    let snapshot = searcher.snapshot_id();
    let requested_limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
    let oracle = searcher
        .file_basename_top_k(basename, Some(requested_limit))
        .unwrap_or_else(|error| panic!("{label} library oracle: {error:#}"));
    assert_bounded_library_work(oracle.work, requested_limit, label);
    assert_eq!(
        oracle.work.entries_returned,
        oracle.entries.len(),
        "{label}"
    );
    let expected = json!({
        "snapshot_id": snapshot,
        "basename": basename,
        "limit": requested_limit,
        "files": files_json(&oracle.entries),
        "truncated": oracle.truncated,
    });
    let uri = basename_uri(
        Some(snapshot),
        Some(basename),
        limit.map(|l| l.to_string()).as_deref(),
    );
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    assert_eq!(
        body, expected,
        "{label}: HTTP body must match #86 library oracle"
    );
    assert!(
        body.get("work").is_none(),
        "{label}: work must stay internal: {body}"
    );
    assert!(
        body.get("next_cursor").is_none(),
        "{label}: no cursor: {body}"
    );
    assert!(body.get("total").is_none(), "{label}: no total: {body}");
    (body, oracle.work)
}

fn paths(body: &Value) -> Vec<String> {
    body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_string())
        .collect()
}

fn generation_dirs(index: &Path) -> BTreeSet<String> {
    fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[tokio::test]
async fn files_basename_http_matches_library_oracle_and_strict_query_contract() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let corpus = [
        "a/dup.c",
        "b/dup.c",
        "z/deep/dup.c",
        "a/File.c",
        "b/file.c",
        "u1/café.c",
        "u2/cafe\u{0301}.c",
        "sp/space name.c",
        "lit/100%_literal.c",
        "lit/a_b.c",
        "lit/axb.c",
        "lit/double%25.c",
        "lit/double%.c",
        "lit/starX.c",
        "root.c",
    ];
    for path in corpus {
        write(root.path(), path, &format!("// {path}\n"));
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    // Default limit and duplicate basenames across directories: full path
    // byte order, stable, with no total/cursor/work response fields.
    let (dup_default, dup_default_work) =
        assert_page_matches_library(&app, &searcher, "dup.c", None, "dup default").await;
    assert_eq!(dup_default["limit"], DEFAULT_BASENAME_LIMIT);
    assert_eq!(dup_default["basename"], "dup.c");
    assert_eq!(dup_default["snapshot_id"], snapshot);
    assert_eq!(
        paths(&dup_default),
        vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]
    );
    assert_eq!(dup_default["truncated"], false);
    assert_eq!(dup_default_work.bucket_lookups, 1);
    assert_eq!(dup_default_work.path_comparisons, 0);
    assert_eq!(dup_default_work.candidate_entries_accessed, 3);

    // K/K+1 boundaries and min/max limits.
    let (dup_one, dup_one_work) =
        assert_page_matches_library(&app, &searcher, "dup.c", Some(1), "dup K=1").await;
    assert_eq!(paths(&dup_one), vec!["a/dup.c"]);
    assert_eq!(dup_one["truncated"], true);
    assert_eq!(dup_one["limit"], 1);
    assert_eq!(dup_one_work.candidate_entries_accessed, 2);
    let (dup_two, dup_two_work) =
        assert_page_matches_library(&app, &searcher, "dup.c", Some(2), "dup K=2").await;
    assert_eq!(paths(&dup_two), vec!["a/dup.c", "b/dup.c"]);
    assert_eq!(dup_two["truncated"], true);
    assert_eq!(dup_two_work.candidate_entries_accessed, 3);
    let (dup_three, dup_three_work) =
        assert_page_matches_library(&app, &searcher, "dup.c", Some(3), "dup K=3").await;
    assert_eq!(
        paths(&dup_three),
        vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]
    );
    assert_eq!(dup_three["truncated"], false);
    assert_eq!(dup_three_work.candidate_entries_accessed, 3);
    let (dup_max, dup_max_work) = assert_page_matches_library(
        &app,
        &searcher,
        "dup.c",
        Some(MAX_BASENAME_LIMIT),
        "dup K=100",
    )
    .await;
    assert_eq!(dup_max["limit"], MAX_BASENAME_LIMIT);
    assert_eq!(dup_max["truncated"], false);
    assert_eq!(dup_max_work.candidate_entries_accessed, 3);

    // No hit: valid typed 200 with empty files, truncated=false, bucket lookup=1.
    let (missing, missing_work) =
        assert_page_matches_library(&app, &searcher, "missing.c", None, "missing").await;
    assert_eq!(missing["files"], json!([]));
    assert_eq!(missing["truncated"], false);
    assert_eq!(missing_work.bucket_lookups, 1);
    assert_eq!(missing_work.candidate_entries_accessed, 0);

    // Exact literal matching: case, composed/decomposed Unicode, spaces and
    // literal `%`, `_`, `*`; input values are percent-encoded exactly once.
    for (basename, expected_paths) in [
        ("File.c", vec!["a/File.c"]),
        ("file.c", vec!["b/file.c"]),
        ("café.c", vec!["u1/café.c"]),
        ("cafe\u{0301}.c", vec!["u2/cafe\u{0301}.c"]),
        ("cafe.c", vec![]),
        ("space name.c", vec!["sp/space name.c"]),
        ("100%_literal.c", vec!["lit/100%_literal.c"]),
        ("a_b.c", vec!["lit/a_b.c"]),
        ("axb.c", vec!["lit/axb.c"]),
        ("double%25.c", vec!["lit/double%25.c"]),
        ("double%.c", vec!["lit/double%.c"]),
        ("starX.c", vec!["lit/starX.c"]),
        ("star*.c", vec![]),
        ("dup*", vec![]),
        ("*", vec![]),
        ("root.c", vec!["root.c"]),
    ] {
        let (body, _) =
            assert_page_matches_library(&app, &searcher, basename, Some(10), "literal").await;
        assert_eq!(
            paths(&body),
            expected_paths,
            "literal basename {basename:?}"
        );
        assert_eq!(body["truncated"], false);
    }
    // Explicit percent-encoded underscore decodes once and matches `a_b.c`
    // (never `axb.c`); encoded star is an ordinary character, not a wildcard.
    let (status, encoded_underscore) = get(
        &app,
        &format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=a%5Fb.c"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_underscore}");
    assert_eq!(paths(&encoded_underscore), vec!["lit/a_b.c"]);
    let (status, encoded_star) = get(
        &app,
        &format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=%2A"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_star}");
    assert_eq!(encoded_star["files"], json!([]));
    // Percent-encoded known key and value decode exactly once: `%62asename`
    // is accepted as `basename`, and `dup%2Ec` is matched as `dup.c`.
    let (status, encoded_key_value) = get(
        &app,
        &format!("/api/v1/files/basename?snapshot_id={snapshot}&%62asename=dup%2Ec"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_key_value}");
    assert_eq!(
        paths(&encoded_key_value),
        vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]
    );

    // Wrong pin is typed 409 snapshot_mismatch and never falls back to the
    // loaded snapshot; missing/empty pin is typed 400 bad_request.
    for wrong_pin in ["gen-not-loaded", "gen-0", ""] {
        let uri = basename_uri(Some(wrong_pin), Some("dup.c"), None);
        let (status, error) = get(&app, &uri).await;
        if wrong_pin.is_empty() {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{error}");
        }
        assert_eq!(
            error["code"],
            if wrong_pin.is_empty() {
                "bad_request"
            } else {
                "snapshot_mismatch"
            }
        );
        assert_eq!(error["retryable"], false);
        assert!(error.get("files").is_none(), "{error}");
    }
    let (status, missing_snapshot) = get(&app, &basename_uri(None, Some("dup.c"), None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_snapshot}");
    assert_eq!(missing_snapshot["code"], "bad_request");
    assert_eq!(missing_snapshot["retryable"], false);

    // Invalid library-layer basenames (missing/empty, separators, NUL and
    // oversized) are typed 400 with the #86 criteria; the adapter does not
    // duplicate or relax those checks.
    let long_basename = "x".repeat(4097);
    for bad_basename in [
        None,
        Some(""),
        Some("a/dup.c"),
        Some("a\\dup.c"),
        Some("dup\0.c"),
        Some(long_basename.as_str()),
    ] {
        let uri = basename_uri(Some(&snapshot), bad_basename, None);
        let (status, error) = get(&app, &uri).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "basename {bad_basename:?}: {error}"
        );
        assert_eq!(error["code"], "bad_request", "{error}");
        assert_eq!(error["retryable"], false, "{error}");
        assert!(error.get("files").is_none(), "{error}");
    }
    // A raw unencoded space/slash in the query is still decoded exactly once
    // and rejected by the #86 basename criteria rather than accepted.
    let (status, raw_slash) = get(
        &app,
        &format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=a/dup.c"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{raw_slash}");
    assert_eq!(raw_slash["code"], "bad_request");

    // Limit is strict decimal 1..=100, default 20; invalid values are typed
    // 400 and never clamped.
    for bad_limit in [
        "0",
        "101",
        "999",
        "",
        "abc",
        "+1",
        "%2B1",
        "1.0",
        "-1",
        "%201",
        "9999999999999999999999999999999999999999",
    ] {
        let uri = format!(
            "/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&limit={bad_limit}"
        );
        let (status, error) = get(&app, &uri).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "limit={bad_limit:?}: {error}"
        );
        assert_eq!(error["code"], "bad_request", "{error}");
        assert_eq!(error["retryable"], false, "{error}");
        assert!(error.get("files").is_none(), "{error}");
    }

    // Strict query whitelist and strict key/value encoding (once, UTF-8):
    // unknown/percent-encoded keys, duplicates, malformed escapes and invalid
    // UTF-8 all return typed 400 before any query.
    let strict_bad_uris = vec![
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&offset=1"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&cursor=x"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&prefix=dup"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&path=dup.c"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&max%5Flimit=1"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&%70ath=x"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=bad%ZZ"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=%FF"),
        "/api/v1/files/basename?snapshot_id=%FF&basename=dup.c".to_string(),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&limit=1%ZZ"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=%E4%B8"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&%ZZ=1"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&%FF=1"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&basename=dup.c"),
        format!(
            "/api/v1/files/basename?snapshot_id={snapshot}&%73napshot_id={snapshot}&basename=dup.c"
        ),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&limit=1&limit=2"),
        format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c&%6Cimit=1&limit=2"),
    ];
    for uri in strict_bad_uris {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false, "{uri}: {error}");
        assert!(error.get("files").is_none(), "{uri}: {error}");
        let message = error["error"].as_str().unwrap_or("");
        assert!(
            message.contains("percent-encoding")
                || message.contains("not accepted")
                || message.contains("duplicate"),
            "unexpected strict query error for {uri}: {error}"
        );
    }

    // HEAD is explicitly rejected with 405 + Allow: GET and no handler work or
    // side effects; the following GET still returns the same page.
    let (status, headers, body) = request(
        &app,
        Method::HEAD,
        &basename_uri(Some(&snapshot), Some("dup.c"), Some("1")),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert!(body.is_empty());
    let (after_head, _) =
        assert_page_matches_library(&app, &searcher, "dup.c", Some(1), "after HEAD").await;
    assert_eq!(after_head, dup_one);

    // Legacy substring `/api/v1/files` and `/api/v1/files/prefix` behavior,
    // parameters, ordering and response shape are unchanged.
    let (status, legacy) = get(
        &app,
        &format!("/api/v1/files?path=dup.c&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    let legacy_paths: Vec<&str> = legacy["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert!(legacy_paths.contains(&"a/dup.c"));
    assert!(legacy_paths.contains(&"b/dup.c"));
    assert!(legacy_paths.contains(&"z/deep/dup.c"));
    assert!(legacy.get("next_offset").is_some());
    assert!(legacy.get("complete").is_some());
    assert!(legacy.get("next_cursor").is_none());
    assert!(legacy.get("work").is_none());

    let (status, prefix) = get(
        &app,
        &format!("/api/v1/files/prefix?prefix=a/&snapshot_id={snapshot}&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prefix}");
    assert_eq!(prefix["prefix"], "a/");
    assert_eq!(prefix["snapshot_id"], snapshot);
    let prefix_paths = paths(&prefix);
    let mut expected_prefix = corpus
        .iter()
        .filter(|path| path.starts_with("a/"))
        .map(|path| path.to_string())
        .collect::<Vec<_>>();
    expected_prefix.sort();
    assert_eq!(prefix_paths, expected_prefix);
    assert_eq!(prefix["complete"], true);
    assert!(prefix["next_cursor"].is_null());
    assert!(prefix.get("work").is_some());

    // Requests never open/switch the index or mutate CURRENT/generations.
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);

    // Capability advertisement: endpoint, feature and default/max limits.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename"));
    assert_eq!(caps["features"]["file_basename_top_k"], true);
    assert_eq!(
        caps["limits"]["basename_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(caps["limits"]["basename_limit_max"], MAX_BASENAME_LIMIT);
}

#[tokio::test]
async fn files_basename_high_duplicate_route_reuses_bounded_library_query() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    const TOTAL: usize = 512;
    for index in 0..TOTAL {
        let path = format!("heavy/{index:04}/heavy.c");
        write(root.path(), &path, &format!("// {path}\n"));
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    for limit in [DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT] {
        let oracle = searcher
            .file_basename_top_k("heavy.c", Some(limit))
            .unwrap();
        // Library-layer work evidence: one bucket lookup, zero query-time path
        // comparisons and exactly K+1 candidate reads even though 512 files
        // share this basename (the route exposes none of these internals).
        assert_eq!(oracle.work.algorithm, "sorted_basename_bucket_lookup");
        assert_eq!(oracle.work.bucket_lookups, 1);
        assert_eq!(oracle.work.path_comparisons, 0);
        assert_eq!(oracle.work.candidate_entries_accessed, limit + 1);
        assert_eq!(oracle.work.entries_returned, limit);
        assert!(limit + 1 < TOTAL);

        let uri = basename_uri(Some(&snapshot), Some("heavy.c"), Some(&limit.to_string()));
        let (status, body) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["snapshot_id"], snapshot);
        assert_eq!(body["basename"], "heavy.c");
        assert_eq!(body["limit"], limit);
        assert_eq!(body["truncated"], true);
        assert_eq!(body["files"], json!(files_json(&oracle.entries)));
        assert!(body.get("work").is_none(), "{body}");
        assert!(body.get("total").is_none(), "{body}");
        let returned = paths(&body);
        assert_eq!(returned.len(), limit);
        assert_eq!(returned[0], "heavy/0000/heavy.c");
        assert_eq!(
            returned[limit - 1],
            format!("heavy/{:04}/heavy.c", limit - 1)
        );
        assert!(returned.windows(2).all(|pair| pair[0] < pair[1]));
    }

    // Default limit (no limit parameter) follows the same K+1 bound.
    let uri = basename_uri(Some(&snapshot), Some("heavy.c"), None);
    let (status, body) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], DEFAULT_BASENAME_LIMIT);
    assert_eq!(
        body["files"].as_array().unwrap().len(),
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(body["truncated"], true);
}
