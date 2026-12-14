use std::fs;
use std::process::Command;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("a.c"),
        "int alpha(void) { return 0; }\r\n// 😀 needle\r\nneedle\r\n",
    )
    .unwrap();
    let idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    (root, idx, snapshot)
}

#[tokio::test]
async fn cli_json_search_is_field_equal_to_http() {
    let (_root, idx, snapshot) = fixture();
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let uri = format!("/api/v1/search?q=needle&limit=2&offset=0&snapshot_id={snapshot}");
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let http: Value = serde_json::from_slice(&body).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--limit",
            "2",
            "--offset",
            "0",
            "--snapshot",
            &snapshot,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cli["snapshot_id"], snapshot);
    assert_eq!(cli, http, "CLI and HTTP JSON must be field-equal");
}

#[test]
fn cli_json_rejects_a_different_snapshot_on_stderr() {
    let (_root, idx, _snapshot) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--snapshot",
            "gen-wrong",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "errors must not print JSON");
    assert!(String::from_utf8_lossy(&out.stderr).contains("snapshot mismatch"));
}

#[test]
fn cli_json_rejects_a_symbol_filter_with_nonzero_exit() {
    let (_root, idx, _snapshot) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle sym:main",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("sym:"));
}
