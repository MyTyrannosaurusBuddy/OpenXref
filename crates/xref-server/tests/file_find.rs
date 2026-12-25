//! HTTP contract tests for `GET /api/v1/file/find` (#156).
//!
//! Thin read-only adapter over #154 `Searcher::file_literal_find`: strict
//! four-parameter query whitelist with single decode (no writeback), exact
//! library parity, three outcomes, typed/sanitized errors, HEAD 405 +
//! Allow: GET, other methods, capabilities and old-route regression.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    FileLiteralOutcome, FileLiteralPage, Searcher, SearcherPool, DEFAULT_FILE_LITERAL_LIMIT,
    MAX_FILE_LITERAL_LIMIT, MAX_FILE_LITERAL_NEEDLE_BYTES, MAX_FILE_LITERAL_SCAN_BYTES,
};

fn write(root: &Path, rel: &str, content: &[u8]) {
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

fn find_uri(pin: &str, path: &str, needle: &str, limit: Option<&str>) -> String {
    let mut uri = format!(
        "/api/v1/file/find?snapshot_id={}&path={}&needle={}",
        query_encode(pin),
        query_encode(path),
        query_encode(needle)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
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

fn claim_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn expected_page_json(page: &FileLiteralPage) -> Value {
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "line": entry.line,
                "character": entry.character,
                "end_line": entry.end_line,
                "end_character": entry.end_character,
                "byte_start": entry.byte_start,
                "byte_end": entry.byte_end,
            })
        })
        .collect();
    let outcome = match page.outcome {
        FileLiteralOutcome::Complete => "complete",
        FileLiteralOutcome::Truncated => "truncated",
        FileLiteralOutcome::BudgetExhausted => "budget_exhausted",
    };
    let work = &page.work;
    json!({
        "snapshot_id": page.snapshot_id,
        "path": page.path,
        "needle": page.needle,
        "limit": page.limit,
        "entries": entries,
        "outcome": outcome,
        "work": {
            "algorithm": work.algorithm,
            "scan_budget_bytes": work.scan_budget_bytes,
            "bytes_read": work.bytes_read,
            "bytes_scanned": work.bytes_scanned,
            "files_read": work.files_read,
            "files_scanned": work.files_scanned,
            "matches_seen": work.matches_seen,
            "entries_returned": work.entries_returned,
        },
    })
}

#[allow(clippy::too_many_arguments)]
async fn assert_http_matches_library(
    app: &axum::Router,
    searcher: &Searcher,
    pin: &str,
    path: &str,
    needle: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let page = searcher
        .file_literal_find(pin, path, needle, limit)
        .unwrap_or_else(|error| panic!("{label}: library oracle failed: {error}"));
    let limit_text = limit.map(|value| value.to_string());
    let uri = find_uri(pin, path, needle, limit_text.as_deref());
    let (status, body) = get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{label}: {body}");
    let expected = expected_page_json(&page);
    assert_eq!(body, expected, "{label}: HTTP vs #154 library parity");
    // Closed exact response field set, no total/cursor/snippet/extra fields.
    let keys: BTreeSet<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "snapshot_id",
            "path",
            "needle",
            "limit",
            "entries",
            "outcome",
            "work"
        ]
        .into_iter()
        .collect::<BTreeSet<_>>(),
        "{label}"
    );
    if let Some(first_entry) = body["entries"].as_array().unwrap().first() {
        let entry_keys: BTreeSet<&str> = first_entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            entry_keys,
            [
                "line",
                "character",
                "end_line",
                "end_character",
                "byte_start",
                "byte_end"
            ]
            .into_iter()
            .collect::<BTreeSet<_>>(),
            "{label}"
        );
    }
    body
}

fn assert_error(status: StatusCode, body: &Value, expected: StatusCode, code: &str, label: &str) {
    assert_eq!(status, expected, "{label}: {body}");
    assert_eq!(body["code"], code, "{label}: {body}");
    assert_eq!(body["retryable"], false, "{label}: {body}");
    assert!(body.get("entries").is_none(), "{label}: {body}");
    assert!(body.get("outcome").is_none(), "{label}: {body}");
    assert!(body.get("work").is_none(), "{label}: {body}");
    assert!(body.get("response").is_none(), "{label}: {body}");
}

fn pack_path_for_file(
    index: &Path,
    generation: &str,
    searcher: &Searcher,
    path: &str,
) -> (std::path::PathBuf, u64) {
    let meta = searcher.store().file_by_path(path).unwrap().unwrap();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let pack = manifest["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pack| pack["id"].as_str() == Some(meta.content_pack.as_str()))
        .unwrap_or_else(|| panic!("pack {} missing", meta.content_pack));
    let pack_generation = pack["generation"].as_str().unwrap_or(generation);
    let pack_file = pack["file"].as_str().unwrap();
    (
        index
            .join("generations")
            .join(pack_generation)
            .join(pack_file),
        meta.content_offset,
    )
}

fn overwrite_byte(pack_path: &Path, offset: u64, byte: u8) {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pack_path)
        .unwrap();
    let mut current = [0u8; 1];
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.read_exact(&mut current).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&[byte]).unwrap();
    file.sync_all().unwrap();
}

#[tokio::test]
async fn file_find_http_matches_library_oracle_and_strict_query_contract() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let mut long = String::new();
    for line in 0..5200 {
        match line {
            0 => long.push_str("begin long_needle start\n"),
            5000 => long.push_str("line5000 long_needle tail\n"),
            5199 => long.push_str("last long_needle end\n"),
            _ => long.push_str("padding line without the pattern\n"),
        }
    }
    write(root.path(), "src/long.txt", long.as_bytes());
    write(root.path(), "src/overlap.txt", b"aaaa\nababa\n");
    write(
        root.path(),
        "src/eol_crlf.txt",
        "first target\r\n😀 target\r\n".as_bytes(),
    );
    write(root.path(), "src/eol_cr.txt", b"one\rtarget\rtwo target\n");
    write(
        root.path(),
        "src/unicode.txt",
        "caf\u{00e9} literal %+ plus space  end\ncafe\u{0301} literal %+ plus space  end\n"
            .as_bytes(),
    );
    write(root.path(), "src/trim.txt", b" needle \nneedle\n");
    write(
        root.path(),
        "src/nfc/caf\u{00e9}+%_ name.txt",
        b"nfc path needle\n",
    );
    write(
        root.path(),
        "src/nfd/cafe\u{0301}+%_ name.txt",
        b"nfd path needle\n",
    );
    write(root.path(), "src/nohit.txt", b"nothing here\n");
    write(root.path(), "src/empty.txt", b"");
    write(root.path(), "src/many.txt", "m ".repeat(250).as_bytes());
    let needle_4096 = format!("{}b", "a".repeat(4095));
    write(
        root.path(),
        "src/needle_4096.txt",
        format!("{needle_4096}\n").as_bytes(),
    );
    write(root.path(), "src/probe_binary.txt", b"probe needle\n");
    write(root.path(), "src/probe_encoding.txt", b"probe needle\n");
    write(root.path(), "src/skip_binary.bin", b"abc\0def\n");
    write(root.path(), "src/skip_bad_utf8.txt", b"ok\xffbad\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();
    let generations_before: BTreeSet<String> = fs::read_dir(idx.path().join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();

    // Inject unreadable content in the immutable pack range (length unchanged
    // so the pinned snapshot still loads): binary NUL prefix and invalid UTF-8.
    {
        let before = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
        let (binary_pack, binary_offset) =
            pack_path_for_file(idx.path(), &snapshot, &before, "src/probe_binary.txt");
        let (encoding_pack, encoding_offset) =
            pack_path_for_file(idx.path(), &snapshot, &before, "src/probe_encoding.txt");
        drop(before);
        overwrite_byte(&binary_pack, binary_offset, 0x00);
        overwrite_byte(&encoding_pack, encoding_offset, 0xFF);
    }

    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    // Success parity with #154 library: long >5000-line file, overlaps,
    // CRLF/bare CR, emoji/CJK/NFC/NFD, literal space/%/+, K/K+1 and limits.
    let long_page = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/long.txt",
        "long_needle",
        None,
        "long default",
    )
    .await;
    assert_eq!(long_page["outcome"], "complete");
    assert_eq!(long_page["limit"], DEFAULT_FILE_LITERAL_LIMIT);
    assert_eq!(long_page["entries"].as_array().unwrap().len(), 3);
    assert_eq!(long_page["entries"][0]["line"], 0);
    assert_eq!(long_page["entries"][2]["line"], 5199);
    let truncated = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/many.txt",
        "m",
        Some(1),
        "many K=1",
    )
    .await;
    assert_eq!(truncated["outcome"], "truncated");
    assert_eq!(truncated["entries"].as_array().unwrap().len(), 1);
    assert_eq!(truncated["work"]["matches_seen"], 2);
    let max_page = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/many.txt",
        "m",
        Some(MAX_FILE_LITERAL_LIMIT),
        "many limit=200",
    )
    .await;
    assert_eq!(max_page["outcome"], "truncated");
    assert_eq!(max_page["entries"].as_array().unwrap().len(), 200);
    assert_eq!(max_page["work"]["matches_seen"], 201);

    let overlap = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/overlap.txt",
        "aa",
        None,
        "overlap aa",
    )
    .await;
    assert_eq!(
        overlap["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (
                entry["line"].as_u64().unwrap(),
                entry["character"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![(0, 0), (0, 1), (0, 2)]
    );
    assert_eq!(
        overlap["entries"][0],
        json!({
            "line": 0, "character": 0, "end_line": 0, "end_character": 2,
            "byte_start": 0, "byte_end": 2
        })
    );

    let crlf = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/eol_crlf.txt",
        "target",
        None,
        "crlf target",
    )
    .await;
    assert_eq!(
        crlf["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (
                entry["line"].as_u64().unwrap(),
                entry["character"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![(0, 6), (1, 3)],
        "CRLF keeps \\r on the previous line; emoji is two UTF-16 units"
    );
    let bare_cr = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/eol_cr.txt",
        "target",
        None,
        "bare cr target",
    )
    .await;
    assert_eq!(bare_cr["entries"].as_array().unwrap().len(), 2);
    assert_eq!(bare_cr["entries"][1]["line"], 0);
    assert_eq!(bare_cr["entries"][1]["character"], 15);
    assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/unicode.txt",
        "caf\u{00e9} literal %+ plus space  end",
        None,
        "NFC literal",
    )
    .await;
    assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/unicode.txt",
        "cafe\u{0301} literal %+ plus space  end",
        None,
        "NFD literal",
    )
    .await;
    assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/unicode.txt",
        "literal",
        None,
        "literal twice",
    )
    .await;
    // Raw '+' form decodes once to space (existing query contract); literal
    // '+%' in the needle requires percent-encoding by the caller.
    assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/trim.txt",
        " needle ",
        None,
        "padded needle",
    )
    .await;
    let (status, body) = get(
        &app,
        &format!(
            "/api/v1/file/find?snapshot_id={}&path=src%2Ftrim.txt&needle=+needle+",
            query_encode(&snapshot)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["needle"], " needle ");
    assert_eq!(body["entries"].as_array().unwrap().len(), 1);

    // Literal Unicode/space/%/+ paths, NFC/NFD stored paths, single decode.
    let nfc_path: String = searcher
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfc/%' ORDER BY path LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let nfd_path: String = searcher
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfd/%' ORDER BY path LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let nfc_page = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        &nfc_path,
        "nfc path needle",
        None,
        "nfc path",
    )
    .await;
    assert_eq!(nfc_page["path"], nfc_path);
    assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        &nfd_path,
        "nfd path needle",
        None,
        "nfd path",
    )
    .await;
    let flip = |path: &str| {
        if path.contains("caf\u{00e9}") {
            path.replace("caf\u{00e9}", "cafe\u{0301}")
        } else {
            path.replace("cafe\u{0301}", "caf\u{00e9}")
        }
    };
    for alias in [flip(&nfc_path), flip(&nfd_path)] {
        let (status, body) = get(&app, &find_uri(&snapshot, &alias, "path needle", None)).await;
        assert_error(
            status,
            &body,
            StatusCode::NOT_FOUND,
            "not_found",
            "NFC/NFD alias is literal not normalized",
        );
    }
    // Double-encoded path is decoded once, so it is a different (missing)
    // literal path, never a second decode to the real file.
    let double_encoded = query_encode(&query_encode(&nfc_path));
    let (status, body) = get(
        &app,
        &format!(
            "/api/v1/file/find?snapshot_id={}&path={double_encoded}&needle={}",
            query_encode(&snapshot),
            query_encode("path needle")
        ),
    )
    .await;
    assert_error(
        status,
        &body,
        StatusCode::NOT_FOUND,
        "not_found",
        "double-encoded path not decoded twice",
    );

    // No-hit/empty are proven complete; missing/capture-skipped are 404.
    let nohit = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/nohit.txt",
        "needle",
        None,
        "nohit",
    )
    .await;
    assert_eq!(nohit["outcome"], "complete");
    assert!(nohit["entries"].as_array().unwrap().is_empty());
    let empty = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/empty.txt",
        "x",
        None,
        "empty",
    )
    .await;
    assert_eq!(empty["outcome"], "complete");
    assert_eq!(empty["work"]["bytes_read"], 0);
    for missing in [
        "src/missing.txt",
        "src/skip_binary.bin",
        "src/skip_bad_utf8.txt",
    ] {
        let (status, body) = get(&app, &find_uri(&snapshot, missing, "needle", None)).await;
        assert_error(status, &body, StatusCode::NOT_FOUND, "not_found", missing);
    }

    // 4096-byte needle succeeds; 4097-byte needle/path are typed 400.
    let boundary = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/needle_4096.txt",
        &needle_4096,
        None,
        "4096 needle",
    )
    .await;
    assert_eq!(boundary["outcome"], "complete");
    assert_eq!(
        boundary["entries"][0]["byte_end"],
        MAX_FILE_LITERAL_NEEDLE_BYTES
    );
    let over_needle = format!("{}c", "a".repeat(MAX_FILE_LITERAL_NEEDLE_BYTES));
    let (status, body) = get(
        &app,
        &find_uri(&snapshot, "src/needle_4096.txt", &over_needle, None),
    )
    .await;
    assert_error(
        status,
        &body,
        StatusCode::BAD_REQUEST,
        "bad_request",
        "4097-byte needle",
    );
    let over_path = "a".repeat(4097);
    let (status, body) = get(&app, &find_uri(&snapshot, &over_path, "x", None)).await;
    assert_error(
        status,
        &body,
        StatusCode::BAD_REQUEST,
        "bad_request",
        "4097-byte path",
    );
    let boundary_path = "a".repeat(4096);
    let (status, body) = get(&app, &find_uri(&snapshot, &boundary_path, "x", None)).await;
    assert_error(
        status,
        &body,
        StatusCode::NOT_FOUND,
        "not_found",
        "4096-byte missing path is a legal literal path",
    );

    // Binary/non-UTF-8 content is a fixed sanitized 409 distinct from no-hit.
    for probe in ["src/probe_binary.txt", "src/probe_encoding.txt"] {
        let (status, body) = get(&app, &find_uri(&snapshot, probe, "needle", None)).await;
        assert_error(
            status,
            &body,
            StatusCode::CONFLICT,
            "file_content_unavailable",
            probe,
        );
        let message = body["error"].as_str().unwrap();
        assert!(!message.contains("probe"), "{message}");
        assert!(!message.contains("src/"), "{message}");
        assert!(!message.contains("SELECT"), "{message}");
        assert!(
            !message.contains(&root.path().display().to_string()),
            "{message}"
        );
        assert!(
            !message.contains(&idx.path().display().to_string()),
            "{message}"
        );
    }

    // Invalid/missing/duplicate/unknown/malformed query parameters -> typed 400.
    let pin_q = query_encode(&snapshot);
    for (uri, label) in [
        (
            "/api/v1/file/find?path=src%2Ftrim.txt&needle=needle".to_string(),
            "missing snapshot_id",
        ),
        (
            "/api/v1/file/find?snapshot_id=&path=src%2Ftrim.txt&needle=needle".to_string(),
            "empty snapshot_id",
        ),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&needle=needle"), "missing path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt"), "missing needle"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=&needle=x"), "empty path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle="), "empty needle"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit="), "empty limit"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit=0"), "limit 0"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit=201"), "limit 201"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit=-1"), "limit -1"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit=abc"), "limit abc"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit=1.0"), "limit float"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&limit=%2B1"), "limit +1"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&offset=1"), "unknown offset"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle&cursor=x"), "unknown cursor"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&path=src%2Ftrim.txt&needle=needle"), "duplicate path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=needle"), "duplicate snapshot_id"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=x&needle=y"), "duplicate needle"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=x&limit=1&limit=2"), "duplicate limit"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=%ZZ&needle=x"), "malformed percent value"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&%ZZ=x&path=src%2Ftrim.txt&needle=x"), "malformed percent key"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=%FF&needle=x"), "invalid utf8 value"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=..%2Fx&needle=x"), "traversal path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=%2Fabs&needle=x"), "absolute path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%5Clong.txt&needle=x"), "backslash path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2F%2Flong.txt&needle=x"), "empty component path"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=a%00b"), "NUL needle"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=a%0Ab"), "LF needle"),
        (format!("/api/v1/file/find?snapshot_id={pin_q}&path=src%2Ftrim.txt&needle=a%0Db"), "CR needle"),
    ] {
        let (status, body) = get(&app, &uri).await;
        assert_error(status, &body, StatusCode::BAD_REQUEST, "bad_request", label);
    }

    // Wrong pin priority over missing/invalid path/needle/limit -> 409.
    for uri in [
        "/api/v1/file/find?snapshot_id=wrong-pin".to_string(),
        "/api/v1/file/find?snapshot_id=wrong-pin&limit=0".to_string(),
        "/api/v1/file/find?snapshot_id=wrong-pin&path=..%2Fx&needle=".to_string(),
        "/api/v1/file/find?snapshot_id=wrong-pin&path=src%2Ftrim.txt&needle=needle&limit=201"
            .to_string(),
    ] {
        let (status, body) = get(&app, &uri).await;
        assert_error(
            status,
            &body,
            StatusCode::CONFLICT,
            "snapshot_mismatch",
            "wrong pin priority",
        );
    }

    // HEAD 405 + Allow: GET with zero query side effects (even malformed);
    // other methods are rejected without writes; GET still matches library.
    for uri in [
        find_uri(&snapshot, "src/trim.txt", "needle", None),
        "/api/v1/file/find?snapshot_id=x&path=%ZZ&limit=0&unknown=1".to_string(),
    ] {
        let (status, headers, body) = request(&app, Method::HEAD, &uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(claim_header(&headers, "allow"), Some("GET"));
        assert!(body.is_empty());
    }
    for method in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        let (status, _headers, body) = request(
            &app,
            method.clone(),
            &find_uri(&snapshot, "src/trim.txt", "needle", None),
        )
        .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert!(
            !String::from_utf8_lossy(&body).contains("entries"),
            "{method}: {body:?}"
        );
    }
    assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "src/trim.txt",
        "needle",
        None,
        "after HEAD/method controls",
    )
    .await;

    // Capabilities advertise endpoint/feature/limits/outcomes and bytes_read
    // semantics; old /file and /search routes still work unchanged.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/find"));
    assert_eq!(caps["features"]["file_literal_find"], true);
    assert_eq!(
        caps["limits"]["file_find_limit_default"],
        DEFAULT_FILE_LITERAL_LIMIT
    );
    assert_eq!(
        caps["limits"]["file_find_limit_max"],
        MAX_FILE_LITERAL_LIMIT
    );
    assert_eq!(
        caps["limits"]["file_find_needle_max_bytes"],
        MAX_FILE_LITERAL_NEEDLE_BYTES
    );
    assert_eq!(caps["limits"]["file_find_path_max_bytes"], 4096);
    assert_eq!(
        caps["limits"]["file_find_scan_budget_bytes"],
        MAX_FILE_LITERAL_SCAN_BYTES
    );
    assert_eq!(caps["file_literal_find"]["enabled"], true);
    assert_eq!(caps["file_literal_find"]["endpoint"], "/api/v1/file/find");
    assert_eq!(caps["file_literal_find"]["limit_default"], 20);
    assert_eq!(caps["file_literal_find"]["limit_max"], 200);
    assert_eq!(caps["file_literal_find"]["needle_max_bytes"], 4096);
    assert_eq!(
        caps["file_literal_find"]["scan_budget_bytes"],
        MAX_FILE_LITERAL_SCAN_BYTES
    );
    assert_eq!(
        caps["file_literal_find"]["outcomes"],
        json!(["complete", "truncated", "budget_exhausted"])
    );
    let bytes_note = caps["file_literal_find"]["bytes_read_note"]
        .as_str()
        .unwrap();
    assert!(bytes_note.contains("logical"), "{bytes_note}");
    assert!(bytes_note.contains("not OS physical I/O"), "{bytes_note}");

    let (status, file_body) = get(
        &app,
        &format!("/api/v1/file?path=src%2Ftrim.txt&snapshot_id={pin_q}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file_body}");
    assert_eq!(file_body["snapshot_id"], snapshot);
    assert_eq!(file_body["path"], "src/trim.txt");
    let (status, search_body) = get(
        &app,
        &format!("/api/v1/search?q=long_needle&snapshot_id={pin_q}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{search_body}");
    assert_eq!(search_body["snapshot_id"], snapshot);
    assert!(!search_body["hits"].as_array().unwrap().is_empty());

    // No request changed CURRENT or created/switched generations.
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    let generations_after: BTreeSet<String> = fs::read_dir(idx.path().join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(generations_after, generations_before);
}

#[tokio::test]
async fn file_find_http_budget_states_are_distinct_and_not_flattened() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    const BUDGET: usize = MAX_FILE_LITERAL_SCAN_BYTES;
    // Exactly 8 MiB (captured): tail marker is found Complete.
    let head = b"head_marker\n";
    let tail = b"\ntail_marker";
    let filler = BUDGET - head.len() - tail.len();
    let mut exact = Vec::with_capacity(BUDGET);
    exact.extend_from_slice(head);
    exact.extend(std::iter::repeat_n(b'a', filler));
    exact.extend_from_slice(tail);
    write(root.path(), "big/exact_8mib.txt", &exact);
    // 8 MiB + 2: a 2-byte UTF-8 character straddles the budget cut; the
    // validated prefix ends before that incomplete character.
    let head2 = b"prefix_marker\n";
    let tail2 = b"tail_beyond";
    let mut over = Vec::with_capacity(BUDGET + 8);
    over.extend_from_slice(head2);
    over.extend(std::iter::repeat_n(b'b', BUDGET - head2.len() - 1));
    over.extend_from_slice("é".as_bytes()); // 2 bytes: one inside budget, one cut
    over.extend_from_slice(tail2);
    assert!(over.len() > BUDGET);
    write(root.path(), "big/over_cut.txt", &over);
    let options = IndexOptions {
        max_file_size: (BUDGET + 4096) as u64,
        ..IndexOptions::new(root.path(), idx.path())
    };
    build_index(&options).unwrap();
    let snapshot = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let pool = SearcherPool::open_generation(idx.path(), &snapshot, 2).unwrap();
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &snapshot).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let exact_tail = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "big/exact_8mib.txt",
        "tail_marker",
        None,
        "8MiB exact complete",
    )
    .await;
    assert_eq!(exact_tail["outcome"], "complete");
    assert_eq!(exact_tail["work"]["bytes_read"], BUDGET);
    assert_eq!(exact_tail["work"]["bytes_scanned"], BUDGET);
    assert_eq!(exact_tail["work"]["scan_budget_bytes"], BUDGET);
    assert_eq!(exact_tail["entries"].as_array().unwrap().len(), 1);

    // Absent needle in the >8MiB file: explicit budget_exhausted with empty
    // entries (NOT a no-match complete).
    let empty_partial = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "big/over_cut.txt",
        "zz_not_present",
        None,
        "over-budget empty partial",
    )
    .await;
    assert_eq!(empty_partial["outcome"], "budget_exhausted");
    assert!(empty_partial["entries"].as_array().unwrap().is_empty());
    assert_eq!(empty_partial["work"]["bytes_read"], BUDGET - 1);
    assert_eq!(empty_partial["work"]["bytes_scanned"], BUDGET - 1);
    assert_eq!(empty_partial["work"]["scan_budget_bytes"], BUDGET);

    // Prefix marker is returned with partial budget_exhausted (not complete);
    // tail beyond the budget is not observed; K+1 within the budget proves
    // truncated.
    let prefix_partial = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "big/over_cut.txt",
        "prefix_marker",
        None,
        "over-budget prefix partial",
    )
    .await;
    assert_eq!(prefix_partial["outcome"], "budget_exhausted");
    assert_eq!(prefix_partial["entries"].as_array().unwrap().len(), 1);
    assert_eq!(prefix_partial["entries"][0]["line"], 0);
    assert_eq!(prefix_partial["entries"][0]["character"], 0);
    let beyond = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "big/over_cut.txt",
        "tail_beyond",
        None,
        "over-budget tail invisible",
    )
    .await;
    assert_eq!(beyond["outcome"], "budget_exhausted");
    assert!(beyond["entries"].as_array().unwrap().is_empty());
    let truncated = assert_http_matches_library(
        &app,
        &searcher,
        &snapshot,
        "big/over_cut.txt",
        "b",
        Some(1),
        "over-budget K+1 truncated",
    )
    .await;
    assert_eq!(truncated["outcome"], "truncated");
    assert_eq!(truncated["entries"].as_array().unwrap().len(), 1);
    assert_eq!(truncated["work"]["matches_seen"], 2);
    // Client cannot raise the fixed 8 MiB budget with any extra parameter.
    let (status, body) = get(
        &app,
        &format!(
            "/api/v1/file/find?snapshot_id={}&path=big%2Fover_cut.txt&needle=tail_beyond&budget=999999999",
            query_encode(&snapshot)
        ),
    )
    .await;
    assert_error(
        status,
        &body,
        StatusCode::BAD_REQUEST,
        "bad_request",
        "budget override param rejected",
    );
}
