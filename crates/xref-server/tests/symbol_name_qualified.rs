//! HTTP contract tests for `GET /api/v1/symbols/name-qualified` (#119).
//!
//! Thin explicit-opt-in adapter over the accepted #118
//! `Searcher::symbol_name_qualified_top_k` library query. Covers exact
//! library oracle parity (identity/order/outcome/work), all four outcomes
//! including explicit `budget_exhausted` and `missing_qualification_metadata`
//! (never flattened to zero-results/complete), literal Unicode/URL encoding,
//! K+1 boundaries, strict query validation, typed 400/409 errors, default
//! disabled typed unavailable, explicit HEAD 405 + Allow: GET, capabilities and
//! regression of the old routes.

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
    Searcher, SearcherPool, SymbolQualifiedEntry, SymbolQualifiedOutcome, SymbolQualifiedTopKPage,
    DEFAULT_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_BYTES, MAX_SYMBOL_QUALIFIED_LIMIT,
    MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
};
use xref_index::store::Store;

const ENDPOINT: &str = "/api/v1/symbols/name-qualified";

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

fn qualified_uri(
    snapshot: Option<&str>,
    container: Option<&str>,
    name: Option<&str>,
    limit: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(snapshot) = snapshot {
        parts.push(format!("snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(container) = container {
        parts.push(format!("container={}", query_encode(container)));
    }
    if let Some(name) = name {
        parts.push(format!("name={}", query_encode(name)));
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

fn inject_qualified_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    for index in 0..3 {
        add_symbol(
            &mut store,
            "l1",
            &format!("http_q_outer_dup_{index:02}"),
            "python",
            "dup",
            "method",
            Some("Outer"),
        );
    }
    for index in 0..2 {
        add_symbol(
            &mut store,
            "scip",
            &format!("http_q_other_dup_{index:02}"),
            "python",
            "dup",
            "method",
            Some("Other"),
        );
    }
    add_symbol(
        &mut store,
        "l1",
        "http_q_lower_outer_dup",
        "python",
        "dup",
        "method",
        Some("outer"),
    );
    for index in 0..21 {
        add_symbol(
            &mut store,
            "l1",
            &format!("http_q_over_tick_{index:02}"),
            "python",
            "tick",
            "method",
            Some("Over"),
        );
    }
    add_symbol(
        &mut store,
        "l1",
        "http_q_nfc",
        "python",
        "m\u{e9}todo",
        "method",
        Some("Caf\u{e9}"),
    );
    add_symbol(
        &mut store,
        "l1",
        "http_q_nfc_case",
        "python",
        "m\u{e9}todo",
        "method",
        Some("caf\u{e9}"),
    );
    add_symbol(
        &mut store,
        "l1",
        "http_q_nfd",
        "python",
        "m\u{e9}todo",
        "method",
        Some("Cafe\u{301}"),
    );
    add_symbol(
        &mut store,
        "l1",
        "http_q_free",
        "python",
        "free_symbol",
        "function",
        None,
    );
    add_symbol(
        &mut store,
        "l1",
        "http_q_encoded",
        "c",
        "name+%_",
        "function",
        Some("space name"),
    );
    add_symbol(
        &mut store,
        "l1",
        "http_q_encoded2",
        "c",
        "plain",
        "function",
        Some("space+plus"),
    );
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn insert_mass_hot_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let store = Store::open_rw(&db).unwrap();
    let start_id: i64 = {
        store
            .conn()
            .query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM symbols", [], |row| {
                row.get(0)
            })
            .unwrap()
    };
    let conn = store.conn();
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut stmt = conn
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', 'hot', 'function', ?3, 'l1', 'exact')",
            )
            .unwrap();
        for index in 0..4200 {
            stmt.execute((
                start_id + index as i64,
                format!("http_q_hot_other_{index:04}"),
                format!("Other{index:04}"),
            ))
            .unwrap();
        }
        stmt.execute((
            start_id + 4200,
            "http_q_hot_target".to_string(),
            "Target".to_string(),
        ))
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
}

fn entries_json(entries: &[SymbolQualifiedEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect()
}

fn outcome_str(outcome: SymbolQualifiedOutcome) -> &'static str {
    match outcome {
        SymbolQualifiedOutcome::Complete => "complete",
        SymbolQualifiedOutcome::Truncated => "truncated",
        SymbolQualifiedOutcome::BudgetExhausted => "budget_exhausted",
        SymbolQualifiedOutcome::MissingQualificationMetadata => "missing_qualification_metadata",
    }
}

fn expected_body(page: &SymbolQualifiedTopKPage) -> Value {
    json!({
        "snapshot_id": &page.snapshot_id,
        "container": &page.container,
        "name": &page.name,
        "limit": page.limit,
        "entries": entries_json(&page.entries),
        "outcome": outcome_str(page.outcome),
        "work": {
            "algorithm": page.work.algorithm,
            "scan_budget": page.work.scan_budget,
            "scanned_rows": page.work.scanned_rows,
            "matches_seen": page.work.matches_seen,
            "unqualified_container_rows": page.work.unqualified_container_rows,
            "entries_returned": page.work.entries_returned,
            "cursor_probes": page.work.cursor_probes,
            "sqlite_vm_steps": page.work.sqlite_vm_steps,
        },
    })
}

fn assert_library_page_matches_response(
    page: &SymbolQualifiedTopKPage,
    body: &Value,
    container: &str,
    name: &str,
    requested_limit: usize,
    snapshot: &str,
    label: &str,
) {
    assert_eq!(page.snapshot_id, snapshot, "{label}");
    assert_eq!(page.container, container, "{label}");
    assert_eq!(page.name, name, "{label}");
    assert_eq!(page.limit, requested_limit, "{label}");
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    assert_eq!(
        page.work.scan_budget, MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
        "{label}"
    );
    assert!(
        page.work.scanned_rows <= MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
        "{label}"
    );
    assert_eq!(
        page.work.algorithm, "sqlite_symbols_name_index_qualified_cursor",
        "{label}"
    );
    assert_eq!(page.work.cursor_probes, 1, "{label}");
    assert_eq!(
        body,
        &expected_body(page),
        "{label}: HTTP body vs #118 library oracle"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "container",
            "entries",
            "limit",
            "name",
            "outcome",
            "snapshot_id",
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
            "cursor_probes",
            "entries_returned",
            "matches_seen",
            "scan_budget",
            "scanned_rows",
            "sqlite_vm_steps",
            "unqualified_container_rows"
        ],
        "{label}: exact work fields"
    );
    for entry in body["entries"].as_array().unwrap() {
        assert_eq!(
            entry
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["container", "kind", "lang", "name", "scheme", "symbol_id"],
            "{label}: entries expose only identity fields"
        );
        assert!(entry.get("path").is_none(), "{label}: no fabricated path");
        assert!(entry.get("location").is_none(), "{label}: no location");
    }
    assert!(body.get("total").is_none(), "{label}");
    assert!(body.get("cursor").is_none(), "{label}");
    assert!(body.get("next_cursor").is_none(), "{label}");
    assert!(body.get("truncated").is_none(), "{label}");
    assert!(body.get("complete").is_none(), "{label}");
}

async fn assert_page_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    container: &str,
    name: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let snapshot = searcher.snapshot_id();
    let requested_limit = limit.unwrap_or(DEFAULT_SYMBOL_QUALIFIED_LIMIT);
    let page = searcher
        .symbol_name_qualified_top_k(snapshot, container, name, Some(requested_limit))
        .unwrap_or_else(|error| {
            panic!("{label} library oracle container={container:?} name={name:?}: {error}")
        });
    let uri = qualified_uri(
        Some(snapshot),
        Some(container),
        Some(name),
        limit.map(|value| value.to_string()).as_deref(),
    );
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    assert_library_page_matches_response(
        &page,
        &body,
        container,
        name,
        requested_limit,
        snapshot,
        label,
    );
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
    assert!(error.get("outcome").is_none(), "{label}: {error}");
    assert!(error.get("work").is_none(), "{label}: {error}");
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
    inject_qualified_symbols(idx.path(), &snapshot);
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = if enabled {
        xref_server::router_with_workers_and_symbol_name_qualified(
            pool,
            None,
            2,
            Vec::new(),
            None,
            true,
        )
    } else {
        xref_server::router_with_workers(pool, None, 2, Vec::new())
    };
    (root, idx, snapshot, searcher, app)
}

#[tokio::test]
async fn symbols_name_qualified_disabled_by_default_is_typed_unavailable_and_head_405() {
    let (_root, idx, snapshot, searcher, app) = build_app_with_flag(false).await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    let uri = qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("10"));
    let (status, error) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "symbol_name_qualified_unavailable");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(error.get("outcome").is_none());
    assert!(error.get("work").is_none());

    for head_uri in [
        uri.as_str(),
        "/api/v1/symbols/name-qualified?snapshot_id=x&container=%ZZ&limit=999",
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
    assert_eq!(caps["features"]["symbol_name_qualified_top_k"], false);
    assert_eq!(caps["symbol_name_qualified"]["enabled"], false);
    assert_eq!(caps["symbol_name_qualified"]["loopback_only"], true);
    assert_eq!(
        caps["symbol_name_qualified"]["scan_row_budget"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    assert_eq!(
        caps["symbol_name_qualified"]["covers_large_index_full_scan"],
        false
    );
    assert_eq!(
        caps["symbol_name_qualified"]["outcome_after_budget_exhausted"],
        "unknown"
    );
    assert_eq!(
        caps["symbol_name_qualified"]["missing_qualification_metadata_is_not_no_match"],
        true
    );
    let limitation = caps["symbol_name_qualified"]["limitation"]
        .as_str()
        .unwrap();
    assert!(limitation.contains("4096"), "{limitation}");
    assert!(limitation.contains("budget_exhausted"), "{limitation}");
    assert!(
        limitation.contains("missing_qualification_metadata"),
        "{limitation}"
    );
    assert!(limitation.contains("unknown"), "{limitation}");
    assert!(limitation.contains("composite index"), "{limitation}");
    assert_eq!(
        caps["limits"]["symbol_name_qualified_limit_default"],
        DEFAULT_SYMBOL_QUALIFIED_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_limit_max"],
        MAX_SYMBOL_QUALIFIED_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_max_bytes"],
        MAX_SYMBOL_QUALIFIED_BYTES
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_scan_rows"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    // Existing feature fields are unchanged.
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], false);

    let (status, old_symbols) = get(
        &app,
        &format!("/api/v1/symbols?name=seed_symbol&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_symbols}");
    assert!(!old_symbols["symbols"].as_array().unwrap().is_empty());
    let (status, _) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let page = searcher
        .symbol_name_qualified_top_k(&snapshot, "Outer", "dup", None)
        .unwrap();
    assert_eq!(page.outcome, SymbolQualifiedOutcome::Complete);
    assert_eq!(page.entries.len(), 3);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);
}

#[tokio::test]
async fn symbols_name_qualified_matches_library_oracle_strict_query_and_regressions() {
    let (_root, idx, snapshot, searcher, app) = build_app_with_flag(true).await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert_eq!(caps["features"]["symbol_name_qualified_top_k"], true);
    assert_eq!(caps["symbol_name_qualified"]["enabled"], true);
    assert_eq!(
        caps["limits"]["symbol_name_qualified_scan_rows"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );

    let outer =
        assert_page_matches_library(&app, &searcher, "Outer", "dup", None, "Outer dup").await;
    assert_eq!(outer["limit"], DEFAULT_SYMBOL_QUALIFIED_LIMIT);
    assert_eq!(outer["outcome"], "complete");
    assert_eq!(outer["entries"].as_array().unwrap().len(), 3);
    assert_eq!(outer["work"]["unqualified_container_rows"], 0);
    assert_eq!(outer["work"]["entries_returned"], 3);
    let outer_ids: Vec<i64> = outer["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert!(outer_ids.windows(2).all(|pair| pair[0] < pair[1]));
    for entry in outer["entries"].as_array().unwrap() {
        assert_eq!(entry["name"], "dup");
        assert_eq!(entry["container"], "Outer");
    }

    let other =
        assert_page_matches_library(&app, &searcher, "Other", "dup", None, "Other dup").await;
    assert_eq!(other["entries"].as_array().unwrap().len(), 2);
    assert_eq!(other["work"]["unqualified_container_rows"], 0);
    let lower =
        assert_page_matches_library(&app, &searcher, "outer", "dup", None, "lower outer dup").await;
    assert_eq!(lower["entries"].as_array().unwrap().len(), 1);
    // Same basename in different containers never mixes IDs.
    let other_ids: BTreeSet<i64> = other["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert!(outer_ids.iter().all(|id| !other_ids.contains(id)));

    // K+1 truncation and tight bounds match #118 library page byte-for-byte.
    let tick_default =
        assert_page_matches_library(&app, &searcher, "Over", "tick", None, "Over tick K=20").await;
    assert_eq!(tick_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(tick_default["outcome"], "truncated");
    assert_eq!(tick_default["work"]["matches_seen"], 21);
    let tick_21 =
        assert_page_matches_library(&app, &searcher, "Over", "tick", Some(21), "Over tick K=21")
            .await;
    assert_eq!(tick_21["entries"].as_array().unwrap().len(), 21);
    assert_eq!(tick_21["outcome"], "complete");
    let tick_1 =
        assert_page_matches_library(&app, &searcher, "Over", "tick", Some(1), "Over tick K=1")
            .await;
    assert_eq!(tick_1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(tick_1["outcome"], "truncated");
    assert_eq!(tick_1["work"]["matches_seen"], 2);

    // Literal UTF-8/case/space/URL single decoding.
    let nfc = assert_page_matches_library(
        &app,
        &searcher,
        "Caf\u{e9}",
        "m\u{e9}todo",
        None,
        "Cafe NFC",
    )
    .await;
    assert_eq!(nfc["outcome"], "complete");
    assert_eq!(nfc["entries"].as_array().unwrap().len(), 1);
    assert_eq!(nfc["work"]["unqualified_container_rows"], 0);
    let lower_cafe = assert_page_matches_library(
        &app,
        &searcher,
        "caf\u{e9}",
        "m\u{e9}todo",
        None,
        "lower cafe",
    )
    .await;
    assert_eq!(lower_cafe["entries"].as_array().unwrap().len(), 1);
    let nfd = assert_page_matches_library(
        &app,
        &searcher,
        "Cafe\u{301}",
        "m\u{e9}todo",
        None,
        "Cafe NFD",
    )
    .await;
    assert_eq!(nfd["entries"].as_array().unwrap().len(), 1);
    for (container, name, label) in [
        ("caf\u{e9}", "metodo", "case/accent miss"),
        ("Caf\u{e9}", "cafe\u{301}", "NFC/NFD miss"),
        ("Outer.dup", "dup", "no dot split"),
        ("Outer", "Outer.dup", "no dot name split"),
        ("Missing", "dup", "complete empty with metadata"),
    ] {
        let body = assert_page_matches_library(&app, &searcher, container, name, None, label).await;
        assert!(body["entries"].as_array().unwrap().is_empty(), "{label}");
        assert_eq!(body["outcome"], "complete", "{label}");
        assert_eq!(body["work"]["unqualified_container_rows"], 0, "{label}");
    }
    let encoded = assert_page_matches_library(
        &app,
        &searcher,
        "space name",
        "name+%_",
        None,
        "encoded literal",
    )
    .await;
    assert_eq!(encoded["outcome"], "complete");
    assert_eq!(encoded["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        encoded["entries"][0]["container"], "space name",
        "single percent decode"
    );
    // Raw `+` decodes once to space (no second decode/trim/synthesis).
    let (status, plus_body) = get(
        &app,
        &format!("{ENDPOINT}?snapshot_id={snapshot}&container=space+name&name=name%2B%25_"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plus_body}");
    assert_eq!(plus_body["container"], "space name");
    assert_eq!(plus_body["name"], "name+%_");
    assert_eq!(plus_body["entries"].as_array().unwrap().len(), 1);

    // Missing container metadata is explicit and never a zero-result/complete.
    let missing = assert_page_matches_library(
        &app,
        &searcher,
        "Outer",
        "free_symbol",
        None,
        "missing qualification metadata",
    )
    .await;
    assert!(missing["entries"].as_array().unwrap().is_empty());
    assert_eq!(missing["outcome"], "missing_qualification_metadata");
    assert_eq!(missing["work"]["matches_seen"], 0);
    assert_eq!(missing["work"]["unqualified_container_rows"], 1);
    assert_eq!(missing["work"]["scanned_rows"], 1);

    // Wrong pin first (typed 409 snapshot_mismatch), never fallback CURRENT.
    assert_typed_error(
        &app,
        &qualified_uri(Some("wrong-pin"), Some(""), Some(""), Some("0")),
        StatusCode::CONFLICT,
        "snapshot_mismatch",
        "wrong pin before validation",
    )
    .await;

    // Missing/invalid inputs and strict 4-key query whitelist.
    let long = "x".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1);
    for (uri, label) in [
        (
            format!("{ENDPOINT}?container=Outer&name=dup"),
            "missing snapshot_id",
        ),
        (
            format!("{ENDPOINT}?snapshot_id=&container=Outer&name=dup"),
            "empty snapshot_id",
        ),
        (
            qualified_uri(Some(&snapshot), None, Some("dup"), None),
            "missing container",
        ),
        (
            qualified_uri(Some(&snapshot), Some(""), Some("dup"), None),
            "empty container",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), None, None),
            "missing name",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some(""), None),
            "empty name",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer\0x"), Some("dup"), None),
            "nul container",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some("dup\0x"), None),
            "nul name",
        ),
        (
            qualified_uri(Some(&snapshot), Some(&long), Some("dup"), None),
            "overlong container",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some(&long), None),
            "overlong name",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("0")),
            "limit 0",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("101")),
            "limit 101",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("")),
            "limit empty",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("abc")),
            "limit abc",
        ),
        (
            qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("%2B1")),
            "limit +1",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&container=Outer&name=dup&limit=1&limit=2"),
            "duplicate limit",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&container=Outer&%63ontainer=Outer&name=dup"),
            "encoded duplicate key",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&container=Outer&name=bad%ZZ"),
            "malformed value",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&container=%FF&name=dup"),
            "invalid utf8",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&container=Outer&name=dup&prefix=o"),
            "unknown param",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={snapshot}&container=Outer&name=dup&%FF=1"),
            "bad encoded key",
        ),
    ] {
        assert_typed_error(&app, &uri, StatusCode::BAD_REQUEST, "bad_request", label).await;
    }
    let boundary = format!(
        "{ENDPOINT}?snapshot_id={snapshot}&container={}&name={}",
        "c".repeat(MAX_SYMBOL_QUALIFIED_BYTES),
        "n".repeat(MAX_SYMBOL_QUALIFIED_BYTES)
    );
    let (status, boundary_body) = get(&app, &boundary).await;
    assert_eq!(status, StatusCode::OK, "{boundary_body}");
    assert_eq!(boundary_body["outcome"], "complete");
    assert!(boundary_body["entries"].as_array().unwrap().is_empty());

    // HEAD explicit 405 + Allow: GET with zero side effects; GET unchanged.
    for head_uri in [
        qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), Some("1")),
        format!("{ENDPOINT}?snapshot_id=x&container=%ZZ&name=dup&limit=999"),
    ] {
        let (status, headers, body) = request(&app, Method::HEAD, &head_uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{head_uri}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET", "{head_uri}");
        assert!(body.is_empty(), "{head_uri}");
    }
    let after_head =
        assert_page_matches_library(&app, &searcher, "Outer", "dup", None, "GET after HEAD").await;
    assert_eq!(after_head["entries"].as_array().unwrap().len(), 3);

    // Old routes unchanged.
    let (status, old_symbols) = get(
        &app,
        &format!("/api/v1/symbols?name=seed_symbol&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_symbols}");
    assert!(!old_symbols["symbols"].as_array().unwrap().is_empty());
    let (status, prefix) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prefix}");
    assert_eq!(prefix["snapshot_id"], snapshot.as_str());
    let (status, substring) = get(
        &app,
        &format!("/api/v1/symbols/name-substring?snapshot_id={snapshot}&substring=dup&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{substring}");
    assert_eq!(substring["code"], "symbol_name_substring_unavailable");

    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);
}

#[tokio::test]
async fn symbols_name_qualified_budget_exhausted_and_missing_metadata_are_not_zero_results() {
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
    inject_qualified_symbols(idx.path(), &snapshot);
    insert_mass_hot_symbols(idx.path(), &snapshot);
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers_and_symbol_name_qualified(
        pool,
        None,
        2,
        Vec::new(),
        None,
        true,
    );

    // Database truth: the target exists strictly outside the 4096-row budget.
    let total_target: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE name='hot' AND container='Target'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(total_target, 1);
    let oracle = searcher
        .symbol_name_qualified_top_k(&snapshot, "Target", "hot", None)
        .unwrap();
    assert_eq!(oracle.outcome, SymbolQualifiedOutcome::BudgetExhausted);
    assert!(oracle.entries.is_empty());
    assert_eq!(oracle.work.scanned_rows, MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
    let body = assert_page_matches_library(
        &app,
        &searcher,
        "Target",
        "hot",
        None,
        "budget exhausted empty",
    )
    .await;
    assert_eq!(body["outcome"], "budget_exhausted");
    assert_eq!(body["entries"], json!([]));
    assert_eq!(body["work"]["scanned_rows"], MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
    assert_eq!(body["work"]["matches_seen"], 0);
    assert_ne!(body["outcome"], "complete");
    assert_ne!(body["outcome"], "not_found");

    let missing = assert_page_matches_library(
        &app,
        &searcher,
        "Outer",
        "free_symbol",
        None,
        "missing metadata not no-match",
    )
    .await;
    assert_eq!(missing["outcome"], "missing_qualification_metadata");
    assert_eq!(missing["entries"], json!([]));
    assert_eq!(missing["work"]["unqualified_container_rows"], 1);
    assert_eq!(missing["work"]["matches_seen"], 0);
}

#[tokio::test]
async fn symbols_name_qualified_storage_failure_is_sanitized_500() {
    let (_root, idx, snapshot, _searcher, app) = build_app_with_flag(true).await;
    let db = idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("index.sqlite");
    {
        let store = Store::open_rw(&db).unwrap();
        store.conn().execute_batch("DROP TABLE symbols").unwrap();
    }
    let uri = qualified_uri(Some(&snapshot), Some("Outer"), Some("dup"), None);
    let (status, error) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    assert_eq!(error["code"], "internal");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(error.get("outcome").is_none());
    assert!(error.get("work").is_none());
    let message = error["error"].as_str().unwrap();
    assert!(!message.contains("no such table"), "{error}");
    assert!(!message.contains("sqlite"), "{error}");
    assert!(!message.to_ascii_lowercase().contains("select"), "{error}");
    assert!(!message.contains("index.sqlite"), "{error}");
    assert!(
        !message.contains(&idx.path().to_string_lossy().to_string()),
        "{error}"
    );
}
