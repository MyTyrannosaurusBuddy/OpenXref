//! HTTP contract tests for the optional literal `exact_path` on the bounded
//! context `refs` item (#150). Reuses the #141/#143 exact-path query through
//! real router HTTP and compares item payloads field-for-field with same-pin
//! single GET `/api/v1/refs` responses.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::store::{Resolution, Store, STATUS_RESOLVED};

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

async fn get_raw(app: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, bytes) = get_raw(app, uri).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn post_json_raw(app: &axum::Router, body: &Value) -> (StatusCode, Vec<u8>) {
    let bytes = serde_json::to_vec(body).unwrap();
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/context")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

async fn post_json(app: &axum::Router, body: &Value) -> (StatusCode, Value) {
    let (status, raw) = post_json_raw(app, body).await;
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

async fn post_json_text(app: &axum::Router, body: String) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/context")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let raw = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

fn exact_get_uri(
    snapshot: &str,
    symbol_id: i64,
    path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut uri = format!(
        "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
        query_encode(snapshot),
        symbol_id,
        query_encode(path)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    uri
}

fn decode_cursor(raw: &str) -> Value {
    let hex = raw.strip_prefix("refs1:").expect("refs1 cursor prefix");
    assert!(hex.len().is_multiple_of(2), "cursor hex length");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    serde_json::from_slice(&bytes).unwrap()
}

const CONTENT: &str = "line one alpha beta gamma delta\nline two alpha beta gamma delta\n";

fn add_file_occ(
    store: &mut Store,
    file_id: i64,
    start: u32,
    end: u32,
    origin: &str,
    symbol_id: i64,
) -> i64 {
    let rid = store
        .insert_ref(
            file_id,
            start,
            end,
            1,
            start + 1,
            1,
            end + 1,
            "exact_target",
            "function",
            None,
            STATUS_RESOLVED,
        )
        .unwrap();
    store
        .conn()
        .execute(
            "UPDATE refs SET origin=?1 WHERE id=?2",
            rusqlite::params![origin, rid],
        )
        .unwrap();
    store
        .apply_resolutions(&[Resolution {
            ref_id: rid,
            symbol_id,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
    rid
}

struct ExactFixture {
    _root: tempfile::TempDir,
    idx: tempfile::TempDir,
    app: axum::Router,
    snapshot: String,
    target: i64,
    other: i64,
    cafe_paths: Vec<String>,
    cafe_aliases: Vec<String>,
}

fn flip_cafe_normalization(path: &str) -> String {
    if path.contains("caf\u{00e9}") {
        path.replace("caf\u{00e9}", "cafe\u{0301}")
    } else {
        path.replace("cafe\u{0301}", "caf\u{00e9}")
    }
}

fn exact_fixture() -> ExactFixture {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let paths = [
        "src/a.c",
        "src/a.c.bak",
        "src/中文 空格+100%.c",
        "src/caf\u{00e9}.c",
        "src/nfd/cafe\u{0301}.c",
        "dir1/same.c",
        "dir2/same.c",
        "src/Case.c",
        "src/liter%ZZ.c",
        "src/fallback.c",
        "src/covered_hidden.c",
        "src/Covered.XML",
    ];
    for path in paths {
        write(root.path(), path, CONTENT);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let db = index_db_path(idx.path());
    let mut store = Store::open_rw(&db).unwrap();
    let cafe_root: String = store
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/caf%' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let cafe_nfd_dir: String = store
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfd/%' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let cafe_aliases = vec![
        flip_cafe_normalization(&cafe_root),
        flip_cafe_normalization(&cafe_nfd_dir),
    ];
    let target = store
        .upsert_symbol(
            "l1",
            "exact::target",
            None,
            "c",
            "exact_target",
            "function",
            None,
            None,
            None,
            None,
            false,
            "l1",
        )
        .unwrap();
    let other = store
        .upsert_symbol(
            "l1",
            "exact::other",
            None,
            "c",
            "other_target",
            "function",
            None,
            None,
            None,
            None,
            false,
            "l1",
        )
        .unwrap();
    let file_id = |store: &Store, path: &str| -> i64 {
        store
            .conn()
            .query_row(
                "SELECT id FROM files WHERE path=?1",
                rusqlite::params![path],
                |r| r.get(0),
            )
            .unwrap_or_else(|error| panic!("missing fixture file path {path:?}: {error}"))
    };
    for (path, start, origin) in [
        ("src/a.c", 1, "l1"),
        ("src/a.c", 4, "ctx-a"),
        ("src/a.c", 7, "l1"),
        ("src/a.c.bak", 1, "l1"),
        ("src/中文 空格+100%.c", 2, "ctx-a"),
        ("dir1/same.c", 2, "l1"),
        ("dir2/same.c", 2, "l1"),
        ("src/Case.c", 2, "l1"),
        ("src/liter%ZZ.c", 2, "l1"),
        ("src/Covered.XML", 2, "l1"),
    ] {
        let fid = file_id(&store, path);
        add_file_occ(&mut store, fid, start, start + 1, origin, target);
    }
    for (path, start) in [(&cafe_root, 2), (&cafe_nfd_dir, 3)] {
        let fid = file_id(&store, path);
        add_file_occ(&mut store, fid, start, start + 1, "ctx-b", target);
    }
    let fallback = file_id(&store, "src/fallback.c");
    store.set_coverage(fallback, "ctx-b", "covered").unwrap();
    add_file_occ(&mut store, fallback, 2, 3, "l1", target);
    let covered = file_id(&store, "src/covered_hidden.c");
    store.set_coverage(covered, "ctx-a", "covered").unwrap();
    add_file_occ(&mut store, covered, 2, 3, "l1", target);
    let shared = file_id(&store, "src/a.c");
    add_file_occ(&mut store, shared, 9, 10, "l1", other);
    store.rebuild_ref_occurrence_keys().unwrap();
    drop(store);
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    ExactFixture {
        _root: root,
        idx,
        app,
        snapshot,
        target,
        other,
        cafe_paths: vec![cafe_root, cafe_nfd_dir],
        cafe_aliases,
    }
}

#[derive(Clone)]
struct ExactCase {
    label: String,
    symbol_id: i64,
    path: String,
    origin: Option<String>,
    limit: Option<usize>,
}

fn case(
    label: &str,
    symbol_id: i64,
    path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
) -> ExactCase {
    ExactCase {
        label: label.to_string(),
        symbol_id,
        path: path.to_string(),
        origin: origin.map(str::to_string),
        limit,
    }
}

async fn assert_exact_cases_parity(
    app: &axum::Router,
    snapshot: &str,
    cases: &[ExactCase],
) -> Vec<Value> {
    let mut all_items = Vec::new();
    for chunk in cases.chunks(16) {
        let items: Vec<Value> = chunk
            .iter()
            .map(|case| {
                let mut item = json!({
                    "kind": "refs",
                    "symbol_id": case.symbol_id,
                    "exact_path": case.path,
                });
                if let Some(limit) = case.limit {
                    item["limit"] = json!(limit);
                }
                if let Some(origin) = &case.origin {
                    item["origin"] = json!(origin);
                }
                item
            })
            .collect();
        let body = json!({"snapshot_id": snapshot, "items": items});
        let (status, raw) = post_json_raw(app, &body).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
        let batch: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(batch["complete"], true, "{batch}");
        assert_eq!(batch["limit_status"]["hit"], false, "{batch}");
        assert_eq!(
            batch["response_bytes"].as_u64().unwrap() as usize,
            raw.len()
        );
        let out = batch["items"].as_array().unwrap();
        assert_eq!(out.len(), chunk.len());
        for (offset, case) in chunk.iter().enumerate() {
            let item = &out[offset];
            assert_eq!(item["index"], offset as u64);
            assert_eq!(item["kind"], "refs");
            assert_eq!(item["ok"], true, "{}: {item}", case.label);
            let direct_uri = exact_get_uri(
                snapshot,
                case.symbol_id,
                &case.path,
                case.origin.as_deref(),
                case.limit,
                None,
            );
            let (direct_status, direct) = get(app, &direct_uri).await;
            assert_eq!(direct_status, StatusCode::OK, "{}: {}", case.label, direct);
            assert_eq!(
                item["data"], direct,
                "{}: context exact_path data must match single GET field-for-field",
                case.label
            );
            assert_eq!(item["data"]["exact_path"], case.path);
            assert_eq!(
                item["data"]["origin"],
                case.origin
                    .as_deref()
                    .map(Value::from)
                    .unwrap_or(Value::Null)
            );
            assert_eq!(item["data"]["limit"], case.limit.unwrap_or(100));
            assert!(item["data"].get("next_offset").is_none(), "{direct}");
            assert!(item["data"]["terminal"].is_boolean(), "{direct}");
            assert_eq!(
                item["data"]["complete"], item["data"]["terminal"],
                "{direct}"
            );
            assert!(item["data"]["evidence_budget_reached"].is_boolean());
            assert!(item["data"]["evidence_complete"].is_boolean());
            assert!(item["data"]["work"]["posting_rows"].is_u64());
            assert!(item["data"]["work"]["sqlite_vm_steps"].is_u64());
            all_items.push(item["data"].clone());
        }
    }
    all_items
}

async fn direct_exact_error(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, body) = get(app, uri).await;
    (status, body)
}

#[tokio::test]
async fn context_refs_exact_path_matches_single_get_literal_origins_and_legacy_regression() {
    let f = exact_fixture();
    let mut cases = vec![
        case("default limit", f.target, "src/a.c", None, None),
        case(
            "explicit ctx-a",
            f.target,
            "src/a.c",
            Some("ctx-a"),
            Some(10),
        ),
        case(
            "explicit ctx-b",
            f.target,
            "src/a.c",
            Some("ctx-b"),
            Some(10),
        ),
        case("explicit l1", f.target, "src/a.c", Some("l1"), Some(10)),
        case(
            "unknown origin",
            f.target,
            "src/a.c",
            Some("unknown-ctx"),
            Some(10),
        ),
        case("empty origin", f.target, "src/a.c", Some(""), Some(10)),
        case("prefix sibling", f.target, "src/a.c.bak", None, Some(10)),
        case(
            "literal cjk space plus percent",
            f.target,
            "src/中文 空格+100%.c",
            None,
            Some(10),
        ),
        case(
            "literal malformed percent",
            f.target,
            "src/liter%ZZ.c",
            None,
            Some(10),
        ),
        case(
            "percent encoded spelling is literal miss",
            f.target,
            "src%2Fa.c",
            None,
            Some(10),
        ),
        case(
            "same basename dir1",
            f.target,
            "dir1/same.c",
            None,
            Some(10),
        ),
        case(
            "same basename dir2",
            f.target,
            "dir2/same.c",
            None,
            Some(10),
        ),
        case("case exact", f.target, "src/Case.c", None, Some(10)),
        case("case miss", f.target, "src/case.c", None, Some(10)),
        case("xml exact", f.target, "src/Covered.XML", None, Some(10)),
        case("xml case miss", f.target, "src/Covered.xml", None, Some(10)),
        case("prefix not dir match", f.target, "src/a", None, Some(10)),
        case("other symbol isolation", f.other, "src/a.c", None, Some(10)),
    ];
    cases.push(case(
        "cafe actual nfc",
        f.target,
        &f.cafe_paths[0],
        Some("ctx-b"),
        Some(10),
    ));
    cases.push(case(
        "cafe actual nfd dir",
        f.target,
        &f.cafe_paths[1],
        Some("ctx-b"),
        Some(10),
    ));
    cases.push(case(
        "cafe flipped nfc alias miss",
        f.target,
        &f.cafe_aliases[0],
        Some("ctx-b"),
        Some(10),
    ));
    cases.push(case(
        "cafe flipped nfd alias miss",
        f.target,
        &f.cafe_aliases[1],
        Some("ctx-b"),
        Some(10),
    ));
    for origin in [None, Some("ctx-a"), Some("ctx-b"), Some("l1")] {
        let label = format!("fallback origin {origin:?}");
        cases.push(case(&label, f.target, "src/fallback.c", origin, Some(10)));
        let label = format!("covered hidden origin {origin:?}");
        cases.push(case(
            &label,
            f.target,
            "src/covered_hidden.c",
            origin,
            Some(10),
        ));
    }
    cases.push(case(
        "missing path empty terminal",
        f.target,
        "src/does-not-exist.c",
        None,
        Some(10),
    ));

    let data = assert_exact_cases_parity(&f.app, &f.snapshot, &cases).await;

    // Literal/semantic spot checks on top of exact parity.
    let by_label = |label: &str| -> &Value {
        let index = cases
            .iter()
            .position(|case| case.label == label)
            .unwrap_or_else(|| panic!("missing case {label}"));
        &data[index]
    };
    let default_a = by_label("default limit");
    assert_eq!(default_a["exact_path"], "src/a.c");
    assert_eq!(default_a["limit"], 100);
    assert!(default_a["origin"].is_null());
    assert!(!default_a["references"].as_array().unwrap().is_empty());
    let ctx_b = by_label("explicit ctx-b");
    assert_eq!(ctx_b["origin"], "ctx-b");
    let empty_origin = by_label("empty origin");
    assert_eq!(empty_origin["origin"], "");
    let literal = by_label("literal cjk space plus percent");
    assert_eq!(literal["exact_path"], "src/中文 空格+100%.c");
    assert!(!literal["references"].as_array().unwrap().is_empty());
    for miss in [
        "case miss",
        "percent encoded spelling is literal miss",
        "xml case miss",
        "prefix not dir match",
        "cafe flipped nfc alias miss",
        "cafe flipped nfd alias miss",
        "missing path empty terminal",
    ] {
        let row = by_label(miss);
        assert_eq!(row["references"], json!([]), "{miss}: {row}");
        assert_eq!(row["terminal"], true, "{miss}: {row}");
        assert_eq!(row["complete"], true, "{miss}: {row}");
        assert_eq!(row["response_bytes"], 0, "{miss}: {row}");
        assert!(row["next_cursor"].is_null(), "{miss}: {row}");
    }
    let fallback = by_label("fallback origin Some(\"ctx-a\")");
    assert_eq!(fallback["references"][0]["origins"], json!(["l1"]));
    let hidden = by_label("covered hidden origin Some(\"ctx-a\")");
    assert_eq!(hidden["references"], json!([]));
    let other_symbol = by_label("other symbol isolation");
    assert_eq!(other_symbol["references"].as_array().unwrap().len(), 1);
    assert_eq!(other_symbol["references"][0]["start_byte"], 9);

    // Legacy refs context item (missing exact_path) must stay field-for-field
    // identical to legacy GET, including clamp, next_offset, v1 cursor, and no
    // new exact_path/terminal fields.
    for (label, legacy_uri, item) in [
        (
            "legacy first page",
            format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1",
                query_encode(&f.snapshot),
                f.target
            ),
            json!({"kind": "refs", "symbol_id": f.target, "limit": 1}),
        ),
        (
            "legacy origin",
            format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=10&origin=ctx-b",
                query_encode(&f.snapshot),
                f.target
            ),
            json!({"kind": "refs", "symbol_id": f.target, "limit": 10, "origin": "ctx-b"}),
        ),
        (
            "legacy clamp limit 0",
            format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=0",
                query_encode(&f.snapshot),
                f.target
            ),
            json!({"kind": "refs", "symbol_id": f.target, "limit": 0}),
        ),
    ] {
        let (status, direct) = get(&f.app, &legacy_uri).await;
        assert_eq!(status, StatusCode::OK, "{label}: {direct}");
        let (status, batch) =
            post_json(&f.app, &json!({"snapshot_id": f.snapshot, "items": [item]})).await;
        assert_eq!(status, StatusCode::OK, "{label}: {batch}");
        let out = &batch["items"][0];
        assert_eq!(out["ok"], true, "{label}: {out}");
        assert_eq!(out["data"], direct, "{label}: legacy data changed");
        assert!(out["data"].get("exact_path").is_none(), "{label}: {out}");
        assert!(out["data"].get("terminal").is_none(), "{label}: {out}");
        if label == "legacy first page" {
            assert_eq!(out["data"]["next_offset"], 1);
            assert!(out["data"]["next_cursor"].is_string());
            let cursor = decode_cursor(out["data"]["next_cursor"].as_str().unwrap());
            assert_eq!(cursor["v"], 1);
            assert!(cursor.get("exact_path").is_none());
        }
    }
}

#[tokio::test]
async fn context_refs_exact_path_205_two_pages_terminal_and_cursor_binding() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content: String = (0..205)
        .map(|i| format!("line {i:03} alpha beta gamma delta\n"))
        .collect();
    write(root.path(), "src/many.c", &content);
    write(root.path(), "src/other.c", CONTENT);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let target = {
        let mut store = Store::open_rw(&index_db_path(idx.path())).unwrap();
        let fid: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='src/many.c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let target = store
            .upsert_symbol(
                "l1",
                "exact::many",
                None,
                "c",
                "many_target",
                "function",
                None,
                None,
                None,
                None,
                false,
                "l1",
            )
            .unwrap();
        let other = store
            .upsert_symbol(
                "l1",
                "exact::many_other",
                None,
                "c",
                "many_other",
                "function",
                None,
                None,
                None,
                None,
                false,
                "l1",
            )
            .unwrap();
        for i in 1..=205u32 {
            let start = (i - 1) * 32;
            let rid = store
                .insert_ref(
                    fid,
                    start,
                    start + 1,
                    1,
                    start + 1,
                    1,
                    start + 2,
                    "many_target",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            store
                .conn()
                .execute(
                    "UPDATE refs SET origin='l1' WHERE id=?1",
                    rusqlite::params![rid],
                )
                .unwrap();
            store
                .apply_resolutions(&[Resolution {
                    ref_id: rid,
                    symbol_id: target,
                    rank: 0,
                    status: STATUS_RESOLVED,
                    candidate_count: Some(1),
                    truncated: false,
                }])
                .unwrap();
        }
        let _ = other;
        store.rebuild_ref_occurrence_keys().unwrap();
        target
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let first_uri = exact_get_uri(&snapshot, target, "src/many.c", None, Some(200), None);
    let (status, direct_first) = get(&app, &first_uri).await;
    assert_eq!(status, StatusCode::OK, "{direct_first}");
    assert_eq!(direct_first["references"].as_array().unwrap().len(), 200);
    assert_eq!(direct_first["terminal"], false);
    assert_eq!(direct_first["complete"], false);
    let cursor = direct_first["next_cursor"].as_str().unwrap().to_string();
    let payload = decode_cursor(&cursor);
    assert_eq!(payload["v"], 2);
    assert_eq!(payload["snapshot_id"], snapshot);
    assert_eq!(payload["symbol_id"], target);
    assert_eq!(payload["exact_path"], "src/many.c");
    assert_eq!(payload["path"], "src/many.c");
    assert!(payload["origin"].is_null());

    let (status, batch) = post_json(
        &app,
        &json!({
            "snapshot_id": snapshot,
            "items": [
                {"kind": "refs", "symbol_id": target, "limit": 200, "exact_path": "src/many.c"},
                {"kind": "refs", "symbol_id": target, "limit": 1000, "exact_path": "src/many.c"},
                {"kind": "refs", "symbol_id": target, "limit": 10, "exact_path": "src/does-not-exist.c"},
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["data"], direct_first);
    let page1 = out[0]["data"]["references"].as_array().unwrap();
    assert_eq!(page1.len(), 200);
    assert_eq!(out[0]["data"]["terminal"], false);
    assert_eq!(out[0]["data"]["complete"], false);
    let context_cursor = out[0]["data"]["next_cursor"].as_str().unwrap();
    assert_eq!(context_cursor, cursor);

    // The context-returned v2 cursor continues through the shared #143 route.
    let second_uri = exact_get_uri(
        &snapshot,
        target,
        "src/many.c",
        None,
        Some(200),
        Some(context_cursor),
    );
    let (status, direct_second) = get(&app, &second_uri).await;
    assert_eq!(status, StatusCode::OK, "{direct_second}");
    let page2 = direct_second["references"].as_array().unwrap();
    assert_eq!(page2.len(), 5);
    assert_eq!(direct_second["terminal"], true);
    assert_eq!(direct_second["complete"], true);
    assert!(direct_second["next_cursor"].is_null());
    let mut keys = BTreeSet::new();
    for row in page1.iter().chain(page2.iter()) {
        let key = format!("{}:{}-{}", row["path"], row["start_byte"], row["end_byte"]);
        assert!(keys.insert(key), "duplicate row");
        assert_eq!(row["path"], "src/many.c");
    }
    assert_eq!(keys.len(), 205);

    // limit=1000 terminal page and empty hit.
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    let (status, direct_all) = get(
        &app,
        &exact_get_uri(&snapshot, target, "src/many.c", None, Some(1000), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_all}");
    assert_eq!(out[1]["data"], direct_all);
    assert_eq!(out[1]["data"]["references"].as_array().unwrap().len(), 205);
    assert_eq!(out[1]["data"]["terminal"], true);
    assert_eq!(out[1]["data"]["complete"], true);
    assert!(out[1]["data"]["next_cursor"].is_null());
    assert_eq!(out[2]["ok"], true, "{}", out[2]);
    assert_eq!(out[2]["data"]["references"], json!([]));
    assert_eq!(out[2]["data"]["terminal"], true);
    assert_eq!(out[2]["data"]["complete"], true);
    assert_eq!(out[2]["data"]["work"]["posting_rows"], 0);
    assert_eq!(out[2]["data"]["response_bytes"], 0);

    // Cursor binding: cross path/origin/symbol -> 400; cross pin -> 409;
    // exact v2 cursor in legacy mode -> 400.
    for (label, uri, want_status, needle) in [
        (
            "wrong path",
            exact_get_uri(
                &snapshot,
                target,
                "src/other.c",
                None,
                Some(200),
                Some(context_cursor),
            ),
            StatusCode::BAD_REQUEST,
            "exact_path",
        ),
        (
            "wrong origin",
            exact_get_uri(
                &snapshot,
                target,
                "src/many.c",
                Some("ctx-a"),
                Some(200),
                Some(context_cursor),
            ),
            StatusCode::BAD_REQUEST,
            "symbol/origin",
        ),
        (
            "wrong symbol",
            exact_get_uri(
                &snapshot,
                target + 100_000,
                "src/many.c",
                None,
                Some(200),
                Some(context_cursor),
            ),
            StatusCode::BAD_REQUEST,
            "symbol/origin",
        ),
        (
            "exact cursor in legacy mode",
            format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=200&cursor={}",
                query_encode(&snapshot),
                target,
                query_encode(context_cursor)
            ),
            StatusCode::BAD_REQUEST,
            "exact_path cursor",
        ),
    ] {
        let (status, err) = get(&app, &uri).await;
        assert_eq!(status, want_status, "{label}: {err}");
        assert_eq!(err["code"], "bad_request", "{label}: {err}");
        assert!(
            err["error"].as_str().unwrap().contains(needle),
            "{label}: {err}"
        );
    }
    let (status, legacy_first) = get(
        &app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1",
            query_encode(&snapshot),
            target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy_first}");
    let v1_cursor = legacy_first["next_cursor"].as_str().unwrap().to_string();
    let v1_payload = decode_cursor(&v1_cursor);
    assert_eq!(v1_payload["v"], 1);
    assert!(v1_payload.get("exact_path").is_none());
    let (status, err) = get(
        &app,
        &exact_get_uri(
            &snapshot,
            target,
            "src/many.c",
            None,
            Some(200),
            Some(&v1_cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "bad_request");
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("not an exact_path cursor"));

    // Cross-pin exact cursor is a typed 409 snapshot conflict.
    let f2 = exact_fixture();
    let (status, cross) = get(
        &f2.app,
        &exact_get_uri(&f2.snapshot, f2.target, "src/a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cross}");
    let _ = cross;
    // A cursor minted on `snapshot` presented to another loaded snapshot with
    // its own valid pin is rejected as snapshot_mismatch before query work.
    let (status, err) = get(
        &f2.app,
        &exact_get_uri(
            &f2.snapshot,
            target,
            "src/many.c",
            None,
            Some(200),
            Some(context_cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
}

#[tokio::test]
async fn context_refs_exact_path_partial_and_page_budget_keep_terminal_vs_evidence_distinct() {
    // Single occurrence with >512 targets: terminal=true/complete=true but
    // returned-row evidence is partial.
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "src/partial.c", CONTENT);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let partial_symbol = {
        let mut store = Store::open_rw(&index_db_path(idx.path())).unwrap();
        let fid: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='src/partial.c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let sym = store
            .upsert_symbol(
                "l1",
                "exact::partial",
                None,
                "c",
                "partial_target",
                "function",
                None,
                None,
                None,
                None,
                false,
                "l1",
            )
            .unwrap();
        let rid = add_file_occ(&mut store, fid, 2, 3, "l1", sym);
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<600)
                 INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic' FROM n",
                [],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT ?1, id, 1, 'l1', 'heuristic'
                 FROM symbols WHERE scheme='scip'",
                rusqlite::params![rid],
            )
            .unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
        sym
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, batch) = post_json(
        &app,
        &json!({
            "snapshot_id": snapshot,
            "items": [{"kind": "refs", "symbol_id": partial_symbol, "limit": 10, "exact_path": "src/partial.c"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let (status, direct) = get(
        &app,
        &exact_get_uri(
            &snapshot,
            partial_symbol,
            "src/partial.c",
            None,
            Some(10),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    let item = &batch["items"][0];
    assert_eq!(item["ok"], true, "{item}");
    assert_eq!(item["data"], direct);
    let data = &item["data"];
    assert_eq!(data["references"].as_array().unwrap().len(), 1);
    assert_eq!(data["terminal"], true);
    assert_eq!(data["complete"], true);
    assert!(data["next_cursor"].is_null());
    assert_eq!(data["evidence_budget_reached"], true);
    assert_eq!(data["evidence_complete"], false);
    assert_eq!(data["references"][0]["evidence_partial"], true);
    assert_eq!(data["references"][0]["primary_is_final"], false);
    assert!(data["references"][0]["evidence"].as_array().unwrap().len() >= 512);

    // Page evidence budget defers complete rows to cursor page two; returned
    // rows in page one stay evidence-complete.
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content: String = (0..200)
        .map(|_| "int page_target(void) { return 0; }\n")
        .collect();
    write(root.path(), "src/page.c", &content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let symbol = {
        let mut store = Store::open_rw(&index_db_path(idx.path())).unwrap();
        let fid: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='src/page.c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let sym = store
            .upsert_symbol(
                "l1",
                "exact::page_budget",
                None,
                "c",
                "page_budget_target",
                "function",
                None,
                None,
                None,
                None,
                false,
                "l1",
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH RECURSIVE occ(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM occ WHERE x<9)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, x*10, x*10+1, x+1, 1, x+1, 2,
                        'page_budget_target', 'function', 'resolved', 'l1' FROM occ",
                rusqlite::params![fid],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, ?1, 0, 'l1', 'heuristic'
                 FROM refs r WHERE r.file_id=?2 AND r.name='page_budget_target'",
                rusqlite::params![sym, fid],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<511)
                 INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 SELECT 'scip','page-ev-'||x,NULL,'c','page_ev_'||x,'function','scip:test','heuristic' FROM n",
                [],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH t AS (
                   SELECT r.id AS rid, s.id AS sid,
                          ROW_NUMBER() OVER (PARTITION BY r.id ORDER BY s.id) AS rn
                   FROM refs r
                   JOIN symbols s ON s.scheme='scip' AND s.key LIKE 'page-ev-%'
                   WHERE r.file_id=?1 AND r.name='page_budget_target'
                 )
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT rid, sid, 1, 'l1', 'heuristic' FROM t WHERE rn<=511",
                rusqlite::params![fid],
            )
            .unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
        sym
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, batch) = post_json(
        &app,
        &json!({
            "snapshot_id": snapshot,
            "items": [{"kind": "refs", "symbol_id": symbol, "limit": 10, "exact_path": "src/page.c"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let (status, direct_first) = get(
        &app,
        &exact_get_uri(&snapshot, symbol, "src/page.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_first}");
    let item = &batch["items"][0];
    assert_eq!(item["ok"], true, "{item}");
    assert_eq!(item["data"], direct_first);
    let first = &item["data"];
    assert_eq!(first["references"].as_array().unwrap().len(), 8);
    assert_eq!(first["terminal"], false);
    assert_eq!(first["complete"], false);
    assert_eq!(first["evidence_budget_reached"], true);
    assert_eq!(first["evidence_complete"], true);
    assert_eq!(first["partial_reason"], "request evidence budget reached");
    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, direct_second) = get(
        &app,
        &exact_get_uri(
            &snapshot,
            symbol,
            "src/page.c",
            None,
            Some(10),
            Some(cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_second}");
    let second_rows = direct_second["references"].as_array().unwrap();
    assert_eq!(second_rows.len(), 2);
    assert_eq!(direct_second["terminal"], true);
    assert_eq!(direct_second["complete"], true);
    assert_eq!(direct_second["evidence_complete"], true);
    let mut coords: Vec<(u64, u64)> = first["references"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second_rows.iter())
        .map(|row| {
            (
                row["start_byte"].as_u64().unwrap(),
                row["end_byte"].as_u64().unwrap(),
            )
        })
        .collect();
    coords.sort_unstable();
    let expected: Vec<(u64, u64)> = (0..10).map(|x| (x * 10, x * 10 + 1)).collect();
    assert_eq!(coords, expected);
}

#[tokio::test]
async fn context_refs_exact_path_validation_errors_are_item_local_and_typed() {
    let f = exact_fixture();
    let snap = f.snapshot.as_str();
    let target = f.target;
    let invalid_path_message = "invalid exact_path: path must be a normalized index-relative path (non-empty, <=4096 bytes, no control/backslash/colon/absolute/traversal/empty component)";
    let non_string_message =
        "exact_path must be a string when provided; null or non-string values are not accepted";
    let offset_message =
        "offset is not supported with exact_path; use limit and the exact_path cursor";

    // Mixed batch <=16: valid file/refs before and after item-local exact_path
    // errors; every index/kind/order and successful sibling must be preserved.
    let (status, direct_valid_first) = get(
        &f.app,
        &exact_get_uri(snap, target, "src/a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_valid_first}");
    let (status, direct_4096) = get(
        &f.app,
        &exact_get_uri(snap, target, &"a".repeat(4096), None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_4096}");
    let (status, direct_legacy) = get(
        &f.app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=10",
            query_encode(snap),
            target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_legacy}");

    let too_long = "a".repeat(4097);
    let items = vec![
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": target, "limit": 10, "exact_path": "src/a.c"}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": null}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": 42}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": false}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": []}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": {}}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": ""}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": too_long}),
        json!({"kind": "refs", "symbol_id": target, "limit": 10, "exact_path": "a".repeat(4096)}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": "src/a.c", "offset": 1}),
        json!({"kind": "refs", "symbol_id": target, "limit": 0, "exact_path": "src/a.c"}),
        json!({"kind": "refs", "symbol_id": target, "limit": 1001, "exact_path": "src/a.c"}),
        json!({"kind": "refs", "symbol_id": 999_999_999_i64, "exact_path": "src/a.c"}),
        json!({"kind": "refs", "symbol_id": target, "limit": 10}),
        json!({"kind": "file", "path": "src/a.c.bak", "start_line": 0, "end_line": 1}),
    ];
    let (status, raw) = post_json_raw(&f.app, &json!({"snapshot_id": snap, "items": items})).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let batch: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], false, "{batch}");
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    for (index, item) in out.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    assert_eq!(out[0]["kind"], "file");
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[1]["kind"], "refs");
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"], direct_valid_first);
    for item in &out[2..=6] {
        assert_eq!(item["kind"], "refs");
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], "bad_request", "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
        assert_eq!(item["error"]["error"], non_string_message, "{item}");
    }
    let empty_err = &out[7];
    assert_eq!(empty_err["ok"], false, "{empty_err}");
    assert_eq!(empty_err["error"]["code"], "bad_request");
    assert_eq!(
        empty_err["error"]["error"],
        "exact_path is required to be non-empty"
    );
    let (status, direct_empty) = direct_exact_error(
        &f.app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=",
            query_encode(snap),
            target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{direct_empty}");
    assert_eq!(empty_err["error"]["error"], direct_empty["error"]);
    let long_err = &out[8];
    assert_eq!(long_err["ok"], false, "{long_err}");
    assert_eq!(long_err["error"]["code"], "bad_request");
    assert_eq!(long_err["error"]["error"], invalid_path_message);
    let (status, direct_long) = direct_exact_error(
        &f.app,
        &exact_get_uri(snap, target, &"a".repeat(4097), None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{direct_long}");
    assert_eq!(long_err["error"]["error"], direct_long["error"]);
    assert_eq!(out[9]["ok"], true, "{}", out[9]);
    assert_eq!(out[9]["data"], direct_4096);
    assert_eq!(out[9]["data"]["references"], json!([]));
    assert_eq!(out[9]["data"]["terminal"], true);
    assert_eq!(out[9]["data"]["complete"], true);
    let offset_err = &out[10];
    assert_eq!(offset_err["ok"], false, "{offset_err}");
    assert_eq!(offset_err["error"]["code"], "bad_request");
    assert_eq!(offset_err["error"]["error"], offset_message);
    let (status, direct_offset) = direct_exact_error(
        &f.app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}&offset=1",
            query_encode(snap),
            target,
            query_encode("src/a.c")
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{direct_offset}");
    assert_eq!(offset_err["error"]["error"], direct_offset["error"]);
    for (index, limit) in [(11usize, 0usize), (12, 1001)] {
        let item = &out[index];
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "bad_request");
        let (status, direct) = direct_exact_error(
            &f.app,
            &exact_get_uri(snap, target, "src/a.c", None, Some(limit), None),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{direct}");
        assert_eq!(item["error"]["error"], direct["error"], "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not clamped for exact_path"));
    }
    let missing = &out[13];
    assert_eq!(missing["ok"], false, "{missing}");
    assert_eq!(missing["error"]["code"], "not_found");
    assert_eq!(missing["error"]["retryable"], false);
    assert_eq!(
        missing["error"]["error"],
        "symbol 999999999 does not exist in this snapshot"
    );
    let (status, direct_missing) = direct_exact_error(
        &f.app,
        &exact_get_uri(snap, 999_999_999, "src/a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{direct_missing}");
    assert_eq!(missing["error"]["code"], direct_missing["code"]);
    assert_eq!(missing["error"]["error"], direct_missing["error"]);
    assert_eq!(out[14]["ok"], true, "{}", out[14]);
    assert_eq!(out[14]["data"], direct_legacy);
    assert!(out[14]["data"].get("exact_path").is_none());
    assert_eq!(out[15]["ok"], true, "{}", out[15]);
    assert_eq!(batch["work"]["items_requested"], 16);
    assert_eq!(batch["work"]["items_processed"], 16);
    assert_eq!(batch["work"]["successful_items"], 5);
    assert_eq!(batch["work"]["failed_items"], 11);
    assert_eq!(batch["work"]["skipped_items"], 0);
    assert_eq!(batch["work"]["refs_items_ok"], 3);

    // Invalid literal paths: compare each item error message/code with the
    // #143 direct GET error for the same literal path. Keep a valid sibling
    // before and after in every batch.
    let invalid_paths: Vec<String> = vec![
        "/abs/path.c".to_string(),
        "../escape.c".to_string(),
        "a/../b.c".to_string(),
        "a//b.c".to_string(),
        "a\\b.c".to_string(),
        "a:b.c".to_string(),
        "src/a.c\u{0000}".to_string(),
        "src/a.c\u{0001}".to_string(),
        "中".repeat(1366), // 4098 UTF-8 bytes
        "a".repeat(4097),
    ];
    for path in &invalid_paths {
        let body = json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "refs", "symbol_id": target, "limit": 10, "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": target, "limit": 10, "exact_path": path},
                {"kind": "refs", "symbol_id": target, "limit": 10, "exact_path": "src/a.c"},
            ]
        });
        let (status, batch) = post_json(&f.app, &body).await;
        assert_eq!(status, StatusCode::OK, "{path:?}: {batch}");
        assert_eq!(batch["complete"], true, "{batch}");
        let out = batch["items"].as_array().unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["ok"], true, "{}", out[0]);
        assert_eq!(out[0]["data"], direct_valid_first);
        assert_eq!(out[2]["ok"], true, "{}", out[2]);
        assert_eq!(out[2]["data"], direct_valid_first);
        let err = &out[1];
        assert_eq!(err["kind"], "refs");
        assert_eq!(err["ok"], false, "{path:?}: {err}");
        assert!(err.get("data").is_none());
        assert_eq!(err["error"]["code"], "bad_request");
        assert_eq!(err["error"]["retryable"], false);
        assert_eq!(err["error"]["error"], invalid_path_message, "{path:?}");
        let (status, direct) = direct_exact_error(
            &f.app,
            &exact_get_uri(snap, target, path, None, Some(10), None),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path:?}: {direct}");
        assert_eq!(err["error"]["code"], direct["code"], "{path:?}");
        assert_eq!(err["error"]["error"], direct["error"], "{path:?}");
    }

    // Missing exact_path legacy schema/request errors remain request-level 400
    // before any item is read (offset/cursor/unknown/wrong types/required).
    for bad_item in [
        json!({"kind": "refs", "symbol_id": target, "offset": 1}),
        json!({"kind": "refs", "symbol_id": target, "offset": null}),
        json!({"kind": "refs", "symbol_id": target, "cursor": "refs1:00"}),
        json!({"kind": "refs", "symbol_id": target, "limit": "x"}),
        json!({"kind": "refs", "symbol_id": target, "limit": -1}),
        json!({"kind": "refs", "exact_path": "src/a.c"}),
        json!({"kind": "refs", "symbol_id": target, "exact_path": "src/a.c", "cursor": "refs1:00"}),
    ] {
        let (status, err) = post_json(
            &f.app,
            &json!({
                "snapshot_id": snap,
                "items": [
                    {"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1},
                    bad_item
                ]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_item}: {err}");
        assert_eq!(err["code"], "bad_request", "{bad_item}: {err}");
        assert!(err.get("items").is_none(), "{bad_item}: {err}");
    }

    // Top-level pin remains batch-level typed 409 before any item work.
    let (status, err) = post_json(
        &f.app,
        &json!({
            "snapshot_id": "gen-wrong",
            "items": [{"kind": "refs", "symbol_id": target, "exact_path": "src/a.c"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    assert!(err.get("items").is_none());

    // Item count and request body budgets remain unchanged.
    let too_many: Vec<Value> = (0..17)
        .map(|_| json!({"kind": "refs", "symbol_id": target, "exact_path": "src/a.c"}))
        .collect();
    let (status, err) = post_json(&f.app, &json!({"snapshot_id": snap, "items": too_many})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "bad_request");
    let huge_path = "a".repeat(300 * 1024);
    let huge_body = json!({
        "snapshot_id": snap,
        "items": [{"kind": "refs", "symbol_id": target, "exact_path": huge_path}]
    });
    let (status, raw) = post_json_raw(&f.app, &huge_body).await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        String::from_utf8_lossy(&raw)
    );
    let err: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(err["code"], "request_too_large");
}

#[tokio::test]
async fn context_refs_exact_path_old_postings_typed_409_is_isolated_and_never_rebuilds() {
    // Missing explicit-origin postings: exact origin fails closed with typed
    // 409 refs_exact_path_unavailable; sibling default exact, legacy refs and
    // file items still succeed and the DB is never written/rebuilt.
    let f = exact_fixture();
    {
        let store = Store::open_rw(&index_db_path(f.idx.path())).unwrap();
        store
            .conn()
            .execute(
                "DELETE FROM meta WHERE key='ref_origin_occurrence_keys'",
                [],
            )
            .unwrap();
        store
            .conn()
            .execute("DROP TABLE ref_origin_occurrence_keys", [])
            .unwrap();
    }
    let pool = SearcherPool::open(f.idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let snap = f.snapshot.as_str();
    let (status, direct_err) = get(
        &app,
        &exact_get_uri(snap, f.target, "src/a.c", Some("ctx-a"), Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{direct_err}");
    assert_eq!(direct_err["code"], "refs_exact_path_unavailable");
    let message = direct_err["error"].as_str().unwrap().to_string();
    assert!(message.contains("ref_origin_occurrence_keys"), "{message}");
    assert!(message.contains("rebuild"), "{message}");
    assert!(message.contains("new output directory"), "{message}");
    let (status, direct_default) = get(
        &app,
        &exact_get_uri(snap, f.target, "src/a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_default}");
    let (status, direct_legacy) = get(
        &app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&origin=ctx-a&limit=10",
            query_encode(snap),
            f.target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_legacy}");
    let (status, batch) = post_json(
        &app,
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1},
                {"kind": "refs", "symbol_id": f.target, "limit": 10, "origin": "ctx-a", "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": f.target, "limit": 10, "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": f.target, "limit": 10, "origin": "ctx-a"},
                {"kind": "refs", "symbol_id": f.target, "limit": 10, "origin": "ctx-b", "exact_path": "src/a.c"},
                {"kind": "file", "path": "src/a.c.bak", "start_line": 0, "end_line": 1}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], false, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 6);
    for (index, item) in out.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    assert_eq!(out[0]["kind"], "file");
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    for (index, expected_table) in [
        (1usize, "ref_origin_occurrence_keys"),
        (4, "ref_origin_occurrence_keys"),
    ] {
        let item = &out[index];
        assert_eq!(item["kind"], "refs");
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "no empty success: {item}");
        assert_eq!(
            item["error"]["code"], "refs_exact_path_unavailable",
            "{item}"
        );
        assert_eq!(item["error"]["retryable"], false, "{item}");
        let msg = item["error"]["error"].as_str().unwrap();
        assert!(msg.contains(expected_table), "{msg}");
        assert!(msg.contains("rebuild"), "{msg}");
        assert!(msg.contains("new output directory"), "{msg}");
    }
    assert_eq!(out[1]["error"]["error"], direct_err["error"]);
    assert_eq!(out[2]["ok"], true, "{}", out[2]);
    assert_eq!(out[2]["data"], direct_default);
    assert_eq!(out[3]["ok"], true, "{}", out[3]);
    assert_eq!(out[3]["data"], direct_legacy);
    assert_eq!(out[5]["kind"], "file");
    assert_eq!(out[5]["ok"], true, "{}", out[5]);
    assert_eq!(batch["work"]["successful_items"], 4);
    assert_eq!(batch["work"]["failed_items"], 2);
    assert_eq!(batch["work"]["skipped_items"], 0);
    assert_eq!(batch["work"]["refs_items_ok"], 2);

    let verify = rusqlite::Connection::open_with_flags(
        index_db_path(f.idx.path()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let origin_table: i64 = verify
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(origin_table, 0);
    let origin_marker: i64 = verify
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(origin_marker, 0);

    // Missing default postings: exact default fails closed; exact origin and
    // legacy default still work; no implicit rebuild/write.
    let f2 = exact_fixture();
    {
        let store = Store::open_rw(&index_db_path(f2.idx.path())).unwrap();
        store
            .conn()
            .execute("DELETE FROM meta WHERE key='ref_occurrence_keys'", [])
            .unwrap();
        store
            .conn()
            .execute("DROP TABLE ref_occurrence_keys", [])
            .unwrap();
    }
    let pool = SearcherPool::open(f2.idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let snap = f2.snapshot.as_str();
    let (status, direct_err) = get(
        &app,
        &exact_get_uri(snap, f2.target, "src/a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{direct_err}");
    assert_eq!(direct_err["code"], "refs_exact_path_unavailable");
    let message = direct_err["error"].as_str().unwrap();
    assert!(message.contains("ref_occurrence_keys"), "{message}");
    assert!(message.contains("rebuild"), "{message}");
    let (status, direct_origin) = get(
        &app,
        &exact_get_uri(snap, f2.target, "src/a.c", Some("ctx-a"), Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_origin}");
    let (status, direct_legacy) = get(
        &app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=10",
            query_encode(snap),
            f2.target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_legacy}");
    let (status, batch) = post_json(
        &app,
        &json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1},
                {"kind": "refs", "symbol_id": f2.target, "limit": 10, "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": f2.target, "limit": 10, "origin": "ctx-a", "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": f2.target, "limit": 10},
                {"kind": "file", "path": "src/a.c.bak", "start_line": 0, "end_line": 1}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 5);
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[1]["ok"], false, "{}", out[1]);
    assert_eq!(out[1]["error"]["code"], "refs_exact_path_unavailable");
    assert_eq!(out[1]["error"]["error"], direct_err["error"]);
    assert_eq!(out[2]["ok"], true, "{}", out[2]);
    assert_eq!(out[2]["data"], direct_origin);
    assert_eq!(out[3]["ok"], true, "{}", out[3]);
    assert_eq!(out[3]["data"], direct_legacy);
    assert_eq!(out[4]["ok"], true, "{}", out[4]);
    let verify = rusqlite::Connection::open_with_flags(
        index_db_path(f2.idx.path()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let default_table: i64 = verify
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='ref_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(default_table, 0);
    let default_marker: i64 = verify
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(default_marker, 0);
}

#[tokio::test]
async fn context_refs_exact_path_shares_work_and_output_budgets_without_losing_siblings() {
    // Shared actual source-file read work budget: each exact refs item reads
    // the large file once for UTF-16 coordinate conversion. An item error in
    // the middle must not stop later valid items before the budget is hit.
    let big_comment = format!("/*{}*/", "x".repeat(600 * 1024));
    let big_content = format!(
        "{big_comment}\nint target(void) {{ return 0; }}\nint use1(void) {{ return target(); }}\nint use2(void) {{ return target(); }}\n"
    );
    let small_content = "int small(void) { return 0; }\n";
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "big.c", &big_content);
    write(root.path(), "small.c", small_content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, syms) = get(&app, "/api/v1/symbols?name=target&role=definition").await;
    assert_eq!(status, StatusCode::OK, "{syms}");
    let target_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (status, direct) = get(
        &app,
        &exact_get_uri(&snapshot, target_id, "big.c", None, Some(100), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    assert!(
        !direct["references"].as_array().unwrap().is_empty(),
        "{direct}"
    );
    let mut items = vec![
        json!({"kind": "file", "path": "small.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": target_id, "limit": 100, "exact_path": "big.c"}),
        json!({"kind": "refs", "symbol_id": target_id, "limit": 100, "exact_path": null}),
    ];
    for _ in 0..13 {
        items.push(json!({
            "kind": "refs",
            "symbol_id": target_id,
            "limit": 100,
            "exact_path": "big.c"
        }));
    }
    assert_eq!(items.len(), 16);
    let (status, raw) =
        post_json_raw(&app, &json!({"snapshot_id": snapshot, "items": items})).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let batch: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
    assert_eq!(
        batch["limit_status"]["kind"], "request_work_bytes",
        "{batch}"
    );
    assert_eq!(batch["limit_status"]["limit"], 8 * 1024 * 1024);
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    for (index, item) in out.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"], direct);
    let middle_error = &out[2];
    assert_eq!(middle_error["kind"], "refs");
    assert_eq!(middle_error["ok"], false, "{middle_error}");
    assert_eq!(middle_error["error"]["code"], "bad_request");
    assert_eq!(
        middle_error["error"]["error"],
        "exact_path must be a string when provided; null or non-string values are not accepted"
    );
    let first_limit_index = out
        .iter()
        .position(|item| item["ok"] == false && item["error"]["code"] == "batch_limit_exceeded")
        .expect("work budget must trigger");
    assert_eq!(first_limit_index, 15, "{batch}");
    for item in &out[3..first_limit_index] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "refs");
        assert_eq!(item["data"], direct, "{item}");
    }
    let limit_item = &out[first_limit_index];
    assert_eq!(limit_item["ok"], false, "{limit_item}");
    assert!(limit_item.get("data").is_none());
    assert_eq!(limit_item["error"]["code"], "batch_limit_exceeded");
    assert_eq!(limit_item["error"]["retryable"], false);
    assert_eq!(limit_item["error"]["limit"]["kind"], "request_work_bytes");
    assert_eq!(limit_item["error"]["limit"]["limit"], 8 * 1024 * 1024);
    assert!(limit_item["error"]["error"]
        .as_str()
        .unwrap()
        .contains("source-file read"));
    let used = batch["work"]["file_bytes_read"].as_u64().unwrap();
    assert!(used <= 8 * 1024 * 1024, "{used}");
    assert!(used > 7 * 1024 * 1024, "{used}");
    assert_eq!(batch["limit_status"]["used"], used);
    assert_eq!(batch["work"]["items_processed"], 16);
    assert_eq!(batch["work"]["successful_items"], 14);
    assert_eq!(batch["work"]["failed_items"], 2);
    assert_eq!(batch["work"]["skipped_items"], 0);
    assert_eq!(batch["work"]["refs_items_ok"], 13);
    assert_eq!(
        batch["work"]["file_bytes_read"],
        (small_content.len() + 13 * big_content.len()) as u64
    );

    // Shared cumulative output budget: exact refs data (including exact_path,
    // terminal/complete and evidence rows) enters the same 2 MiB response budget.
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
    let (status, direct) = get(
        &app,
        &exact_get_uri(&snapshot, symbol_id, "a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    assert_eq!(direct["references"].as_array().unwrap().len(), 10);
    assert_eq!(direct["terminal"], false);
    let items: Vec<Value> = (0..6)
        .map(|_| {
            json!({
                "kind": "refs",
                "symbol_id": symbol_id,
                "limit": 10,
                "exact_path": "a.c"
            })
        })
        .collect();
    let (status, raw) =
        post_json_raw(&app, &json!({"snapshot_id": snapshot, "items": items})).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    assert!(
        raw.len() <= 2 * 1024 * 1024,
        "raw response bytes {}",
        raw.len()
    );
    let batch: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
    assert_eq!(batch["limit_status"]["kind"], "response_bytes", "{batch}");
    assert_eq!(batch["limit_status"]["limit"], 2 * 1024 * 1024);
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let listed = batch["items"].as_array().unwrap();
    assert_eq!(listed.len(), 6);
    for (index, item) in listed.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(item["kind"], "refs");
    }
    assert_eq!(listed[0]["ok"], true);
    assert_eq!(listed[0]["data"], direct);
    let successes = batch["work"]["successful_items"].as_u64().unwrap() as usize;
    assert!((1..6).contains(&successes), "{batch}");
    assert_eq!(batch["work"]["refs_items_ok"], successes);
    let failed = batch["work"]["failed_items"].as_u64().unwrap() as usize;
    let skipped = batch["work"]["skipped_items"].as_u64().unwrap() as usize;
    assert!(failed >= 1, "{batch}");
    assert!(skipped >= 1, "{batch}");
    assert_eq!(successes + failed + skipped, 6);
    for item in &listed[successes..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(item["error"]["limit"]["kind"], "response_bytes");
        assert_eq!(item["error"]["limit"]["limit"], 2 * 1024 * 1024);
        assert!(item["error"]["limit"]["used"].as_u64().is_some());
    }
    assert!(batch["partial_reason"]
        .as_str()
        .unwrap()
        .contains("response_bytes"));
    assert_eq!(
        batch["work"]["file_bytes_read"],
        ((successes as u64) + failed as u64) * source.len() as u64
    );
}

#[tokio::test]
async fn context_refs_exact_path_limit_errors_are_item_local_and_legacy_stays_request_level() {
    let f = exact_fixture();
    let snap = f.snapshot.as_str();
    let snap_json = serde_json::to_string(snap).unwrap();
    let target = f.target;
    let (status, direct_valid) = get(
        &f.app,
        &exact_get_uri(snap, target, "src/a.c", None, Some(10), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_valid}");

    // Exact mode: every invalid non-absent limit shape is an item-local typed
    // bad_request; valid siblings before and after survive untouched.
    let raw_limits = [
        ("negative", "-1"),
        ("negative_large", "-9007199254740993"),
        ("u64_overflow", "18446744073709551616"),
        (
            "huge_finite",
            "999999999999999999999999999999999999999999999999999999999999999999",
        ),
        ("float", "1.5"),
        ("float_zero", "0.0"),
        ("string", "\"10\""),
        ("null", "null"),
        ("bool", "true"),
        ("array", "[]"),
        ("object", "{}"),
    ];
    for (label, raw_limit) in raw_limits {
        let raw_body = format!(
            r#"{{"snapshot_id":{snap_json},"items":[
                {{"kind":"refs","symbol_id":{target},"limit":10,"exact_path":"src/a.c"}},
                {{"kind":"refs","symbol_id":{target},"limit":{raw_limit},"exact_path":"src/a.c"}},
                {{"kind":"refs","symbol_id":{target},"limit":10,"exact_path":"src/a.c"}}
            ]}}"#
        );
        let (status, batch) = post_json_text(&f.app, raw_body).await;
        assert_eq!(status, StatusCode::OK, "{label}: {batch}");
        assert_eq!(batch["complete"], true, "{label}: {batch}");
        let items = batch["items"].as_array().unwrap();
        assert_eq!(items.len(), 3, "{label}: {batch}");
        assert_eq!(items[0]["ok"], true, "{label}: {}", items[0]);
        assert_eq!(items[0]["data"], direct_valid, "{label}: {}", items[0]);
        let err = &items[1];
        assert_eq!(err["index"], 1, "{label}: {err}");
        assert_eq!(err["kind"], "refs", "{label}: {err}");
        assert_eq!(err["ok"], false, "{label}: {err}");
        assert!(err.get("data").is_none(), "{label}: {err}");
        assert_eq!(err["error"]["code"], "bad_request", "{label}: {err}");
        assert_eq!(err["error"]["retryable"], false, "{label}: {err}");
        let message = err["error"]["error"].as_str().unwrap_or("");
        assert!(!message.is_empty(), "{label}: {err}");
        assert_eq!(items[2]["ok"], true, "{label}: {}", items[2]);
        assert_eq!(items[2]["data"], direct_valid, "{label}: {}", items[2]);
        assert_eq!(batch["work"]["successful_items"], 2, "{label}: {batch}");
        assert_eq!(batch["work"]["failed_items"], 1, "{label}: {batch}");
        assert_eq!(batch["work"]["skipped_items"], 0, "{label}: {batch}");
        assert_eq!(batch["work"]["refs_items_ok"], 2, "{label}: {batch}");
    }

    // Negative-range error remains a clear typed integer-range message and
    // zero/1001 keep matching the shared #143 validation message.
    let negative_body = format!(
        r#"{{"snapshot_id":{snap_json},"items":[
            {{"kind":"file","path":"src/a.c","start_line":0,"end_line":1}},
            {{"kind":"refs","symbol_id":{target},"limit":-1,"exact_path":"src/a.c"}},
            {{"kind":"file","path":"src/a.c","start_line":0,"end_line":1}}
        ]}}"#
    );
    let (status, negative) = post_json_text(&f.app, negative_body).await;
    assert_eq!(status, StatusCode::OK, "{negative}");
    assert_eq!(
        negative["items"][1]["error"]["error"],
        "limit -1 must be between 1 and 1000; values are not clamped for exact_path"
    );
    assert_eq!(negative["items"][0]["ok"], true);
    assert_eq!(negative["items"][2]["ok"], true);
    for raw_limit in ["0", "1001"] {
        let body = format!(
            r#"{{"snapshot_id":{snap_json},"items":[
                {{"kind":"file","path":"src/a.c","start_line":0,"end_line":1}},
                {{"kind":"refs","symbol_id":{target},"limit":{raw_limit},"exact_path":"src/a.c"}},
                {{"kind":"file","path":"src/a.c","start_line":0,"end_line":1}}
            ]}}"#
        );
        let (status, batch) = post_json_text(&f.app, body).await;
        assert_eq!(status, StatusCode::OK, "limit {raw_limit}: {batch}");
        let (direct_status, direct) = direct_exact_error(
            &f.app,
            &exact_get_uri(
                snap,
                target,
                "src/a.c",
                None,
                Some(raw_limit.parse().unwrap()),
                None,
            ),
        )
        .await;
        assert_eq!(direct_status, StatusCode::BAD_REQUEST);
        assert_eq!(batch["items"][1]["ok"], false);
        assert_eq!(
            batch["items"][1]["error"]["error"], direct["error"],
            "limit {raw_limit}: {batch}"
        );
        assert_eq!(batch["items"][0]["ok"], true);
        assert_eq!(batch["items"][2]["ok"], true);
    }

    // Legacy refs item without exact_path keeps the old request-level schema
    // rejection before any item is read (including negative and huge limits).
    for raw_limit in ["-1", "\"x\"", "18446744073709551616", "null"] {
        let raw_body = format!(
            r#"{{"snapshot_id":{snap_json},"items":[
                {{"kind":"file","path":"src/a.c","start_line":0,"end_line":1}},
                {{"kind":"refs","symbol_id":{target},"limit":{raw_limit}}},
                {{"kind":"file","path":"src/a.c","start_line":0,"end_line":1}}
            ]}}"#
        );
        // null is valid legacy Option<usize> (default limit) and therefore
        // stays item-local success; all other invalid values stay request-level.
        if raw_limit == "null" {
            let (status, batch) = post_json_text(&f.app, raw_body).await;
            assert_eq!(status, StatusCode::OK, "{batch}");
            assert_eq!(batch["items"][1]["ok"], true, "{batch}");
            assert!(batch["items"][1]["data"].get("exact_path").is_none());
            continue;
        }
        let (status, err) = post_json_text(&f.app, raw_body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "legacy {raw_limit}: {err}");
        assert_eq!(err["code"], "bad_request", "legacy {raw_limit}: {err}");
        assert!(err.get("items").is_none(), "legacy {raw_limit}: {err}");
    }
}
