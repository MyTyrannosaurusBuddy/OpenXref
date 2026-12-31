//! HTTP contract tests for `GET /api/v1/symbols/location` (#105).
//!
//! Thin read-only adapter over #104 `Searcher::symbol_location_by_id`:
//! strict two-parameter query validation, exact library parity for every
//! returned field, located/no-readable/unknown separation, typed pin errors,
//! separate hard-limit error, sanitized internal error mapping, HEAD 405 +
//! Allow: GET, capabilities and old-route regression.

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
    Searcher, SearcherPool, SymbolLocationQueryError, SymbolLocationResolution,
};
use xref_index::store::Store;

const CRLF_UTF8_CONTENT: &str =
    "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";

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

fn percent_encode_all(raw: &str) -> String {
    raw.bytes().map(|byte| format!("%{byte:02X}")).collect()
}

fn location_uri(snapshot: &str, symbol_id: i64) -> String {
    format!(
        "/api/v1/symbols/location?snapshot_id={}&symbol_id={symbol_id}",
        query_encode(snapshot)
    )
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

#[allow(clippy::too_many_arguments)]
fn add_symbol(
    store: &mut Store,
    scheme: &str,
    key: &str,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
) -> i64 {
    store
        .upsert_symbol(
            scheme, key, None, lang, name, kind, container, None, None, None, false, "l1",
        )
        .unwrap()
}

struct ControlledIds {
    decl: i64,
    crlf: i64,
    orphan: i64,
    empty: i64,
}

fn inject_symbols(index: &Path, generation: &str) -> ControlledIds {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    let file_id = |store: &Store, path: &str| -> i64 {
        store
            .conn()
            .query_row(
                "SELECT id FROM files WHERE path=?1",
                rusqlite::params![path],
                |row| row.get(0),
            )
            .unwrap()
    };
    let dual_a = file_id(&store, "src/dual_a.c");
    let dual_b = file_id(&store, "src/dual_b.c");
    let crlf = file_id(&store, "src/crlf_utf8.c");
    // Declaration-only identity: JSON role must remain declaration.
    let decl = add_symbol(
        &mut store,
        "l1",
        "ctrl_decl",
        "c",
        "ctrl_decl",
        "function",
        None,
    );
    store
        .insert_symbol_location(decl, dual_a, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();
    // CRLF + multi-byte byte-column positive case.
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u32;
    let crlf_id = add_symbol(
        &mut store,
        "l1",
        "ctrl_crlf",
        "c",
        "ctrl_crlf",
        "function",
        None,
    );
    store
        .insert_symbol_location(crlf_id, crlf, alpha, alpha + 3, 2, 10, 2, 13, "definition")
        .unwrap();
    // Explicit definition priority even when declaration id is lower (unsure
    // order avoided by using only declaration here and real api_fn elsewhere).
    let _ = dual_b;
    let orphan = store
        .upsert_external_symbol("scip", "ext_ctrl_orphan")
        .unwrap();
    let empty = add_symbol(
        &mut store,
        "l1",
        "ctrl_empty",
        "c",
        "ctrl_empty",
        "function",
        None,
    );
    ControlledIds {
        decl,
        crlf: crlf_id,
        orphan,
        empty,
    }
}

fn identity_json(identity: &xref_index::search::SymbolIdentity) -> Value {
    json!({
        "snapshot_id": &identity.snapshot_id,
        "symbol_id": identity.symbol_id,
        "name": &identity.name,
        "scheme": &identity.scheme,
        "kind": &identity.kind,
        "lang": &identity.lang,
        "container": &identity.container,
    })
}

fn expected_body(resolution: &SymbolLocationResolution) -> Value {
    match resolution {
        SymbolLocationResolution::Located {
            identity, location, ..
        } => {
            let mut body = identity_json(identity);
            let object = body.as_object_mut().unwrap();
            object.insert("status".to_string(), json!("located"));
            object.insert(
                "location".to_string(),
                json!({
                    "location_id": location.location_id,
                    "path": &location.path,
                    "role": &location.role,
                    "start_byte": location.start_byte,
                    "end_byte": location.end_byte,
                    "line": location.line,
                    "col": location.col,
                    "end_line": location.end_line,
                    "end_col": location.end_col,
                }),
            );
            body
        }
        SymbolLocationResolution::NoReadableLocation { identity, .. } => {
            let mut body = identity_json(identity);
            body.as_object_mut()
                .unwrap()
                .insert("status".to_string(), json!("no_readable_location"));
            body
        }
    }
}

fn assert_exact_response_contract(body: &Value, located: bool) {
    let mut expected: BTreeSet<&str> = [
        "snapshot_id",
        "symbol_id",
        "name",
        "scheme",
        "kind",
        "lang",
        "container",
        "status",
    ]
    .into_iter()
    .collect();
    if located {
        expected.insert("location");
        let location = body["location"]
            .as_object()
            .expect("located response has location object");
        assert_eq!(
            location.keys().cloned().collect::<BTreeSet<_>>(),
            [
                "location_id",
                "path",
                "role",
                "start_byte",
                "end_byte",
                "line",
                "col",
                "end_line",
                "end_col"
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
        );
    } else {
        assert!(body.get("location").is_none());
    }
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        expected
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
    );
    assert!(body.get("work").is_none());
    assert!(body.get("total").is_none());
    assert!(body.get("cursor").is_none());
    assert!(body.get("next_cursor").is_none());
    assert!(body.get("symbol").is_none());
}

async fn assert_http_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    snapshot: &str,
    symbol_id: i64,
) -> Value {
    let resolution = searcher
        .symbol_location_by_id(snapshot, symbol_id)
        .unwrap_or_else(|error| panic!("library oracle failed for {symbol_id}: {error}"));
    let located = matches!(resolution, SymbolLocationResolution::Located { .. });
    let expected = expected_body(&resolution);
    let (status, body) = get(app, &location_uri(snapshot, symbol_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, expected, "HTTP vs #104 library for {symbol_id}");
    assert_eq!(body["snapshot_id"], snapshot);
    assert_eq!(body["symbol_id"], symbol_id);
    assert_eq!(
        body["status"],
        if located {
            "located"
        } else {
            "no_readable_location"
        }
    );
    assert_exact_response_contract(&body, located);
    body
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
    assert!(error.get("status").is_none(), "{label}: {error}");
    assert!(error.get("location").is_none(), "{label}: {error}");
    assert!(error.get("work").is_none(), "{label}: {error}");
    error
}

fn db(path: &Path) -> Store {
    Store::open(path).unwrap()
}

fn symbol_ids_by_name(store: &Store, name: &str) -> Vec<i64> {
    let mut stmt = store
        .conn()
        .prepare("SELECT id FROM symbols WHERE name=?1 ORDER BY id")
        .unwrap();
    stmt.query_map(rusqlite::params![name], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

#[tokio::test]
async fn symbols_location_http_matches_library_oracle_and_strict_query_contract() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "src/dual_a.c",
        "int shared_name(void) { return 1; }\n",
    );
    write(
        root.path(),
        "src/dual_b.c",
        "int shared_name(void) { return 2; }\n",
    );
    write(root.path(), "include/api.h", "int api_fn(int x);\n");
    write(
        root.path(),
        "src/api_impl.c",
        "int api_fn(int x) { return x; }\n",
    );
    write(root.path(), "src/crlf_utf8.c", CRLF_UTF8_CONTENT);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();
    let generation_dirs_before: BTreeSet<String> = fs::read_dir(idx.path().join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let ctrl = inject_symbols(idx.path(), &snapshot);
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let store = db(&idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("index.sqlite"));

    // Same-name distinct identities: both exact ids resolve to their own path,
    // never merged or swapped by name.
    let shared_ids = symbol_ids_by_name(&store, "shared_name");
    assert_eq!(shared_ids.len(), 2);
    let mut shared_paths = Vec::new();
    for id in &shared_ids {
        let body = assert_http_matches_library(&app, &searcher, &snapshot, *id).await;
        assert_eq!(body["name"], "shared_name");
        assert_eq!(body["status"], "located");
        shared_paths.push(body["location"]["path"].as_str().unwrap().to_string());
    }
    shared_paths.sort();
    assert_eq!(shared_paths, vec!["src/dual_a.c", "src/dual_b.c"]);

    // Real C declaration/definition identities and controller declaration-only
    // role must preserve the raw stored role.
    for id in symbol_ids_by_name(&store, "api_fn") {
        let body = assert_http_matches_library(&app, &searcher, &snapshot, id).await;
        if body["location"]["path"] == "src/api_impl.c" {
            assert_eq!(body["location"]["role"], "definition");
        }
        if body["location"]["path"] == "include/api.h" {
            assert_eq!(body["location"]["role"], "declaration");
        }
    }
    let decl_body = assert_http_matches_library(&app, &searcher, &snapshot, ctrl.decl).await;
    assert_eq!(decl_body["location"]["role"], "declaration");

    // CRLF + multi-byte stored coordinates are returned verbatim in the
    // documented units: 0-based bytes, 1-based line/byte-column.
    let crlf_body = assert_http_matches_library(&app, &searcher, &snapshot, ctrl.crlf).await;
    assert_eq!(crlf_body["location"]["path"], "src/crlf_utf8.c");
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u64;
    assert_eq!(crlf_body["location"]["start_byte"], alpha);
    assert_eq!(crlf_body["location"]["end_byte"], alpha + 3);
    assert_eq!(crlf_body["location"]["line"], 2);
    assert_eq!(crlf_body["location"]["col"], 10);
    assert_eq!(crlf_body["location"]["end_line"], 2);
    assert_eq!(crlf_body["location"]["end_col"], 13);

    // Known identity without readable location: explicit 200 status, no
    // location field, identity preserved.
    for id in [ctrl.orphan, ctrl.empty] {
        let body = assert_http_matches_library(&app, &searcher, &snapshot, id).await;
        assert_eq!(body["status"], "no_readable_location");
        assert!(body.get("location").is_none());
    }
    let orphan_body = assert_http_matches_library(&app, &searcher, &snapshot, ctrl.orphan).await;
    assert_eq!(orphan_body["scheme"], "scip");
    assert_eq!(orphan_body["kind"], "external");
    assert_eq!(orphan_body["lang"], "");
    assert_eq!(orphan_body["container"], Value::Null);

    // Unknown symbol_id -> typed 404, distinct from no_readable_location.
    let unknown = assert_typed_error(
        &app,
        &location_uri(&snapshot, i64::MAX),
        StatusCode::NOT_FOUND,
        "not_found",
        "unknown id",
    )
    .await;
    assert!(unknown["error"]
        .as_str()
        .unwrap()
        .contains("does not exist"));

    // Pin checks: missing/empty snapshot 400; wrong pin 409 before symbol_id
    // parsing/rows, never falling back to the loaded snapshot.
    for uri in [
        format!("/api/v1/symbols/location?symbol_id={}", ctrl.crlf),
        format!(
            "/api/v1/symbols/location?snapshot_id=&symbol_id={}",
            ctrl.crlf
        ),
    ] {
        assert_typed_error(
            &app,
            &uri,
            StatusCode::BAD_REQUEST,
            "bad_request",
            "missing/empty snapshot",
        )
        .await;
    }
    for uri in [
        format!(
            "/api/v1/symbols/location?snapshot_id=not-loaded&symbol_id={}",
            ctrl.crlf
        ),
        format!(
            "/api/v1/symbols/location?snapshot_id=not-loaded&symbol_id={}",
            ctrl.decl
        ),
        "/api/v1/symbols/location?snapshot_id=not-loaded".to_string(),
        "/api/v1/symbols/location?snapshot_id=not-loaded&symbol_id=0".to_string(),
        "/api/v1/symbols/location?snapshot_id=not-loaded&symbol_id=bad".to_string(),
    ] {
        assert_typed_error(
            &app,
            &uri,
            StatusCode::CONFLICT,
            "snapshot_mismatch",
            "wrong pin",
        )
        .await;
    }

    // Missing / malformed / zero / signed / fractional / hex / whitespace /
    // overflow symbol_id are typed 400 and never clamped.
    for uri in [
        format!("/api/v1/symbols/location?snapshot_id={snapshot}"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id="),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=0"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=-1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=+1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=%2B1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1.0"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=0x10"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1e2"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=%201"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1%20"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=%00"),
        format!(
            "/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=999999999999999999999999999999"
        ),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1%ZZ"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=%FF"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=%E4%B8"),
    ] {
        assert_typed_error(
            &app,
            &uri,
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid symbol_id",
        )
        .await;
    }

    // Strict two-key whitelist and once-only key/value decoding.
    for uri in [
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&limit=1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&prefix=x"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&role=definition"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&origin=l1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&path=a.c"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&cursor=x"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&work=1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&%6Cimit=1"),
        "/api/v1/symbols/location?symbol_id=%FF".to_string(),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&%FF=1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=1&%ZZ=1"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id=%31&symbol_id=2"),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&%73ymbol_id=1&symbol_id=2"),
        format!(
            "/api/v1/symbols/location?snapshot_id={snapshot}&%73napshot_id={snapshot}&symbol_id=1"
        ),
        format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol%5Fid=1&symbol_id=2"),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false, "{uri}: {error}");
        assert!(error.get("status").is_none(), "{uri}: {error}");
        assert!(error.get("location").is_none(), "{uri}: {error}");
        let message = error["error"].as_str().unwrap_or("");
        assert!(
            message.contains("percent-encoding")
                || message.contains("not accepted")
                || message.contains("duplicate"),
            "unexpected strict query error for {uri}: {error}"
        );
    }

    // Encoded known key and symbol_id decode exactly once; value remains a
    // decimal integer after decoding.
    let encoded_uri = format!(
        "/api/v1/symbols/location?%73napshot_id={}&%73ymbol_id={}",
        percent_encode_all(&snapshot),
        percent_encode_all(&ctrl.crlf.to_string())
    );
    let (status, encoded_body) = get(&app, &encoded_uri).await;
    assert_eq!(status, StatusCode::OK, "{encoded_body}");
    assert_eq!(encoded_body, crlf_body);

    // HEAD is explicitly 405 + Allow: GET, empty body, zero locating work;
    // GET afterwards is unchanged.
    for uri in [
        location_uri(&snapshot, ctrl.crlf),
        "/api/v1/symbols/location?snapshot_id=x&symbol_id=%ZZ".to_string(),
    ] {
        let (status, headers, body) = request(&app, Method::HEAD, &uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
        assert!(body.is_empty(), "{uri}");
    }
    let after_head = assert_http_matches_library(&app, &searcher, &snapshot, ctrl.crlf).await;
    assert_eq!(after_head, crlf_body);

    // Old routes remain unchanged and #103 candidate IDs can be passed
    // straight into this location endpoint with exact library parity.
    let (status, old_symbols) = get(
        &app,
        &format!("/api/v1/symbols?name=shared_name&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_symbols}");
    assert!(old_symbols["symbols"].as_array().unwrap().len() >= 2);
    let (status, candidates) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=shared"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{candidates}");
    let candidate_entries = candidates["entries"].as_array().unwrap();
    assert_eq!(candidate_entries.len(), 2);
    for entry in candidate_entries {
        let id = entry["symbol_id"].as_i64().unwrap();
        let body = assert_http_matches_library(&app, &searcher, &snapshot, id).await;
        assert_eq!(body["status"], "located");
        assert_eq!(body["name"], "shared_name");
    }
    let sample_id = symbol_ids_by_name(&store, "api_fn")[0];
    let (status, old_refs) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={sample_id}&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_refs}");
    assert!(old_refs.get("references").is_some());
    let (status, old_relationships) = get(
        &app,
        &format!(
            "/api/v1/relationships?snapshot_id={snapshot}&symbol_id={sample_id}&direction=outgoing"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_relationships}");
    assert!(old_relationships.get("edges").is_some());

    // Capabilities advertise the endpoint and feature; old fields remain.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/location"));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_search"], true);
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_max"], 100);

    // No request changed CURRENT or created/switched generations.
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    let generation_dirs_after: BTreeSet<String> = fs::read_dir(idx.path().join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(generation_dirs_after, generation_dirs_before);
}

#[tokio::test]
async fn symbols_location_hard_limit_is_distinct_error_not_no_readable_location() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "seed.c",
        "int seed_symbol(void) { return 0; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db_path = idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("index.sqlite");
    let symbol_id = {
        let mut store = Store::open_rw(&db_path).unwrap();
        let file_id: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='seed.c'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let symbol_id = add_symbol(
            &mut store,
            "l1",
            "too_many_locations",
            "c",
            "too_many_locations",
            "function",
            None,
        );
        let conn = store.conn();
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut stmt = conn
                .prepare(
                    "INSERT INTO symbol_locations
                     (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                     VALUES(?1,?2,0,3,1,1,1,4,'declaration','l1')",
                )
                .unwrap();
            for _ in 0..=xref_index::search::MAX_SYMBOL_LOCATION_ROWS {
                stmt.execute(rusqlite::params![symbol_id, file_id]).unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
        symbol_id
    };
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    assert!(matches!(
        searcher.symbol_location_by_id(&snapshot, symbol_id),
        Err(SymbolLocationQueryError::LocationLimitExceeded { .. })
    ));
    let (status, error) = get(&app, &location_uri(&snapshot, symbol_id)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    assert_eq!(error["code"], "symbol_location_limit_exceeded");
    assert_eq!(error["retryable"], false);
    assert!(error.get("status").is_none(), "{error}");
    assert!(error.get("location").is_none(), "{error}");
    assert!(error.get("work").is_none(), "{error}");
    assert!(error.get("snapshot_id").is_none(), "{error}");
    let message = error["error"].as_str().unwrap();
    assert!(!message.contains("4096"), "{error}");
    assert!(!message.contains("seed.c"), "{error}");
    assert!(!message.contains("SELECT"), "{error}");
}
