//! HTTP contract tests for the bounded context `refs` item (#66).

use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::store::Store;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn index_db_path(idx: &Path) -> std::path::PathBuf {
    let current = fs::read_to_string(idx.join("CURRENT")).unwrap();
    idx.join("generations")
        .join(current.trim())
        .join("index.sqlite")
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

#[tokio::test]
async fn context_refs_mixed_batch_order_route_parity_and_isolated_errors() {
    let f = fixture(&[
        (
            "a.c",
            "int foo(void) { return 0; }\nint use1(void) { return foo(); }\nint use2(void) { return foo(); }\n",
        ),
        ("b.c", "int b(void) { return 2; }\n"),
    ]);
    let snap = f.snapshot.as_str();
    let (status, syms) = get(&f.app, "/api/v1/symbols?name=foo&role=definition").await;
    assert_eq!(status, StatusCode::OK, "{syms}");
    let foo_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();

    let call_line = "int use1(void) { return foo(); }";
    let character = call_line.find("foo").unwrap() as u32;
    let (s, file_get) = get(&f.app, &format!("/api/v1/file?path=b.c&snapshot_id={snap}")).await;
    assert_eq!(s, StatusCode::OK, "{file_get}");
    let (s, xref_get) = get(
        &f.app,
        &format!("/api/v1/xref?path=a.c&line=1&character={character}&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{xref_get}");
    assert_eq!(xref_get["status"], "resolved", "{xref_get}");
    let (s, refs_first) = get(
        &f.app,
        &format!("/api/v1/refs?symbol_id={foo_id}&limit=1&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{refs_first}");
    assert_eq!(refs_first["complete"], false, "{refs_first}");
    assert!(refs_first["next_cursor"].is_string(), "{refs_first}");
    assert_eq!(refs_first["next_offset"], 1, "{refs_first}");
    let (s, refs_origin) = get(
        &f.app,
        &format!("/api/v1/refs?symbol_id={foo_id}&limit=2&origin=l1&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{refs_origin}");

    let body = json!({
        "snapshot_id": snap,
        "items": [
            {"kind": "file", "path": "b.c"},
            {"kind": "refs", "symbol_id": foo_id, "limit": 1},
            {"kind": "xref", "path": "a.c", "line": 1, "character": character},
            {"kind": "refs", "symbol_id": 999_999_999_i64, "limit": 1},
            {"kind": "file", "path": "missing.c"},
            {"kind": "refs", "symbol_id": foo_id, "limit": 2, "origin": "l1"},
            {"kind": "file", "path": "a.c", "start_line": 0, "end_line": 1}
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
    assert_eq!(items.len(), 7, "{v}");
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    assert_eq!(
        items
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["file", "refs", "xref", "refs", "file", "refs", "file"]
    );

    // Successful mixed items are field-equal to the single-route responses.
    assert_eq!(items[0]["ok"], true);
    assert_eq!(items[0]["data"], file_get);
    assert_eq!(items[1]["ok"], true);
    assert_eq!(items[1]["data"], refs_first);
    assert_eq!(items[1]["data"]["complete"], false);
    assert!(items[1]["data"]["next_cursor"].is_string());
    assert_eq!(items[1]["data"]["evidence_complete"], true);
    assert_eq!(items[2]["ok"], true);
    assert_eq!(items[2]["data"], xref_get);
    assert_eq!(items[5]["ok"], true);
    assert_eq!(items[5]["data"], refs_origin);
    assert_eq!(items[6]["ok"], true);
    assert_eq!(items[6]["data"]["path"], "a.c");

    // Item errors are isolated, typed, and never empty successes.
    assert_eq!(items[3]["ok"], false);
    assert_eq!(items[3]["kind"], "refs");
    assert_eq!(items[3]["error"]["code"], "not_found");
    assert_eq!(items[3]["error"]["retryable"], false);
    assert!(items[3].get("data").is_none());
    assert_eq!(items[4]["ok"], false);
    assert_eq!(items[4]["kind"], "file");
    assert_eq!(items[4]["error"]["code"], "not_found");
    assert!(items[4].get("data").is_none());

    // Existing work fields remain present/compatible; refs has its own count.
    assert_eq!(v["work"]["items_requested"], 7);
    assert_eq!(v["work"]["items_processed"], 7);
    assert_eq!(v["work"]["successful_items"], 5);
    assert_eq!(v["work"]["failed_items"], 2);
    assert_eq!(v["work"]["skipped_items"], 0);
    assert_eq!(v["work"]["file_items_ok"], 2);
    assert_eq!(v["work"]["xref_items_ok"], 1);
    assert_eq!(v["work"]["refs_items_ok"], 2);
    assert!(v["work"]["file_bytes_read"].as_u64().unwrap() > 0);
    assert_eq!(v["work"]["budget"]["items"], 16);

    // First-page only: offset/cursor are not item fields; malformed/unknown
    // fields stay request-level 400 before any item is read.
    for bad in [
        json!({"snapshot_id": snap, "items": [{"kind": "refs", "symbol_id": foo_id, "cursor": "refs1:00"}]}),
        json!({"snapshot_id": snap, "items": [{"kind": "refs", "symbol_id": foo_id, "offset": 1}]}),
        json!({"snapshot_id": snap, "items": [{"kind": "refs"}]}),
        json!({"snapshot_id": snap, "items": [{"kind": "refs", "symbol_id": foo_id, "limit": "x"}]}),
        json!({"snapshot_id": snap, "items": [{"kind": "search", "q": "foo"}]}),
    ] {
        let (s, err) = post_json(&f.app, "/api/v1/context", &bad).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {err}");
        assert_eq!(err["code"], "bad_request");
    }
    let (s, err) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": "gen-wrong",
            "items": [{"kind": "refs", "symbol_id": foo_id}]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
}

#[tokio::test]
async fn context_refs_cross_origin_caps_and_partial_flags_match_refs_http() {
    // Two explicit origins on one symbol with different occurrence offsets.
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let symbol_id = {
        let mut store = Store::open_rw(&index_db_path(idx.path())).unwrap();
        let fid: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = store
            .conn()
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        for (origin, base, count) in [
            ("ctx-a", 100_000_i64, 30_i64),
            ("ctx-b", 200_000_i64, 10_i64),
        ] {
            store
                .conn()
                .execute(
                    "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x+1<?3)
                     INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                      name,kind,resolution_status,origin)
                     SELECT ?1, ?2+x*4, ?2+x*4+1, x+1, 1, x+1, 2,
                            'x', 'function', 'resolved', ?4 FROM n",
                    rusqlite::params![fid, base, count, origin],
                )
                .unwrap();
            store
                .conn()
                .execute(
                    "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                     SELECT id, ?1, 0, ?2, 'heuristic'
                     FROM refs WHERE origin=?2",
                    rusqlite::params![a, origin],
                )
                .unwrap();
        }
        store.rebuild_ref_occurrence_keys().unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let cases = [
        ("ctx-a limit 10", "&limit=10&origin=ctx-a"),
        ("ctx-b limit 10", "&limit=10&origin=ctx-b"),
        ("merged limit 10", "&limit=10"),
        ("empty origin", "&limit=10&origin=empty-origin"),
        ("limit 0 clamp", "&limit=0&origin=ctx-a"),
        ("limit 1001 cap", "&limit=1001&origin=ctx-a"),
    ];
    let items: Vec<Value> = cases
        .iter()
        .map(|(_, suffix)| {
            let origin = if suffix.contains("origin=ctx-a") {
                Some("ctx-a")
            } else if suffix.contains("origin=ctx-b") {
                Some("ctx-b")
            } else if suffix.contains("origin=empty-origin") {
                Some("empty-origin")
            } else {
                None
            };
            let mut item = json!({"kind": "refs", "symbol_id": symbol_id});
            if let Some(limit_start) = suffix.find("limit=") {
                let digits: String = suffix[limit_start + 6..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                item["limit"] = json!(digits.parse::<u64>().unwrap());
            }
            if let Some(origin) = origin {
                item["origin"] = json!(origin);
            }
            item
        })
        .collect();
    let body = json!({"snapshot_id": snapshot, "items": items});
    let (status, v) = post_json(&app, "/api/v1/context", &body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["work"]["refs_items_ok"], cases.len());
    assert_eq!(v["items"].as_array().unwrap().len(), cases.len());
    for (index, (label, suffix)) in cases.iter().enumerate() {
        let (s, direct) = get(
            &app,
            &format!("/api/v1/refs?symbol_id={symbol_id}{suffix}&snapshot_id={snapshot}"),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{label}: {direct}");
        let item = &v["items"][index];
        assert_eq!(item["ok"], true, "{label}: {item}");
        assert_eq!(item["kind"], "refs");
        assert_eq!(
            item["data"], direct,
            "{label}: context and refs HTTP differ"
        );
        if *label == "ctx-a limit 10" {
            assert_eq!(direct["references"][0]["start_byte"], 100_000);
            assert_eq!(direct["complete"], false);
            assert!(direct["next_cursor"].is_string());
        }
        if *label == "ctx-b limit 10" {
            assert_eq!(direct["references"][0]["start_byte"], 200_000);
            assert_eq!(direct["complete"], true);
        }
        if *label == "empty origin" {
            assert_eq!(direct["references"], json!([]));
            assert_eq!(direct["complete"], true);
        }
        if *label == "limit 0 clamp" {
            assert_eq!(direct["references"].as_array().unwrap().len(), 1);
            assert_eq!(direct["complete"], false);
        }
        if *label == "limit 1001 cap" {
            assert_eq!(direct["references"].as_array().unwrap().len(), 30);
            assert_eq!(direct["complete"], true);
        }
    }

    // Fixed refs page row/evidence cap: dense untargeted occurrences hit the
    // existing 8192-row budget; the partial data and flags are preserved
    // verbatim inside the context refs item.
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let dense_symbol = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE occ(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM occ WHERE x<9),
             origin(y) AS (SELECT 0 UNION ALL SELECT y+1 FROM origin WHERE y<1023)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*100, x*100+1, x+1, 1, x+1, 2,
                    'a', 'function', 'resolved', 'o'||y
             FROM occ, origin",
            rusqlite::params![fid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT id, ?1, 0, 'l1', 'heuristic'
             FROM refs WHERE file_id=?2 AND origin='o0'",
            rusqlite::params![a, fid],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT ?1, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM refs r JOIN files f ON f.id=r.file_id
             WHERE r.file_id=?2 AND r.origin='o0'",
            rusqlite::params![a, fid],
        )
        .unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (s, direct) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={dense_symbol}&limit=100&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{direct}");
    assert_eq!(direct["complete"], false, "{direct}");
    assert_eq!(direct["evidence_budget_reached"], true, "{direct}");
    assert_eq!(direct["work"]["ref_rows"], 8_192, "{direct}");
    assert!(direct["partial_reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("ref-row")));
    assert!(direct["next_cursor"].is_string(), "{direct}");
    let (s, batch) = post_json(
        &app,
        "/api/v1/context",
        &json!({
            "snapshot_id": snapshot,
            "items": [{"kind": "refs", "symbol_id": dense_symbol, "limit": 100}]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], false);
    assert_eq!(batch["items"][0]["ok"], true);
    assert_eq!(batch["items"][0]["data"], direct);
    assert_eq!(batch["items"][0]["data"]["complete"], false);
    assert_eq!(batch["items"][0]["data"]["evidence_budget_reached"], true);
    assert!(batch["items"][0]["data"]["partial_reason"].is_string());
}

#[tokio::test]
async fn context_refs_items_charge_shared_work_budget() {
    let big_comment = format!("/*{}*/", "x".repeat(600 * 1024));
    let content = format!(
        "{big_comment}\nint target(void) {{ return 0; }}\nint use1(void) {{ return target(); }}\nint use2(void) {{ return target(); }}\n"
    );
    let f = fixture(&[("big.c", content.as_str())]);
    let snap = f.snapshot.as_str();
    let (s, syms) = get(&f.app, "/api/v1/symbols?name=target&role=definition").await;
    assert_eq!(s, StatusCode::OK, "{syms}");
    let target_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (s, direct) = get(
        &f.app,
        &format!("/api/v1/refs?symbol_id={target_id}&limit=100&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{direct}");
    assert!(
        !direct["references"].as_array().unwrap().is_empty(),
        "fixture must have refs that read the large source file: {direct}"
    );

    let items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "refs", "symbol_id": target_id, "limit": 100}))
        .collect();
    let body = json!({"snapshot_id": snap, "items": items});
    let (status, raw) = post_json_raw(
        &f.app,
        "/api/v1/context",
        serde_json::to_vec(&body).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["limit_status"]["hit"], true, "{v}");
    assert_eq!(v["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(v["limit_status"]["limit"], 8 * 1024 * 1024);
    let listed = v["items"].as_array().unwrap();
    assert_eq!(listed.len(), 16);
    for (index, item) in listed.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(item["kind"], "refs");
    }
    let first_limit_index = listed
        .iter()
        .position(|item| item["ok"] == false)
        .expect("multi refs items must hit the shared work budget");
    assert!(first_limit_index > 0, "{v}");
    let successes = v["work"]["refs_items_ok"].as_u64().unwrap() as usize;
    assert_eq!(successes, first_limit_index);
    assert_eq!(v["work"]["successful_items"], successes);
    assert_eq!(v["work"]["file_items_ok"], 0);
    assert_eq!(v["work"]["xref_items_ok"], 0);
    for item in &listed[first_limit_index..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(item["error"]["limit"]["kind"], "request_work_bytes");
        assert_eq!(item["error"]["limit"]["limit"], 8 * 1024 * 1024);
    }
    assert!(listed[first_limit_index]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("source-file read"));
    assert!(listed[first_limit_index + 1..]
        .iter()
        .all(|item| item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed")));
    let used = v["work"]["file_bytes_read"].as_u64().unwrap();
    assert!(used <= 8 * 1024 * 1024, "{used}");
    assert!(
        used > 7 * 1024 * 1024,
        "refs source reads must consume the shared work budget: {used}"
    );
    assert_eq!(v["limit_status"]["used"], used);
    assert!(
        v["work"]["items_processed"].as_u64().unwrap() < 16,
        "unprocessed items must stay typed skipped"
    );
    assert_eq!(
        v["work"]["successful_items"].as_u64().unwrap()
            + v["work"]["failed_items"].as_u64().unwrap()
            + v["work"]["skipped_items"].as_u64().unwrap(),
        16
    );
    assert_eq!(v["response_bytes"].as_u64().unwrap() as usize, raw.len());
}

#[tokio::test]
async fn context_refs_items_charge_shared_output_budget() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let source = "int a(void) { return 0; }\n";
    write(root.path(), "a.c", source);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let long_origin = "o".repeat(2048);
    let symbol_id = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<1900)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic' FROM n",
            [],
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<99)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*10, x*10+1, x+1, 1, x+1, 2,
                    'a', 'function', 'resolved', ?2 FROM n",
            rusqlite::params![fid, long_origin],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT r.id, ?1, 0, 'l1', 'heuristic'
             FROM refs r WHERE r.name='a' AND r.origin=?2",
            rusqlite::params![a, long_origin],
        )
        .unwrap();
        conn.execute(
            "WITH t AS (
               SELECT r.id AS rid, s.id AS sid,
                      ROW_NUMBER() OVER (PARTITION BY r.id ORDER BY s.id) AS rn
               FROM refs r
               JOIN symbols s ON s.scheme='scip' AND s.key LIKE 'ev-%'
               WHERE r.name='a' AND r.origin=?1
             )
             INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT rid, sid, 1, 'l1', 'heuristic' FROM t WHERE rn<=19",
            rusqlite::params![long_origin],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT ?1, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM refs r JOIN files f ON f.id=r.file_id
             WHERE r.name='a' AND r.origin=?2",
            rusqlite::params![a, long_origin],
        )
        .unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (s, direct) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={symbol_id}&limit=10&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{direct}");
    assert_eq!(direct["references"].as_array().unwrap().len(), 10);
    assert_eq!(direct["complete"], false);

    let items: Vec<Value> = (0..6)
        .map(|_| json!({"kind": "refs", "symbol_id": symbol_id, "limit": 10}))
        .collect();
    let body = json!({"snapshot_id": snapshot, "items": items});
    let (status, raw) =
        post_json_raw(&app, "/api/v1/context", serde_json::to_vec(&body).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    assert!(
        raw.len() <= 2 * 1024 * 1024,
        "raw response bytes {}",
        raw.len()
    );
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["limit_status"]["hit"], true, "{v}");
    assert_eq!(v["limit_status"]["kind"], "response_bytes");
    assert_eq!(v["limit_status"]["limit"], 2 * 1024 * 1024);
    assert_eq!(v["response_bytes"].as_u64().unwrap() as usize, raw.len());
    let listed = v["items"].as_array().unwrap();
    assert_eq!(listed.len(), 6);
    for (index, item) in listed.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(item["kind"], "refs");
    }
    assert_eq!(listed[0]["ok"], true);
    assert_eq!(listed[0]["data"], direct);
    let successes = v["work"]["successful_items"].as_u64().unwrap() as usize;
    assert!((1..6).contains(&successes), "{v}");
    assert_eq!(v["work"]["refs_items_ok"], successes);
    assert_eq!(
        v["work"]["successful_items"].as_u64().unwrap()
            + v["work"]["failed_items"].as_u64().unwrap()
            + v["work"]["skipped_items"].as_u64().unwrap(),
        6
    );
    assert!(v["work"]["failed_items"].as_u64().unwrap() >= 1);
    assert!(v["work"]["skipped_items"].as_u64().unwrap() >= 1);
    for item in &listed[successes..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(item["error"]["limit"]["kind"], "response_bytes");
        assert_eq!(item["error"]["limit"]["limit"], 2 * 1024 * 1024);
        assert!(item["error"]["limit"]["used"].as_u64().is_some());
    }
    assert!(v["partial_reason"]
        .as_str()
        .unwrap()
        .contains("response_bytes"));
    // Ref source reads for each processed refs item (successful plus the
    // triggering item rejected on cumulative output bytes) are charged to the
    // same shared work accounting: one cached read of a.c per item processed.
    let failed = v["work"]["failed_items"].as_u64().unwrap();
    assert_eq!(
        v["work"]["file_bytes_read"],
        ((successes as u64) + failed) * source.len() as u64
    );
}
