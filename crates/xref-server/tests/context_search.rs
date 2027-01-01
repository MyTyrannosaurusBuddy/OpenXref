//! HTTP contract tests for the bounded context `search` item (#263).

use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

struct Fixture {
    _root: tempfile::TempDir,
    _idx: tempfile::TempDir,
    app: axum::Router,
    snapshot: String,
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in files {
        write(root.path(), rel, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 4).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    Fixture {
        _root: root,
        _idx: idx,
        app,
        snapshot,
    }
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, bytes, _) = get_raw(app, uri).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get_raw(app: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>, Option<String>) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes, content_type)
}

async fn post_json_raw(app: &axum::Router, uri: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

async fn post_json(app: &axum::Router, uri: &str, body: &Value) -> (StatusCode, Value) {
    let (status, raw) = post_json_raw(app, uri, serde_json::to_vec(body).unwrap()).await;
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

async fn search_get(app: &axum::Router, snapshot: &str, q: &str, limit: Option<usize>) -> Value {
    let mut uri = format!(
        "/api/v1/search?snapshot_id={}&q={}",
        percent_encode(snapshot),
        percent_encode(q)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    let (status, value) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "GET search failed: {value}");
    value
}

#[tokio::test]
async fn context_search_mixed_batch_parity_counts_and_strict_boundaries() {
    let f = fixture(&[
        (
            "a.c",
            "int foo(void) { return 0; }\nint use1(void) { return foo(); }\n",
        ),
        (
            "u.txt",
            "first\r\n中x😀 needle\r\nlast needle\r\nthird needle\r\n",
        ),
    ]);
    let snap = f.snapshot.as_str();
    let (status, syms) = get(&f.app, "/api/v1/symbols?name=foo&role=definition").await;
    assert_eq!(status, StatusCode::OK, "{syms}");
    let foo_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (status, file_direct) =
        get(&f.app, &format!("/api/v1/file?path=a.c&snapshot_id={snap}")).await;
    assert_eq!(status, StatusCode::OK, "{file_direct}");
    let (status, xref_direct) = get(
        &f.app,
        &format!("/api/v1/xref?path=a.c&line=1&character=27&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{xref_direct}");
    let (status, refs_direct) = get(
        &f.app,
        &format!("/api/v1/refs?symbol_id={foo_id}&limit=2&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refs_direct}");
    let (status, rel_direct) = get(
        &f.app,
        &format!("/api/v1/relationships?symbol_id={foo_id}&direction=outgoing&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rel_direct}");

    let search_default = search_get(&f.app, snap, "needle", None).await;
    assert_eq!(
        search_default["hits"].as_array().unwrap().len(),
        3,
        "{search_default}"
    );
    assert!(search_default["complete"].as_bool().unwrap());
    let search_limit1 = search_get(&f.app, snap, "needle", Some(1)).await;
    assert_eq!(
        search_limit1["hits"].as_array().unwrap().len(),
        1,
        "{search_limit1}"
    );
    assert_eq!(search_limit1["complete"], false);
    assert_eq!(search_limit1["next_offset"], 1);
    let search_emoji = search_get(&f.app, snap, "😀", None).await;
    assert_eq!(
        search_emoji["hits"].as_array().unwrap().len(),
        1,
        "{search_emoji}"
    );
    let hit = &search_emoji["hits"][0];
    assert_eq!(hit["path"], "u.txt");
    assert_eq!(hit["start_line"], 1);
    // "中x😀" = 1+1+2 UTF-16 units => emoji starts at column 2; match ends 4.
    assert_eq!(hit["start_character"], 2);
    assert_eq!(hit["end_character"], 4);
    let search_empty = search_get(&f.app, snap, "zzzz_no_such_match_9f3a", None).await;
    assert!(search_empty["hits"].as_array().unwrap().is_empty());
    assert_eq!(search_empty["complete"], true);

    let body = json!({
        "snapshot_id": snap,
        "items": [
            {"kind": "file", "path": "a.c"},
            {"kind": "xref", "path": "a.c", "line": 1, "character": 27},
            {"kind": "refs", "symbol_id": foo_id, "limit": 2},
            {"kind": "relationships", "symbol_id": foo_id, "direction": "outgoing"},
            {"kind": "search", "q": "needle"},
            {"kind": "search", "q": "needle", "limit": 1},
            {"kind": "search", "q": "needle"},
            {"kind": "search", "q": "😀"},
            {"kind": "search", "q": "zzzz_no_such_match_9f3a"},
            {"kind": "search", "q": "needle", "limit": null},
            {"kind": "search", "q": "needle", "limit": 200},
        ]
    });
    let (status, raw) = post_json_raw(
        &f.app,
        "/api/v1/context",
        serde_json::to_vec(&body).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["snapshot_id"], snap);
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["limit_status"]["hit"], false, "{v}");
    assert_eq!(v["response_bytes"].as_u64().unwrap() as usize, raw.len());
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 11, "{v}");
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(item["ok"], true, "{item}");
    }
    assert_eq!(items[0]["data"], file_direct);
    assert_eq!(items[1]["data"], xref_direct);
    assert_eq!(items[2]["data"], refs_direct);
    assert_eq!(items[3]["data"], rel_direct);
    assert_eq!(items[4]["data"], search_default);
    assert_eq!(items[5]["data"], search_limit1);
    assert_eq!(
        items[6]["data"], search_default,
        "repeated search is stable"
    );
    assert_eq!(items[7]["data"], search_emoji);
    assert_eq!(items[8]["data"], search_empty);
    assert_eq!(
        items[9]["data"], search_default,
        "null limit uses default 100"
    );
    let search_limit200 = search_get(&f.app, snap, "needle", Some(200)).await;
    assert_eq!(items[10]["data"], search_limit200);
    assert_eq!(v["work"]["file_items_ok"], 1);
    assert_eq!(v["work"]["xref_items_ok"], 1);
    assert_eq!(v["work"]["refs_items_ok"], 1);
    assert_eq!(v["work"]["relationships_items_ok"], 1);
    assert_eq!(v["work"]["search_items_ok"], 7);
    assert_eq!(v["work"]["successful_items"], 11);
    assert_eq!(v["work"]["failed_items"], 0);
    assert_eq!(v["work"]["skipped_items"], 0);

    // Strict limit range is item-local typed bad_request (never clamped) and
    // does not swallow sibling items or set top-level partial.
    for (limit, label) in [(0, "zero"), (201, "over max")] {
        let (status, v) = post_json(
            &f.app,
            "/api/v1/context",
            &json!({
                "snapshot_id": snap,
                "items": [
                    {"kind": "file", "path": "a.c"},
                    {"kind": "search", "q": "needle", "limit": limit},
                    {"kind": "search", "q": "needle", "limit": 1}
                ]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {v}");
        assert_eq!(v["complete"], true, "{label}: {v}");
        assert_eq!(v["items"][0]["ok"], true, "{label}: {v}");
        assert_eq!(v["items"][1]["ok"], false, "{label}: {v}");
        assert_eq!(
            v["items"][1]["error"]["code"], "bad_request",
            "{label}: {v}"
        );
        assert_eq!(v["items"][1]["error"]["retryable"], false, "{label}: {v}");
        assert!(v["items"][1].get("data").is_none(), "{label}: {v}");
        assert!(v["items"][1]["error"]["error"]
            .as_str()
            .unwrap()
            .contains("limit"));
        assert_eq!(v["items"][2]["ok"], true, "{label}: {v}");
        assert_eq!(v["items"][2]["data"], search_limit1, "{label}: {v}");
        assert_eq!(v["work"]["search_items_ok"], 1, "{label}: {v}");
    }

    // Empty/filter-only/invalid queries are item-local bad_request with
    // sibling isolation (old GET keeps its own top-level 400).
    for q in ["", "   ", "file:a.c", "sym:foo", "/[/"] {
        let (get_status, get_value) = get(
            &f.app,
            &format!("/api/v1/search?snapshot_id={snap}&q={}", percent_encode(q)),
        )
        .await;
        assert_eq!(
            get_status,
            StatusCode::BAD_REQUEST,
            "GET {q:?}: {get_value}"
        );
        assert_eq!(get_value["code"], "bad_request", "GET {q:?}: {get_value}");

        let (status, v) = post_json(
            &f.app,
            "/api/v1/context",
            &json!({
                "snapshot_id": snap,
                "items": [
                    {"kind": "search", "q": q},
                    {"kind": "file", "path": "a.c"}
                ]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "context {q:?}: {v}");
        assert_eq!(v["complete"], true, "context {q:?}: {v}");
        assert_eq!(v["items"][0]["ok"], false, "context {q:?}: {v}");
        assert_eq!(
            v["items"][0]["error"]["code"], "bad_request",
            "context {q:?}: {v}"
        );
        assert!(v["items"][0].get("data").is_none(), "context {q:?}: {v}");
        assert_eq!(v["items"][1]["ok"], true, "context {q:?}: {v}");
        assert_eq!(v["work"]["search_items_ok"], 0, "context {q:?}: {v}");
    }

    // Request-level structural errors: unknown fields specific to a search
    // item, missing/wrong q, wrong-type/negative limit; no item work happens.
    for (label, item) in [
        (
            "unknown snapshot",
            json!({"kind": "search", "q": "needle", "snapshot_id": snap}),
        ),
        (
            "unknown root",
            json!({"kind": "search", "q": "needle", "root": "/tmp"}),
        ),
        (
            "unknown offset",
            json!({"kind": "search", "q": "needle", "offset": 1}),
        ),
        (
            "unknown cursor",
            json!({"kind": "search", "q": "needle", "cursor": "x"}),
        ),
        ("missing q", json!({"kind": "search"})),
        ("nonstring q", json!({"kind": "search", "q": 1})),
        ("q array", json!({"kind": "search", "q": ["needle"]})),
        (
            "negative limit",
            json!({"kind": "search", "q": "needle", "limit": -1}),
        ),
        (
            "float limit",
            json!({"kind": "search", "q": "needle", "limit": 1.5}),
        ),
        (
            "string limit",
            json!({"kind": "search", "q": "needle", "limit": "10"}),
        ),
        (
            "bool limit",
            json!({"kind": "search", "q": "needle", "limit": true}),
        ),
    ] {
        let (status, v) = post_json(
            &f.app,
            "/api/v1/context",
            &json!({"snapshot_id": snap, "items": [item]}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {v}");
        assert_eq!(v["code"], "bad_request", "{label}: {v}");
        assert!(v.get("items").is_none(), "{label}: {v}");
    }
    let huge_limit_body = format!(
        "{{\"snapshot_id\":\"{snap}\",\"items\":[{{\"kind\":\"search\",\"q\":\"needle\",\"limit\":18446744073709551616}}]}}"
    );
    let (status, raw) =
        post_json_raw(&f.app, "/api/v1/context", huge_limit_body.into_bytes()).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&raw)
    );
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["code"], "bad_request", "{v}");
    assert!(v.get("items").is_none(), "{v}");

    // Wrong pin is rejected at the batch boundary before any item work.
    let (status, v) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": "wrong-pin",
            "items": [{"kind": "search", "q": "needle"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "snapshot_mismatch", "{v}");
    assert!(v.get("items").is_none(), "{v}");
}

#[tokio::test]
async fn context_search_default_limit_100_explicit_200_and_query_filters_match_get() {
    let mut content = String::new();
    for index in 0..150 {
        content.push_str(&format!("needle line {index}\n"));
    }
    let f = fixture(&[("many.txt", content.as_str())]);
    let snap = f.snapshot.as_str();
    let direct_default = search_get(&f.app, snap, "needle", None).await;
    assert_eq!(
        direct_default["hits"].as_array().unwrap().len(),
        100,
        "{direct_default}"
    );
    assert_eq!(direct_default["next_offset"], 100);
    assert_eq!(direct_default["complete"], false);
    let direct_200 = search_get(&f.app, snap, "needle", Some(200)).await;
    assert_eq!(direct_200["hits"].as_array().unwrap().len(), 150);
    assert_eq!(direct_200["complete"], true);
    assert_eq!(direct_200["next_offset"], Value::Null);
    // Filtered query uses the same shared parse_query semantics.
    let direct_filtered = search_get(&f.app, snap, "file:many.txt case:yes needle", None).await;
    assert_eq!(direct_filtered["hits"].as_array().unwrap().len(), 100);
    let no_match = search_get(&f.app, snap, "file:other.txt needle", None).await;
    assert!(no_match["hits"].as_array().unwrap().is_empty());
    assert_eq!(no_match["complete"], true);

    let (status, batch) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "search", "q": "needle"},
                {"kind": "search", "q": "needle", "limit": 200},
                {"kind": "search", "q": "file:many.txt case:yes needle"},
                {"kind": "search", "q": "file:other.txt needle"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["items"][0]["data"], direct_default);
    assert_eq!(batch["items"][1]["data"], direct_200);
    assert_eq!(batch["items"][2]["data"], direct_filtered);
    assert_eq!(batch["items"][3]["data"], no_match);
    assert_eq!(batch["work"]["search_items_ok"], 4);
}

#[tokio::test]
async fn context_search_charges_candidate_and_render_reads_against_shared_work_budget() {
    // Each file is 600 KiB and contains the short query "ab" (a full scan with
    // no trigram narrowing). One successful search item reads all three files
    // for verification and re-reads all three for coordinate rendering:
    // 6 * 614400 bytes. Two successful items consume 12 * 614400 bytes; the
    // third item pre-checks before the first candidate (fits, 13 * 614400),
    // then pre-checks the second candidate (does not fit) and stops without
    // reading it. This proves the hook stops before exceeding 8 MiB, not just
    // that final output is bounded.
    let per_file = 600 * 1024usize;
    let make = |tag: char| {
        let mut s = String::with_capacity(per_file + 64);
        s.push_str("ab\n");
        while s.len() < per_file {
            s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
        }
        s.truncate(per_file);
        let mut s = String::from_utf8(s.into_bytes()).unwrap();
        if s.len() < per_file {
            s.push_str(&"x".repeat(per_file - s.len()));
        }
        let _ = tag;
        s
    };
    let a = make('a');
    let b = make('b');
    let c = make('c');
    assert_eq!(a.len(), per_file);
    assert_eq!(b.len(), per_file);
    assert_eq!(c.len(), per_file);
    let f = fixture(&[("a.txt", &a), ("b.txt", &b), ("c.txt", &c)]);
    let snap = f.snapshot.as_str();
    let direct = search_get(&f.app, snap, "ab", None).await;
    assert_eq!(direct["full_scan"], true, "{direct}");
    assert_eq!(direct["candidate_files"], 3, "{direct}");
    assert_eq!(direct["scanned_files"], 3, "{direct}");
    assert_eq!(direct["hits"].as_array().unwrap().len(), 3, "{direct}");

    // Single search item: scan reads 3 files + coordinate render rereads 3.
    let (status, single) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({"snapshot_id": snap, "items": [{"kind": "search", "q": "ab"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{single}");
    assert_eq!(single["complete"], true, "{single}");
    assert_eq!(single["items"][0]["data"], direct);
    assert_eq!(
        single["work"]["file_bytes_read"].as_u64().unwrap(),
        (6 * per_file) as u64,
        "candidate scan reads and coordinate render rereads must all be charged: {single}"
    );

    let items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "search", "q": "ab"}))
        .collect();
    let (status, raw) = post_json_raw(
        &f.app,
        "/api/v1/context",
        serde_json::to_vec(&json!({"snapshot_id": snap, "items": items})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let batch: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
    assert_eq!(
        batch["limit_status"]["kind"], "request_work_bytes",
        "{batch}"
    );
    assert_eq!(batch["limit_status"]["limit"], 8 * 1024 * 1024);
    let expected_used = (13 * per_file) as u64;
    assert_eq!(batch["work"]["file_bytes_read"], expected_used, "{batch}");
    assert_eq!(batch["limit_status"]["used"], expected_used, "{batch}");
    assert!(expected_used <= 8 * 1024 * 1024);
    assert!(
        8 * 1024 * 1024 - expected_used < per_file as u64,
        "remaining budget must be smaller than the rejected next file"
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["data"], direct);
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"], direct);
    assert_eq!(out[2]["ok"], false, "{}", out[2]);
    assert!(out[2].get("data").is_none(), "{}", out[2]);
    assert_eq!(
        out[2]["error"]["code"], "batch_limit_exceeded",
        "{}",
        out[2]
    );
    assert_eq!(out[2]["error"]["retryable"], false, "{}", out[2]);
    assert_eq!(
        out[2]["error"]["limit"]["kind"], "request_work_bytes",
        "{}",
        out[2]
    );
    assert_eq!(out[2]["error"]["limit"]["limit"], 8 * 1024 * 1024);
    assert_eq!(out[2]["error"]["limit"]["used"], expected_used);
    for item in &out[3..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(batch["work"]["items_processed"], 3);
    assert_eq!(batch["work"]["successful_items"], 2);
    assert_eq!(batch["work"]["failed_items"], 1);
    assert_eq!(batch["work"]["skipped_items"], 13);
    assert_eq!(batch["work"]["search_items_ok"], 2);
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
}

#[tokio::test]
async fn context_search_explicit_mount_request_errors_plain_catalog_and_item_local_isolation() {
    let f = fixture(&[("a.c", "int foo(void) { return 0; }\nneedle\n")]);
    let snap = f.snapshot.as_str();
    let old_direct = search_get(&f.app, snap, "needle", None).await;
    assert_eq!(old_direct.as_object().unwrap().len(), 8);
    assert!(old_direct.get("mount").is_none());

    // Explicit mount is an omitted-only JSON string. Null/number/bool/array/
    // object and unknown item fields are request-level typed 400 with zero
    // item work (no items array in the error response).
    for (label, mount) in [
        ("null", json!(null)),
        ("number", json!(7)),
        ("bool", json!(true)),
        ("array", json!(["a"])),
        ("object", json!({"mount": "a"})),
    ] {
        let (status, raw) = post_json_raw(
            &f.app,
            "/api/v1/context",
            serde_json::to_vec(&json!({
                "snapshot_id": snap,
                "items": [{"kind": "search", "q": "needle", "mount": mount}]
            }))
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}");
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["code"], "bad_request", "{label}: {v}");
        assert!(v.get("items").is_none(), "{label}: {v}");
    }
    for (label, item) in [
        (
            "offset",
            json!({"kind": "search", "q": "needle", "mount": "", "offset": 0}),
        ),
        (
            "cursor",
            json!({"kind": "search", "q": "needle", "mount": "", "cursor": "x"}),
        ),
        (
            "item pin",
            json!({"kind": "search", "q": "needle", "mount": "", "snapshot_id": snap}),
        ),
        (
            "root",
            json!({"kind": "search", "q": "needle", "mount": "", "root": "/tmp"}),
        ),
    ] {
        let (status, v) = post_json(
            &f.app,
            "/api/v1/context",
            &json!({"snapshot_id": snap, "items": [item]}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {v}");
        assert_eq!(v["code"], "bad_request", "{label}: {v}");
        assert!(v.get("items").is_none(), "{label}: {v}");
    }

    // On a plain single-repo snapshot (no explicit workspace mount catalog),
    // valid mount strings are item-local 409 mount_search_catalog_unavailable;
    // empty/non-normalized strings remain item-local 400 bad_request. Both
    // preserve legal siblings and count only successful search items in
    // work.search_items_ok (no new kind/counter).
    let (status, batch) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "search", "q": "needle"},
                {"kind": "search", "q": "needle", "mount": ""},
                {"kind": "search", "q": "needle", "mount": "a/"},
                {"kind": "search", "q": "needle", "mount": "missing"},
                {"kind": "search", "q": "needle", "mount": ""},
                {"kind": "search", "q": "needle"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["data"], old_direct);
    assert_eq!(out[1]["ok"], false, "{}", out[1]);
    assert_eq!(out[1]["error"]["code"], "bad_request", "{}", out[1]);
    assert_eq!(out[1]["error"]["retryable"], false, "{}", out[1]);
    assert_eq!(out[2]["error"]["code"], "bad_request", "{}", out[2]);
    assert_eq!(
        out[3]["error"]["code"], "mount_search_catalog_unavailable",
        "{}",
        out[3]
    );
    assert_eq!(out[3]["error"]["retryable"], false, "{}", out[3]);
    assert_eq!(out[4]["error"]["code"], "bad_request", "{}", out[4]);
    assert!(out
        .iter()
        .all(|item| item["ok"] == true || item.get("data").is_none()));
    assert_eq!(out[5]["ok"], true, "{}", out[5]);
    assert_eq!(out[5]["data"], old_direct);
    assert_eq!(batch["work"]["search_items_ok"], 2);
    assert_eq!(batch["work"]["successful_items"], 2);
    assert_eq!(batch["work"]["failed_items"], 4);
    assert_eq!(batch["work"]["skipped_items"], 0);

    // Actual item-local error order: strict limit before explicit mount
    // selector semantics; explicit mount selector/catalog errors before query
    // business validation. Wrong top-level pin still wins at batch 409.
    let (status, order) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "search", "q": "needle", "limit": 0, "mount": ""},
                {"kind": "search", "q": "", "mount": "missing"},
                {"kind": "search", "q": ""}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{order}");
    assert_eq!(order["items"][0]["error"]["code"], "bad_request", "{order}");
    assert!(order["items"][0]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("limit"));
    assert!(order["items"][0]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("1 and 200"));
    assert_eq!(
        order["items"][1]["error"]["code"], "mount_search_catalog_unavailable",
        "{order}"
    );
    assert_eq!(order["items"][2]["error"]["code"], "bad_request", "{order}");
    assert!(order["items"][2]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("query"));
    assert_eq!(order["work"]["search_items_ok"], 0);

    let (status, wrong) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": "wrong-pin",
            "items": [{"kind": "search", "q": "needle", "mount": ""}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch", "{wrong}");
    assert!(wrong.get("items").is_none(), "{wrong}");
}

#[tokio::test]
async fn context_search_exact_8mib_boundary_zero_source_sibling_scope_errors_and_skipped_tail() {
    // Two 2 MiB text files both match the short literal "ab" (full scan via
    // path filter); one search item reads both files for candidate verification
    // and re-reads both for UTF-16 coordinate rendering: 2 * (2 MiB + 2 MiB) =
    // 8 MiB exactly. A tiny separate C source only supplies the zero-source
    // relationships sibling symbol and is filtered out before any source read.
    let per_file = 2 * 1024 * 1024usize;
    let make = |header: &str| {
        let mut content = String::with_capacity(per_file);
        content.push_str(header);
        while content.len() + 65 <= per_file {
            content.push_str(&"x".repeat(64));
            content.push('\n');
        }
        let remaining = per_file - content.len();
        content.push_str(&"x".repeat(remaining));
        assert_eq!(content.len(), per_file);
        content
    };
    let source_a = make("ab\n");
    let source_b = make("ab\n");
    let symbol_source = "int foo(void) { return 0; }\n";
    let f = fixture(&[
        ("big_a.txt", &source_a),
        ("big_b.txt", &source_b),
        ("sym.c", symbol_source),
    ]);
    let snap = f.snapshot.as_str();
    let (status, syms) = get(&f.app, "/api/v1/symbols?name=foo&role=definition").await;
    assert_eq!(status, StatusCode::OK, "{syms}");
    let foo_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let q = "file:big ab";
    let direct = search_get(&f.app, snap, q, None).await;
    assert_eq!(direct["full_scan"], true, "{direct}");
    assert_eq!(direct["candidate_files"], 3, "{direct}");
    assert_eq!(direct["scanned_files"], 2, "{direct}");
    assert_eq!(direct["hits"].as_array().unwrap().len(), 2, "{direct}");

    // At the exact 8 MiB boundary (no budget reset, no epsilon): item-local
    // explicit-mount 400/409 errors perform no reads and preserve the exact
    // used count; a zero-source sibling succeeds; the next positive search
    // read is rejected typed batch_limit_exceeded with no data and the tail is
    // skipped.
    let (status, raw) = post_json_raw(
        &f.app,
        "/api/v1/context",
        serde_json::to_vec(&json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "search", "q": q},
                {"kind": "search", "q": q, "mount": ""},
                {"kind": "search", "q": q, "mount": "missing"},
                {"kind": "relationships", "symbol_id": foo_id, "direction": "outgoing"},
                {"kind": "search", "q": q},
                {"kind": "relationships", "symbol_id": foo_id, "direction": "outgoing"}
            ]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let batch: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 6, "{batch}");
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["data"], direct);
    assert_eq!(
        batch["work"]["file_bytes_read"].as_u64().unwrap(),
        (2 * 2 * per_file) as u64,
        "candidate scan + coordinate render must charge exactly 2*(2 MiB+2 MiB): {batch}"
    );
    assert_eq!(out[1]["ok"], false, "{}", out[1]);
    assert_eq!(out[1]["error"]["code"], "bad_request", "{}", out[1]);
    assert!(out[1].get("data").is_none(), "{}", out[1]);
    assert_eq!(out[2]["ok"], false, "{}", out[2]);
    assert_eq!(
        out[2]["error"]["code"], "mount_search_catalog_unavailable",
        "{}",
        out[2]
    );
    assert!(out[2].get("data").is_none(), "{}", out[2]);
    assert_eq!(out[3]["ok"], true, "{}", out[3]);
    assert_eq!(
        out[3]["kind"], "relationships",
        "zero-source legal sibling at exact boundary must succeed: {}",
        out[3]
    );
    assert_eq!(out[4]["ok"], false, "{}", out[4]);
    assert!(out[4].get("data").is_none(), "{}", out[4]);
    assert_eq!(
        out[4]["error"]["code"], "batch_limit_exceeded",
        "{}",
        out[4]
    );
    assert_eq!(out[4]["error"]["retryable"], false, "{}", out[4]);
    assert_eq!(
        out[4]["error"]["limit"]["kind"], "request_work_bytes",
        "{}",
        out[4]
    );
    assert_eq!(
        out[4]["error"]["limit"]["limit"],
        8 * 1024 * 1024,
        "{}",
        out[4]
    );
    assert_eq!(
        out[4]["error"]["limit"]["used"],
        8 * 1024 * 1024,
        "{}",
        out[4]
    );
    assert_eq!(out[5]["ok"], false, "{}", out[5]);
    assert_eq!(
        out[5]["error"]["code"], "batch_limit_exceeded",
        "{}",
        out[5]
    );
    assert!(out[5]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("not processed"));
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
    assert_eq!(
        batch["limit_status"]["kind"], "request_work_bytes",
        "{batch}"
    );
    assert_eq!(batch["limit_status"]["used"], 8 * 1024 * 1024, "{batch}");
    assert_eq!(batch["work"]["file_bytes_read"], 8 * 1024 * 1024, "{batch}");
    assert_eq!(batch["work"]["items_processed"], 5, "{batch}");
    assert_eq!(batch["work"]["successful_items"], 2, "{batch}");
    assert_eq!(batch["work"]["failed_items"], 3, "{batch}");
    assert_eq!(batch["work"]["skipped_items"], 1, "{batch}");
    assert_eq!(batch["work"]["search_items_ok"], 1, "{batch}");
}

#[tokio::test]
async fn context_search_response_byte_budget_is_typed_and_never_silently_truncated() {
    // Large escaped snippets and a long path make each 200-hit search page
    // large enough that repeated search items cross the shared 2 MiB output
    // budget. The triggering item is a typed batch_limit_exceeded with no
    // data; subsequent items are skipped, never a partial success.
    let long_path = format!("{}.txt", "p".repeat(170));
    let mut content = String::new();
    // Each line is ~200 bytes of JSON-escaped quote/backslash noise around
    // the match, so the 200-byte snippet roughly doubles when serialized.
    let noise = "\"\\".repeat(50);
    let noisy = format!("{noise}needle{noise}");
    for _ in 0..200 {
        content.push_str(&noisy);
        content.push('\n');
    }
    let f = fixture(&[(long_path.as_str(), content.as_str())]);
    let snap = f.snapshot.as_str();
    let direct = search_get(&f.app, snap, "needle", Some(200)).await;
    assert_eq!(direct["hits"].as_array().unwrap().len(), 200, "{direct}");
    let single_size = serde_json::to_vec(&json!({
        "index": 0,
        "kind": "search",
        "ok": true,
        "data": direct,
    }))
    .unwrap()
    .len();
    assert!(
        single_size * 16 > 2 * 1024 * 1024 + 128 * 1024,
        "fixture pages must be large enough: single={single_size}"
    );

    let items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "search", "q": "needle", "limit": 200}))
        .collect();
    let (status, raw) = post_json_raw(
        &f.app,
        "/api/v1/context",
        serde_json::to_vec(&json!({"snapshot_id": snap, "items": items})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let batch: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
    assert_eq!(batch["limit_status"]["kind"], "response_bytes", "{batch}");
    assert_eq!(batch["limit_status"]["limit"], 2 * 1024 * 1024);
    assert!(batch["response_bytes"].as_u64().unwrap() as usize <= 2 * 1024 * 1024);
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    let first_limit = out
        .iter()
        .position(|item| item["ok"] == false)
        .expect("output budget must trigger");
    assert!(first_limit > 0, "{batch}");
    for item in &out[..first_limit] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["data"], direct);
    }
    let limit_item = &out[first_limit];
    assert!(limit_item.get("data").is_none(), "{limit_item}");
    assert_eq!(
        limit_item["error"]["code"], "batch_limit_exceeded",
        "{limit_item}"
    );
    assert_eq!(
        limit_item["error"]["limit"]["kind"], "response_bytes",
        "{limit_item}"
    );
    assert!(limit_item["error"]["error"]
        .as_str()
        .unwrap()
        .contains("output byte budget"));
    for item in &out[first_limit + 1..] {
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(batch["work"]["search_items_ok"], first_limit as u64);
}
