//! HTTP contract tests for `GET /api/v1/tree/descendants` (#123).
//!
//! Thin explicit-opt-in adapter over the accepted #120
//! `Searcher::directory_descendant_top_k` library query. Covers default
//! disabled typed unavailable, explicit HEAD 405 + Allow: GET, capabilities,
//! strict query validation/one-decode checks, typed 400/409 errors, alias and
//! segment-boundary semantics, K/K+1 boundaries, work passthrough and old
//! `/api/v1/tree` depth=1/recursive behavior unchanged.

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
    DirectoryDescendantEntry, DirectoryDescendantTopKPage, Searcher, SearcherPool,
    DEFAULT_DIRECTORY_DESCENDANT_LIMIT, MAX_DIRECTORY_DESCENDANT_LIMIT,
    MAX_DIRECTORY_DESCENDANT_PATH_BYTES,
};

const ENDPOINT: &str = "/api/v1/tree/descendants";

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

fn descendants_uri(snapshot: Option<&str>, directory: Option<&str>, limit: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(snapshot) = snapshot {
        parts.push(format!("snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(directory) = directory {
        parts.push(format!("directory={}", query_encode(directory)));
    }
    if let Some(limit) = limit {
        parts.push(format!("limit={limit}"));
    }
    format!("{ENDPOINT}?{}", parts.join("&"))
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

fn entries_json(entries: &[DirectoryDescendantEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| json!({ "path": &entry.path }))
        .collect()
}

fn expected_body(page: &DirectoryDescendantTopKPage) -> Value {
    json!({
        "snapshot_id": &page.snapshot_id,
        "directory": &page.directory,
        "limit": page.limit,
        "entries": entries_json(&page.entries),
        "truncated": page.truncated,
        "work": {
            "algorithm": page.work.algorithm,
            "binary_search_probes": page.work.binary_search_probes,
            "sequential_paths_checked": page.work.sequential_paths_checked,
            "paths_accessed": page.work.paths_accessed,
            "entries_returned": page.work.entries_returned,
        },
    })
}

async fn assert_page_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    directory: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let pin = searcher.snapshot_id();
    let requested = limit.unwrap_or(DEFAULT_DIRECTORY_DESCENDANT_LIMIT);
    let page = searcher
        .directory_descendant_top_k(pin, directory, Some(requested))
        .unwrap_or_else(|error| panic!("{label} library oracle directory={directory:?}: {error}"));
    let uri = descendants_uri(
        Some(pin),
        Some(directory),
        limit.map(|value| value.to_string()).as_deref(),
    );
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(&page),
        "{label}: HTTP body vs #120 library oracle"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "directory",
            "entries",
            "limit",
            "snapshot_id",
            "truncated",
            "work"
        ],
        "{label}: exact response fields"
    );
    assert_eq!(
        body["work"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "algorithm",
            "binary_search_probes",
            "entries_returned",
            "paths_accessed",
            "sequential_paths_checked"
        ],
        "{label}: exact work fields"
    );
    assert_eq!(
        body["work"]["paths_accessed"].as_u64().unwrap(),
        body["work"]["binary_search_probes"].as_u64().unwrap()
            + body["work"]["sequential_paths_checked"].as_u64().unwrap(),
        "{label}"
    );
    for entry in body["entries"].as_array().unwrap() {
        assert_eq!(
            entry
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["path"],
            "{label}: entries expose only path"
        );
    }
    assert!(body.get("total").is_none(), "{label}");
    assert!(body.get("cursor").is_none(), "{label}");
    assert!(body.get("next_cursor").is_none(), "{label}");
    body
}

fn generation_dirs(index: &Path) -> BTreeSet<String> {
    fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

async fn assert_typed_error(
    app: &axum::Router,
    uri: &str,
    expected_status: StatusCode,
    expected_code: &str,
    label: &str,
) -> Value {
    let (status, error) = get(app, uri).await;
    assert_eq!(status, expected_status, "{label}: {error}");
    assert_eq!(error["code"], expected_code, "{label}: {error}");
    assert_eq!(error["retryable"], false, "{label}: {error}");
    assert!(error.get("entries").is_none(), "{label}: {error}");
    assert!(error.get("work").is_none(), "{label}: {error}");
    assert!(error.get("directory").is_none(), "{label}: {error}");
    assert!(error.get("truncated").is_none(), "{label}: {error}");
    error
}

async fn build_app_with_flag(
    enabled: bool,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    String,
    Searcher,
    axum::Router,
) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in [
        ("root.c", "int root_symbol(void) { return 0; }\n"),
        ("a/b/c/file.c", "int c(void) { return 1; }\n"),
        ("a/b/d/file.c", "int d(void) { return 2; }\n"),
        ("a/bc/file.c", "int bc(void) { return 3; }\n"),
        ("a/b2/file.c", "int b2(void) { return 4; }\n"),
        ("a/b!x/file.c", "int bang(void) { return 5; }\n"),
        (
            "space dir/sub dir/file.c",
            "int space(void) { return 6; }\n",
        ),
        (
            "\u{4e2d}\u{6587} \u{76ee}\u{5f55}/\u{5b50} \u{76ee}\u{5f55}/file.c",
            "int unicode(void) { return 7; }\n",
        ),
        ("deep/one/two/file.c", "int deep(void) { return 8; }\n"),
    ] {
        write(root.path(), rel, content);
    }
    for position in 0..21 {
        write(
            root.path(),
            &format!("a/many/m{position:02}/file.c"),
            &format!("int m{position}(void) {{ return {position}; }}\n"),
        );
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = if enabled {
        xref_server::router_with_workers_and_tree_descendants(pool, None, 2, Vec::new(), None, true)
    } else {
        xref_server::router_with_workers(pool, None, 2, Vec::new())
    };
    (root, idx, snapshot, searcher, app)
}

#[tokio::test]
async fn tree_descendants_disabled_by_default_is_typed_unavailable_and_head_405() {
    let (_root, idx, snapshot, searcher, app) = build_app_with_flag(false).await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    let uri = descendants_uri(Some(&snapshot), Some("a/b"), Some("10"));
    let (status, error) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "tree_descendant_unavailable");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(error.get("work").is_none());
    assert!(error.get("directory").is_none());

    for head_uri in [
        uri.as_str(),
        "/api/v1/tree/descendants?snapshot_id=x&directory=%ZZ&limit=999",
    ] {
        let (status, headers, body) = request(&app, Method::HEAD, head_uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{head_uri}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET", "{head_uri}");
        assert!(body.is_empty(), "{head_uri}");
    }

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == ENDPOINT));
    assert_eq!(caps["features"]["tree_descendant_top_k"], false);
    assert_eq!(caps["tree_descendant"]["enabled"], false);
    assert_eq!(caps["tree_descendant"]["loopback_only"], true);
    let note = caps["tree_descendant"]["query_work_note"].as_str().unwrap();
    assert!(
        note.contains("One bounded lower-bound binary search"),
        "{note}"
    );
    assert!(note.contains("at most K+1"), "{note}");
    assert!(note.contains("unrelated paths"), "{note}");
    assert!(note.contains("not repeated per HTTP request"), "{note}");
    let limitation = caps["tree_descendant"]["limitation"].as_str().unwrap();
    assert!(limitation.contains("unrelated paths"), "{limitation}");
    assert!(limitation.contains("non-matching path"), "{limitation}");
    assert!(limitation.contains("K+1"), "{limitation}");
    assert!(limitation.contains("not a total"), "{limitation}");
    assert_eq!(
        caps["limits"]["tree_descendant_limit_default"],
        DEFAULT_DIRECTORY_DESCENDANT_LIMIT
    );
    assert_eq!(
        caps["limits"]["tree_descendant_limit_max"],
        MAX_DIRECTORY_DESCENDANT_LIMIT
    );
    assert_eq!(
        caps["limits"]["tree_descendant_max_bytes"],
        MAX_DIRECTORY_DESCENDANT_PATH_BYTES
    );
    // Existing feature fields are unchanged; old tree depth=1 still works.
    assert_eq!(caps["features"]["tree_direct_children_pagination"], true);
    let (status, old_tree) = get(
        &app,
        &format!("/api/v1/tree?path=a/b&depth=1&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_tree}");
    assert_eq!(
        old_tree["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/d"]
    );
    let page = searcher
        .directory_descendant_top_k(&snapshot, "a/b", None)
        .unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);
}

#[tokio::test]
async fn tree_descendants_matches_library_oracle_strict_query_and_regressions() {
    let (_root, idx, snapshot, searcher, app) = build_app_with_flag(true).await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert_eq!(caps["features"]["tree_descendant_top_k"], true);
    assert_eq!(caps["tree_descendant"]["enabled"], true);
    assert_eq!(
        caps["limits"]["tree_descendant_limit_default"],
        DEFAULT_DIRECTORY_DESCENDANT_LIMIT
    );

    let a_b = assert_page_matches_library(&app, &searcher, "a/b", None, "a/b").await;
    assert_eq!(a_b["directory"], "a/b");
    assert_eq!(
        a_b["entries"],
        json!([{"path": "a/b/c"}, {"path": "a/b/d"}])
    );
    assert_eq!(a_b["truncated"], false);
    assert_eq!(a_b["work"]["entries_returned"], 2);
    // Two matching paths plus one non-matching boundary check (a/b/c, a/b/d,
    // then the next sorted path is outside the "a/b/" segment range).
    assert_eq!(a_b["work"]["sequential_paths_checked"], 3);
    // Segment boundary excludes sibling prefixes and files.
    let a_entries = assert_page_matches_library(&app, &searcher, "a", Some(100), "a full").await;
    let a_paths: Vec<&str> = a_entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(a_paths.contains(&"a/b"));
    assert!(a_paths.contains(&"a/b/c"));
    assert!(a_paths.contains(&"a/b!x"));
    assert!(a_paths.contains(&"a/b2"));
    assert!(a_paths.contains(&"a/bc"));
    assert!(a_paths.iter().all(|path| !path.ends_with(".c")));

    // Aliases share one canonical result set.
    let canonical =
        assert_page_matches_library(&app, &searcher, "a/b", None, "canonical a/b").await;
    for alias in [
        "/a/b/", "a/b/", "a//b", "a/./b", "a/x/../b", "a/b/../b", "a\\b",
    ] {
        let body = assert_page_matches_library(&app, &searcher, alias, None, "alias").await;
        assert_eq!(body, canonical, "alias {alias:?}");
        assert_eq!(body["directory"], "a/b");
    }
    let root = assert_page_matches_library(&app, &searcher, "", Some(100), "root").await;
    assert_eq!(root["directory"], "");
    for alias in ["/", "///", ".", "./", ".//"] {
        let body =
            assert_page_matches_library(&app, &searcher, alias, Some(100), "root alias").await;
        assert_eq!(body, root, "root alias {alias:?}");
    }
    assert_page_matches_library(
        &app,
        &searcher,
        "\u{4e2d}\u{6587} \u{76ee}\u{5f55}",
        None,
        "unicode",
    )
    .await;
    assert_page_matches_library(&app, &searcher, "space dir", None, "space").await;
    assert_page_matches_library(&app, &searcher, "deep/one", None, "deep").await;

    // K/K+1 boundaries at 1/20/21/100.
    let many_default =
        assert_page_matches_library(&app, &searcher, "a/many", None, "many K=20").await;
    assert_eq!(many_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(many_default["truncated"], true);
    assert_eq!(many_default["work"]["sequential_paths_checked"], 21);
    let many_21 =
        assert_page_matches_library(&app, &searcher, "a/many", Some(21), "many K=21").await;
    assert_eq!(many_21["entries"].as_array().unwrap().len(), 21);
    assert_eq!(many_21["truncated"], false);
    let many_1 = assert_page_matches_library(&app, &searcher, "a/many", Some(1), "many K=1").await;
    assert_eq!(many_1["entries"], json!([{"path": "a/many/m00"}]));
    assert_eq!(many_1["truncated"], true);
    assert_eq!(many_1["work"]["sequential_paths_checked"], 2);
    assert_page_matches_library(&app, &searcher, "a/many", Some(100), "many K=100").await;

    // Leaf, missing and file path are complete empty.
    for directory in ["a/b/c", "missing/dir", "root.c"] {
        let body = assert_page_matches_library(&app, &searcher, directory, None, directory).await;
        assert_eq!(body["directory"], directory);
        assert_eq!(body["entries"], json!([]));
        assert_eq!(body["truncated"], false);
        assert_eq!(body["work"]["entries_returned"], 0);
    }

    // Wrong pin precedes limit/directory validation; no CURRENT fallback.
    assert_typed_error(
        &app,
        &descendants_uri(Some("wrong-pin"), Some(".."), Some("0")),
        StatusCode::CONFLICT,
        "snapshot_mismatch",
        "wrong pin before validation",
    )
    .await;
    let long = "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES + 1);
    for (uri, label) in [
        (format!("{ENDPOINT}?directory=a"), "missing snapshot_id"),
        (
            format!("{ENDPOINT}?snapshot_id=&directory=a"),
            "empty snapshot_id",
        ),
        (
            descendants_uri(Some(&snapshot), Some(".."), None),
            "escaping ..",
        ),
        (
            descendants_uri(Some(&snapshot), Some("../a"), None),
            "escaping ../",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a/../../b"), None),
            "escaping nested",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a\0b"), None),
            "nul directory",
        ),
        (
            descendants_uri(Some(&snapshot), Some(&long), None),
            "overlong directory",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a"), Some("0")),
            "limit 0",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a"), Some("101")),
            "limit 101",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a"), Some("")),
            "limit empty",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a"), Some("abc")),
            "limit abc",
        ),
        (
            descendants_uri(Some(&snapshot), Some("a"), Some("%2B1")),
            "limit +1",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=a&limit=1&limit=2"),
            "duplicate limit",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=a&%64irectory=a"),
            "encoded duplicate key",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=bad%ZZ"),
            "malformed value",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=%FF"),
            "invalid utf8",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=a&path=a"),
            "unknown path param",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=a&prefix=a"),
            "unknown prefix param",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&directory=a&%FF=1"),
            "bad encoded key",
        ),
    ] {
        assert_typed_error(&app, &uri, StatusCode::BAD_REQUEST, "bad_request", label).await;
    }
    let boundary = format!(
        "{ENDPOINT}?snapshot_id={snapshot}&directory={}",
        "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES)
    );
    let (status, boundary_body) = get(&app, &boundary).await;
    assert_eq!(status, StatusCode::OK, "{boundary_body}");
    assert_eq!(boundary_body["entries"], json!([]));
    assert_eq!(boundary_body["truncated"], false);
    assert_eq!(
        boundary_body["directory"],
        "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES)
    );

    // HEAD explicit 405 + Allow GET zero side effects; GET after unchanged.
    for head_uri in [
        descendants_uri(Some(&snapshot), Some("a/b"), Some("1")),
        format!("{ENDPOINT}?snapshot_id=x&directory=%ZZ&limit=999"),
    ] {
        let (status, headers, body) = request(&app, Method::HEAD, &head_uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{head_uri}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET", "{head_uri}");
        assert!(body.is_empty(), "{head_uri}");
    }
    let after_head =
        assert_page_matches_library(&app, &searcher, "a/b", None, "GET after HEAD").await;
    assert_eq!(after_head, canonical);

    // Old depth=1 and recursive HTTP routes still behave as before.
    let (status, old_depth1) = get(
        &app,
        &format!("/api/v1/tree?path=a/b&depth=1&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_depth1}");
    assert_eq!(
        old_depth1["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/d"]
    );
    let (status, old_depth2) = get(
        &app,
        &format!("/api/v1/tree?path=deep&depth=2&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_depth2}");
    let old_depth2_paths: Vec<&str> = old_depth2["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(old_depth2_paths.contains(&"deep/one"));
    assert!(old_depth2_paths.contains(&"deep/one/two"));
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);
}
