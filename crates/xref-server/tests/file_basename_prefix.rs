//! HTTP contract tests for `GET /api/v1/files/basename-prefix` (#90).
//!
//! The route is a thin adapter over #89 `Searcher::file_basename_prefix_top_k`.
//! Covers exact library oracle parity, prefix literal matching and ordering,
//! strict query key/value validation, typed 400/409 errors, HEAD, capabilities
//! and regression of the existing `/files/basename`, `/files/prefix` and
//! `/files` substring routes.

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
    BasenameEntry, BasenamePrefixTopKPage, BasenamePrefixTopKWork, Searcher, SearcherPool,
    DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT,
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

fn prefix_uri(snapshot: Option<&str>, prefix: Option<&str>, limit: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(snapshot) = snapshot {
        parts.push(format!("snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(prefix) = prefix {
        parts.push(format!("prefix={}", query_encode(prefix)));
    }
    if let Some(limit) = limit {
        parts.push(format!("limit={limit}"));
    }
    format!("/api/v1/files/basename-prefix?{}", parts.join("&"))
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

fn files_json(entries: &[BasenameEntry]) -> Vec<Value> {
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

fn assert_prefix_work(work: BasenamePrefixTopKWork, limit: usize, label: &str) {
    assert_eq!(
        work.algorithm, "sorted_basename_prefix_binary_search",
        "{label}"
    );
    assert_eq!(work.path_comparisons, 0, "{label}");
    assert!(
        work.candidate_entries_accessed <= limit + 1,
        "{label}: candidate access must be <= K+1: {work:?}"
    );
    assert!(
        work.matching_keys_visited <= limit + 1,
        "{label}: matching keys must be <= K+1: {work:?}"
    );
    assert!(
        work.matching_keys_visited <= work.candidate_entries_accessed,
        "{label}"
    );
}

fn assert_library_page_matches_response(
    page: &BasenamePrefixTopKPage,
    body: &Value,
    requested_prefix: &str,
    requested_limit: usize,
    snapshot: &str,
    label: &str,
) {
    assert_eq!(page.snapshot_id, snapshot, "{label}");
    assert_eq!(page.prefix, requested_prefix, "{label}");
    assert_eq!(page.limit, requested_limit, "{label}");
    assert_prefix_work(page.work, requested_limit, label);
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    let expected = json!({
        "snapshot_id": snapshot,
        "prefix": requested_prefix,
        "limit": requested_limit,
        "files": files_json(&page.entries),
        "truncated": page.truncated,
    });
    assert_eq!(body, &expected, "{label}: HTTP body vs #89 library oracle");
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["files", "limit", "prefix", "snapshot_id", "truncated"],
        "{label}: exact response fields"
    );
    for file in body["files"].as_array().unwrap() {
        assert_eq!(
            file.as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["lang", "mtime", "path", "size"],
            "{label}: entries must not expose file_id"
        );
    }
    assert!(body.get("work").is_none(), "{label}");
    assert!(body.get("total").is_none(), "{label}");
    assert!(body.get("next_cursor").is_none(), "{label}");
    assert!(body.get("complete").is_none(), "{label}");
}

async fn assert_page_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    prefix: &str,
    limit: Option<usize>,
    label: &str,
) -> (Value, BasenamePrefixTopKWork) {
    let snapshot = searcher.snapshot_id();
    let requested_limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
    let page = searcher
        .file_basename_prefix_top_k(snapshot, prefix, Some(requested_limit))
        .unwrap_or_else(|error| panic!("{label} library oracle prefix={prefix:?}: {error}"));
    assert_eq!(page.limit, requested_limit, "{label}");
    assert_prefix_work(page.work, requested_limit, label);
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    let uri = prefix_uri(
        Some(snapshot),
        Some(prefix),
        limit.map(|l| l.to_string()).as_deref(),
    );
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    assert_library_page_matches_response(&page, &body, prefix, requested_limit, snapshot, label);
    (body, page.work)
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

async fn build_app() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    String,
    Searcher,
    axum::Router,
) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let corpus = [
        "a/dup.c",
        "b/dup.c",
        "z/deep/dup.c",
        "a/dup_extra.c",
        "a/File.c",
        "b/file.c",
        "case/Case.c",
        "case2/case.c",
        "case3/caseExtra.c",
        "u1/café.c",
        "u2/cafe\u{0301}.c",
        "sp/space name.c",
        "sp2/spaceX.c",
        "zh/中文 文件.c",
        "lit/100%_literal.c",
        "lit/double%25.c",
        "lit/double%.c",
        "lit/a_b.c",
        "lit/axb.c",
        "lit/starX.c",
        "lit/a+b.c",
        "lit/a b.c",
        "srcdir/child.c",
        "other/srcdir_file.c",
    ];
    for path in corpus {
        write(root.path(), path, &format!("// {path}\n"));
    }
    for index in 0..25 {
        let path = format!("heavy/{index:02}/heavy.c");
        write(root.path(), &path, &format!("// {path}\n"));
    }
    for index in 0..7 {
        let path = format!("seven/{index}/seven.c");
        write(root.path(), &path, &format!("// {path}\n"));
    }
    for index in 0..8 {
        let path = format!("eight/{index}/eight.c");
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
    (root, idx, snapshot, searcher, app)
}

#[tokio::test]
async fn files_basename_prefix_http_matches_library_oracle_and_strict_query_contract() {
    let (_root, idx, snapshot, searcher, app) = build_app().await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    // Prefix ordering, duplicate basenames, K/K+1 and default/max limits.
    for (prefix, limits, expected_paths_default) in [
        (
            "dup",
            vec![
                None,
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                Some(MAX_BASENAME_LIMIT),
            ],
            vec!["a/dup.c", "b/dup.c", "z/deep/dup.c", "a/dup_extra.c"],
        ),
        ("d", vec![Some(1), Some(10), Some(100)], vec![]),
        ("seven", vec![Some(7), Some(8), Some(100)], vec![]),
        ("eight", vec![Some(7), Some(8), Some(100)], vec![]),
        ("missing", vec![None, Some(1), Some(100)], vec![]),
    ] {
        for limit in &limits {
            let (body, _) =
                assert_page_matches_library(&app, &searcher, prefix, *limit, "basic prefix").await;
            if prefix == "dup" && limit.is_none() {
                assert_eq!(paths(&body), expected_paths_default);
            }
        }
    }
    let (dup_default, _) =
        assert_page_matches_library(&app, &searcher, "dup", None, "dup default").await;
    assert_eq!(
        paths(&dup_default),
        vec!["a/dup.c", "b/dup.c", "z/deep/dup.c", "a/dup_extra.c"]
    );
    assert_eq!(dup_default["truncated"], false);
    let (dup_two, _) =
        assert_page_matches_library(&app, &searcher, "dup", Some(2), "dup K=2").await;
    assert_eq!(paths(&dup_two), vec!["a/dup.c", "b/dup.c"]);
    assert_eq!(dup_two["truncated"], true);
    let (dup_three, _) =
        assert_page_matches_library(&app, &searcher, "dup", Some(3), "dup K=3").await;
    assert_eq!(
        paths(&dup_three),
        vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]
    );
    assert_eq!(dup_three["truncated"], true);
    let (dup_four, _) =
        assert_page_matches_library(&app, &searcher, "dup", Some(4), "dup K=4").await;
    assert_eq!(dup_four["truncated"], false);

    // Default 20 truncates a 25-row same-name bucket; K=100 returns all 25.
    let (heavy_default, heavy_default_work) =
        assert_page_matches_library(&app, &searcher, "heavy", None, "heavy default").await;
    assert_eq!(heavy_default["limit"], DEFAULT_BASENAME_LIMIT);
    assert_eq!(heavy_default["files"].as_array().unwrap().len(), 20);
    assert_eq!(heavy_default["truncated"], true);
    assert_eq!(heavy_default_work.matching_keys_visited, 1);
    assert_eq!(heavy_default_work.candidate_entries_accessed, 21);
    let (heavy_max, _) = assert_page_matches_library(
        &app,
        &searcher,
        "heavy",
        Some(MAX_BASENAME_LIMIT),
        "heavy max",
    )
    .await;
    assert_eq!(heavy_max["files"].as_array().unwrap().len(), 25);
    assert_eq!(heavy_max["truncated"], false);
    let (seven_exact, _) =
        assert_page_matches_library(&app, &searcher, "seven", Some(7), "exact K").await;
    assert_eq!(seven_exact["files"].as_array().unwrap().len(), 7);
    assert_eq!(seven_exact["truncated"], false);
    let (eight_over, _) =
        assert_page_matches_library(&app, &searcher, "eight", Some(7), "K+1").await;
    assert_eq!(eight_over["files"].as_array().unwrap().len(), 7);
    assert_eq!(eight_over["truncated"], true);
    let (missing_default, missing_work) =
        assert_page_matches_library(&app, &searcher, "missing", None, "zero hits").await;
    assert_eq!(missing_default["files"], json!([]));
    assert_eq!(missing_default["truncated"], false);
    assert_eq!(missing_work.candidate_entries_accessed, 0);
    assert_eq!(missing_work.matching_keys_visited, 0);
    assert!(missing_work.key_lower_bound_probes > 0);

    // Literal byte prefix semantics: single-char/case/NFC-NFD/Chinese/spaces,
    // `+`, `%`, `_`, `*`, once URL-decoding and parent-directory negative.
    let (single_d, _) =
        assert_page_matches_library(&app, &searcher, "d", Some(10), "single char d").await;
    assert!(paths(&single_d).contains(&"a/dup.c".to_string()));
    assert!(paths(&single_d).iter().all(|path| {
        let base = path.rsplit('/').next().unwrap();
        base.starts_with('d')
    }));
    for (prefix, expected_paths) in [
        ("dup.", vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]),
        ("Case", vec!["case/Case.c"]),
        ("case", vec!["case2/case.c", "case3/caseExtra.c"]),
        ("File", vec!["a/File.c"]),
        ("file", vec!["b/file.c"]),
        ("caf", vec!["u2/cafe\u{0301}.c", "u1/café.c"]),
        ("café", vec!["u1/café.c"]),
        ("cafe\u{0301}", vec!["u2/cafe\u{0301}.c"]),
        ("中文", vec!["zh/中文 文件.c"]),
        ("中文 ", vec!["zh/中文 文件.c"]),
        ("space ", vec!["sp/space name.c"]),
        ("space", vec!["sp/space name.c", "sp2/spaceX.c"]),
        ("100%_", vec!["lit/100%_literal.c"]),
        ("double%25", vec!["lit/double%25.c"]),
        ("double%", vec!["lit/double%.c", "lit/double%25.c"]),
        ("a_b", vec!["lit/a_b.c"]),
        ("a+b", vec!["lit/a+b.c"]),
        ("star*", vec![]),
        ("star", vec!["lit/starX.c"]),
        ("srcdir", vec!["other/srcdir_file.c"]),
    ] {
        let (body, _) =
            assert_page_matches_library(&app, &searcher, prefix, Some(10), "literal prefix").await;
        assert_eq!(paths(&body), expected_paths, "prefix {prefix:?}");
        assert_eq!(body["truncated"], false);
    }
    // Leading-space prefix is not trimmed and does not match the non-leading
    // basename; raw `+` decodes to a space once, while `%2B` is literal `+`.
    let (leading_space, _) =
        assert_page_matches_library(&app, &searcher, " space name.c", None, "leading space").await;
    assert_eq!(leading_space["files"], json!([]));
    let (status, raw_plus) = get(
        &app,
        &format!("/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=a+b"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw_plus}");
    assert_eq!(raw_plus["prefix"], "a b");
    assert_eq!(paths(&raw_plus), vec!["lit/a b.c"]);
    let (status, encoded_plus) = get(
        &app,
        &format!("/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=a%2Bb"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_plus}");
    assert_eq!(encoded_plus["prefix"], "a+b");
    assert_eq!(paths(&encoded_plus), vec!["lit/a+b.c"]);
    // Percent-encoded known key and value decode exactly once: `%70refix`
    // becomes `prefix`, `dup%2E` becomes `dup.`.
    let (status, encoded_key_value) = get(
        &app,
        &format!("/api/v1/files/basename-prefix?snapshot_id={snapshot}&%70refix=dup%2E"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_key_value}");
    assert_eq!(encoded_key_value["prefix"], "dup.");
    assert_eq!(
        paths(&encoded_key_value),
        vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]
    );
    // Non-segment boundary: prefix "dup." matches dup.c, not dup_extra.c; the
    // parent directory name "srcdir" never matches srcdir/child.c.

    // Pin errors: missing/empty snapshot is 400; wrong pin is 409 and never
    // falls back to the loaded snapshot.
    for uri in [
        prefix_uri(None, Some("dup"), None),
        prefix_uri(Some(""), Some("dup"), None),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        assert!(error.get("files").is_none());
    }
    let (status, wrong_pin) =
        get(&app, &prefix_uri(Some("gen-not-loaded"), Some("dup"), None)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_pin}");
    assert_eq!(wrong_pin["code"], "snapshot_mismatch");
    assert_eq!(wrong_pin["retryable"], false);
    assert!(wrong_pin.get("files").is_none());

    // Invalid prefixes reuse #89/#86 criteria and are typed 400.
    let long_prefix = "x".repeat(4097);
    for bad_prefix in [
        None,
        Some(""),
        Some("a/dup.c"),
        Some("a\\dup.c"),
        Some("dup\0.c"),
        Some(long_prefix.as_str()),
    ] {
        let uri = prefix_uri(Some(&snapshot), bad_prefix, None);
        let (status, error) = get(&app, &uri).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "prefix={bad_prefix:?}: {error}"
        );
        assert_eq!(error["code"], "bad_request", "{error}");
        assert_eq!(error["retryable"], false, "{error}");
        assert!(error.get("files").is_none(), "{error}");
    }
    // 4096 bytes is legal and returns a typed 200 empty result.
    let exact_4096 = "x".repeat(4096);
    let (status, exact_4096_body) = get(
        &app,
        &prefix_uri(Some(&snapshot), Some(&exact_4096), Some("10")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exact_4096_body}");
    assert_eq!(exact_4096_body["files"], json!([]));
    assert_eq!(exact_4096_body["truncated"], false);

    // Limit strict decimal 1..=100 default 20, never clamped.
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
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&limit={bad_limit}"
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

    // Strict whitelist and key/value encoding (once, valid UTF-8).
    for uri in [
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&offset=1"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&cursor=x"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&path=dup.c"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&basename=dup.c"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&max%5Flimit=1"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&%70ath=x"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=bad%ZZ"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=%FF"
        ),
        "/api/v1/files/basename-prefix?snapshot_id=%FF&prefix=dup".to_string(),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&limit=1%ZZ"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=%E4%B8"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&%ZZ=1"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&%FF=1"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&prefix=dup"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&%70refix=dup&prefix=dup"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&%73napshot_id={snapshot}&prefix=dup"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&limit=1&limit=2"
        ),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={snapshot}&prefix=dup&%6Cimit=1&limit=2"
        ),
    ] {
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

    // HEAD is explicitly 405 + Allow: GET, empty body, zero query work; GET
    // afterwards still returns the same result.
    let (status, headers, body) = request(
        &app,
        Method::HEAD,
        &prefix_uri(Some(&snapshot), Some("dup"), Some("1")),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert!(body.is_empty());
    let (status, headers, body) = request(
        &app,
        Method::HEAD,
        "/api/v1/files/basename-prefix?snapshot_id=x&prefix=%ZZ&limit=999",
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert!(body.is_empty());
    let (after_head, _) =
        assert_page_matches_library(&app, &searcher, "dup", Some(1), "after HEAD").await;
    assert_eq!(after_head["files"].as_array().unwrap().len(), 1);

    // Existing routes are unchanged: exact basename (#87), full-path prefix
    // (#74) and File substring/offset.
    let (status, exact) = get(
        &app,
        &format!("/api/v1/files/basename?snapshot_id={snapshot}&basename=dup.c"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exact}");
    let exact_oracle = searcher
        .file_basename_top_k("dup.c", Some(DEFAULT_BASENAME_LIMIT))
        .unwrap();
    assert_eq!(
        exact["files"],
        json!(files_json(&exact_oracle.entries)),
        "exact basename route regression"
    );
    assert_eq!(exact["basename"], "dup.c");
    assert!(exact.get("work").is_none());

    let (status, full_prefix) = get(
        &app,
        &format!("/api/v1/files/prefix?prefix=a/&snapshot_id={snapshot}&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{full_prefix}");
    assert_eq!(full_prefix["prefix"], "a/");
    assert_eq!(
        paths(&full_prefix),
        vec!["a/File.c", "a/dup.c", "a/dup_extra.c"]
    );
    assert_eq!(full_prefix["complete"], true);
    assert!(full_prefix["next_cursor"].is_null());
    assert!(full_prefix.get("work").is_some());

    let (status, legacy) = get(
        &app,
        &format!("/api/v1/files?path=dup.c&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    let legacy_paths = paths(&legacy);
    assert!(legacy_paths.contains(&"a/dup.c".to_string()));
    assert!(legacy_paths.contains(&"b/dup.c".to_string()));
    assert!(legacy_paths.contains(&"z/deep/dup.c".to_string()));
    assert!(legacy.get("next_offset").is_some());
    assert!(legacy.get("complete").is_some());
    assert!(legacy.get("next_cursor").is_none());
    assert!(legacy.get("work").is_none());

    // No request mutated CURRENT or created/switched generations.
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);

    // Capabilities: new endpoint/feature/limits; old basename fields intact.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename-prefix"));
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename"));
    assert_eq!(caps["features"]["file_basename_prefix_top_k"], true);
    assert_eq!(caps["features"]["file_basename_top_k"], true);
    assert_eq!(
        caps["limits"]["basename_prefix_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(
        caps["limits"]["basename_prefix_limit_max"],
        MAX_BASENAME_LIMIT
    );
    assert_eq!(
        caps["limits"]["basename_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(caps["limits"]["basename_limit_max"], MAX_BASENAME_LIMIT);
}
