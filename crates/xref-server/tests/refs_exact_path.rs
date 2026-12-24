//! HTTP protocol tests for opt-in exact_path refs filtering (#143).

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

async fn get_raw(
    app: &axum::Router,
    method: &str,
    uri: &str,
) -> (StatusCode, Vec<u8>, Option<String>, Option<String>) {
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
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let allow = res
        .headers()
        .get(axum::http::header::ALLOW)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes, content_type, allow)
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, bytes, content_type, _) = get_raw(app, "GET", uri).await;
    assert!(
        content_type
            .as_deref()
            .unwrap_or("")
            .starts_with("application/json"),
        "{uri}: missing JSON content type {content_type:?}"
    );
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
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
    // APFS/HFS+ may normalize NFC/NFD on disk; use the actual indexed paths
    // for fixture rows and keep both alias forms as negative controls.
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
    // Explicit origin coverage: A sees L1 fallback on B-covered file; A hides
    // L1 on A-covered file; default hides both.
    let fallback = file_id(&store, "src/fallback.c");
    store.set_coverage(fallback, "ctx-b", "covered").unwrap();
    add_file_occ(&mut store, fallback, 2, 3, "l1", target);
    let covered = file_id(&store, "src/covered_hidden.c");
    store.set_coverage(covered, "ctx-a", "covered").unwrap();
    add_file_occ(&mut store, covered, 2, 3, "l1", target);
    // Another symbol on a shared path proves symbol isolation.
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

fn exact_uri(
    snapshot: &str,
    symbol_id: i64,
    path: &str,
    origin: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> String {
    let mut uri = format!(
        "/api/v1/refs?snapshot_id={snapshot}&symbol_id={symbol_id}&limit={limit}&exact_path={}",
        query_encode(path)
    );
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    uri
}

#[tokio::test]
async fn exact_path_http_matches_unfiltered_filtered_oracle_all_origins_literal_paths_and_pages() {
    let f = exact_fixture();
    let mut paths: Vec<&str> = vec![
        "src/a.c",
        "src/a.c.bak",
        "src/中文 空格+100%.c",
        "dir1/same.c",
        "dir2/same.c",
        "src/Case.c",
        "src/case.c",
        "src/liter%ZZ.c",
        "src/fallback.c",
        "src/covered_hidden.c",
        "src/Covered.XML",
        "src/Covered.xml",
        "src/does-not-exist.c",
        "src/a",
    ];
    paths.extend(f.cafe_paths.iter().map(String::as_str));
    paths.extend(f.cafe_aliases.iter().map(String::as_str));
    let origins: [Option<&str>; 6] = [
        None,
        Some("ctx-a"),
        Some("ctx-b"),
        Some("l1"),
        Some("unknown-ctx"),
        Some(""),
    ];
    for origin in origins {
        let mut old_uri = format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1000",
            f.snapshot, f.target
        );
        if let Some(origin) = origin {
            old_uri.push_str(&format!("&origin={}", query_encode(origin)));
        }
        let (status, old) = get(&f.app, &old_uri).await;
        assert_eq!(status, StatusCode::OK, "{old_uri}: {old}");
        let old_refs = old["references"].as_array().unwrap();
        for &path in &paths {
            let expected: Vec<Value> = old_refs
                .iter()
                .filter(|row| row["path"] == path)
                .cloned()
                .collect();
            for page_size in [1usize, 2, 5] {
                let mut cursor: Option<String> = None;
                let mut got: Vec<Value> = Vec::new();
                let mut pages = 0usize;
                loop {
                    pages += 1;
                    assert!(pages < 50, "pagination must terminate");
                    let uri = exact_uri(
                        &f.snapshot,
                        f.target,
                        path,
                        origin,
                        page_size,
                        cursor.as_deref(),
                    );
                    let (status, page) = get(&f.app, &uri).await;
                    assert_eq!(status, StatusCode::OK, "{uri}: {page}");
                    assert_eq!(page["snapshot_id"], f.snapshot);
                    assert_eq!(page["requested_symbol_id"], f.target);
                    assert_eq!(page["exact_path"], path);
                    assert_eq!(
                        page["origin"],
                        origin.map(Value::from).unwrap_or(Value::Null)
                    );
                    assert_eq!(page["limit"], page_size);
                    let rows = page["references"].as_array().unwrap();
                    assert!(rows.len() <= page_size);
                    assert!(page.get("next_offset").is_none());
                    assert!(page["work"]["sqlite_vm_steps"].is_u64());
                    if rows.is_empty() {
                        assert_eq!(page["terminal"], true, "{page}");
                        assert_eq!(page["complete"], true, "{page}");
                        assert!(page["next_cursor"].is_null(), "{page}");
                    }
                    got.extend(rows.iter().cloned());
                    if page["terminal"] == true {
                        assert!(page["next_cursor"].is_null(), "{page}");
                        assert_eq!(page["complete"], true, "{page}");
                        break;
                    }
                    assert_eq!(page["complete"], false, "{page}");
                    cursor = Some(
                        page["next_cursor"]
                            .as_str()
                            .unwrap_or_else(|| panic!("missing next_cursor: {page}"))
                            .to_string(),
                    );
                }
                assert_eq!(
                    serde_json::to_string(&got).unwrap(),
                    serde_json::to_string(&expected).unwrap(),
                    "origin={origin:?} path={path:?} page_size={page_size}: exact HTTP rows must match old unfiltered filtered rows"
                );
            }
        }
    }

    // Empty hit is complete and terminal, with zero accessed rows.
    let uri = exact_uri(
        &f.snapshot,
        f.target,
        "src/does-not-exist.c",
        None,
        10,
        None,
    );
    let (status, no_hit) = get(&f.app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{no_hit}");
    assert_eq!(no_hit["references"], json!([]));
    assert_eq!(no_hit["terminal"], true);
    assert_eq!(no_hit["complete"], true);
    assert_eq!(no_hit["evidence_budget_reached"], false);
    assert_eq!(no_hit["evidence_complete"], true);
    assert!(no_hit["next_cursor"].is_null());
    assert_eq!(no_hit["response_bytes"], 0);
    assert_eq!(no_hit["work"]["posting_rows"], 0);
    assert_eq!(no_hit["work"]["ref_rows"], 0);
    assert_eq!(no_hit["work"]["target_rows"], 0);
    assert_eq!(no_hit["work"]["evidence_rows"], 0);

    // Prefix is not a directory match; NFC and NFD stay distinct; case stays literal.
    let mut literal_cases: Vec<(&str, usize)> = vec![
        ("src/a", 0),
        ("src/Covered.XML", 1),
        ("src/Covered.xml", 0),
        ("src/Case.c", 1),
        ("src/case.c", 0),
    ];
    literal_cases.extend(f.cafe_paths.iter().map(|p| (p.as_str(), 1)));
    literal_cases.extend(f.cafe_aliases.iter().map(|p| (p.as_str(), 0)));
    for (path, expect_len) in literal_cases {
        let (status, page) = get(
            &f.app,
            &exact_uri(&f.snapshot, f.target, path, None, 10, None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        assert_eq!(
            page["references"].as_array().unwrap().len(),
            expect_len,
            "{path}: {page}"
        );
    }

    // Capabilities publish the opt-in exact-path feature.
    let (status, caps) = get(&f.app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert_eq!(caps["features"]["refs_exact_path"], true);
    assert_eq!(caps["refs_exact_path"]["enabled"], true);
    assert_eq!(caps["refs_exact_path"]["cursor_version"], 2);
    assert_eq!(caps["refs_exact_path"]["offset_supported"], false);
}

#[tokio::test]
async fn exact_path_query_validation_cursor_isolation_older_cursor_and_head() {
    let f = exact_fixture();
    let path = "src/a.c";

    // Missing snapshot_id is rejected in exact mode (legacy still allows omission).
    let (status, err) = get(
        &f.app,
        &format!(
            "/api/v1/refs?symbol_id={}&limit=10&exact_path={}",
            f.target,
            query_encode(path)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "bad_request");

    // Wrong pin is typed 409 conflict, never CURRENT fallback.
    let (status, err) = get(
        &f.app,
        &exact_uri("wrong-pin", f.target, path, None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");

    // Exact pin comparison is literal: surrounding whitespace must not be
    // trimmed into a valid pin; empty/whitespace-only pins stay typed 400.
    for padded in [
        format!(" {}", f.snapshot),
        format!("{} ", f.snapshot),
        format!("\t{}\n", f.snapshot),
    ] {
        let uri = format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=10&exact_path={}",
            query_encode(&padded),
            f.target,
            query_encode(path)
        );
        let (status, err) = get(&f.app, &uri).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}: {err}");
        assert_eq!(err["code"], "snapshot_mismatch", "{uri}: {err}");
    }
    for blank in ["", " ", "   \t\n"] {
        let uri = format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=10&exact_path={}",
            query_encode(blank),
            f.target,
            query_encode(path)
        );
        let (status, err) = get(&f.app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {err}");
        assert_eq!(err["code"], "bad_request", "{uri}: {err}");
    }

    // Unknown symbol is explicit 404.
    let (status, err) = get(
        &f.app,
        &exact_uri(&f.snapshot, 999_999, path, None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    assert_eq!(err["code"], "not_found");

    // Strict exact-mode query validation.
    for uri in [
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=0&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1001&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=abc&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&offset=1&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=&extra=1",
            f.snapshot, f.target
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path),
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1&limit=2&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&unknown=1&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode("/abs/path.c")
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode("../escape.c")
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode("a/../b.c")
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode("a//b.c")
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode("a\\b.c")
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode("a:b.c")
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src%2Fa.c%00",
            f.snapshot, f.target
        ),
        // malformed percent / invalid UTF-8 / double-encoded malformed escape
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src/a.c%ZZ",
            f.snapshot, f.target
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src/a.c%FF",
            f.snapshot, f.target
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src/a.c%2",
            f.snapshot, f.target
        ),
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src%2Fa.c&cursor=bad",
            f.snapshot, f.target
        ),
    ] {
        let (status, v) = get(&f.app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {v}");
        assert_eq!(v["code"], "bad_request", "{uri}: {v}");
    }

    // Legacy unfiltered protocol remains permissive for unknown params and
    // preserves its exact cursor (v1) decoding.
    let (status, old) = get(
        &f.app,
        &format!("/api/v1/refs?symbol_id={}&limit=1&future=1", f.target),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old}");
    let legacy_cursor = old["next_cursor"].as_str().unwrap().to_string();
    let (status, old2) = get(
        &f.app,
        &format!(
            "/api/v1/refs?symbol_id={}&limit=1&cursor={}",
            f.target,
            query_encode(&legacy_cursor)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old2}");
    let payload = legacy_cursor
        .strip_prefix("refs1:")
        .and_then(|hex| hex.decode_owned())
        .expect("legacy cursor hex");
    let payload: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(payload["v"], 1);
    assert!(payload.get("exact_path").is_none());

    // Legacy cursor is rejected in exact mode even when it points at the exact path.
    let (status, err) = get(
        &f.app,
        &exact_uri(&f.snapshot, f.target, path, None, 1, Some(&legacy_cursor)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("not an exact_path cursor"));

    // Exact cursor is v2 + exact_path and is rejected by both unfiltered mode
    // and any different exact-path condition.
    let (status, exact_first) = get(
        &f.app,
        &exact_uri(&f.snapshot, f.target, path, None, 1, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exact_first}");
    assert_eq!(exact_first["terminal"], false);
    let exact_cursor = exact_first["next_cursor"].as_str().unwrap().to_string();
    let exact_payload = exact_cursor
        .strip_prefix("refs1:")
        .and_then(|hex| hex.decode_owned())
        .expect("exact cursor hex");
    let exact_payload: Value = serde_json::from_slice(&exact_payload).unwrap();
    assert_eq!(exact_payload["v"], 2);
    assert_eq!(exact_payload["exact_path"], path);
    assert_eq!(exact_payload["path"], path);

    let (status, err) = get(
        &f.app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1&cursor={}",
            f.snapshot,
            f.target,
            query_encode(&exact_cursor)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(err["error"].as_str().unwrap().contains("exact_path cursor"));

    let (status, err) = get(
        &f.app,
        &exact_uri(
            &f.snapshot,
            f.target,
            "src/a.c.bak",
            None,
            1,
            Some(&exact_cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert!(err["error"].as_str().unwrap().contains("exact_path"));

    let (status, err) = get(
        &f.app,
        &exact_uri(
            &f.snapshot,
            f.target,
            path,
            Some("ctx-a"),
            1,
            Some(&exact_cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    let (status, err) = get(
        &f.app,
        &exact_uri(&f.snapshot, f.other, path, None, 1, Some(&exact_cursor)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // Cross-snapshot exact cursor is typed 409 snapshot conflict.
    let f2 = exact_fixture();
    assert_ne!(f.snapshot, f2.snapshot);
    let (status, err) = get(
        &f2.app,
        &exact_uri(&f2.snapshot, f2.target, path, None, 1, Some(&exact_cursor)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");

    // Literal plus/space/percent/CJK path single decode: %2B -> +, + -> space,
    // %25 -> %, malformed %ZZ requires encoding to match the literal file.
    for (path, expect) in [("src/中文 空格+100%.c", 1), ("src/liter%ZZ.c", 1)] {
        let (status, page) = get(
            &f.app,
            &exact_uri(&f.snapshot, f.target, path, None, 10, None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        assert_eq!(page["references"].as_array().unwrap().len(), expect);
    }
    let (status, page) = get(
        &f.app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B100%25.c",
            f.snapshot, f.target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["exact_path"], "src/中文 空格+100%.c");
    assert_eq!(page["references"].as_array().unwrap().len(), 1);
    // Double-encoded '%25' decodes once to '%' and must not match another file.
    let (status, page) = get(
        &f.app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=src%2Fliter%2525ZZ.c",
            f.snapshot, f.target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["references"], json!([]));
    assert_eq!(page["terminal"], true);

    // HEAD is explicitly 405 + Allow: GET with no JSON body and no query work,
    // including for otherwise invalid/valid exact/legacy query shapes.
    for uri in [
        format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
            f.snapshot,
            f.target,
            query_encode(path)
        ),
        format!("/api/v1/refs?symbol_id={}&limit=1", f.target),
        "/api/v1/refs?symbol_id=abc&exact_path=../bad".to_string(),
    ] {
        let (status, bytes, content_type, allow) = get_raw(&f.app, "HEAD", &uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        assert_eq!(allow.as_deref(), Some("GET"), "{uri}");
        assert!(bytes.is_empty(), "{uri}: HEAD must have empty body");
        assert_eq!(content_type, None, "{uri}");
    }
    // GET remains usable after HEAD.
    let (status, _) = get(
        &f.app,
        &exact_uri(&f.snapshot, f.target, path, None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

trait HexExt {
    fn decode_owned(self) -> Option<Vec<u8>>;
}
impl HexExt for &str {
    fn decode_owned(self) -> Option<Vec<u8>> {
        fn nibble(b: u8) -> Option<u8> {
            match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            }
        }
        if !self.len().is_multiple_of(2) {
            return None;
        }
        let bytes = self.as_bytes();
        let mut out = Vec::with_capacity(bytes.len() / 2);
        for i in (0..bytes.len()).step_by(2) {
            out.push((nibble(bytes[i])? << 4) | nibble(bytes[i + 1])?);
        }
        Some(out)
    }
}

#[tokio::test]
async fn exact_path_legacy_missing_postings_typed_unavailable_and_old_mode_preserved() {
    // Missing explicit-origin postings: exact origin fails closed with typed
    // rebuild guidance; default exact and legacy unfiltered queries keep working.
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
    let (status, err) = get(
        &app,
        &exact_uri(&f.snapshot, f.target, "src/a.c", Some("ctx-a"), 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "refs_exact_path_unavailable");
    let message = err["error"].as_str().unwrap();
    assert!(message.contains("ref_origin_occurrence_keys"), "{message}");
    assert!(message.contains("rebuild"), "{message}");
    assert!(message.contains("new output directory"), "{message}");
    // No implicit rebuild/write occurred.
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
    // Default exact path still works.
    let (status, ok) = get(
        &app,
        &exact_uri(&f.snapshot, f.target, "src/a.c", None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    assert_eq!(ok["references"].as_array().unwrap().len(), 3);
    // Legacy unfiltered origin query still uses its original bounded fallback.
    let (status, old) = get(
        &app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&origin=ctx-a&limit=10",
            f.snapshot, f.target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old}");
    assert!(!old["references"].as_array().unwrap().is_empty());
    assert!(old["references"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["path"] == "src/a.c"));

    // Missing default postings: exact default fails closed; legacy unfiltered
    // still works (fallback scan), and no write/rebuild occurs.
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
    let (status, err) = get(
        &app,
        &exact_uri(&f2.snapshot, f2.target, "src/a.c", None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "refs_exact_path_unavailable");
    let message = err["error"].as_str().unwrap();
    assert!(message.contains("ref_occurrence_keys"), "{message}");
    assert!(message.contains("rebuild"), "{message}");
    let (status, old) = get(
        &app,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=10",
            f2.snapshot, f2.target
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old}");
    assert!(!old["references"].as_array().unwrap().is_empty());
    assert!(old["references"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["path"] == "src/a.c"));
    // HEAD remains 405 without touching unavailable postings.
    let (status, bytes, _, allow) = get_raw(
        &app,
        "HEAD",
        &exact_uri(&f2.snapshot, f2.target, "src/a.c", None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn exact_path_http_terminal_vs_evidence_partial_distinction() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "src/partial.c", CONTENT);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let symbol = {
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
    let (status, page) = get(
        &app,
        &exact_uri(&snapshot, symbol, "src/partial.c", None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["references"].as_array().unwrap().len(), 1);
    assert_eq!(page["terminal"], true, "{page}");
    assert_eq!(page["complete"], true, "{page}");
    assert!(page["next_cursor"].is_null(), "{page}");
    assert_eq!(page["evidence_budget_reached"], true, "{page}");
    assert_eq!(page["evidence_complete"], false, "{page}");
    assert_eq!(page["references"][0]["evidence_partial"], true, "{page}");
    assert_eq!(page["references"][0]["primary_is_final"], false, "{page}");
    assert!(page["references"][0]["evidence"].as_array().unwrap().len() >= 512);
}

#[tokio::test]
async fn exact_path_page_budget_defers_complete_rows_and_keeps_evidence_complete() {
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

    let (status, first) = get(
        &app,
        &exact_uri(&snapshot, symbol, "src/page.c", None, 10, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first_rows = first["references"].as_array().unwrap();
    assert_eq!(first_rows.len(), 8, "{first}");
    assert_eq!(first["terminal"], false, "{first}");
    assert_eq!(first["complete"], false, "{first}");
    assert_eq!(first["evidence_budget_reached"], true, "{first}");
    assert_eq!(
        first["partial_reason"], "request evidence budget reached",
        "{first}"
    );
    // Page budget only defers later complete occurrences; every row actually
    // returned on this page has complete evidence and reports that separately.
    assert_eq!(first["evidence_complete"], true, "{first}");
    assert!(first_rows
        .iter()
        .all(|row| row["evidence_partial"] == false
            && row["evidence"].as_array().unwrap().len() == 512));
    let cursor = first["next_cursor"].as_str().unwrap().to_string();

    let (status, second) = get(
        &app,
        &exact_uri(&snapshot, symbol, "src/page.c", None, 10, Some(&cursor)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second_rows = second["references"].as_array().unwrap();
    assert_eq!(second_rows.len(), 2, "{second}");
    assert_eq!(second["terminal"], true, "{second}");
    assert_eq!(second["complete"], true, "{second}");
    assert!(second["next_cursor"].is_null(), "{second}");
    assert_eq!(second["evidence_budget_reached"], false, "{second}");
    assert_eq!(second["evidence_complete"], true, "{second}");
    assert!(second["partial_reason"].is_null(), "{second}");

    let mut coords: Vec<(u64, u64)> = Vec::new();
    for row in first_rows.iter().chain(second_rows.iter()) {
        let coord = (
            row["start_byte"].as_u64().unwrap(),
            row["end_byte"].as_u64().unwrap(),
        );
        assert!(!coords.contains(&coord), "duplicate coordinate {coord:?}");
        coords.push(coord);
    }
    coords.sort_unstable();
    let expected: Vec<(u64, u64)> = (0..10).map(|x| (x * 10, x * 10 + 1)).collect();
    assert_eq!(
        coords, expected,
        "continuation must not lose or repeat rows"
    );
}

fn scale_fixture(non_target: usize) -> (tempfile::TempDir, tempfile::TempDir, String, i64) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content: String = (0..500)
        .map(|_| "0123456789abcdefghijklmnopqrstuvwxyz0123456789\n")
        .collect();
    write(root.path(), "zzz/target.c", &content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let db = index_db_path(idx.path());
    let mut store = Store::open_rw(&db).unwrap();
    let fid: i64 = store
        .conn()
        .query_row("SELECT id FROM files WHERE path='zzz/target.c'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let symbol = store
        .upsert_symbol(
            "l1",
            "exact::scale",
            None,
            "c",
            "scale_target",
            "function",
            None,
            None,
            None,
            None,
            false,
            "l1",
        )
        .unwrap();
    store.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
    store
        .conn()
        .execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<9999)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*2, x*2+1, 1, x*2+1, 1, x*2+2,
                    'scale_target', 'function', 'resolved', 'l1' FROM n",
            rusqlite::params![fid],
        )
        .unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT id, ?1, 0, 'l1', 'heuristic' FROM refs WHERE file_id=?2 AND name='scale_target'",
            rusqlite::params![symbol, fid],
        )
        .unwrap();
    if non_target > 0 {
        let pack: String = store
            .conn()
            .query_row(
                "SELECT content_pack FROM files WHERE id=?1",
                rusqlite::params![fid],
                |r| r.get(0),
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<?1)
                 INSERT INTO files(id,doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,
                                   content_pack,content_offset,content_length,indexed_at)
                 SELECT 1000+x, 1000+x, 'aaa/non_target_'||printf('%06d',x)||'.c',
                        'aaa/non_target_'||printf('%06d',x)||'.c', NULL, 'c', 1, 1, 'h', 1,
                        ?2, 0, 1, 1 FROM n",
                rusqlite::params![non_target as i64, pack],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<?1)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT 1000+x, 2, 3, 1, 3, 1, 4,
                        'scale_target', 'function', 'resolved', 'l1' FROM n",
                rusqlite::params![non_target as i64],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, ?1, 0, 'l1', 'heuristic'
                 FROM refs r JOIN files f ON f.id=r.file_id
                 WHERE f.path LIKE 'aaa/non_target_%'",
                rusqlite::params![symbol],
            )
            .unwrap();
    }
    store.conn().execute_batch("COMMIT").unwrap();
    store.rebuild_ref_occurrence_keys().unwrap();
    drop(store);
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    (root, idx, snapshot, symbol)
}

fn encode_exact_cursor(
    snapshot: &str,
    symbol_id: i64,
    origin: Option<&str>,
    exact_path: &str,
    start_byte: u32,
    end_byte: u32,
) -> String {
    let payload = json!({
        "v": 2,
        "snapshot_id": snapshot,
        "symbol_id": symbol_id,
        "origin": origin,
        "path": exact_path,
        "start_byte": start_byte,
        "end_byte": end_byte,
        "exact_path": exact_path,
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("refs1:{hex}")
}

async fn measure_http_scale(non_target: usize) -> serde_json::Value {
    let (root, idx, snapshot, symbol) = scale_fixture(non_target);
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, first) = get(
        &app,
        &exact_uri(&snapshot, symbol, "zzz/target.c", None, 20, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["references"].as_array().unwrap().len(), 20);
    assert_eq!(first["references"][0]["start_byte"], 0);
    let deep_cursor = encode_exact_cursor(&snapshot, symbol, None, "zzz/target.c", 18_000, 18_001);
    let (status, deep) = get(
        &app,
        &exact_uri(
            &snapshot,
            symbol,
            "zzz/target.c",
            None,
            20,
            Some(&deep_cursor),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deep}");
    assert_eq!(deep["references"][0]["start_byte"], 18_002);
    assert_eq!(deep["references"][19]["start_byte"], 18_040);
    let (status, missing) = get(
        &app,
        &exact_uri(&snapshot, symbol, "zzz/missing.c", None, 20, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{missing}");
    assert_eq!(missing["references"], json!([]));
    assert_eq!(missing["terminal"], true);
    assert_eq!(missing["complete"], true);
    assert_eq!(missing["work"]["posting_rows"], 0);
    assert_eq!(missing["work"]["ref_rows"], 0);
    assert_eq!(missing["work"]["target_rows"], 0);
    assert_eq!(missing["work"]["evidence_rows"], 0);
    let (status, origin_first) = get(
        &app,
        &exact_uri(&snapshot, symbol, "zzz/target.c", Some("l1"), 20, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{origin_first}");
    assert_eq!(origin_first["references"].as_array().unwrap().len(), 20);

    // Direct library oracle for the same page (same work counters).
    let searcher = xref_index::search::Searcher::open(root.path(), idx.path()).unwrap();
    let lib_first = searcher
        .store()
        .refs_for_symbol_page_with_exact_path(&snapshot, symbol, 20, 0, None, "zzz/target.c")
        .unwrap();
    assert_eq!(
        first["work"]["posting_rows"],
        lib_first.posting_rows_fetched as u64
    );
    assert_eq!(first["work"]["ref_rows"], lib_first.ref_rows_scanned as u64);
    assert_eq!(
        first["work"]["target_rows"],
        lib_first.target_rows_scanned as u64
    );
    assert_eq!(
        first["work"]["evidence_rows"],
        lib_first.evidence_tuples_scanned as u64
    );
    assert_eq!(
        first["work"]["sqlite_vm_steps"],
        lib_first.sqlite_vm_steps as u64
    );
    // HTTP did not introduce an extra unfiltered scan: exact work is page-sized.
    assert_eq!(first["work"]["posting_rows"], 21);
    assert_eq!(deep["work"]["posting_rows"], 21);
    assert!(deep["work"]["sqlite_vm_steps"].as_u64().unwrap() > 0);
    json!({
        "first": first["work"].clone(),
        "deep": deep["work"].clone(),
        "missing": missing["work"].clone(),
        "origin_first": origin_first["work"].clone(),
    })
}

#[tokio::test]
async fn exact_path_http_scale_10k_to_100k_non_target_refs_stays_flat_with_path_pk() {
    let small = measure_http_scale(10_000).await;
    let large = measure_http_scale(100_000).await;
    eprintln!("[refs-exact-http-scale] 10k={small} 100k={large}");
    for label in ["first", "deep", "missing", "origin_first"] {
        let small_work = &small[label];
        let large_work = &large[label];
        for field in ["posting_rows", "ref_rows", "target_rows", "evidence_rows"] {
            assert_eq!(
                large_work[field], small_work[field],
                "{label}.{field}: HTTP accessed rows must not grow with non-target refs"
            );
        }
        let small_steps = small_work["sqlite_vm_steps"].as_u64().unwrap();
        let large_steps = large_work["sqlite_vm_steps"].as_u64().unwrap();
        assert!(
            large_steps <= small_steps + 300 && large_steps < 5_000,
            "{label}: HTTP SQLite VM steps must stay bounded: {small_steps} -> {large_steps}"
        );
    }
    assert_eq!(large["missing"]["posting_rows"], 0);
}
