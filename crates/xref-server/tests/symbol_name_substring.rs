//! HTTP contract tests for `GET /api/v1/symbols/name-substring` (#109).
//!
//! This route is a thin explicit-opt-in adapter over the accepted #108
//! `Searcher::symbol_name_substring_top_k` library query. It covers exact
//! library oracle parity, all three explicit outcome states
//! (`complete`/`truncated`/`budget_exhausted`), budget exhaustion with hits
//! before the budget and with zero entries but a real match outside the
//! budget, same-name distinct identities, literal UTF-8 substring semantics,
//! strict three-parameter query validation, typed 400/409 errors, default
//! disabled typed unavailable, explicit HEAD 405 + Allow: GET, capabilities
//! and regression of the old routes.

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
    Searcher, SearcherPool, SymbolSubstringEntry, SymbolSubstringOutcome, SymbolSubstringTopKPage,
    DEFAULT_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_BYTES, MAX_SYMBOL_SUBSTRING_LIMIT,
    MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
};
use xref_index::store::Store;

const ENDPOINT: &str = "/api/v1/symbols/name-substring";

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

fn substring_uri(snapshot: Option<&str>, substring: Option<&str>, limit: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(snapshot) = snapshot {
        parts.push(format!("snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(substring) = substring {
        parts.push(format!("substring={}", query_encode(substring)));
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
            &format!("http_sub_dup_key_{index:02}"),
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
            &format!("http_sub_seven_key_{index:02}"),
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
            &format!("http_sub_eight_key_{index:02}"),
            "c",
            &format!("eight_{index}"),
            "function",
            None,
        );
    }
    let extras = [
        ("c", "alpha", "function", None),
        ("c", "alpha_beta", "function", None),
        ("c", "beta_alpha", "function", None),
        ("c", "gamma_alpha_tail", "function", None),
        ("c", "Alpha", "function", None),
        ("c", "ALPHA", "function", None),
        ("c", "middle_needle_here", "function", None),
        ("c", "tail_needle", "function", None),
        ("c", "needle_start", "function", None),
        ("c", "NoNeedle", "function", None),
        ("c", "caf\u{e9}_middle", "function", None),
        ("c", "cafe\u{0301}_middle", "function", None),
        ("c", "cafeteria", "function", None),
        (
            "c",
            "\u{4e2d}\u{6587}_\u{540d}\u{5b57}_\u{4e2d}\u{95f4}",
            "function",
            Some("\u{6a21}\u{5757}"),
        ),
        ("c", "\u{4e2d}\u{6587}\u{540d}", "function", None),
        ("c", "\u{4e2d}\u{6587} \u{7a7a}\u{683c}", "function", None),
        ("c", "\u{4e2d}\u{6587}%_\u{5b57}\u{9762}", "function", None),
        ("c", "  spaces  ", "variable", None),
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
        ("c", "double%", "function", None),
        ("c", "double%25", "function", None),
    ];
    for (index, (lang, name, kind, container)) in extras.into_iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("http_sub_extra_key_{index:02}"),
            lang,
            name,
            kind,
            container,
        );
    }
    // External placeholder identity with no symbol_locations row.
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn entries_json(entries: &[SymbolSubstringEntry]) -> Vec<Value> {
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

fn outcome_str(outcome: SymbolSubstringOutcome) -> &'static str {
    match outcome {
        SymbolSubstringOutcome::Complete => "complete",
        SymbolSubstringOutcome::Truncated => "truncated",
        SymbolSubstringOutcome::BudgetExhausted => "budget_exhausted",
    }
}

fn expected_body(page: &SymbolSubstringTopKPage) -> Value {
    json!({
        "snapshot_id": &page.snapshot_id,
        "substring": &page.substring,
        "limit": page.limit,
        "entries": entries_json(&page.entries),
        "outcome": outcome_str(page.outcome),
    })
}

fn assert_library_page_matches_response(
    page: &SymbolSubstringTopKPage,
    body: &Value,
    requested_substring: &str,
    requested_limit: usize,
    snapshot: &str,
    label: &str,
) {
    assert_eq!(page.snapshot_id, snapshot, "{label}");
    assert_eq!(page.substring, requested_substring, "{label}");
    assert_eq!(page.limit, requested_limit, "{label}");
    assert_eq!(
        page.work.entries_returned,
        page.entries.len(),
        "{label}: library work entries_returned"
    );
    assert_eq!(
        page.work.scan_budget, MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
        "{label}"
    );
    assert!(
        page.work.scanned_rows <= MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
        "{label}: bounded scan"
    );
    assert_eq!(
        page.work.algorithm, "sqlite_symbols_name_index_substring_cursor",
        "{label}"
    );
    assert!(page.work.cursor_probes >= 1, "{label}");
    assert_eq!(
        body,
        &expected_body(page),
        "{label}: HTTP body vs #108 library oracle"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["entries", "limit", "outcome", "snapshot_id", "substring"],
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
            "{label}: entries expose only #108 identity fields"
        );
        assert!(entry.get("path").is_none(), "{label}: no fabricated path");
        assert!(entry.get("location").is_none(), "{label}: no location");
    }
    assert!(body.get("work").is_none(), "{label}");
    assert!(body.get("total").is_none(), "{label}");
    assert!(body.get("cursor").is_none(), "{label}");
    assert!(body.get("next_cursor").is_none(), "{label}");
    assert!(body.get("truncated").is_none(), "{label}");
    assert!(body.get("complete").is_none(), "{label}");
}

async fn assert_page_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    substring: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let snapshot = searcher.snapshot_id();
    let requested_limit = limit.unwrap_or(DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    let page = searcher
        .symbol_name_substring_top_k(snapshot, substring, Some(requested_limit))
        .unwrap_or_else(|error| panic!("{label} library oracle substring={substring:?}: {error}"));
    let uri = substring_uri(
        Some(snapshot),
        Some(substring),
        limit.map(|l| l.to_string()).as_deref(),
    );
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    assert_library_page_matches_response(&page, &body, substring, requested_limit, snapshot, label);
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
    inject_symbols(idx.path(), &snapshot);
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = if enabled {
        xref_server::router_with_workers_and_symbol_name_substring(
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

async fn build_app() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    String,
    Searcher,
    axum::Router,
) {
    build_app_with_flag(true).await
}

#[tokio::test]
async fn symbols_name_substring_disabled_by_default_is_typed_unavailable_and_head_405() {
    let (_root, idx, snapshot, searcher, app) = build_app_with_flag(false).await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    let uri = substring_uri(Some(&snapshot), Some("needle"), Some("10"));
    let (status, error) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "symbol_name_substring_unavailable");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(error.get("outcome").is_none());
    assert!(error.get("work").is_none());

    // The route still exists for HEAD even while disabled: explicit 405 +
    // Allow: GET, never falling through to the GET handler.
    for head_uri in [
        uri.as_str(),
        "/api/v1/symbols/name-substring?snapshot_id=x&substring=%ZZ&limit=999",
    ] {
        let (status, headers, body) = request(&app, Method::HEAD, head_uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{head_uri}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET", "{head_uri}");
        assert!(body.is_empty(), "{head_uri}");
    }

    // Capabilities distinguish disabled from enabled and always publish the
    // independent scan limit / large-index coverage limitation.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == ENDPOINT));
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], false);
    assert_eq!(caps["symbol_name_substring"]["enabled"], false);
    assert_eq!(caps["symbol_name_substring"]["loopback_only"], true);
    assert_eq!(
        caps["symbol_name_substring"]["scan_row_budget"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    assert_eq!(
        caps["symbol_name_substring"]["covers_large_index_full_scan"],
        false
    );
    let limitation = caps["symbol_name_substring"]["limitation"]
        .as_str()
        .unwrap();
    assert!(limitation.contains("4096"), "{limitation}");
    assert!(limitation.contains("full-index"), "{limitation}");
    assert!(limitation.contains("budget_exhausted"), "{limitation}");
    assert_eq!(
        caps["limits"]["symbol_name_substring_limit_default"],
        DEFAULT_SYMBOL_SUBSTRING_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_limit_max"],
        MAX_SYMBOL_SUBSTRING_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_max_bytes"],
        MAX_SYMBOL_SUBSTRING_BYTES
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_scan_rows"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);

    // Existing routes still work while the new opt-in route is disabled.
    let (status, old_symbols) = get(
        &app,
        &format!("/api/v1/symbols?name=seed_symbol&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_symbols}");
    assert!(!old_symbols["symbols"].as_array().unwrap().is_empty());
    let (status, _) = get(&app, &substring_uri(Some(&snapshot), Some("needle"), None)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Library query still works for the oracle; no request mutated anything.
    let page = searcher
        .symbol_name_substring_top_k(&snapshot, "needle", None)
        .unwrap();
    assert_eq!(page.outcome, SymbolSubstringOutcome::Complete);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);
}

#[tokio::test]
async fn symbols_name_substring_matches_library_oracle_strict_query_and_regressions() {
    let (_root, idx, snapshot, searcher, app) = build_app().await;
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_dirs(idx.path());

    // Same-name identities are returned as distinct IDs; default/max/strict K
    // and K+1 boundaries match the #108 library oracle exactly.
    let dup_default =
        assert_page_matches_library(&app, &searcher, "dup", None, "dup default").await;
    assert_eq!(dup_default["limit"], DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    assert_eq!(dup_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(dup_default["outcome"], "truncated");
    let dup_24 = assert_page_matches_library(&app, &searcher, "dup", Some(24), "dup K=24").await;
    assert_eq!(dup_24["entries"].as_array().unwrap().len(), 24);
    assert_eq!(dup_24["outcome"], "truncated");
    let dup_25 = assert_page_matches_library(&app, &searcher, "dup", Some(25), "dup K=25").await;
    assert_eq!(dup_25["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_25["outcome"], "complete");
    let dup_max = assert_page_matches_library(
        &app,
        &searcher,
        "dup",
        Some(MAX_SYMBOL_SUBSTRING_LIMIT),
        "dup max",
    )
    .await;
    assert_eq!(dup_max["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_max["outcome"], "complete");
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

    let seven_7 =
        assert_page_matches_library(&app, &searcher, "seven_", Some(7), "seven exact K").await;
    assert_eq!(seven_7["outcome"], "complete");
    assert_eq!(seven_7["entries"].as_array().unwrap().len(), 7);
    let seven_6 =
        assert_page_matches_library(&app, &searcher, "seven_", Some(6), "seven K+1").await;
    assert_eq!(seven_6["outcome"], "truncated");
    let eight_7 =
        assert_page_matches_library(&app, &searcher, "eight_", Some(7), "eight K+1").await;
    assert_eq!(eight_7["outcome"], "truncated");
    let eight_8 =
        assert_page_matches_library(&app, &searcher, "eight_", Some(8), "eight exact K").await;
    assert_eq!(eight_8["outcome"], "complete");

    // Complete empty result is explicitly `complete` with empty entries, not
    // an error and not `budget_exhausted`.
    let missing = assert_page_matches_library(
        &app,
        &searcher,
        "no_such_substring_anywhere",
        None,
        "complete empty",
    )
    .await;
    assert_eq!(missing["entries"], json!([]));
    assert_eq!(missing["outcome"], "complete");

    // Substring is literal anywhere in the name, case-sensitive, with no
    // trim/case-folding/Unicode normalization. `%`, `_`, `*`, `+` are literal.
    for substring in [
        "alpha",
        "Alpha",
        "ALPHA",
        "needle",
        "needle_here",
        "ta_needle",
        "NoNeedle",
        "seven_",
        "eight_",
        "caf\u{e9}",
        "cafe\u{0301}",
        "cafe",
        "cafeteria",
        "\u{4e2d}\u{6587}",
        "\u{4e2d}\u{6587}\u{540d}",
        "\u{4e2d}\u{6587} \u{7a7a}\u{683c}",
        "\u{4e2d}\u{6587}%_",
        "  spaces  ",
        "%_",
        "a_b",
        "a%b",
        "star*",
        "foo+bar",
        "operator++",
        "double%",
        "double%25",
        "ext_orphan",
    ] {
        assert_page_matches_library(&app, &searcher, substring, Some(10), "literal substring")
            .await;
    }
    let alpha = assert_page_matches_library(&app, &searcher, "alpha", Some(10), "alpha").await;
    assert_eq!(
        names(&alpha),
        vec!["alpha", "alpha_beta", "beta_alpha", "gamma_alpha_tail"]
    );
    assert_eq!(alpha["outcome"], "complete");
    let upper = assert_page_matches_library(&app, &searcher, "Alpha", Some(10), "Alpha").await;
    assert_eq!(names(&upper), vec!["Alpha"]);
    let all_upper = assert_page_matches_library(&app, &searcher, "ALPHA", Some(10), "ALPHA").await;
    assert_eq!(names(&all_upper), vec!["ALPHA"]);
    let needle_limit_2 =
        assert_page_matches_library(&app, &searcher, "needle", Some(2), "needle K+1").await;
    assert_eq!(needle_limit_2["outcome"], "truncated");
    assert_eq!(needle_limit_2["entries"].as_array().unwrap().len(), 2);
    let needle_limit_3 =
        assert_page_matches_library(&app, &searcher, "needle", Some(3), "needle exact K").await;
    assert_eq!(needle_limit_3["outcome"], "complete");
    assert_eq!(
        names(&needle_limit_3),
        vec!["middle_needle_here", "needle_start", "tail_needle"]
    );
    let pct = assert_page_matches_library(&app, &searcher, "%_", Some(10), "literal %_").await;
    assert!(names(&pct).contains(&"%_literal".to_string()));
    assert!(names(&pct).contains(&"%_next".to_string()));
    assert!(names(&pct).contains(&"\u{4e2d}\u{6587}%_\u{5b57}\u{9762}".to_string()));
    let under = assert_page_matches_library(&app, &searcher, "a_b", Some(10), "literal a_b").await;
    // Unlike prefix matching, the literal substring `a_b` also occurs inside
    // `alpha_beta`; only the literal byte sequence matters.
    assert_eq!(names(&under), vec!["a_b", "alpha_beta"]);
    let mixed = assert_page_matches_library(&app, &searcher, "a%b", Some(10), "literal a%b").await;
    assert_eq!(names(&mixed), vec!["a%b"]);
    let star =
        assert_page_matches_library(&app, &searcher, "star*", Some(10), "literal star*").await;
    assert_eq!(names(&star), vec!["star*name"]);
    let plus = assert_page_matches_library(&app, &searcher, "+bar", Some(10), "literal +bar").await;
    assert_eq!(names(&plus), vec!["foo+bar", "foo+bar2"]);
    let nfc = assert_page_matches_library(&app, &searcher, "caf\u{e9}", Some(10), "NFC").await;
    assert_eq!(names(&nfc), vec!["caf\u{e9}_middle"]);
    let nfd = assert_page_matches_library(&app, &searcher, "cafe\u{0301}", Some(10), "NFD").await;
    assert_eq!(names(&nfd), vec!["cafe\u{0301}_middle"]);
    let cafe = assert_page_matches_library(&app, &searcher, "cafe", Some(10), "cafe").await;
    assert!(names(&cafe).contains(&"cafe\u{0301}_middle".to_string()));
    assert!(names(&cafe).contains(&"cafeteria".to_string()));
    assert!(!names(&cafe).contains(&"caf\u{e9}_middle".to_string()));
    let spaces =
        assert_page_matches_library(&app, &searcher, "  spaces  ", Some(10), "literal spaces")
            .await;
    assert_eq!(names(&spaces), vec!["  spaces  "]);
    let leading_space =
        assert_page_matches_library(&app, &searcher, "\u{4e2d}\u{6587} ", Some(10), "space").await;
    assert_eq!(
        names(&leading_space),
        vec!["\u{4e2d}\u{6587} \u{7a7a}\u{683c}"]
    );
    let double_pct =
        assert_page_matches_library(&app, &searcher, "double%", Some(10), "double %").await;
    assert_eq!(names(&double_pct), vec!["double%", "double%25"]);
    let double_pct25 =
        assert_page_matches_library(&app, &searcher, "double%25", Some(10), "double %25").await;
    assert_eq!(names(&double_pct25), vec!["double%25"]);

    // External placeholder without a symbol_locations row is still a candidate
    // identity candidate; no fabricated path/location and no navigability filter.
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

    // Exact 4096-byte boundary is valid and matches nothing here; 4097 bytes
    // is typed 400 through the #108 library criteria.
    let exact_4096 = "x".repeat(MAX_SYMBOL_SUBSTRING_BYTES);
    let boundary =
        assert_page_matches_library(&app, &searcher, &exact_4096, Some(10), "exact 4096 bytes")
            .await;
    assert_eq!(boundary["outcome"], "complete");
    assert_eq!(boundary["entries"], json!([]));

    // Raw `+` decodes once to space; `%2B` is literal `+`; encoded key/value
    // decode once; `double%2525` -> `double%25`.
    let (status, raw_plus) = get(
        &app,
        &format!("{ENDPOINT}?snapshot_id={snapshot}&substring=foo+bar"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw_plus}");
    assert_eq!(raw_plus["substring"], "foo bar");
    assert_eq!(raw_plus["entries"], json!([]));
    assert_eq!(raw_plus["outcome"], "complete");
    let (status, encoded_plus) = get(
        &app,
        &format!("{ENDPOINT}?snapshot_id={snapshot}&substring=foo%2Bbar"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_plus}");
    assert_eq!(encoded_plus["substring"], "foo+bar");
    assert_eq!(names(&encoded_plus), vec!["foo+bar", "foo+bar2"]);
    let (status, encoded_key) = get(
        &app,
        &format!("{ENDPOINT}?snapshot_id={snapshot}&%73ubstring=%25_"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{encoded_key}");
    assert_eq!(encoded_key["substring"], "%_");
    assert!(names(&encoded_key).contains(&"%_literal".to_string()));
    let (status, double_encoded) = get(
        &app,
        &format!("{ENDPOINT}?snapshot_id={snapshot}&substring=double%2525"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{double_encoded}");
    assert_eq!(double_encoded["substring"], "double%25");
    assert_eq!(names(&double_encoded), vec!["double%25"]);

    // Pin errors: missing/empty snapshot is 400; wrong pin is 409 and is
    // checked before limit/substring validation, never falling back.
    for uri in [
        substring_uri(None, Some("needle"), None),
        substring_uri(Some(""), Some("needle"), None),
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
    let wrong_pin = substring_uri(Some("gen-not-loaded"), Some("needle"), None);
    assert_typed_error(
        &app,
        &wrong_pin,
        StatusCode::CONFLICT,
        "snapshot_mismatch",
        "wrong pin",
    )
    .await;
    let (status, wrong_pin_bad_input) = get(
        &app,
        &format!("{ENDPOINT}?snapshot_id=gen-not-loaded&substring=%00&limit=999"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_pin_bad_input}");
    assert_eq!(wrong_pin_bad_input["code"], "snapshot_mismatch");

    // Empty/NUL/overlong/missing substrings reuse #108 criteria -> typed 400.
    let long_substring = "x".repeat(MAX_SYMBOL_SUBSTRING_BYTES + 1);
    for bad_substring in [
        None,
        Some(""),
        Some("needle\0x"),
        Some(long_substring.as_str()),
    ] {
        let uri = substring_uri(Some(&snapshot), bad_substring, None);
        assert_typed_error(
            &app,
            &uri,
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid substring",
        )
        .await;
    }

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
        let uri = format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&limit={bad_limit}");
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
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&offset=1"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&cursor=x"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&prefix=dup"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&path=dup.c"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&name=dup"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&role=definition"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&max%5Flimit=1"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&%70ath=x"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=bad%ZZ"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=%FF"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=%E4%B8"),
        format!("{ENDPOINT}?snapshot_id=%FF&substring=dup"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&limit=1%ZZ"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&%ZZ=1"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&%FF=1"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&substring=dup"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&%73ubstring=dup&substring=dup"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&%73napshot_id={snapshot}&substring=dup"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&limit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={snapshot}&substring=dup&%6Cimit=1&limit=2"),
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
        &substring_uri(Some(&snapshot), Some("dup"), Some("1")),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert!(body.is_empty());
    let (status, headers, body) = request(
        &app,
        Method::HEAD,
        &format!("{ENDPOINT}?snapshot_id=x&substring=%ZZ&limit=999"),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert!(body.is_empty());
    let after_head =
        assert_page_matches_library(&app, &searcher, "dup", Some(1), "after HEAD").await;
    assert_eq!(after_head["entries"].as_array().unwrap().len(), 1);

    // Existing routes are unchanged: old symbols, refs, relationships, #103
    // name prefix and #105 location all still respond.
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
    let (status, old_prefix) = get(
        &app,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={snapshot}&prefix=alpha&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_prefix}");
    assert_eq!(old_prefix["truncated"], false);
    assert_eq!(
        old_prefix["entries"].as_array().unwrap().len(),
        2,
        "prefix route remains a prefix query, not substring"
    );
    let (status, old_location) = get(
        &app,
        &format!("/api/v1/symbols/location?snapshot_id={snapshot}&symbol_id={seed_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{old_location}");
    assert_eq!(old_location["snapshot_id"], snapshot);

    // No request mutated CURRENT or created/switched generations.
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_dirs(idx.path()), generations_before);

    // Capabilities: endpoint, enabled feature/state, limits and explicit
    // independent scan limit / large-index coverage limitation; old fields
    // remain intact.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints.iter().any(|endpoint| endpoint == ENDPOINT));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/location"));
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], true);
    assert_eq!(caps["symbol_name_substring"]["enabled"], true);
    assert_eq!(caps["symbol_name_substring"]["loopback_only"], true);
    assert_eq!(
        caps["symbol_name_substring"]["scan_row_budget"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    assert_eq!(
        caps["symbol_name_substring"]["covers_large_index_full_scan"],
        false
    );
    let limitation = caps["symbol_name_substring"]["limitation"]
        .as_str()
        .unwrap();
    assert!(limitation.contains("4096"), "{limitation}");
    assert!(limitation.contains("full-index"), "{limitation}");
    assert!(limitation.contains("budget_exhausted"), "{limitation}");
    assert_eq!(
        caps["limits"]["symbol_name_substring_limit_default"],
        DEFAULT_SYMBOL_SUBSTRING_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_limit_max"],
        MAX_SYMBOL_SUBSTRING_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_max_bytes"],
        MAX_SYMBOL_SUBSTRING_BYTES
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_scan_rows"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_max"], 100);
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);
}

fn insert_mass_budget_symbols(store: &mut Store) {
    let start_id: i64 = {
        let conn = store.conn();
        conn.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM symbols", [], |row| {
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
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
            )
            .unwrap();
        for index in 0..MAX_SYMBOL_SUBSTRING_SCAN_ROWS {
            stmt.execute(rusqlite::params![
                start_id + index as i64,
                format!("http_mass_key_{index:04}"),
                format!("aaa_{index:04}")
            ])
            .unwrap();
        }
        let late_id = start_id + MAX_SYMBOL_SUBSTRING_SCAN_ROWS as i64;
        stmt.execute(rusqlite::params![
            late_id,
            "http_mass_key_late_needle",
            "zzz_needle_late"
        ])
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
}

async fn build_mass_app() -> (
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
    let db = idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("index.sqlite");
    {
        let mut store = Store::open_rw(&db).unwrap();
        insert_mass_budget_symbols(&mut store);
    }
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers_and_symbol_name_substring(
        pool,
        None,
        2,
        Vec::new(),
        None,
        true,
    );
    (root, idx, snapshot, searcher, app)
}

#[tokio::test]
async fn symbols_name_substring_budget_exhausted_is_partial_not_no_such_symbol() {
    let (_root, _idx, snapshot, searcher, app) = build_mass_app().await;
    let conn = searcher.store().conn();

    // Oracle truth outside the bounded scan: exactly one symbol contains
    // `needle_late`, and it is ordered after the first 4096 rows.
    let total_matches: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE instr(name, 'needle_late') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(total_matches, 1);
    let outside_name: String = conn
        .query_row(
            "SELECT name FROM symbols WHERE instr(name, 'needle_late') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(outside_name, "zzz_needle_late");
    let matches_inside_budget: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (
                 SELECT name FROM symbols ORDER BY name ASC, id ASC LIMIT ?1
             ) WHERE instr(name, 'needle_late') > 0",
            rusqlite::params![MAX_SYMBOL_SUBSTRING_SCAN_ROWS as i64],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        matches_inside_budget, 0,
        "the real match lies strictly outside the 4096-row budget"
    );

    // Budget exhausted with ZERO entries, while a real match exists beyond the
    // budget: HTTP 200 + explicit `budget_exhausted`, never 404 or complete.
    let oracle = searcher
        .symbol_name_substring_top_k(&snapshot, "needle_late", None)
        .unwrap();
    assert_eq!(oracle.outcome, SymbolSubstringOutcome::BudgetExhausted);
    assert!(oracle.entries.is_empty());
    assert_eq!(oracle.work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(oracle.work.scan_budget, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    let body =
        assert_page_matches_library(&app, &searcher, "needle_late", None, "budget empty").await;
    assert_eq!(body["outcome"], "budget_exhausted");
    assert_eq!(body["entries"], json!([]));
    assert_ne!(body["outcome"], "complete");
    let (status, _) = get(
        &app,
        &substring_uri(Some(&snapshot), Some("needle_late"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "budget_exhausted is not 404");

    // Budget exhausted after a hit was already seen before the budget ended.
    let oracle_hit = searcher
        .symbol_name_substring_top_k(&snapshot, "aaa_0001", None)
        .unwrap();
    assert_eq!(oracle_hit.outcome, SymbolSubstringOutcome::BudgetExhausted);
    assert_eq!(oracle_hit.entries.len(), 1);
    assert_eq!(oracle_hit.entries[0].name, "aaa_0001");
    let hit_body =
        assert_page_matches_library(&app, &searcher, "aaa_0001", None, "budget with hit").await;
    assert_eq!(hit_body["outcome"], "budget_exhausted");
    assert_eq!(names(&hit_body), vec!["aaa_0001"]);

    // Early K+1 observation still reports `truncated` without scanning the
    // full budget.
    let truncated_oracle = searcher
        .symbol_name_substring_top_k(&snapshot, "aaa_", Some(20))
        .unwrap();
    assert_eq!(truncated_oracle.outcome, SymbolSubstringOutcome::Truncated);
    assert_eq!(truncated_oracle.entries.len(), 20);
    assert!(truncated_oracle.work.scanned_rows < MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    let truncated =
        assert_page_matches_library(&app, &searcher, "aaa_", Some(20), "truncated").await;
    assert_eq!(truncated["outcome"], "truncated");
    assert_eq!(truncated["entries"].as_array().unwrap().len(), 20);
    assert_eq!(truncated["entries"][0]["name"], "aaa_0000");
    assert_eq!(truncated["entries"][19]["name"], "aaa_0019");
}

#[tokio::test]
async fn symbols_name_substring_storage_failure_is_sanitized_500() {
    let (_root, idx, snapshot, _searcher, app) = build_app().await;
    let db = idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("index.sqlite");
    {
        let store = Store::open_rw(&db).unwrap();
        store.conn().execute_batch("DROP TABLE symbols").unwrap();
    }
    let (status, error) = get(&app, &substring_uri(Some(&snapshot), Some("needle"), None)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    assert_eq!(error["code"], "internal", "{error}");
    assert_eq!(error["retryable"], false, "{error}");
    let message = error["error"].as_str().unwrap();
    assert!(!message.contains("no such table"), "{error}");
    assert!(!message.contains("sqlite"), "{error}");
    assert!(!message.to_ascii_lowercase().contains("select"), "{error}");
    assert!(!message.contains("index.sqlite"), "{error}");
    assert!(
        !message.contains(&idx.path().to_string_lossy().to_string()),
        "{error}"
    );
    assert!(error.get("entries").is_none(), "{error}");
    assert!(error.get("outcome").is_none(), "{error}");
    assert!(error.get("work").is_none(), "{error}");
}
