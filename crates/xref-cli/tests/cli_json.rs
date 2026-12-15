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
    assert_eq!(http["hits"].as_array().unwrap().len(), 2);
    assert_eq!(http["next_offset"], Value::Null);
    assert_eq!(http["complete"], true);
}

#[tokio::test]
async fn cli_json_pages_are_field_equal_to_http_and_do_not_repeat() {
    let (_root, idx, snapshot) = fixture();
    let cli = |offset: usize| {
        let out = Command::new(env!("CARGO_BIN_EXE_xref"))
            .args([
                "search",
                "needle",
                "-i",
                idx.path().to_str().unwrap(),
                "--json",
                "--limit",
                "1",
                "--offset",
                &offset.to_string(),
                "--snapshot",
                &snapshot,
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let http = |offset: usize| {
        let app = app.clone();
        let snapshot = snapshot.clone();
        async move {
            let uri =
                format!("/api/v1/search?q=needle&limit=1&offset={offset}&snapshot_id={snapshot}");
            let response = app
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&body).unwrap()
        }
    };

    let first_cli = cli(0);
    let first_http = http(0).await;
    assert_eq!(first_cli, first_http);
    let first = &first_cli["hits"][0];
    assert_eq!(first["start_line"], 1);
    assert_eq!(first["start_character"], 6, "// + space + emoji(2) + space");
    assert_eq!(first_cli["next_offset"], 1);
    assert_eq!(first_cli["complete"], false);

    let last_cli = cli(1);
    let last_http = http(1).await;
    assert_eq!(last_cli, last_http);
    let last = &last_cli["hits"][0];
    assert_eq!(last["start_line"], 2);
    assert_eq!(last["start_character"], 0);
    assert_eq!(last_cli["next_offset"], Value::Null);
    assert_eq!(last_cli["complete"], true);
    assert_ne!(
        (
            first["start_line"].clone(),
            first["start_character"].clone()
        ),
        (last["start_line"].clone(), last["start_character"].clone())
    );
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

#[tokio::test]
async fn typescript_language_family_filter_is_equal_over_cli_and_http() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.ts"), "export const a = \"needle\";\n").unwrap();
    fs::write(root.path().join("b.tsx"), "export const b = \"needle\";\n").unwrap();
    let idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = SearcherPool::open(idx.path(), 1)
        .unwrap()
        .snapshot_id()
        .to_string();

    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let uri = format!("/api/v1/search?q=needle%20lang:typescript&snapshot_id={snapshot}");
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let http: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(http["hits"].as_array().unwrap().len(), 2);
    assert_eq!(http["complete"], true);

    let cli = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle lang:typescript",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--snapshot",
            &snapshot,
        ])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&cli.stdout).unwrap(), http);

    for (query, want_path) in [
        ("needle%20lang:tsx", "b.tsx"),
        ("needle%20lang:plain-ts", "a.ts"),
    ] {
        let uri = format!("/api/v1/search?q={query}&snapshot_id={snapshot}");
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&body).unwrap();
        let hits = v["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{v}");
        assert_eq!(hits[0]["path"], want_path);
    }
}
