//! HTTP tests for the opt-in raw path-prefix keyset cursor (#74).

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

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn encode_component(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn prefix_uri(
    prefix: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
    snapshot: Option<&str>,
) -> String {
    let mut uri = format!("/api/v1/files/prefix?prefix={}", encode_component(prefix));
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", encode_component(cursor)));
    }
    if let Some(snapshot) = snapshot {
        uri.push_str(&format!("&snapshot_id={}", encode_component(snapshot)));
    }
    uri
}

fn paths(response: &Value) -> Vec<String> {
    response["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_string())
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(raw: &str) -> Vec<u8> {
    (0..raw.len() / 2)
        .map(|index| u8::from_str_radix(&raw[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

fn assert_work(response: &Value, limit: usize) {
    let work = &response["work"];
    assert_eq!(work["metadata_rows_read"], 0, "{response}");
    assert_eq!(
        work["paths_accessed"].as_u64().unwrap(),
        work["binary_search_probes"].as_u64().unwrap()
            + work["sequential_paths_checked"].as_u64().unwrap(),
        "{response}"
    );
    assert!(
        work["sequential_paths_checked"].as_u64().unwrap() <= (limit + 1) as u64,
        "{response}"
    );
    assert_eq!(
        work["entries_returned"].as_u64().unwrap(),
        response["files"].as_array().unwrap().len() as u64,
        "{response}"
    );
}

#[tokio::test]
async fn files_prefix_cursor_matches_independent_oracle_and_legacy_substring_stays() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let corpus = [
        ("src/alpha.c", "int alpha(void) { return 1; }\n"),
        ("src/alphabet.c", "int alphabet(void) { return 2; }\n"),
        (
            "vendor/src/alpha.c",
            "int vendor_alpha(void) { return 3; }\n",
        ),
        ("src/中文.c", "int zh(void) { return 4; }\n"),
        ("src/dup.c", "int dup_src(void) { return 5; }\n"),
        ("vendor/src/dup.c", "int dup_vendor(void) { return 6; }\n"),
        ("ab/file.c", "int ab(void) { return 7; }\n"),
        ("src/note.txt", "note\n"),
    ];
    for (path, content) in corpus {
        write(root.path(), path, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let all_paths: Vec<String> = {
        let mut all: Vec<String> = corpus.iter().map(|(path, _)| path.to_string()).collect();
        all.sort();
        all
    };
    let oracle = |prefix: &str| -> Vec<String> {
        all_paths
            .iter()
            .filter(|path| path.starts_with(prefix))
            .cloned()
            .collect()
    };

    // prefix "src/al", limit=1: only src/alpha.c, src/alphabet.c; vendor
    // substring hit must NOT be included by raw prefix, and the tail page is
    // stable with next_cursor=null/truncated=false/complete=true.
    let expected = oracle("src/al");
    assert_eq!(expected, vec!["src/alpha.c", "src/alphabet.c"]);
    let (status, page1) = get(&app, &prefix_uri("src/al", Some(1), None, Some(&snapshot))).await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(paths(&page1), vec!["src/alpha.c"]);
    assert_eq!(page1["prefix"], "src/al");
    assert_eq!(page1["snapshot_id"], snapshot.as_str());
    assert_eq!(page1["truncated"], true);
    assert_eq!(page1["complete"], false);
    assert_work(&page1, 1);
    let cursor = page1["next_cursor"].as_str().unwrap().to_string();
    let (status, page2) = get(
        &app,
        &prefix_uri("src/al", Some(1), Some(&cursor), Some(&snapshot)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(paths(&page2), vec!["src/alphabet.c"]);
    assert_eq!(page2["truncated"], false);
    assert_eq!(page2["complete"], true);
    assert!(page2["next_cursor"].is_null());
    assert_work(&page2, 1);
    assert_eq!(
        [paths(&page1), paths(&page2)].concat(),
        expected,
        "pages must match the independent oracle with no duplicates/loss"
    );
    // Repeating the terminal cursor is deterministic and does not silently
    // restart from the first page.
    let (status, tail_again) = get(
        &app,
        &prefix_uri("src/al", Some(1), Some(&cursor), Some(&snapshot)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tail_again}");
    assert_eq!(paths(&tail_again), vec!["src/alphabet.c"]);
    assert!(tail_again["next_cursor"].is_null());

    // Raw-prefix semantics: "a" matches "ab/file.c" (not a directory boundary).
    let (status, raw) = get(&app, &prefix_uri("a", Some(10), None, None)).await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert_eq!(paths(&raw), vec!["ab/file.c"]);

    // Unicode prefix.
    let (status, unicode) = get(&app, &prefix_uri("src/中", Some(10), None, None)).await;
    assert_eq!(status, StatusCode::OK, "{unicode}");
    assert_eq!(paths(&unicode), vec!["src/中文.c"]);

    // Empty prefix = all paths in ascending order; duplicate basenames are
    // distinct entries and paginate without loss/dup (last_path check must
    // accept any non-empty path when prefix is empty).
    let mut cursor: Option<String> = None;
    let mut empty_prefix_collected = Vec::new();
    let mut pages = 0usize;
    loop {
        let (status, page) = get(&app, &prefix_uri("", Some(2), cursor.as_deref(), None)).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["prefix"], "");
        assert_eq!(page["truncated"], page["next_cursor"].is_string(), "{page}");
        assert_eq!(page["complete"], page["next_cursor"].is_null(), "{page}");
        assert_work(&page, 2);
        empty_prefix_collected.extend(paths(&page));
        cursor = page["next_cursor"].as_str().map(str::to_string);
        pages += 1;
        if cursor.is_none() {
            break;
        }
        assert!(pages < 20, "empty-prefix cursor did not terminate");
    }
    assert_eq!(empty_prefix_collected, all_paths);
    assert!(empty_prefix_collected.contains(&"src/dup.c".to_string()));
    assert!(empty_prefix_collected.contains(&"vendor/src/dup.c".to_string()));
    assert_eq!(pages, 4);

    // Unknown prefix => empty result, terminal page, no cursor.
    let (status, unknown) = get(&app, &prefix_uri("no-such-prefix/", Some(5), None, None)).await;
    assert_eq!(status, StatusCode::OK, "{unknown}");
    assert_eq!(unknown["files"], json!([]));
    assert!(unknown["next_cursor"].is_null());
    assert_eq!(unknown["truncated"], false);
    assert_eq!(unknown["complete"], true);
    assert_eq!(unknown["work"]["entries_returned"], 0);
    assert_eq!(unknown["work"]["metadata_rows_read"], 0);

    // Legacy /api/v1/files substring behavior/shape is unchanged: vendor path
    // is still found by substring "src/al"; no next_cursor/work fields.
    let (status, legacy) = get(
        &app,
        &format!("/api/v1/files?path=src/al&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    let legacy_paths = paths(&legacy);
    assert!(
        legacy_paths.contains(&"vendor/src/alpha.c".to_string()),
        "{legacy}"
    );
    assert!(
        legacy_paths.contains(&"src/alpha.c".to_string()),
        "{legacy}"
    );
    assert!(
        legacy_paths.contains(&"src/alphabet.c".to_string()),
        "{legacy}"
    );
    assert!(legacy.get("next_cursor").is_none(), "{legacy}");
    assert!(legacy.get("work").is_none(), "{legacy}");
    assert!(legacy.get("next_offset").is_some(), "{legacy}");
    assert!(legacy.get("complete").is_some(), "{legacy}");
}

#[tokio::test]
async fn files_prefix_cursor_deep_http_pages_report_bounded_seek_and_zero_metadata_rows() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let mut expected = Vec::new();
    for index in 0..300 {
        let path = if index < 50 {
            format!("app/f{index:03}.c")
        } else {
            format!("unrelated/d{:02}/f{index:03}.c", index / 100)
        };
        if index < 50 {
            expected.push(path.clone());
        }
        write(
            root.path(),
            &path,
            &format!("int fn_{index}(void) {{ return {index}; }}\n"),
        );
    }
    expected.sort();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let mut cursor: Option<String> = None;
    let mut collected = Vec::new();
    let mut works = Vec::new();
    let mut pages = 0usize;
    loop {
        let (status, page) = get(&app, &prefix_uri("app/", Some(5), cursor.as_deref(), None)).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_work(&page, 5);
        let work = page["work"].clone();
        assert_eq!(work["metadata_rows_read"], 0, "{page}");
        assert!(
            work["binary_search_probes"].as_u64().unwrap() <= 9,
            "log2(300+1) ceiling: {work}"
        );
        works.push(work);
        collected.extend(paths(&page));
        cursor = page["next_cursor"].as_str().map(str::to_string);
        pages += 1;
        if cursor.is_none() {
            break;
        }
        assert!(pages < 20, "deep HTTP prefix cursor did not terminate");
    }
    assert_eq!(pages, 10);
    assert_eq!(collected, expected);
    let early = &works[0];
    let deep = &works[pages - 1];
    assert_eq!(early["sequential_paths_checked"], 6);
    assert_eq!(deep["sequential_paths_checked"], 6);
    assert!(
        deep["paths_accessed"].as_u64().unwrap() <= early["paths_accessed"].as_u64().unwrap() + 2,
        "deep page seek must remain O(log F + limit): early={early} deep={deep}"
    );
    assert!(works.iter().all(|work| work["metadata_rows_read"] == 0));
}

#[tokio::test]
async fn files_prefix_cursor_binds_old_pin_prefix_and_rejects_mismatches() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/keep.c", "int keep(void) { return 0; }\n");
    write(root.path(), "a/old.c", "int old(void) { return 1; }\n");
    write(root.path(), "a/z.c", "int z(void) { return 2; }\n");
    write(root.path(), "b/keep.c", "int keep_b(void) { return 3; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let old_pool = SearcherPool::open(idx.path(), 1).unwrap();
    let gen_a = old_pool.snapshot_id().to_string();
    let old_app = xref_server::router_with_workers(old_pool, None, 1, Vec::new());

    let (status, first) = get(&old_app, &prefix_uri("a/", Some(1), None, Some(&gen_a))).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(paths(&first), vec!["a/keep.c"]);
    let old_cursor = first["next_cursor"].as_str().unwrap().to_string();

    // Publish a new generation with rename + new file; new sorted order differs.
    fs::rename(root.path().join("a/old.c"), root.path().join("a/new.c")).unwrap();
    write(root.path(), "a/aa.c", "int aa(void) { return 4; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let new_pool = SearcherPool::open(idx.path(), 1).unwrap();
    let gen_b = new_pool.snapshot_id().to_string();
    assert_ne!(gen_a, gen_b);
    let new_app = xref_server::router_with_workers(new_pool, None, 1, Vec::new());

    // The old pinned snapshot keeps serving the old result using the cursor
    // actually emitted by the server (old a/old.c still appears, new aa/new do not).
    let mut cursor = Some(old_cursor.clone());
    let mut old_collected = vec!["a/keep.c".to_string()];
    let mut pages = 1usize;
    while let Some(c) = cursor {
        let (status, page) =
            get(&old_app, &prefix_uri("a/", Some(1), Some(&c), Some(&gen_a))).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        old_collected.extend(paths(&page));
        cursor = page["next_cursor"].as_str().map(str::to_string);
        pages += 1;
        assert!(pages < 10, "old pin cursor did not terminate");
    }
    assert_eq!(old_collected, vec!["a/keep.c", "a/old.c", "a/z.c"]);

    // New loaded generation with the old cursor (no request pin): typed 409,
    // never silently restarted on the new generation.
    let (status, new_with_old_cursor) = get(
        &new_app,
        &prefix_uri("a/", Some(1), Some(&old_cursor), None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{new_with_old_cursor}");
    assert_eq!(new_with_old_cursor["code"], "snapshot_mismatch");

    // New pin + old cursor or old pin on new server: explicit 409.
    for snapshot in [Some(gen_b.as_str()), Some(gen_a.as_str())] {
        let (status, mismatch) = get(
            &new_app,
            &prefix_uri("a/", Some(1), Some(&old_cursor), snapshot),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{mismatch}");
        assert_eq!(mismatch["code"], "snapshot_mismatch");
    }

    // Same pin + wrong prefix: typed 409 cursor_prefix_mismatch.
    let (status, wrong_prefix) = get(
        &old_app,
        &prefix_uri("b/", Some(1), Some(&old_cursor), Some(&gen_a)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{wrong_prefix}");
    assert_eq!(wrong_prefix["code"], "cursor_prefix_mismatch");

    // Malformed / non-hex cursors are 400 invalid_cursor; unsupported version
    // is 400 unsupported_cursor_version; inconsistent last_path is invalid.
    for bad in ["deadbeef", "zz", ""] {
        let (status, invalid) = get(
            &old_app,
            &prefix_uri("a/", Some(1), Some(bad), Some(&gen_a)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}: {invalid}");
        assert_eq!(invalid["code"], "invalid_cursor", "{bad:?}: {invalid}");
    }
    let mut cursor_value: Value =
        serde_json::from_slice(&hex_decode(&old_cursor)).expect("cursor JSON");
    cursor_value["v"] = json!(999);
    let bad_version = hex_encode(&serde_json::to_vec(&cursor_value).unwrap());
    let (status, version_error) = get(
        &old_app,
        &prefix_uri("a/", Some(1), Some(&bad_version), Some(&gen_a)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{version_error}");
    assert_eq!(version_error["code"], "unsupported_cursor_version");

    let mut wrong_last: Value = serde_json::from_slice(&hex_decode(&old_cursor)).unwrap();
    wrong_last["last_path"] = json!("b/keep.c");
    let bad_last = hex_encode(&serde_json::to_vec(&wrong_last).unwrap());
    let (status, last_error) = get(
        &old_app,
        &prefix_uri("a/", Some(1), Some(&bad_last), Some(&gen_a)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{last_error}");
    assert_eq!(last_error["code"], "invalid_cursor");

    for bad_limit in [0usize, 101] {
        let (status, limit_error) = get(
            &old_app,
            &prefix_uri("a/", Some(bad_limit), None, Some(&gen_a)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{limit_error}");
        assert_eq!(limit_error["code"], "bad_request");
    }
    let long_prefix = "x".repeat(4097);
    let (status, long_error) = get(&old_app, &prefix_uri(&long_prefix, Some(1), None, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{long_error}");
    assert_eq!(long_error["code"], "bad_request");
}
