//! HTTP contract tests for `GET /api/v1/symbols/name-prefix` (#103).
//!
//! The route is a thin adapter over the accepted #102
//! `Searcher::symbol_name_prefix_top_k` library query. Covers exact library
//! oracle parity, literal UTF-8 byte-prefix matching and ordering, strict
//! three-parameter query validation, typed 400/409 errors, sanitized 500s,
//! explicit HEAD 405 + Allow: GET, capabilities and regression of the old
//! `/api/v1/symbols`, `/api/v1/refs` and `/api/v1/relationships` routes.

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
    Searcher, SearcherPool, SymbolPrefixEntry, SymbolPrefixTopKPage, DEFAULT_SYMBOL_PREFIX_LIMIT,
    MAX_SYMBOL_PREFIX_LIMIT,
};
use xref_index::store::Store;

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
    format!("/api/v1/symbols/name-prefix?{}", parts.join("&"))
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

fn inject_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    for index in 0..25 {
        let (scheme, lang, kind, container) = match index {
            0 => ("scip", "c", "external", Some("ns")),
            1 => ("l1", "cpp", "method", Some("ClassDup")),
            _ => ("l1", "c", "function", None),
        };
        add_symbol(
            &mut store,
            scheme,
            &format!("http_dup_key_{index:02}"),
            lang,
            "dup",
            kind,
            container,
        );
    }
    for index in 0..7 {
        add_symbol(
            &mut store,
            "l1",
            &format!("http_seven_key_{index:02}"),
            "c",
            &format!("seven_{index}"),
            "function",
            None,
        );
    }
    for index in 0..8 {
        add_symbol(
            &mut store,
            "l1",
            &format!("http_eight_key_{index:02}"),
            "c",
            &format!("eight_{index}"),
            "function",
            None,
        );
    }
    let extras = [
        ("c", "alpha", "function", None),
        ("c", "alpha_beta", "function", None),
        ("c", "Alpha", "function", None),
        ("c", "ALPHA", "function", None),
        ("c", "alph", "function", None),
        ("c", "alpha%_lit", "function", None),
        ("c", "alphaX", "function", None),
        ("c", "%_literal", "function", None),
        ("c", "%_next", "function", None),
        ("c", "a_b", "function", None),
        ("c", "a%b", "function", None),
        ("c", "axb", "function", None),
        ("c", "star*name", "function", None),
        ("c", "starXname", "function", None),
        ("cpp", "foo+bar", "function", Some("space")),
        ("cpp", "foo+bar2", "function", Some("space")),
        ("cpp", "operator++", "function", Some("ns\\space")),
        ("c", "caf\u{e9}", "function", None),
        ("c", "cafe\u{0301}", "function", None),
        ("c", "cafeteria", "function", None),
        ("c", "中文名字", "function", Some("模块")),
        ("c", "中文名", "function", None),
        ("c", "中文 空格", "function", None),
        ("c", "中文%_字面", "function", None),
        ("c", "  spaces  ", "variable", None),
        ("c", "double%", "function", None),
        ("c", "double%25", "function", None),
    ];
    for (index, (lang, name, kind, container)) in extras.into_iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("http_extra_key_{index:02}"),
            lang,
            name,
            kind,
            container,
        );
    }
    // External placeholder identity with no symbol_locations row.
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn entries_json(entries: &[SymbolPrefixEntry]) -> Vec<Value> {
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

fn expected_body(page: &SymbolPrefixTopKPage) -> Value {
    json!({
        "snapshot_id": &page.snapshot_id,
        "prefix": &page.prefix,
        "limit": page.limit,
        "entries": entries_json(&page.entries),
        "truncated": page.truncated,
    })
}

fn assert_library_page_matches_response(
    page: &SymbolPrefixTopKPage,
    body: &Value,
    requested_prefix: &str,
    requested_limit: usize,
    snapshot: &str,
    label: &str,
) {
    assert_eq!(page.snapshot_id, snapshot, "{label}");
    assert_eq!(page.prefix, requested_prefix, "{label}");
    assert_eq!(page.limit, requested_limit, "{label}");
    assert_eq!(
        page.work.entries_returned,
        page.entries.len(),
        "{label}: library work entries_returned"
    );
    assert!(
        page.work.candidate_rows_accessed <= requested_limit + 1,
        "{label}: library candidate access"
    );
    assert_eq!(
        body,
        &expected_body(page),
        "{label}: HTTP body vs #102 library oracle"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["entries", "limit", "prefix", "snapshot_id", "truncated"],
        "{label}: exact response fields"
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
            "{label}: entries expose only #102 identity fields"
        );
        assert!(entry.get("path").is_none(), "{label}: no fabricated path");
        assert!(entry.get("location").is_none(), "{label}: no location");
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
) -> Value {
    let snapshot = searcher.snapshot_id();
    let requested_limit = limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
    let page = searcher
        .symbol_name_prefix_top_k(snapshot, prefix, Some(requested_limit))
        .unwrap_or_else(|error| panic!("{label} library oracle prefix={prefix:?}: {error}"));
    let uri = prefix_uri(
        Some(snapshot),
        Some(prefix),
        limit.map(|l| l.to_string()).as_deref(),
    );
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    assert_library_page_matches_response(&page, &body, prefix, requested_limit, snapshot, label);
    body
}

fn names(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect()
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
    error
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
    inject_symbols(idx.path(), &snapshot);
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    (root, idx, snapshot, searcher, app)
}

#[tokio::test]
async fn symbols_name_prefix_http_matches_library_oracle_and_strict_query_contract() {
    let (_root, idx, snapshot, searcher, app) = build_app().await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    // Default K=20, K/K+1 and max K=100 with a 25-row same-name bucket.
    let dup_default =
        assert_page_matches_library(&app, &searcher, "dup", None, "dup default").await;
    assert_eq!(dup_default["limit"], DEFAULT_SYMBOL_PREFIX_LIMIT);
    assert_eq!(dup_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(dup_default["truncated"], true);
    let dup_one = assert_page_matches_library(&app, &searcher, "dup", Some(1), "dup K=1").await;
    assert_eq!(dup_one["entries"].as_array().unwrap().len(), 1);
    assert_eq!(dup_one["truncated"], true);
    let dup_24 = assert_page_matches_library(&app, &searcher, "dup", Some(24), "dup K=24").await;
    assert_eq!(dup_24["entries"].as_array().unwrap().len(), 24);
    assert_eq!(dup_24["truncated"], true);
    let dup_25 = assert_page_matches_library(&app, &searcher, "dup", Some(25), "dup K=25").await;
    assert_eq!(dup_25["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_25["truncated"], false);
    let dup_max = assert_page_matches_library(
        &app,
        &searcher,
        "dup",
        Some(MAX_SYMBOL_PREFIX_LIMIT),
        "dup max",
    )
    .await;
    assert_eq!(dup_max["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_max["truncated"], false);
    let dup_ids: BTreeSet<i64> = dup_25["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert_eq!(dup_ids.len(), 25, "same-name identities must not merge");
    assert!(names(&dup_25).iter().all(|name| name == "dup"));
    assert_eq!(dup_25["entries"][0]["scheme"], "scip");
    assert_eq!(dup_25["entries"][0]["kind"], "external");
    assert_eq!(dup_25["entries"][0]["container"], "ns");
    assert_eq!(dup_25["entries"][1]["scheme"], "l1");
    assert_eq!(dup_25["entries"][1]["kind"], "method");
    assert_eq!(dup_25["entries"][1]["lang"], "cpp");
    assert_eq!(dup_25["entries"][1]["container"], "ClassDup");
    assert_eq!(dup_25["entries"][2]["container"], Value::Null);

    // Exact K vs K+1 on 7- and 8-row buckets.
    let seven_7 =
        assert_page_matches_library(&app, &searcher, "seven_", Some(7), "seven exact K").await;
    assert_eq!(seven_7["entries"].as_array().unwrap().len(), 7);
    assert_eq!(seven_7["truncated"], false);
    let seven_6 =
        assert_page_matches_library(&app, &searcher, "seven_", Some(6), "seven K+1").await;
    assert_eq!(seven_6["entries"].as_array().unwrap().len(), 6);
    assert_eq!(seven_6["truncated"], true);
    let eight_7 =
        assert_page_matches_library(&app, &searcher, "eight_", Some(7), "eight K+1").await;
    assert_eq!(eight_7["entries"].as_array().unwrap().len(), 7);
    assert_eq!(eight_7["truncated"], true);
    let eight_8 =
        assert_page_matches_library(&app, &searcher, "eight_", Some(8), "eight exact K").await;
    assert_eq!(eight_8["entries"].as_array().unwrap().len(), 8);
    assert_eq!(eight_8["truncated"], false);

    // Literal UTF-8 byte prefix: case-sensitive, no trim/normalization,
    // `%`/`_`/`*`/`+` ordinary characters, Unicode width/composition.
    for prefix in [
        "seed",
        "alpha",
        "Alpha",
        "ALPHA",
        "al",
        "Al",
        "alph",
        "alpha%_",
        "%_",
        "%",
        "a_b",
        "a%b",
        "ax",
        "star*",
        "star",
        "foo+",
        "operator",
        "caf",
        "café",
        "cafe",
        "cafe\u{0301}",
        "中文",
        "中文名",
        "中文 空格",
        "中文%_",
        "  spaces  ",
        "double%",
        "double%25",
        "ext_orphan",
        "no_such_prefix",
    ] {
        assert_page_matches_library(&app, &searcher, prefix, Some(10), "literal prefix").await;
    }
    let pct = assert_page_matches_library(&app, &searcher, "%_", Some(10), "literal %_").await;
    assert_eq!(names(&pct), vec!["%_literal", "%_next"]);
    let under = assert_page_matches_library(&app, &searcher, "a_b", Some(10), "literal a_b").await;
    assert_eq!(names(&under), vec!["a_b"]);
    let star =
        assert_page_matches_library(&app, &searcher, "star*", Some(10), "literal star*").await;
    assert_eq!(names(&star), vec!["star*name"]);
    let lower = assert_page_matches_library(&app, &searcher, "al", Some(10), "lowercase al").await;
    assert!(names(&lower)
        .iter()
        .all(|name| name != "Alpha" && name != "ALPHA"));
    let nfc = assert_page_matches_library(&app, &searcher, "café", Some(10), "NFC café").await;
    assert_eq!(names(&nfc), vec!["café"]);
    let nfd =
        assert_page_matches_library(&app, &searcher, "cafe\u{0301}", Some(10), "NFD cafe").await;
    assert_eq!(names(&nfd), vec!["cafe\u{0301}"]);
    let cafe = assert_page_matches_library(&app, &searcher, "cafe", Some(10), "decomposed").await;
    assert!(names(&cafe).contains(&"cafe\u{0301}".to_string()));
    assert!(!names(&cafe).contains(&"café".to_string()));
    let zh_space =
        assert_page_matches_library(&app, &searcher, "中文 空格", Some(10), "zh space").await;
    assert_eq!(names(&zh_space), vec!["中文 空格"]);
    let zh_pct =
        assert_page_matches_library(&app, &searcher, "中文%_", Some(10), "zh literal pct").await;
    assert_eq!(names(&zh_pct), vec!["中文%_字面"]);
    let spaces =
        assert_page_matches_library(&app, &searcher, "  spaces  ", Some(10), "literal spaces")
            .await;
    assert_eq!(names(&spaces), vec!["  spaces  "]);
    let trimmed =
        assert_page_matches_library(&app, &searcher, " spaces ", Some(10), "not trimmed").await;
    assert_eq!(trimmed["entries"], json!([]));
    let double_pct =
        assert_page_matches_library(&app, &searcher, "double%", Some(10), "double pct").await;
    assert_eq!(names(&double_pct), vec!["double%", "double%25"]);
    let double_pct25 =
        assert_page_matches_library(&app, &searcher, "double%25", Some(10), "double pct25").await;
    assert_eq!(names(&double_pct25), vec!["double%25"]);
    let missing =
        assert_page_matches_library(&app, &searcher, "no_such_prefix", None, "no hit").await;
    assert_eq!(missing["entries"], json!([]));
    assert_eq!(missing["truncated"], false);

    // External placeholder without a symbol_locations row is returned as an
    // identity candidate with no fabricated path/location and no navigability
    // filtering.
    let orphan = assert_page_matches_library(&app, &searcher, "ext_orphan", None, "orphan").await;
    assert_eq!(orphan["entries"].as_array().unwrap().len(), 1);
    assert_eq!(orphan["entries"][0]["scheme"], "scip");
    assert_eq!(orphan["entries"][0]["kind"], "external");
    assert_eq!(orphan["entries"][0]["lang"], "");
    assert_eq!(orphan["entries"][0]["container"], Value::Null);
    let orphan_id = orphan["entries"][0]["symbol_id"].as_i64().unwrap();
    let location_count: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
            rusqlite::params![orphan_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(location_count, 0);

    // Raw `+` decodes once to space; `%2B` is literal `+`; `%25` is literal `%`.
    let (status, raw_plus) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=foo+bar"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw_plus}");
    assert_eq!(raw_plus["prefix"], "foo bar");
    assert_eq!(raw_plus["entries"], json!([]));
    let (status, encoded_plus) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=foo%2Bbar"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_plus}");
    assert_eq!(encoded_plus["prefix"], "foo+bar");
    assert_eq!(names(&encoded_plus), vec!["foo+bar", "foo+bar2"]);
    let (status, raw_operator) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=operator%2B%2B"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw_operator}");
    assert_eq!(raw_operator["prefix"], "operator++");
    assert_eq!(names(&raw_operator), vec!["operator++"]);
    // Encoded known key/value decode exactly once: `%70refix` -> `prefix`,
    // `alpha%5F` -> `alpha_`; `double%2525` -> `double%25` (not double%).
    let (status, encoded_key_value) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&%70refix=alpha%5F"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_key_value}");
    assert_eq!(encoded_key_value["prefix"], "alpha_");
    assert_eq!(names(&encoded_key_value), vec!["alpha_beta"]);
    let (status, double_encoded) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=double%2525"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{double_encoded}");
    assert_eq!(double_encoded["prefix"], "double%25");
    assert_eq!(names(&double_encoded), vec!["double%25"]);

    // Pin errors: missing/empty snapshot is 400; wrong pin is 409 and is
    // checked before input validation, never falling back to the loaded pin.
    for uri in [
        prefix_uri(None, Some("dup"), None),
        prefix_uri(Some(""), Some("dup"), None),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
    }
    let (status, wrong_pin) =
        get(&app, &prefix_uri(Some("gen-not-loaded"), Some("dup"), None)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_pin}");
    assert_eq!(wrong_pin["code"], "snapshot_mismatch");
    assert_eq!(wrong_pin["retryable"], false);
    assert!(wrong_pin.get("entries").is_none());
    let (status, wrong_pin_bad_input) = get(
        &app,
        "/api/v1/symbols/name-prefix?snapshot_id=gen-not-loaded&prefix=%00&limit=999",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_pin_bad_input}");
    assert_eq!(wrong_pin_bad_input["code"], "snapshot_mismatch");

    // Invalid prefixes reuse #102 library criteria and are typed 400.
    let long_prefix = "x".repeat(4097);
    for bad_prefix in [None, Some(""), Some("dup\0"), Some(long_prefix.as_str())] {
        let uri = prefix_uri(Some(&snapshot), bad_prefix, None);
        assert_typed_error(
            &app,
            &uri,
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid prefix",
        )
        .await;
    }
    let exact_4096 = "x".repeat(4096);
    let (status, exact_4096_body) = get(
        &app,
        &prefix_uri(Some(&snapshot), Some(&exact_4096), Some("10")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exact_4096_body}");
    assert_eq!(exact_4096_body["entries"], json!([]));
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
            "/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&limit={bad_limit}"
        );
        assert_typed_error(
            &app,
            &uri,
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid limit",
        )
        .await;
    }

    // Strict three-parameter whitelist and once-only key/value decoding.
    for uri in [
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&offset=1"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&cursor=x"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&path=dup.c"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&name=dup"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&role=definition"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&max%5Flimit=1"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&%70ath=x"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=bad%ZZ"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=%FF"),
        "/api/v1/symbols/name-prefix?snapshot_id=%FF&prefix=dup".to_string(),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&limit=1%ZZ"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=%E4%B8"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&%ZZ=1"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&%FF=1"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&prefix=dup"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&%70refix=dup&prefix=dup"),
        format!(
            "/api/v1/symbols/name-prefix?snapshot_id={snapshot}&%73napshot_id={snapshot}&prefix=dup"
        ),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&limit=1&limit=2"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=dup&%6Cimit=1&limit=2"),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false, "{uri}: {error}");
        assert!(error.get("entries").is_none(), "{uri}: {error}");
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
        "/api/v1/symbols/name-prefix?snapshot_id=x&prefix=%ZZ&limit=999",
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert!(body.is_empty());
    let after_head =
        assert_page_matches_library(&app, &searcher, "dup", Some(1), "after HEAD").await;
    assert_eq!(after_head["entries"].as_array().unwrap().len(), 1);

    // Existing symbols/refs/relationships routes are unchanged.
    let (status, old_symbols) = get(
        &app,
        &format!("/api/v1/symbols?name=seed_symbol&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_symbols}");
    assert_eq!(old_symbols["snapshot_id"], snapshot);
    let seed_symbols = old_symbols["symbols"].as_array().unwrap();
    assert!(!seed_symbols.is_empty());
    assert!(seed_symbols
        .iter()
        .any(|symbol| symbol["name"] == "seed_symbol" && symbol.get("path").is_some()));
    let seed_id = seed_symbols[0]["symbol_id"].as_i64().unwrap();
    let (status, old_refs) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={seed_id}&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_refs}");
    assert_eq!(old_refs["snapshot_id"], snapshot);
    assert!(old_refs.get("references").is_some());
    let (status, old_relationships) = get(
        &app,
        &format!(
            "/api/v1/relationships?snapshot_id={snapshot}&symbol_id={seed_id}&direction=outgoing"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_relationships}");
    assert_eq!(old_relationships["snapshot_id"], snapshot);
    assert_eq!(old_relationships["symbol_id"], seed_id);
    assert!(old_relationships.get("edges").is_some());

    // No request mutated CURRENT or created/switched generations.
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);

    // Capabilities: endpoint, feature and limits; old fields intact.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols"));
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_search"], true);
    assert_eq!(
        caps["limits"]["symbol_name_prefix_limit_default"],
        DEFAULT_SYMBOL_PREFIX_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_prefix_limit_max"],
        MAX_SYMBOL_PREFIX_LIMIT
    );
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);
}
