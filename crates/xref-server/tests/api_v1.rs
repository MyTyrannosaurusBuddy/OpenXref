//! HTTP contract tests for `/api/v1`.

use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

struct Fixture {
    _root: tempfile::TempDir,
    _idx: tempfile::TempDir,
    app: axum::Router,
    snapshot: String,
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in files {
        write(root.path(), rel, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let snapshot = searcher.snapshot_id().to_string();
    let app = xref_server::router(searcher, None);
    Fixture {
        _root: root,
        _idx: idx,
        app,
        snapshot,
    }
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

#[tokio::test]
async fn stats_reports_the_snapshot() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, v) = get(&f.app, "/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["snapshot_id"], f.snapshot);
    assert_eq!(v["files"], 1);
}

#[tokio::test]
async fn search_reports_utf16_positions() {
    // Line 2 contains CJK (1 unit each) and an emoji (2 units).
    let f = fixture(&[("a.txt", "first\n中x😀 end\n")]);
    let (s, v) = get(&f.app, "/api/v1/search?q=end").await;
    assert_eq!(s, StatusCode::OK);
    let hit = &v["hits"][0];
    assert_eq!(hit["path"], "a.txt");
    assert_eq!(hit["start_line"], 1);
    // 中(1) x(1) 😀(2) space(1) => "end" starts at UTF-16 column 5.
    assert_eq!(hit["start_character"], 5);
    assert_eq!(hit["end_character"], 8);
}

#[tokio::test]
async fn search_pagination_is_a_stable_prefix() {
    let f = fixture(&[("a.txt", "x1\nx2\nx3\n")]);
    let (_, p0) = get(&f.app, "/api/v1/search?q=x&limit=1").await;
    let (_, p1) = get(&f.app, "/api/v1/search?q=x&limit=1&offset=1").await;
    let (_, p2) = get(&f.app, "/api/v1/search?q=x&limit=1&offset=2").await;
    assert_eq!(p0["hits"][0]["start_line"], 0);
    assert_eq!(p1["hits"][0]["start_line"], 1);
    assert_eq!(p2["hits"][0]["start_line"], 2);
    assert_eq!(p0["next_offset"], 1);
    assert_eq!(p0["complete"], false);
    assert_eq!(p2["complete"], true);
    assert_eq!(p2["next_offset"], Value::Null);
}

#[tokio::test]
async fn search_exact_limit_is_complete() {
    let f = fixture(&[("a.txt", "x1\nx2\n")]);
    let (_, exact) = get(&f.app, "/api/v1/search?q=x&limit=2").await;
    assert_eq!(exact["complete"], true);
    assert_eq!(exact["truncated"], false);
    let (_, over) = get(&f.app, "/api/v1/search?q=x&limit=1").await;
    assert_eq!(over["complete"], false);
    assert_eq!(over["truncated"], true);
}

#[tokio::test]
async fn wrong_snapshot_is_a_conflict() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, _) = get(&f.app, "/api/v1/stats?snapshot_id=gen-nope").await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = get(
        &f.app,
        &format!("/api/v1/search?q=hello&snapshot_id={}", f.snapshot),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn file_output_is_bounded() {
    let content: String = (0..100).map(|i| format!("line{i}\n")).collect();
    let f = fixture(&[("a.txt", &content)]);
    let (_, v) = get(&f.app, "/api/v1/file?path=a.txt&start_line=10&end_line=15").await;
    assert_eq!(v["start_line"], 10);
    assert_eq!(v["end_line"], 15);
    assert_eq!(v["lines"].as_array().unwrap().len(), 5);
    assert_eq!(v["lines"][0], "line10");
    // Unbounded requests are capped.
    let (_, v) = get(&f.app, "/api/v1/file?path=a.txt").await;
    assert!(v["lines"].as_array().unwrap().len() <= 2000);
    // Unknown paths are 404.
    let (s, _) = get(&f.app, "/api/v1/file?path=nope.txt").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tree_is_lazy_and_bounded() {
    let f = fixture(&[("a/b/c/d.txt", "x\n")]);
    let (_, v) = get(&f.app, "/api/v1/tree").await;
    assert!(v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["path"] == "a" && e["dir"] == true));
    let (_, v) = get(&f.app, "/api/v1/tree?path=a&depth=99").await;
    let entries = v["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["path"] == "a/b/c/d.txt"));
}

#[tokio::test]
async fn xref_ambiguous_has_no_embedded_refs() {
    let src = "class Over {\n  int f(int x) { return x; }\n  int f(String y) { return y.length(); }\n  int g() { return f(1); }\n}\n";
    let f = fixture(&[("Over.java", src)]);
    // The call `f(1)` is on line 4 (0-based 3); find its character offset.
    let line = "  int g() { return f(1); }";
    let ch = line.find("f(1)").unwrap();
    let (s, v) = get(
        &f.app,
        &format!("/api/v1/xref?path=Over.java&line=3&character={ch}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["status"], "ambiguous");
    assert!(v["targets"].as_array().unwrap().len() >= 2);
    assert!(v["references"].as_array().unwrap().is_empty());
    assert_eq!(v["refs_for"], Value::Null);
}

#[tokio::test]
async fn symbols_and_refs_paginate() {
    let f = fixture(&[(
        "a.c",
        "int alpha(void) { return 0; }\nint beta(void) { return alpha(); }\n",
    )]);
    let (_, v) = get(&f.app, "/api/v1/symbols?name=a&limit=1").await;
    assert_eq!(v["symbols"].as_array().unwrap().len(), 1);
    assert!(v["next_offset"].as_u64().is_some());
    let sym = v["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (s, v) = get(&f.app, &format!("/api/v1/refs?symbol_id={sym}&limit=1")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["references"].is_array());
    assert!(v["complete"].is_boolean());
}
