//! HTTP contract tests for the bounded context `relationships` item (#128).
//!
//! Reuses the accepted one-hop SCIP relationship evidence contract and the
//! existing `/api/v1/context` batch file/xref/refs item/budget machinery.
//! Synthetic two-origin SCIP fixture only; no graph inference or storage
//! changes.

use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::{Searcher, SearcherPool};
use xref_index::store::{RelationshipPage, Store};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn import_relationship_scip(root: &Path, idx: &Path, origin: &str) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };

    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 7],
            symbol: "cxx . demo/ Source#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: "cxx . demo/ Source#".into(),
            relationships: vec![
                Relationship {
                    symbol: "cxx . demo/ Target#".into(),
                    is_reference: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Other#".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "local 0".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . external/ Missing#".into(),
                    is_reference: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Impl#".into(),
                    is_implementation: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Def#".into(),
                    is_definition: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.join(format!("relationships-{origin}.scip"));
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.to_path_buf(),
        scip_path,
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
}

fn db_path(idx: &Path) -> std::path::PathBuf {
    let current = fs::read_to_string(idx.join("CURRENT")).unwrap();
    idx.join("generations")
        .join(current.trim())
        .join("index.sqlite")
}

fn make_one_edge_source_file_null(idx: &Path, origin: &str, target_raw: &str) {
    let db = db_path(idx);
    let store = Store::open_rw(&db).unwrap();
    store
        .conn()
        .execute_batch(&format!(
            "PRAGMA foreign_keys=OFF;
             UPDATE symbol_relationships SET source_file_id=999999
             WHERE origin='{origin}' AND target_raw_symbol='{target_raw}';
             PRAGMA foreign_keys=ON;
             PRAGMA wal_checkpoint(TRUNCATE);"
        ))
        .unwrap();
    let changed: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_relationships \
             WHERE origin=?1 AND target_raw_symbol=?2 AND source_file_id=999999",
            [origin, target_raw],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(changed, 1, "expected one nullable-source-file edge");
}

struct Fixture {
    _root: tempfile::TempDir,
    _idx: tempfile::TempDir,
    app: axum::Router,
    snapshot: String,
    source_id: i64,
    target_id: i64,
    local_a_id: i64,
    local_b_id: i64,
}

fn build_relationship_fixture(drop_origin_indexes: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "demo.c",
        "int src(void) { return 0; }\nint use_src(void) { return src(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    import_relationship_scip(root.path(), idx.path(), "A");
    import_relationship_scip(root.path(), idx.path(), "B");
    make_one_edge_source_file_null(idx.path(), "A", "cxx . external/ Missing#");
    if drop_origin_indexes {
        let db = db_path(idx.path());
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_relationships_source_origin;
             DROP INDEX idx_relationships_target_origin;",
        )
        .unwrap();
    }
    let pool = SearcherPool::open(idx.path(), 4).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let rows_a = searcher.store().scip_relationships(Some("A")).unwrap();
    let rows_b = searcher.store().scip_relationships(Some("B")).unwrap();
    let row_a = rows_a
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin A local edge");
    let row_b = rows_b
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin B local edge");
    let target_id = rows_a
        .iter()
        .find(|row| row.target_symbol == "cxx . demo/ Target#")
        .expect("target edge")
        .target_symbol_id;
    assert_eq!(row_a.source_symbol_id, row_b.source_symbol_id);
    assert_ne!(row_a.target_symbol_id, row_b.target_symbol_id);
    Fixture {
        _root: root,
        _idx: idx,
        app,
        snapshot,
        source_id: row_a.source_symbol_id,
        target_id,
        local_a_id: row_a.target_symbol_id,
        local_b_id: row_b.target_symbol_id,
    }
}

fn relationship_uri(
    snapshot: &str,
    symbol_id: i64,
    direction: &str,
    origin: Option<&str>,
    limit: Option<usize>,
) -> String {
    let mut uri = format!(
        "/api/v1/relationships?snapshot_id={snapshot}&symbol_id={symbol_id}&direction={direction}"
    );
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={origin}"));
    }
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
}

fn relationship_page_json(page: &RelationshipPage) -> Value {
    json!({
        "snapshot_id": page.snapshot_id,
        "symbol_id": page.symbol_id,
        "direction": page.direction.as_str(),
        "origin": page.origin,
        "limit": page.limit,
        "edges": page.edges.iter().map(|edge| json!({
            "relationship_id": edge.relationship_id,
            "origin": edge.origin,
            "source_symbol": edge.source_symbol,
            "target_symbol": edge.target_symbol,
            "source_symbol_id": edge.source_symbol_id,
            "target_symbol_id": edge.target_symbol_id,
            "source_file_id": edge.source_file_id,
            "source_file": edge.source_file,
            "is_reference": edge.is_reference,
            "is_implementation": edge.is_implementation,
            "is_type_definition": edge.is_type_definition,
            "is_definition": edge.is_definition,
        })).collect::<Vec<_>>(),
        "truncated": page.truncated,
    })
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn post_json(app: &axum::Router, uri: &str, body: &Value) -> (StatusCode, Value) {
    let raw = serde_json::to_vec(body).unwrap();
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(raw))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn context_relationships_matches_direct_routes_with_flags_nullable_file_truncation_and_errors(
) {
    use xref_index::store::RelationshipDirection as Dir;

    let f = build_relationship_fixture(false);
    let snap = f.snapshot.as_str();
    let library = Searcher::open(f._root.path(), f._idx.path()).unwrap();

    let file_get = get(
        &f.app,
        &format!("/api/v1/file?path=demo.c&start_line=0&end_line=2&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(file_get.0, StatusCode::OK, "{}", file_get.1);
    let xref_get = get(
        &f.app,
        &format!("/api/v1/xref?path=demo.c&line=0&character=4&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(xref_get.0, StatusCode::OK, "{}", xref_get.1);
    let refs_uri = format!(
        "/api/v1/refs?symbol_id={}&limit=20&snapshot_id={snap}",
        f.source_id
    );
    let refs_get = get(&f.app, &refs_uri).await;
    assert_eq!(refs_get.0, StatusCode::OK, "{}", refs_get.1);

    // Direct relationship route cases used for item-by-item parity below.
    let direct_cases = [
        (
            "outgoing A limit 2",
            f.source_id,
            "outgoing",
            Some("A"),
            Some(2usize),
        ),
        (
            "outgoing B limit 2",
            f.source_id,
            "outgoing",
            Some("B"),
            Some(2),
        ),
        (
            "outgoing A default",
            f.source_id,
            "outgoing",
            Some("A"),
            None,
        ),
        (
            "incoming target no origin",
            f.target_id,
            "incoming",
            None,
            None,
        ),
        (
            "outgoing target empty",
            f.target_id,
            "outgoing",
            Some("A"),
            None,
        ),
        (
            "incoming local_a origin B empty",
            f.local_a_id,
            "incoming",
            Some("B"),
            None,
        ),
    ];
    let mut relationship_gets = Vec::new();
    for (label, symbol, direction, origin, limit) in direct_cases {
        let uri = relationship_uri(snap, symbol, direction, origin, limit);
        let got = get(&f.app, &uri).await;
        assert_eq!(got.0, StatusCode::OK, "{label}: {}", got.1);
        let page = library
            .relationships_one_hop(
                snap,
                symbol,
                if direction == "incoming" {
                    Dir::Incoming
                } else {
                    Dir::Outgoing
                },
                origin,
                limit,
            )
            .unwrap();
        assert_eq!(
            got.1,
            relationship_page_json(&page),
            "{label}: route/lib parity"
        );
        relationship_gets.push((label, got.1));
    }

    assert_ne!(f.local_a_id, f.local_b_id);
    let incoming = &relationship_gets[3].1;
    assert_eq!(incoming["limit"], 20);
    assert_eq!(incoming["truncated"], false);
    let incoming_edges = incoming["edges"].as_array().unwrap();
    assert_eq!(
        incoming_edges.len(),
        2,
        "one A + one B incoming edge to Target#"
    );
    assert!(incoming_edges.iter().any(|edge| edge["origin"] == "A"));
    assert!(incoming_edges.iter().any(|edge| edge["origin"] == "B"));
    let empty = &relationship_gets[4].1;
    assert_eq!(empty["edges"], json!([]));
    assert_eq!(empty["truncated"], false);
    let empty_other = &relationship_gets[5].1;
    assert_eq!(empty_other["edges"], json!([]));
    assert_eq!(empty_other["truncated"], false);

    let outgoing_a = &relationship_gets[0].1;
    assert_eq!(outgoing_a["limit"], 2);
    assert_eq!(outgoing_a["truncated"], true);
    assert_eq!(outgoing_a["edges"].as_array().unwrap().len(), 2);
    let outgoing_b = &relationship_gets[1].1;
    assert_eq!(outgoing_b["limit"], 2);
    assert_eq!(outgoing_b["truncated"], true);
    assert_eq!(outgoing_b["edges"].as_array().unwrap().len(), 2);
    let full_a = &relationship_gets[2].1;
    assert_eq!(full_a["limit"], 20);
    assert_eq!(full_a["truncated"], false);
    let full_edges = full_a["edges"].as_array().unwrap();
    assert_eq!(full_edges.len(), 6);
    let ids: Vec<i64> = full_edges
        .iter()
        .map(|edge| edge["relationship_id"].as_i64().unwrap())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "stable relationship_id order");
    assert_eq!(full_edges[0]["source_symbol"], "cxx . demo/ Source#");
    assert_eq!(full_edges[0]["origin"], "A");
    assert!(full_edges.iter().all(|edge| edge["origin"] == "A"));
    for flag in [
        "is_reference",
        "is_implementation",
        "is_type_definition",
        "is_definition",
    ] {
        assert!(
            full_edges.iter().any(|edge| edge[flag] == true),
            "fixture must exercise true {flag}"
        );
        assert!(
            full_edges.iter().any(|edge| edge[flag] == false),
            "fixture must exercise false {flag}"
        );
    }
    let nullable = full_edges
        .iter()
        .find(|edge| edge["target_symbol"] == "cxx . external/ Missing#")
        .expect("nullable source_file edge");
    assert_eq!(nullable["source_file"], Value::Null);
    assert_eq!(nullable["source_file_id"], 999999);
    assert_eq!(nullable["is_reference"], true);

    // One mixed batch (16-item cap): file + xref + refs + six relationship
    // parity cases + isolated local errors + valid sibling after errors.
    let items = vec![
        json!({"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 2}),
        json!({"kind": "xref", "path": "demo.c", "line": 0, "character": 4}),
        json!({"kind": "refs", "symbol_id": f.source_id, "limit": 20}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "A", "limit": 2}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "B", "limit": 2}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "A"}),
        json!({"kind": "relationships", "symbol_id": f.target_id, "direction": "incoming"}),
        json!({"kind": "relationships", "symbol_id": f.target_id, "direction": "outgoing", "origin": "A"}),
        json!({"kind": "relationships", "symbol_id": f.local_a_id, "direction": "incoming", "origin": "B"}),
        json!({"kind": "relationships", "symbol_id": 999_999_999i64, "direction": "outgoing"}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "sideways"}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": ""}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "limit": 0}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "limit": 101}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "A", "limit": 1}),
        json!({"kind": "relationships", "symbol_id": f.target_id, "direction": "incoming", "limit": 1}),
    ];
    assert_eq!(items.len(), 16);
    let (status, batch) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({"snapshot_id": snap, "items": items}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["snapshot_id"], snap);
    assert_eq!(batch["complete"], true);
    assert_eq!(batch["limit_status"]["hit"], false);
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    for (index, item) in out.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    assert_eq!(out[0]["kind"], "file");
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[0]["data"], file_get.1);
    assert_eq!(out[1]["kind"], "xref");
    assert_eq!(out[1]["ok"], true);
    assert_eq!(out[1]["data"], xref_get.1);
    assert_eq!(out[2]["kind"], "refs");
    assert_eq!(out[2]["ok"], true);
    assert_eq!(out[2]["data"], refs_get.1);

    // Successful relationship items equal the direct route data item-by-item.
    for (offset, (label, direct)) in relationship_gets.iter().enumerate() {
        let item = &out[3 + offset];
        assert_eq!(item["kind"], "relationships", "{label}");
        assert_eq!(item["ok"], true, "{label}: {item}");
        assert_eq!(item["data"], *direct, "{label}: context vs direct route");
    }
    // Relationship items never read source files: no batch work charge.
    let work = &batch["work"];
    assert_eq!(work["file_items_ok"], 1);
    assert_eq!(work["xref_items_ok"], 1);
    assert_eq!(work["refs_items_ok"], 1);
    assert_eq!(work["relationships_items_ok"], 8);
    assert_eq!(work["failed_items"], 5);
    assert_eq!(work["successful_items"], 11);
    assert_eq!(work["items_requested"], 16);
    assert_eq!(work["items_processed"], 16);

    // Isolated local errors: no empty success data; valid sibling after errors.
    for (index, code) in [
        (9usize, "not_found"),
        (10, "bad_request"),
        (11, "bad_request"),
        (12, "bad_request"),
        (13, "bad_request"),
    ] {
        let item = &out[index];
        assert_eq!(item["kind"], "relationships");
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], code, "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
    }
    assert!(out[10]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("incoming or outgoing"));
    assert!(out[12]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("must be between 1 and 100"));
    for index in [14usize, 15] {
        let item = &out[index];
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "relationships");
        assert_eq!(item["data"]["limit"], 1);
        assert_eq!(item["data"]["truncated"], true);
        assert_eq!(item["data"]["edges"].as_array().unwrap().len(), 1);
    }

    // A relationships-only batch reports zero source-file read work.
    let (status, rel_only) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "A"},
                {"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "B"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rel_only}");
    assert_eq!(rel_only["complete"], true);
    assert_eq!(rel_only["work"]["file_bytes_read"], 0);
    assert_eq!(rel_only["work"]["relationships_items_ok"], 2);
    assert_eq!(rel_only["work"]["file_items_ok"], 0);
    assert_eq!(rel_only["work"]["xref_items_ok"], 0);
    assert_eq!(rel_only["work"]["refs_items_ok"], 0);

    // Request-level schema checks: required fields/unknown fields are rejected
    // at parse time before any items are read, preserving existing contract.
    for bad_item in [
        json!({"kind": "relationships", "direction": "outgoing"}),
        json!({"kind": "relationships", "symbol_id": f.source_id}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "cursor": "x"}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "offset": 1}),
        json!({"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "limit": -1}),
    ] {
        let (status, err) = post_json(
            &f.app,
            "/api/v1/context",
            &json!({"snapshot_id": snap, "items": [bad_item]}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
        assert_eq!(err["code"], "bad_request", "{err}");
        assert!(err.get("items").is_none());
    }

    // Wrong pin is the existing batch-level typed 409, never CURRENT fallback.
    let (status, err) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": "gen-wrong",
            "items": [{"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    assert!(err.get("items").is_none());

    let (status, caps) = get(&f.app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["features"]["context_batch"], true);
    assert_eq!(caps["features"]["context_relationships"], true);
    assert_eq!(caps["limits"]["relationship_limit_default"], 20);
    assert_eq!(caps["limits"]["relationship_limit_max"], 100);
}

#[tokio::test]
async fn context_relationships_missing_origin_index_is_typed_item_error_without_fallback() {
    use xref_index::store::RelationshipDirection as Dir;

    let f = build_relationship_fixture(true);
    let snap = f.snapshot.as_str();
    let library = Searcher::open(f._root.path(), f._idx.path()).unwrap();

    let (status, direct_err) = get(
        &f.app,
        &relationship_uri(snap, f.source_id, "outgoing", Some("A"), None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{direct_err}");
    assert_eq!(direct_err["code"], "relationship_origin_index_missing");

    let (status, batch) = post_json(
        &f.app,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 1},
                {"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "origin": "A"},
                {"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing"},
                {"kind": "relationships", "symbol_id": f.target_id, "direction": "incoming", "origin": "A"},
                {"kind": "relationships", "symbol_id": f.target_id, "direction": "incoming"},
                {"kind": "relationships", "symbol_id": f.source_id, "direction": "outgoing", "limit": 0},
                {"kind": "relationships", "symbol_id": f.target_id, "direction": "incoming"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["complete"], true);
    assert_eq!(batch["limit_status"]["hit"], false);
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 7);
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[0]["kind"], "file");

    for (index, direction) in [(1usize, "outgoing"), (3usize, "incoming")] {
        let item = &out[index];
        assert_eq!(item["kind"], "relationships", "{item}");
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "no empty success: {item}");
        assert_eq!(item["error"]["code"], direct_err["code"], "{direction}");
        assert_eq!(item["error"]["retryable"], false);
        let message = item["error"]["error"].as_str().unwrap();
        let expected_index = if direction == "outgoing" {
            "idx_relationships_source_origin"
        } else {
            "idx_relationships_target_origin"
        };
        assert!(message.contains(expected_index), "{message}");
        assert!(message.contains("fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
    }

    // Unfiltered relationship sibling succeeds with old indexes only, matching
    // the direct route and not falling back to a slow origin filter.
    for (index, direction, symbol, expected_edges) in [
        (2usize, "outgoing", f.source_id, 12usize),
        (4usize, "incoming", f.target_id, 2usize),
        (6usize, "incoming", f.target_id, 2usize),
    ] {
        let item = &out[index];
        assert_eq!(item["kind"], "relationships", "{item}");
        assert_eq!(item["ok"], true, "{item}");
        let (status, direct) = get(
            &f.app,
            &relationship_uri(snap, symbol, direction, None, None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{direct}");
        assert_eq!(item["data"], direct, "{direction} no-origin parity");
        let page = library
            .relationships_one_hop(
                snap,
                symbol,
                if direction == "incoming" {
                    Dir::Incoming
                } else {
                    Dir::Outgoing
                },
                None,
                None,
            )
            .unwrap();
        assert_eq!(item["data"], relationship_page_json(&page));
        assert_eq!(
            item["data"]["edges"].as_array().unwrap().len(),
            expected_edges
        );
        assert_eq!(item["data"]["truncated"], false);
    }

    let invalid_limit = &out[5];
    assert_eq!(invalid_limit["ok"], false);
    assert_eq!(invalid_limit["error"]["code"], "bad_request");
    assert!(invalid_limit.get("data").is_none());
    assert_eq!(batch["work"]["relationships_items_ok"], 3);
    assert_eq!(batch["work"]["failed_items"], 3);
    assert_eq!(batch["work"]["successful_items"], 4);
    assert_eq!(batch["limit_status"]["hit"], false);
}

fn build_dense_fixture() -> (tempfile::TempDir, axum::Router, String, i64) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "demo.c", "int src(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let source = format!("cxx . demo/ Source_{}#", "s".repeat(2500));
    let target_prefix = format!("cxx . demo/ Target_{}_", "t".repeat(2500));
    let relationships: Vec<Relationship> = (0..105)
        .map(|index| Relationship {
            symbol: format!("{target_prefix}{index:03}"),
            is_reference: true,
            ..Default::default()
        })
        .collect();
    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 7],
            symbol: source.clone(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: source,
            relationships,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("dense.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "A".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let pool = SearcherPool::open(idx.path(), 4).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = searcher.store().scip_relationships(Some("A")).unwrap();
    let source_id = rows
        .first()
        .expect("dense relationship row")
        .source_symbol_id;
    (root, app, snapshot, source_id)
}

#[tokio::test]
async fn context_relationships_dense_results_share_response_budget_and_never_bypass_single_hop_limit(
) {
    let (_root, app, snapshot, source_id) = build_dense_fixture();
    let single_uri = relationship_uri(&snapshot, source_id, "outgoing", Some("A"), Some(100));
    let (status, single) = get(&app, &single_uri).await;
    assert_eq!(status, StatusCode::OK, "{}", single["error"]);
    assert_eq!(single["limit"], 100);
    assert_eq!(single["edges"].as_array().unwrap().len(), 100);
    assert_eq!(single["truncated"], true, "105 edges must not be hidden");

    let items: Vec<Value> = (0..5)
        .map(|_| {
            json!({
                "kind": "relationships",
                "symbol_id": source_id,
                "direction": "outgoing",
                "origin": "A",
                "limit": 100
            })
        })
        .collect();
    let (status, batch) = post_json(
        &app,
        "/api/v1/context",
        &json!({"snapshot_id": snapshot, "items": items}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["complete"], false);
    assert_eq!(batch["limit_status"]["hit"], true);
    assert_eq!(batch["limit_status"]["kind"], "response_bytes");
    assert_eq!(batch["work"]["file_bytes_read"], 0);
    assert!(batch["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 5);
    let successes = out
        .iter()
        .filter(|item| item["ok"] == true)
        .collect::<Vec<_>>();
    assert!(!successes.is_empty(), "{out:?}");
    for item in &successes {
        let edges = item["data"]["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 100, "single-hop max 100 edges per item");
        assert_eq!(item["data"]["limit"], 100);
        assert_eq!(item["data"]["truncated"], true);
        assert_eq!(item["data"], single, "dense item data matches direct route");
    }
    let limited = out
        .iter()
        .find(|item| item["ok"] == false && item["error"]["code"] == "batch_limit_exceeded")
        .expect("response_bytes batch limit item");
    assert!(
        limited.get("data").is_none(),
        "no over-budget data: {limited}"
    );
    assert_eq!(limited["error"]["limit"]["kind"], "response_bytes");
    assert_eq!(limited["error"]["limit"]["limit"], 2 * 1024 * 1024);
    assert_eq!(batch["work"]["relationships_items_ok"], successes.len());
    assert_eq!(
        batch["work"]["successful_items"],
        successes.len(),
        "{:?}",
        batch["work"]
    );
    assert!(batch["work"]["failed_items"].as_u64().unwrap() >= 1);
    assert!(batch["work"]["skipped_items"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn context_relationships_long_invalid_direction_stays_item_local_under_near_budget_batch() {
    let (_root, app, snapshot, source_id) = build_dense_fixture();
    let mut items = vec![
        json!({"kind": "relationships", "symbol_id": source_id, "direction": "outgoing", "origin": "A", "limit": 100}),
        json!({"kind": "relationships", "symbol_id": source_id, "direction": "outgoing", "origin": "A", "limit": 100}),
        json!({"kind": "relationships", "symbol_id": source_id, "direction": "outgoing", "origin": "A", "limit": 100}),
        json!({"kind": "relationships", "symbol_id": source_id, "direction": "outgoing", "origin": "A", "limit": 68}),
    ];
    let huge_direction = "x".repeat(245_000);
    items.push(json!({
        "kind": "relationships",
        "symbol_id": source_id,
        "direction": huge_direction,
    }));
    items.push(json!({
        "kind": "relationships",
        "symbol_id": source_id,
        "direction": "outgoing",
        "origin": "A",
        "limit": 1,
    }));
    let request = json!({"snapshot_id": snapshot, "items": items});
    let request_bytes = serde_json::to_vec(&request).unwrap().len();
    assert!(
        request_bytes <= 256 * 1024,
        "request must remain under the 256 KiB request cap: {request_bytes}"
    );
    let (status, batch) = post_json(&app, "/api/v1/context", &request).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "near-budget batch with huge invalid direction must not become 500: {batch}"
    );
    assert!(
        batch["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024,
        "{}",
        batch["response_bytes"]
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 6);
    for (item, expected_edges) in out[..4].iter().zip([100usize, 100, 100, 68]) {
        assert_eq!(
            item["ok"], true,
            "successful evidence must be preserved: {item}"
        );
        assert_eq!(item["data"]["truncated"], true);
        assert_eq!(
            item["data"]["edges"].as_array().unwrap().len(),
            expected_edges
        );
    }
    let invalid = &out[4];
    assert_eq!(invalid["kind"], "relationships");
    assert_eq!(invalid["ok"], false, "{invalid}");
    assert!(invalid.get("data").is_none());
    assert_eq!(invalid["error"]["code"], "bad_request", "{invalid}");
    assert_eq!(invalid["error"]["retryable"], false);
    let message = invalid["error"]["error"].as_str().unwrap();
    assert!(message.contains("incoming or outgoing"), "{message}");
    assert!(
        message.len() < 256,
        "invalid direction message must be bounded, got {} bytes",
        message.len()
    );
    assert!(!message.contains("xxxx"), "must not echo attacker input");
    // The legal sibling is either admitted or settled by the typed cumulative
    // response budget; it is never HTTP 500 or a missing item.
    let sibling = &out[5];
    if sibling["ok"] == true {
        assert_eq!(sibling["data"]["limit"], 1);
        assert_eq!(sibling["data"]["edges"].as_array().unwrap().len(), 1);
        assert_eq!(batch["complete"], true);
        assert_eq!(batch["limit_status"]["hit"], false);
    } else {
        assert_eq!(
            sibling["error"]["code"], "batch_limit_exceeded",
            "{sibling}"
        );
        assert!(sibling.get("data").is_none());
        assert_eq!(sibling["error"]["limit"]["kind"], "response_bytes");
        assert_eq!(batch["complete"], false);
        assert_eq!(batch["limit_status"]["kind"], "response_bytes");
    }
    assert_eq!(
        batch["work"]["successful_items"].as_u64().unwrap()
            + batch["work"]["failed_items"].as_u64().unwrap()
            + batch["work"]["skipped_items"].as_u64().unwrap(),
        6
    );
}
