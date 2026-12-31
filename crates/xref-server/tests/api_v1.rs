//! HTTP contract tests for `/api/v1`.

use std::fs;
use std::path::Path;
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};
use xref_index::store::Store;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

fn index_db_path(idx: &Path) -> std::path::PathBuf {
    let current = fs::read_to_string(idx.join("CURRENT")).unwrap();
    idx.join("generations")
        .join(current.trim())
        .join("index.sqlite")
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
    let pool = SearcherPool::open(idx.path(), 4).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    Fixture {
        _root: root,
        _idx: idx,
        app,
        snapshot,
    }
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, _content_type, v) = get_with_content_type(app, uri).await;
    (status, v)
}

async fn get_with_content_type(
    app: &axum::Router,
    uri: &str,
) -> (StatusCode, Option<String>, Value) {
    let (status, bytes, content_type) = get_raw(app, uri).await;
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, content_type, v)
}

async fn get_raw(app: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>, Option<String>) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes, content_type)
}

async fn post_json_raw(app: &axum::Router, uri: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    post_raw_with_content_type(app, uri, Some("application/json"), body).await
}

async fn post_raw_with_content_type(
    app: &axum::Router,
    uri: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method("POST").uri(uri);
    if let Some(content_type) = content_type {
        builder = builder.header(axum::http::header::CONTENT_TYPE, content_type);
    }
    let res = app
        .clone()
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

async fn post_json(app: &axum::Router, uri: &str, body: &Value) -> (StatusCode, Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let (status, raw) = post_json_raw(app, uri, bytes).await;
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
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

#[tokio::test]
async fn stats_reports_the_snapshot() {
    let f = fixture(&[("a.c", "int f(void) { return 0; }\n")]);
    let (s, v) = get(&f.app, "/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["snapshot_id"], f.snapshot);
    assert_eq!(v["files"], 1);
    assert!(v["build"]["commit"].is_string());
    assert_eq!(
        v["build"]["index_format"],
        xref_index::pipeline::INDEX_FORMAT as u64
    );
    assert_eq!(
        v["languages"],
        serde_json::json!([{ "id": "c", "files": 1 }])
    );
    // No SCIP import yet: every snapshot file is uncovered, none skipped.
    assert_eq!(v["coverage"]["uncovered_snapshot_files"], 1);
    assert_eq!(v["coverage"]["skipped_scip_documents"], 0);
    assert!(v["coverage"]["by_origin"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn stats_default_head_query_pin_and_closed_shape() {
    let f = fixture(&[("a.c", "int f(void) { return 0; }\n"), ("b.txt", "hello\n")]);
    let (status, body, content_type) = get_raw(&f.app, "/api/v1/stats").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("application/json"));
    let stats: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(stats["snapshot_id"], f.snapshot);
    assert_eq!(stats["generation"], f.snapshot);
    assert_eq!(stats["files"], 2);
    assert_eq!(stats["indexed_files"], 2);
    assert_eq!(stats["symbols"], 1);
    assert_eq!(stats["refs"], 0);
    assert_eq!(
        stats["languages"],
        serde_json::json!([
            {"id": "c", "files": 1},
            {"id": "other", "files": 1}
        ])
    );
    assert_eq!(
        stats
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "build",
            "coverage",
            "files",
            "generation",
            "indexed_files",
            "languages",
            "refs",
            "snapshot_id",
            "symbols"
        ]
    );
    assert_eq!(
        stats["build"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["commit", "dirty", "index_format", "version"]
    );
    assert_eq!(
        stats["build"]["index_format"],
        xref_index::pipeline::INDEX_FORMAT as u64
    );
    assert!(stats["build"]["commit"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert!(stats["build"]["dirty"]
        .as_str()
        .is_some_and(|s| matches!(s, "true" | "false" | "unknown")));
    assert_eq!(
        stats["coverage"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "active_origin",
            "by_origin",
            "skipped_scip_documents",
            "uncovered_snapshot_files"
        ]
    );
    assert_eq!(stats["coverage"]["active_origin"], Value::Null);
    assert_eq!(stats["coverage"]["uncovered_snapshot_files"], 2);
    assert_eq!(stats["coverage"]["skipped_scip_documents"], 0);
    assert_eq!(stats["coverage"]["by_origin"], serde_json::json!([]));
    assert!(
        !String::from_utf8_lossy(&body).contains(&f._root.path().to_string_lossy().into_owned())
    );

    // Unknown query parameters are ignored; correct pin returns byte-identical
    // payload; only the loaded snapshot is discoverable.
    for target in [
        "/api/v1/stats?future=1&foo=bar".to_string(),
        format!("/api/v1/stats?snapshot_id={}", query_encode(&f.snapshot)),
        format!(
            "/api/v1/stats?snapshot_id={}&future=2",
            query_encode(&f.snapshot)
        ),
    ] {
        let (status, pinned_body, _) = get_raw(&f.app, &target).await;
        assert_eq!(status, StatusCode::OK, "{target}");
        assert_eq!(pinned_body, body, "{target}");
    }
    for (target, expected_code) in [
        (
            "/api/v1/stats?snapshot_id=wrong".to_string(),
            "snapshot_mismatch",
        ),
        (
            "/api/v1/stats?snapshot_id=".to_string(),
            "snapshot_mismatch",
        ),
        (
            format!("/api/v1/stats?snapshot_id=%20{}%20", f.snapshot),
            "snapshot_mismatch",
        ),
        (
            "/api/v1/stats?snapshot_id=%ZZ".to_string(),
            "snapshot_mismatch",
        ),
        (
            format!("/api/v1/stats?snapshot_id={0}&snapshot_id={0}", f.snapshot),
            "bad_request",
        ),
    ] {
        let (status, error_bytes, _) = get_raw(&f.app, &target).await;
        let expected_status = if expected_code == "bad_request" {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::CONFLICT
        };
        assert_eq!(status, expected_status, "{target}");
        let error: Value = serde_json::from_slice(&error_bytes).unwrap();
        assert_eq!(error.as_object().unwrap().len(), 3, "{target}");
        assert_eq!(error["code"], expected_code, "{target}");
        assert_eq!(error["retryable"], false, "{target}");
        assert!(!String::from_utf8_lossy(&error_bytes)
            .contains(&f._root.path().to_string_lossy().into_owned()));
    }

    // GET-only route uses axum default HEAD (200 same headers/length, empty
    // body); other methods are 405.
    let head = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/api/v1/stats")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        head.headers()
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some(body.len().to_string().as_str())
    );
    assert!(head
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    let head_bad = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/api/v1/stats?snapshot_id=wrong")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(head_bad.status(), StatusCode::CONFLICT);
    assert!(head_bad
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
        let response = f
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/api/v1/stats")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
        assert!(response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty());
    }
}

#[tokio::test]
async fn workspace_reports_repository_identity_without_faking_revisions() {
    let f = fixture(&[
        (
            ".repo/manifest.xml",
            r#"<manifest>
                 <project name="platform/a" path="a"/>
                 <project name="platform/b" path="b"/>
               </manifest>"#,
        ),
        ("a/foo.c", "int foo(void) { return 0; }\n"),
        ("b/bar.c", "int bar(void) { return 0; }\n"),
    ]);
    let (s, v) = get(&f.app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["snapshot_id"], f.snapshot);
    let repos = v["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 2, "{v}");
    assert!(repos
        .iter()
        .any(|r| r["name"] == "platform/a" && r["files"] == 1));
    assert!(repos
        .iter()
        .any(|r| r["name"] == "platform/b" && r["files"] == 1));
    assert!(repos.iter().all(|r| r["revision"] == "unknown"));
    assert_eq!(v["source_revision"]["status"], "unknown");
    assert_eq!(v["source_revision"]["kind"], "directory");
    assert!(v["source_revision"]["commit"].is_null());
    assert!(v["source_revision"]["observed_head"].is_null());
    assert!(v["source_revision"]["dirty"].is_null());
    assert!(v["runtime_build"]["commit"].is_string());

    let (s, mismatch) = get(
        &f.app,
        &format!("/api/v1/workspace?snapshot_id={}", "gen-wrong"),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{mismatch}");
    assert_eq!(mismatch["code"], "snapshot_mismatch");
}

fn git_in(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to start: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo(root: &Path) -> String {
    git_in(root, &["init", "-q"]);
    git_in(root, &["config", "user.email", "openxref-test@example.com"]);
    git_in(root, &["config", "user.name", "OpenXref Test"]);
    git_in(root, &["config", "core.autocrlf", "false"]);
    git_in(root, &["config", "commit.gpgsign", "false"]);
    git_in(root, &["add", "."]);
    git_in(root, &["commit", "-q", "-m", "initial"]);
    git_in(root, &["rev-parse", "HEAD"])
}

fn app_for(index: &Path) -> (axum::Router, String) {
    let pool = SearcherPool::open(index, 4).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    (app, snapshot)
}

#[tokio::test]
async fn workspace_reports_clean_git_provenance_immutably_and_legacy_fallback() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    let commit_a = init_git_repo(root.path());
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (app, snapshot) = app_for(idx.path());

    let (s, v) = get(&app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["snapshot_id"], snapshot);
    assert_eq!(v["source_revision"]["schema_version"], 1);
    assert_eq!(v["source_revision"]["kind"], "git");
    assert_eq!(v["source_revision"]["status"], "clean");
    assert_eq!(v["source_revision"]["commit"], commit_a.as_str());
    assert_eq!(v["source_revision"]["observed_head"], commit_a.as_str());
    assert_eq!(v["source_revision"]["dirty"], false);
    assert_eq!(v["source_revision"]["capture"]["matched_head_blobs"], 1);
    assert!(v["source_revision"]["capture"]["source_fingerprint"].is_string());

    let (s, pinned) = get(&app, &format!("/api/v1/workspace?snapshot_id={snapshot}")).await;
    assert_eq!(s, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["source_revision"]["commit"], commit_a.as_str());

    // Switching HEAD after the index/server loaded must not change the old
    // snapshot's provenance.
    write(root.path(), "a.c", "int a(void) { return 2; }\n");
    git_in(root.path(), &["add", "."]);
    git_in(root.path(), &["commit", "-q", "-m", "second"]);
    let commit_b = git_in(root.path(), &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);
    let (s, old) = get(&app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{old}");
    assert_eq!(old["snapshot_id"], snapshot);
    assert_eq!(old["source_revision"]["commit"], commit_a.as_str());

    // Legacy generation manifest without source_revision: readable, explicit
    // unknown, never substitutes builder SHA or live HEAD.
    let manifest_path = idx
        .path()
        .join("generations")
        .join(&snapshot)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("source_revision");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let (legacy_app, legacy_snapshot) = app_for(idx.path());
    assert_eq!(legacy_snapshot, snapshot);
    let (s, legacy) = get(&legacy_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{legacy}");
    assert_eq!(legacy["source_revision"]["status"], "unknown");
    assert_eq!(legacy["source_revision"]["kind"], "unknown");
    assert!(legacy["source_revision"]["commit"].is_null());
    assert!(legacy["source_revision"]["observed_head"].is_null());
    assert!(legacy["source_revision"]["dirty"].is_null());
    assert!(legacy["source_revision"]["reason"]
        .as_str()
        .unwrap()
        .contains("legacy"));

    // Unsupported/future source_revision block also degrades to unknown.
    manifest["source_revision"] = serde_json::json!({ "schema_version": 99 });
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let (bad_app, _) = app_for(idx.path());
    let (s, bad) = get(&bad_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{bad}");
    assert_eq!(bad["source_revision"]["status"], "unknown");
    assert!(bad["source_revision"]["commit"].is_null());
    assert!(bad["source_revision"]["reason"]
        .as_str()
        .unwrap()
        .contains("unsupported"));
}

#[tokio::test]
async fn workspace_reports_dirty_git_provenance_with_untracked_capture() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "tracked.c",
        "int tracked(void) { return 0; }\n",
    );
    let head = init_git_repo(root.path());
    write(
        root.path(),
        "tracked.c",
        "int tracked(void) { return 1; }\n",
    );
    write(
        root.path(),
        "untracked.c",
        "int untracked_fn(void) { return 7; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (app, snapshot) = app_for(idx.path());

    let (s, v) = get(&app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["snapshot_id"], snapshot);
    assert_eq!(v["source_revision"]["status"], "dirty");
    assert_eq!(v["source_revision"]["kind"], "git");
    assert!(v["source_revision"]["commit"].is_null());
    assert_eq!(v["source_revision"]["observed_head"], head.as_str());
    assert_eq!(v["source_revision"]["dirty"], true);
    assert_eq!(
        v["source_revision"]["capture"]["untracked_in_index"][0],
        "untracked.c"
    );
    assert_eq!(
        v["source_revision"]["capture"]["modified_in_index"][0],
        "tracked.c"
    );

    // The untracked file really entered the index and is served from the
    // immutable snapshot.
    let (s, file) = get(&app, "/api/v1/file?path=untracked.c").await;
    assert_eq!(s, StatusCode::OK, "{file}");
    assert!(file["lines"][0].as_str().unwrap().contains("untracked_fn"));

    let (s, pinned) = get(&app, &format!("/api/v1/workspace?snapshot_id={snapshot}")).await;
    assert_eq!(s, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["source_revision"]["status"], "dirty");
}

#[tokio::test]
async fn workspace_publishes_changed_provenance_and_legacy_completion_with_pins() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    let commit_a = init_git_repo(root.path());
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (old_app, old_snapshot) = app_for(idx.path());
    let (s, old_ws) = get(&old_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{old_ws}");
    assert_eq!(old_ws["source_revision"]["commit"], commit_a.as_str());
    assert_eq!(old_ws["snapshot_id"], old_snapshot);

    // Same captured bytes, different HEAD (empty commit). An explicit
    // in-place index must publish B; the old loaded snapshot stays A.
    git_in(
        root.path(),
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    );
    let commit_b = git_in(root.path(), &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);
    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report_b.noop);
    let (new_app, new_snapshot) = app_for(idx.path());
    assert_ne!(old_snapshot, new_snapshot);
    let (s, new_ws) = get(&new_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{new_ws}");
    assert_eq!(new_ws["snapshot_id"], new_snapshot);
    assert_eq!(new_ws["source_revision"]["status"], "clean");
    assert_eq!(new_ws["source_revision"]["commit"], commit_b.as_str());
    let (s, pinned_new) = get(
        &new_app,
        &format!("/api/v1/workspace?snapshot_id={new_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{pinned_new}");
    assert_eq!(pinned_new["source_revision"]["commit"], commit_b.as_str());
    // A new process pinned to the old id is a typed mismatch (loaded state is
    // the new generation), while the already loaded old app keeps A.
    let (s, mismatch) = get(
        &new_app,
        &format!("/api/v1/workspace?snapshot_id={old_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{mismatch}");
    assert_eq!(mismatch["code"], "snapshot_mismatch");
    let (s, still_old) = get(&old_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{still_old}");
    assert_eq!(still_old["source_revision"]["commit"], commit_a.as_str());

    // Old generation remains readable with pinned workspace after switching
    // CURRENT back to it (rollback path).
    fs::write(idx.path().join("CURRENT"), &old_snapshot).unwrap();
    let (rollback_app, rollback_snapshot) = app_for(idx.path());
    assert_eq!(rollback_snapshot, old_snapshot);
    let (s, rollback) = get(
        &rollback_app,
        &format!("/api/v1/workspace?snapshot_id={old_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rollback}");
    assert_eq!(rollback["source_revision"]["commit"], commit_a.as_str());

    // Legacy manifest without provenance: in-place index must publish the
    // captured block instead of no-op; the old generation stays legacy.
    let old_manifest_path = idx
        .path()
        .join("generations")
        .join(&old_snapshot)
        .join("manifest.json");
    let mut legacy_manifest: Value =
        serde_json::from_slice(&fs::read(&old_manifest_path).unwrap()).unwrap();
    legacy_manifest
        .as_object_mut()
        .unwrap()
        .remove("source_revision");
    fs::write(
        &old_manifest_path,
        serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();
    let report_upgrade = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        !report_upgrade.noop,
        "legacy manifest must publish captured provenance on in-place index"
    );
    let (upgraded_app, upgraded_snapshot) = app_for(idx.path());
    assert_ne!(upgraded_snapshot, old_snapshot);
    let (s, upgraded) = get(
        &upgraded_app,
        &format!("/api/v1/workspace?snapshot_id={upgraded_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{upgraded}");
    assert_eq!(upgraded["source_revision"]["status"], "clean");
    assert_eq!(upgraded["source_revision"]["commit"], commit_b.as_str());
    let legacy_on_disk: Value =
        serde_json::from_slice(&fs::read(&old_manifest_path).unwrap()).unwrap();
    assert!(legacy_on_disk.get("source_revision").is_none());
}

#[tokio::test]
async fn workspace_reports_two_mount_provenance_immutably_and_legacy_unknown() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
           </manifest>"#,
    );
    let remote_one = "https://example.invalid/private-one.git";
    let remote_two = "https://example.invalid/private-two.git";

    fn init_mount(root: &Path, branch: &str, content: &str, remote: &str) -> String {
        write(root, "src/same.c", content);
        git_in(root, &["init", "-q"]);
        git_in(root, &["config", "user.email", "openxref-test@example.com"]);
        git_in(root, &["config", "user.name", "OpenXref Test"]);
        git_in(root, &["config", "core.autocrlf", "false"]);
        git_in(root, &["config", "commit.gpgsign", "false"]);
        git_in(
            root,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
        );
        git_in(root, &["remote", "add", "origin", remote]);
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-q", "-m", "initial"]);
        git_in(root, &["rev-parse", "HEAD"])
    }

    let mount_one = root.path().join("mount-one");
    let mount_two = root.path().join("mount-two");
    let commit_one = init_mount(
        &mount_one,
        "actual-one",
        "int same_fn(void) { return 1; }\n",
        remote_one,
    );
    let commit_two = init_mount(
        &mount_two,
        "actual-two",
        "int same_fn(void) { return 2; }\n",
        remote_two,
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (old_app, old_snapshot) = app_for(idx.path());
    let (s, ws) = get(&old_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{ws}");
    let repos = ws["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 2, "{ws}");
    let one = repos.iter().find(|r| r["mount"] == "mount-one").unwrap();
    let two = repos.iter().find(|r| r["mount"] == "mount-two").unwrap();
    assert_eq!(one["name"], "shared/project");
    assert_eq!(two["name"], "shared/project");
    assert_eq!(one["files"], 1);
    assert_eq!(two["files"], 1);
    assert_eq!(one["revision"], commit_one.as_str());
    assert_eq!(two["revision"], commit_two.as_str());
    assert_eq!(one["revision_status"], "clean");
    assert_eq!(two["revision_status"], "clean");
    assert_eq!(one["observed_head"], commit_one.as_str());
    assert_eq!(two["observed_head"], commit_two.as_str());
    assert_eq!(one["dirty"], false);
    assert_eq!(two["dirty"], false);
    assert_eq!(one["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(two["source_revision"]["commit"], commit_two.as_str());
    assert_eq!(one["source_revision"]["capture"]["matched_head_blobs"], 1);
    assert_eq!(two["source_revision"]["capture"]["matched_head_blobs"], 1);

    // No absolute host path, remote URL, or manifest-declared branch leaks.
    let body = serde_json::to_string(&ws).unwrap();
    for forbidden in [
        root.path().to_str().unwrap(),
        mount_one.to_str().unwrap(),
        mount_two.to_str().unwrap(),
        remote_one,
        remote_two,
        "declared/one",
        "declared/two",
    ] {
        assert!(
            !body.contains(forbidden),
            "workspace leaked {forbidden}: {body}"
        );
    }

    // Switching live HEAD after loading must not affect the old snapshot.
    git_in(
        &mount_two,
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    );
    let commit_two_b = git_in(&mount_two, &["rev-parse", "HEAD"]);
    assert_ne!(commit_two, commit_two_b);
    let (s, still_old) = get(&old_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK);
    let two_old = still_old["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == "mount-two")
        .unwrap();
    assert_eq!(two_old["revision"], commit_two.as_str());

    // Explicit in-place rebuild publishes a new generation with mount-two B.
    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report_b.noop);
    let (new_app, new_snapshot) = app_for(idx.path());
    assert_ne!(old_snapshot, new_snapshot);
    let (s, ws_new) = get(&new_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{ws_new}");
    let two_new = ws_new["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == "mount-two")
        .unwrap();
    let one_new = ws_new["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == "mount-one")
        .unwrap();
    assert_eq!(two_new["revision"], commit_two_b.as_str());
    assert_eq!(one_new["revision"], commit_one.as_str());
    let (s, pinned_new) = get(
        &new_app,
        &format!("/api/v1/workspace?snapshot_id={new_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{pinned_new}");
    assert_eq!(
        pinned_new["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mount"] == "mount-two")
            .unwrap()["revision"],
        commit_two_b.as_str()
    );
    // Already loaded old app keeps A; a new process pinned to old id is 409.
    let (s, old_again) = get(&old_app, "/api/v1/workspace?snapshot_id=wrong").await;
    assert_eq!(s, StatusCode::CONFLICT, "{old_again}");
    assert_eq!(old_again["code"], "snapshot_mismatch");
    let (s, old_again) = get(
        &old_app,
        &format!("/api/v1/workspace?snapshot_id={old_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        old_again["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mount"] == "mount-two")
            .unwrap()["revision"],
        commit_two.as_str()
    );

    // Legacy snapshot without workspace_repositories: explicit unknown, never
    // live Git/builder commit; same-name mounts collapse to stored repo_counts.
    let old_manifest_path = idx
        .path()
        .join("generations")
        .join(&old_snapshot)
        .join("manifest.json");
    let mut legacy_manifest: Value =
        serde_json::from_slice(&fs::read(&old_manifest_path).unwrap()).unwrap();
    legacy_manifest
        .as_object_mut()
        .unwrap()
        .remove("workspace_repositories");
    fs::write(
        &old_manifest_path,
        serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();
    fs::write(idx.path().join("CURRENT"), &old_snapshot).unwrap();
    let (legacy_app, legacy_snapshot) = app_for(idx.path());
    assert_eq!(legacy_snapshot, old_snapshot);
    let (s, legacy_ws) = get(
        &legacy_app,
        &format!("/api/v1/workspace?snapshot_id={legacy_snapshot}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{legacy_ws}");
    let legacy_repos = legacy_ws["repositories"].as_array().unwrap();
    assert!(!legacy_repos.is_empty());
    for repo in legacy_repos {
        assert_eq!(repo["revision"], "unknown");
        assert_eq!(repo["revision_status"], "unknown");
        assert!(repo["mount"].is_null());
        assert!(repo["source_revision"]["commit"].is_null());
        assert!(repo["reason"].as_str().unwrap().contains("legacy"));
    }

    // Unsupported manifest metadata also degrades to explicit unknown.
    legacy_manifest["workspace_repositories"] =
        serde_json::json!({"schema_version": 99, "kind": "future"});
    fs::write(
        &old_manifest_path,
        serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();
    let (bad_app, _) = app_for(idx.path());
    let (s, bad_ws) = get(&bad_app, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{bad_ws}");
    for repo in bad_ws["repositories"].as_array().unwrap() {
        assert_eq!(repo["revision"], "unknown");
        assert_eq!(repo["revision_status"], "unknown");
        assert!(repo["reason"].as_str().unwrap().contains("unsupported"));
    }
}

#[tokio::test]
async fn workspace_reports_local_manifest_override_and_matches_manifest_item_by_item() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="project/one" path="mount-one" revision="declared/main-one"/>
             <project name="project/two" path="mount-two" revision="declared/main-two"/>
           </manifest>"#,
    );
    write(
        root.path(),
        ".repo/local_manifests/local.xml",
        r#"<manifest>
             <extend-project name="project/one" revision="local/override-one"/>
           </manifest>"#,
    );
    fn init_mount(root: &Path, branch: &str, content: &str) -> String {
        write(root, "src/same.c", content);
        git_in(root, &["init", "-q"]);
        git_in(root, &["config", "user.email", "openxref-test@example.com"]);
        git_in(root, &["config", "user.name", "OpenXref Test"]);
        git_in(root, &["config", "core.autocrlf", "false"]);
        git_in(root, &["config", "commit.gpgsign", "false"]);
        git_in(
            root,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
        );
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-q", "-m", "initial"]);
        git_in(root, &["rev-parse", "HEAD"])
    }
    let mount_one = root.path().join("mount-one");
    let mount_two = root.path().join("mount-two");
    let commit_one = init_mount(&mount_one, "actual-one", "int one_fn(void) { return 1; }\n");
    let commit_two = init_mount(&mount_two, "actual-two", "int two_fn(void) { return 2; }\n");
    assert_ne!(commit_one, commit_two);

    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (old_app, old_snapshot) = app_for(idx.path());
    let (status, ws) = get(&old_app, "/api/v1/workspace").await;
    assert_eq!(status, StatusCode::OK, "{ws}");
    let repos = ws["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 2, "{ws}");
    let one = repos.iter().find(|r| r["mount"] == "mount-one").unwrap();
    let two = repos.iter().find(|r| r["mount"] == "mount-two").unwrap();
    assert_eq!(
        one["revision_override"],
        serde_json::json!({
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": "local/override-one"
        })
    );
    assert!(two["revision_override"].is_null());
    // Actual mount HEAD remains the only identity; declarations never replace it.
    assert_eq!(one["revision"], commit_one.as_str());
    assert_eq!(one["observed_head"], commit_one.as_str());
    assert_eq!(one["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(one["revision_status"], "clean");
    assert_eq!(two["revision"], commit_two.as_str());
    assert_eq!(two["observed_head"], commit_two.as_str());
    assert_eq!(two["source_revision"]["commit"], commit_two.as_str());
    assert_ne!(
        one["revision_override"]["declared_revision"],
        one["revision"]
    );
    let body = serde_json::to_string(&ws).unwrap();
    for forbidden in ["declared/main-one", "declared/main-two"] {
        assert!(
            !body.contains(forbidden),
            "main manifest declaration leaked into workspace: {body}"
        );
    }

    // HTTP workspace corresponds item-by-item to the immutable generation
    // manifest workspace_repositories entries.
    let manifest_path = idx
        .path()
        .join("generations")
        .join(&old_snapshot)
        .join("manifest.json");
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let manifest_repos = manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    assert_eq!(manifest_repos.len(), repos.len());
    for m in manifest_repos {
        let mount = m["mount"].as_str().unwrap();
        let h = repos.iter().find(|r| r["mount"] == mount).unwrap();
        assert_eq!(h["name"], m["name"]);
        assert_eq!(h["mount"], m["mount"]);
        assert_eq!(h["files"], m["files"]);
        assert_eq!(h["source_revision"], m["source_revision"]);
        assert_eq!(h["revision_override"], m["revision_override"]);
    }

    // Change only the local override declaration; old loaded snapshot stays
    // unchanged and a new generation reflects the new declaration while the
    // actual commit remains the real mount HEAD.
    write(
        root.path(),
        ".repo/local_manifests/local.xml",
        r#"<manifest>
             <extend-project name="project/one" revision="local/override-one-v2"/>
           </manifest>"#,
    );
    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report_b.noop);
    let (new_app, new_snapshot) = app_for(idx.path());
    assert_ne!(old_snapshot, new_snapshot);
    let (status, old_again) = get(&old_app, "/api/v1/workspace").await;
    assert_eq!(status, StatusCode::OK, "{old_again}");
    assert_eq!(
        old_again["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mount"] == "mount-one")
            .unwrap()["revision_override"]["declared_revision"],
        "local/override-one"
    );
    let (status, ws_new) = get(&new_app, "/api/v1/workspace").await;
    assert_eq!(status, StatusCode::OK, "{ws_new}");
    let one_new = ws_new["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == "mount-one")
        .unwrap();
    assert_eq!(
        one_new["revision_override"]["declared_revision"],
        "local/override-one-v2"
    );
    assert_eq!(one_new["revision"], commit_one.as_str());
    assert_eq!(one_new["source_revision"]["commit"], commit_one.as_str());
    let (status, mismatch) = get(
        &new_app,
        &format!("/api/v1/workspace?snapshot_id={old_snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{mismatch}");
    assert_eq!(mismatch["code"], "snapshot_mismatch");
}

#[tokio::test]
async fn snapshots_lists_the_loaded_generation_without_switching_to_it() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, v) = get(&f.app, "/api/v1/snapshots").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["snapshot_id"], f.snapshot);
    assert_eq!(v["loaded_generation"], f.snapshot);
    assert_eq!(v["current_generation"], f.snapshot);
    assert_eq!(v["current_known"], true);
    assert_eq!(v["catalog_complete"], true);
    let snaps = v["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 1, "{v}");
    assert_eq!(snaps[0]["generation"], f.snapshot);
    assert_eq!(snaps[0]["manifest_generation"], f.snapshot);
    assert_eq!(snaps[0]["manifest_matches_directory"], true);
    assert_eq!(snaps[0]["status"], "discovered");
    assert_eq!(snaps[0]["current"], true);
    assert_eq!(snaps[0]["loaded"], true);
    assert_eq!(
        snaps[0]["format"],
        xref_index::pipeline::INDEX_FORMAT as u64
    );
    assert_eq!(snaps[0]["format_compatible"], true);
}

#[tokio::test]
async fn snapshots_catalog_reports_synthetic_published_generation_and_broken_manifest() {
    // B is a synthetic catalog state (copied manifest + hand-written CURRENT),
    // not a real second build/publish. Real multi-generation build/read is
    // covered by the index e2e tests.
    let f = fixture(&[("a.txt", "hello\n")]);
    let idx = f._idx.path();
    let gen_a = f.snapshot.clone();
    let gen_b = "gen-test-newer";
    let dir_b = idx.join("generations").join(gen_b);
    fs::create_dir_all(&dir_b).unwrap();
    let manifest_a: Value = serde_json::from_slice(
        &fs::read(idx.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
    )
    .unwrap();
    let mut manifest_b = manifest_a.clone();
    manifest_b["generation"] = Value::String(gen_b.to_string());
    manifest_b["created_ms"] = Value::from(manifest_a["created_ms"].as_i64().unwrap() + 1);
    fs::write(
        dir_b.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest_b).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(idx.join("generations").join("gen-broken")).unwrap();
    fs::write(
        idx.join("generations")
            .join("gen-broken")
            .join("manifest.json"),
        b"{not json",
    )
    .unwrap();
    fs::write(idx.join("CURRENT"), format!("{gen_b}\n")).unwrap();

    let (s, v) = get(&f.app, "/api/v1/snapshots").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["loaded_generation"], gen_a);
    assert_eq!(v["current_generation"], gen_b);
    assert_eq!(v["current_known"], true);
    assert_eq!(
        v["catalog_complete"], false,
        "broken manifest must be visible"
    );
    let snaps = v["snapshots"].as_array().unwrap();
    assert!(snaps
        .iter()
        .any(|x| x["generation"] == gen_a && x["loaded"] == true && x["current"] == false));
    assert!(snaps
        .iter()
        .any(|x| x["generation"] == gen_b && x["current"] == true && x["loaded"] == false));
    assert!(!snaps.iter().any(|x| x["generation"] == "gen-broken"));

    fs::remove_file(idx.join("CURRENT")).unwrap();
    let (s, v) = get(&f.app, "/api/v1/snapshots").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["current_known"], false);
    assert_eq!(v["loaded_generation"], gen_a);
}

#[tokio::test]
async fn line_ranges_reject_overflow_and_unsupported_origin_filters() {
    let f = fixture(&[("a.txt", "hello\nworld\n")]);
    let max = usize::MAX;
    let mut uris = vec![
        format!("/api/v1/file?path=a.txt&start_line={max}"),
        format!("/api/v1/file?path=a.txt&start_line={max}&end_line=1"),
        format!("/api/v1/xref/spans?path=a.txt&start_line={max}&end_line={max}"),
    ];
    uris.push("/api/v1/file?path=a.txt&start_line=1&end_line=0".to_string());
    uris.push("/api/v1/xref/spans?path=a.txt&start_line=1&end_line=0".to_string());
    for uri in uris {
        let (s, v) = get(&f.app, &uri).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {v}");
        assert_eq!(v["code"], "bad_request");
    }
    let (s, v) = get(&f.app, "/api/v1/file?path=a.txt&start_line=0&end_line=0").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["lines"].as_array().unwrap().len(), 0);
    assert_eq!(v["total_lines"], 3);

    let (s, v) = get(&f.app, "/api/v1/file/symbols?path=a.txt&origin=ctx-a").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("does not support origin"));
}

#[tokio::test]
async fn malformed_query_parameters_use_the_json_error_envelope() {
    let f = fixture(&[("a.txt", "needle\n")]);
    let (s, v) = get(&f.app, "/api/v1/search?q=needle&limit=abc").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["code"], "bad_request");
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("invalid query parameters"));
    assert!(v["retryable"].is_boolean());

    let (s, v) = get(&f.app, "/api/v1/refs?symbol_id=abc").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["code"], "bad_request");

    // Unknown non-semantic parameters stay forward-compatible.
    let (s, _) = get(&f.app, "/api/v1/search?q=needle&future=1").await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn query_parameter_contract_negatives_and_empty_last_pages() {
    let f = fixture(&[("a.txt", "hello\nworld\n")]);

    // Missing required fields, bad numeric syntax, overflow, negative values
    // and duplicate known fields all use the typed JSON envelope.
    for uri in [
        "/api/v1/search?limit=1",
        "/api/v1/search?q=x&limit=-1",
        "/api/v1/search?q=x&offset=18446744073709551616",
        "/api/v1/search?q=x&limit=1&limit=2",
        "/api/v1/search?q=x&offset=1&offset=2",
        "/api/v1/file?path=a.txt&start_line=-1",
        "/api/v1/file?path=a.txt&end_line=18446744073709551616",
        "/api/v1/file/symbols?limit=1",
        "/api/v1/xref?path=a.txt&line=0&character=0&character=1",
        "/api/v1/refs?symbol_id=abc",
    ] {
        let (s, content_type, v) = get_with_content_type(&f.app, uri).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {v}");
        assert_eq!(v["code"], "bad_request", "{uri}: {v}");
        assert_eq!(v["retryable"], false, "{uri}: {v}");
        assert!(
            content_type
                .as_deref()
                .is_some_and(|t| t.starts_with("application/json")),
            "{uri}: missing JSON content type {content_type:?}"
        );
    }

    // Unknown files/symbols are explicit 404, not an empty 200.
    for uri in [
        "/api/v1/file?path=missing.txt",
        "/api/v1/refs?symbol_id=987654321",
    ] {
        let (s, content_type, v) = get_with_content_type(&f.app, uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {v}");
        assert_eq!(v["code"], "not_found", "{uri}: {v}");
        assert_eq!(v["retryable"], false, "{uri}: {v}");
        assert!(
            content_type
                .as_deref()
                .is_some_and(|t| t.starts_with("application/json")),
            "{uri}: missing JSON content type {content_type:?}"
        );
    }

    // start_line may equal the line count: that is a legal empty last page,
    // not an error. Only start_line beyond EOF or end < start is rejected.
    for uri in [
        "/api/v1/file?path=a.txt&start_line=3",
        "/api/v1/file?path=a.txt&start_line=3&end_line=3",
    ] {
        let (s, v) = get(&f.app, uri).await;
        assert_eq!(s, StatusCode::OK, "{uri}: {v}");
        assert_eq!(v["lines"].as_array().unwrap().len(), 0);
        assert_eq!(v["total_lines"], 3);
    }
    let (s, v) = get(&f.app, "/api/v1/file?path=a.txt&start_line=30").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = get(&f.app, "/api/v1/file?path=a.txt&start_line=3&end_line=2").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.txt&start_line=3&end_line=3",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["spans"].as_array().unwrap().len(), 0);
    assert_eq!(v["includes"].as_array().unwrap().len(), 0);

    // Known semantic filters that an endpoint does not implement are rejected
    // even when the parameter type itself is valid.
    for uri in [
        "/api/v1/file/symbols?path=a.txt&origin=ctx-a",
        "/api/v1/include?path=a.txt&target=x&origin=ctx-a",
    ] {
        let (s, v) = get(&f.app, uri).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {v}");
        assert!(
            v["error"].as_str().unwrap().contains("origin"),
            "{uri}: {v}"
        );
    }

    // Unknown extension params remain ignored, and a success is JSON too.
    let (s, content_type, v) =
        get_with_content_type(&f.app, "/api/v1/search?q=hello&future=1&future=2").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(
        content_type
            .as_deref()
            .is_some_and(|t| t.starts_with("application/json")),
        "missing JSON content type {content_type:?}"
    );
}

#[tokio::test]
async fn capabilities_publish_limits_and_snapshot_identity() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, v) = get(&f.app, "/api/v1/capabilities").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["api_version"], "v1");
    assert_eq!(v["snapshot_id"], f.snapshot);
    assert_eq!(v["index_format"], xref_index::pipeline::INDEX_FORMAT as u64);
    assert_eq!(v["limits"]["search_limit_max"], 200);
    assert_eq!(v["limits"]["offset_max"], 10000);
    assert_eq!(v["limits"]["file_symbols_max"], 2000);
    assert!(v["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "/api/v1/refs"));
    assert_eq!(v["features"]["full_text"], true);
    assert_eq!(v["features"]["refs_keyset_cursor"], true);
    let languages = v["languages"].as_array().unwrap();
    let kotlin = languages.iter().find(|l| l["id"] == "kotlin").unwrap();
    assert_eq!(kotlin["l0_search"], true);
    assert_eq!(kotlin["l1_parse"], false);
    assert_eq!(kotlin["l1_xref"], false);
    let c = languages.iter().find(|l| l["id"] == "c").unwrap();
    assert_eq!(c["l1_parse"], true);
    assert_eq!(c["l1_xref"], true);
    assert_eq!(c["l2_import"], "external-scip");
    assert_eq!(c["l2_verified_producer"], false);
    let ts = languages.iter().find(|l| l["id"] == "typescript").unwrap();
    assert!(ts["notes"].as_str().unwrap().contains("angle-bracket"));
    let tsx = languages.iter().find(|l| l["id"] == "tsx").unwrap();
    assert!(tsx["notes"].as_str().unwrap().contains("JSX"));
    let other = languages.iter().find(|l| l["id"] == "other").unwrap();
    assert_eq!(other["l0_search"], true);
    let make = languages.iter().find(|l| l["id"] == "make").unwrap();
    assert!(make["filenames"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "Android.mk"));
}

#[tokio::test]
async fn health_is_snapshot_scoped_and_does_not_require_pinning() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, v) = get(&f.app, "/api/v1/health").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["status"], "ok");
    assert_eq!(v["liveness"], "ok");
    assert_eq!(v["readiness"], "loaded_snapshot");
    assert_eq!(v["ready"], true);
    assert_eq!(v["failed_checks"], serde_json::json!([]));
    assert_eq!(v["overloaded"], false);
    assert_eq!(v["snapshot_id"], f.snapshot);
    assert_eq!(v["loaded_generation"], f.snapshot);
    assert!(v["workers"].as_u64().unwrap() >= 1);
    assert!(v["available_workers"].as_u64().unwrap() >= 1);
    assert!(v["queue_timeout_ms"].as_u64().unwrap() >= 1);
    assert!(v["build"]["commit"].is_string());
    let admission = &v["admission"];
    assert_eq!(admission["waiting_now"], 0);
    assert_eq!(admission["executing_now"], 0);
    assert_eq!(admission["in_flight_now"], 0);
    assert_eq!(admission["queue_entries_total"], 0);
    assert!(admission["available_permits"].is_u64());

    // Stats runs through admission; the HTTP health outlet exposes the
    // counters to operators (not only internal tests).
    let (s, _stats) = get(&f.app, "/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = get(&f.app, "/api/v1/health").await;
    assert_eq!(s, StatusCode::OK);
    let admission = &v["admission"];
    assert!(
        admission["queue_entries_total"].as_u64().unwrap() >= 1,
        "{v}"
    );
    assert!(
        admission["queue_acquired_total"].as_u64().unwrap() >= 1,
        "{v}"
    );
    assert!(
        admission["executions_started_total"].as_u64().unwrap() >= 1,
        "{v}"
    );
    assert!(
        admission["executions_finished_total"].as_u64().unwrap() >= 1,
        "{v}"
    );
    assert_eq!(
        admission["executions_succeeded_total"], admission["executions_finished_total"],
        "{v}"
    );
    assert_eq!(admission["executions_errored_total"], 0);
    assert_eq!(admission["executions_panicked_total"], 0);
    assert_eq!(admission["executions_never_started_total"], 0);
    assert_eq!(admission["in_flight_now"], 0);
    assert_eq!(admission["executing_now"], 0);
    assert!(admission["execution_ms_total"].is_u64());
    assert!(admission["queue_closed_wait_ms_total"].is_u64());
    assert!(admission["queue_closed_wait_ms_max"].is_u64());
}

#[tokio::test]
async fn health_http_returns_200_degraded_for_missing_static_dir() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int x(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let static_dir = tempfile::tempdir().unwrap();
    write(static_dir.path(), "index.html", "<html></html>");
    write(static_dir.path(), "build-info.json", "{}");
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(
        pool,
        Some(static_dir.path().to_path_buf()),
        2,
        Vec::new(),
    );
    let (s, healthy) = get(&app, "/api/v1/health").await;
    assert_eq!(s, StatusCode::OK, "{healthy}");
    assert_eq!(healthy["ready"], true);
    assert_eq!(healthy["failed_checks"], serde_json::json!([]));
    fs::remove_dir_all(static_dir.path()).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let (s, degraded) = get(&app, "/api/v1/health").await;
    assert_eq!(
        s,
        StatusCode::OK,
        "readiness uses 200, never 503: {degraded}"
    );
    assert_eq!(degraded["status"], "degraded");
    assert_eq!(degraded["liveness"], "ok");
    assert_eq!(degraded["readiness"], "degraded");
    assert_eq!(degraded["ready"], false);
    assert_eq!(
        degraded["failed_checks"],
        serde_json::json!(["static:index.html", "static:build-info.json"])
    );
}

#[tokio::test]
async fn refs_cursor_traverses_more_than_ten_thousand_occurrences() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "int f(void) { return 0; }\nint g(void) { return 0; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (fid, f, g) = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let f: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='f' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let g: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='g' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<10004)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, 100000+x*10, 100000+x*10+1, x+1, 1, x+1, 2,
                    'x', 'function', 'resolved', 'l1' FROM n",
            rusqlite::params![fid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT id, ?1, 0, 'l1', 'heuristic' FROM refs WHERE name='x'",
            rusqlite::params![f],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE r.origin!='l1'
                OR NOT EXISTS (SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('ref_occurrence_keys','1')",
            [],
        )
        .unwrap();
        (fid, f, g)
    };
    let _ = fid;
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let first_uri = format!("/api/v1/refs?symbol_id={f}&limit=1000");
    let (s, first) = get(&app, &first_uri).await;
    assert_eq!(s, StatusCode::OK, "{first}");
    assert_eq!(first["references"].as_array().unwrap().len(), 1000);
    assert!(first["next_cursor"].is_string());
    assert_eq!(
        first["next_offset"], 1000,
        "offset pagination stays compatible"
    );

    let mut cursor = first["next_cursor"].as_str().unwrap().to_string();
    let sample_cursor = cursor.clone();
    let mut starts: Vec<u64> = first["references"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["start_byte"].as_u64().unwrap())
        .collect();
    let mut pages = 1;
    while !cursor.is_empty() && pages < 20 {
        let uri = format!("/api/v1/refs?symbol_id={f}&limit=1000&cursor={cursor}");
        let (s, page) = get(&app, &uri).await;
        assert_eq!(s, StatusCode::OK, "{page}");
        assert!(
            page["next_offset"].is_null(),
            "cursor pages do not emit an offset token"
        );
        starts.extend(
            page["references"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["start_byte"].as_u64().unwrap()),
        );
        cursor = page["next_cursor"].as_str().unwrap_or("").to_string();
        if page["complete"] == true {
            break;
        }
        pages += 1;
    }
    assert_eq!(starts.len(), 10_005, "all occurrences are reachable");
    let unique: std::collections::HashSet<u64> = starts.iter().copied().collect();
    assert_eq!(
        unique.len(),
        starts.len(),
        "cursor traversal has no duplicates"
    );
    let mut sorted = starts.clone();
    sorted.sort_unstable();
    assert_eq!(starts, sorted, "keyset order is stable");

    // Cursor ownership: malformed, symbol mismatch, offset conflict, snapshot.
    let (s, _) = get(&app, &format!("/api/v1/refs?symbol_id={f}&cursor=refs1:zz")).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={g}&cursor={sample_cursor}"),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "cursor is symbol-bound");
    let (s, _) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={f}&cursor={sample_cursor}&offset=10"),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "cursor and offset conflict");

    let f2 = fixture(&[("a.c", "int f(void) { return 0; }\n")]);
    assert_ne!(first["snapshot_id"], f2.snapshot, "fixtures must differ");
    let (_, syms) = get(&f2.app, "/api/v1/symbols?name=f&role=definition").await;
    let f2_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (s, _) = get(
        &f2.app,
        &format!("/api/v1/refs?symbol_id={f2_id}&cursor={sample_cursor}"),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "cursor is snapshot-bound");
}

#[tokio::test]
async fn refs_explicit_origin_cursor_uses_ordered_origin_postings() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let a = {
        let mut store = Store::open_rw(&index_db_path(idx.path())).unwrap();
        let fid: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = store
            .conn()
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<29)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 100000+x*4, 100000+x*4+1, x+1, 1, x+1, 2,
                        'x', 'function', 'resolved', 'ctx-a' FROM n",
                rusqlite::params![fid],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?1, 0, 'ctx-a', 'heuristic'
                 FROM refs WHERE origin='ctx-a'",
                rusqlite::params![a],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<9)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 200000+x*4, 200000+x*4+1, x+100, 1, x+100, 2,
                        'x', 'function', 'resolved', 'ctx-b' FROM n",
                rusqlite::params![fid],
            )
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?1, 0, 'ctx-b', 'heuristic'
                 FROM refs WHERE origin='ctx-b'",
                rusqlite::params![a],
            )
            .unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
        let marker: String = store
            .conn()
            .query_row(
                "SELECT value FROM meta WHERE key='ref_origin_occurrence_keys'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(marker, "1");
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let (s, first) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={a}&limit=10&origin=ctx-a"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{first}");
    assert_eq!(first["references"].as_array().unwrap().len(), 10);
    assert!(first["next_cursor"].is_string());
    assert_eq!(first["next_offset"], 10);
    assert_eq!(
        first["references"][0]["start_byte"], 100000,
        "ctx-a occurrences start at its own origin offset"
    );
    let mut cursor = first["next_cursor"].as_str().unwrap().to_string();
    let sample_cursor = cursor.clone();
    let mut starts: Vec<u64> = first["references"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["start_byte"].as_u64().unwrap())
        .collect();
    while !cursor.is_empty() {
        let uri = format!("/api/v1/refs?symbol_id={a}&limit=10&origin=ctx-a&cursor={cursor}");
        let (s, page) = get(&app, &uri).await;
        assert_eq!(s, StatusCode::OK, "{page}");
        starts.extend(
            page["references"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["start_byte"].as_u64().unwrap()),
        );
        cursor = page["next_cursor"].as_str().unwrap_or("").to_string();
        if page["complete"] == true {
            break;
        }
    }
    assert_eq!(starts.len(), 30, "origin ctx-a traversal complete");
    let mut sorted = starts.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), 30, "origin traversal has no duplicates");
    assert!(
        starts.iter().all(|b| (100_000..100_200).contains(b)),
        "ctx-b occurrences must not leak into ctx-a: {starts:?}"
    );

    let (s, v) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={a}&limit=10&origin=ctx-b"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["references"].as_array().unwrap().len(), 10);
    assert_eq!(v["references"][0]["start_byte"], 200000);
    assert_eq!(v["complete"], true);

    let (s, v) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={a}&limit=10&origin=ctx-b&cursor={sample_cursor}"),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "cursor is origin-bound: {v}");

    let (s, v) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={a}&limit=10&origin=empty-origin"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["references"].as_array().unwrap().is_empty());
    assert_eq!(v["complete"], true);
}

#[tokio::test]
async fn refs_report_relation_to_the_requested_identity() {
    let f = fixture(&[(
        "a.c",
        "int x(void) { return 0; }\nint use(void) { return x(); }\n",
    )]);
    let (_, syms) = get(&f.app, "/api/v1/symbols?name=x&role=definition").await;
    let id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (s, v) = get(&f.app, &format!("/api/v1/refs?symbol_id={id}")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["requested_symbol_id"], id);
    let reference = &v["references"][0];
    assert_eq!(reference["relation"], "primary");
    assert_eq!(reference["target_symbol_id"], id);
    assert_eq!(reference["target_rank"], 0);
}

#[tokio::test]
async fn refs_distinguish_unknown_symbols_from_valid_zero_reference_symbols() {
    let f = fixture(&[("a.c", "int zero(void) { return 0; }\n")]);
    let (s, v) = get(&f.app, "/api/v1/refs?symbol_id=999999").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    assert_eq!(v["code"], "not_found");

    let (s, v) = get(&f.app, "/api/v1/symbols?name=zero&role=definition").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (s, v) = get(&f.app, &format!("/api/v1/refs?symbol_id={id}")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["references"].as_array().unwrap().len(), 0);
    assert_eq!(v["complete"], true);
    assert_eq!(v["next_offset"], Value::Null);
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

fn utf16_slice(text: &str, start: u32, end: u32) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    String::from_utf16(&units[start as usize..end as usize]).unwrap()
}

#[tokio::test]
async fn search_highlights_are_the_actual_match_range() {
    // Phrase: the browser must not re-split it into `foo` and `bar`.
    let f = fixture(&[("a.txt", "say foo bar and foo\n")]);
    let (_, v) = get(&f.app, "/api/v1/search?q=%22foo%20bar%22").await;
    let hit = &v["hits"][0];
    let (start, end) = (
        hit["highlight_start"].as_u64().unwrap() as u32,
        hit["highlight_end"].as_u64().unwrap() as u32,
    );
    assert_eq!(
        utf16_slice(hit["text"].as_str().unwrap(), start, end),
        "foo bar"
    );
}

#[tokio::test]
async fn search_highlight_respects_case_and_literal_dash() {
    let f = fixture(&[("a.txt", "Foo foo -foo\n")]);
    let (_, v) = get(&f.app, "/api/v1/search?q=case%3Ayes%20Foo").await;
    let hit = &v["hits"][0];
    let (start, end) = (
        hit["highlight_start"].as_u64().unwrap() as u32,
        hit["highlight_end"].as_u64().unwrap() as u32,
    );
    assert_eq!(
        utf16_slice(hit["text"].as_str().unwrap(), start, end),
        "Foo"
    );

    let (_, v) = get(&f.app, "/api/v1/search?q=-foo").await;
    let hit = &v["hits"][0];
    let (start, end) = (
        hit["highlight_start"].as_u64().unwrap() as u32,
        hit["highlight_end"].as_u64().unwrap() as u32,
    );
    // The leading '-' is part of the server-side pattern.
    assert_eq!(
        utf16_slice(hit["text"].as_str().unwrap(), start, end),
        "-foo"
    );
}

#[tokio::test]
async fn search_highlight_handles_emoji_and_cropped_snippets() {
    let f = fixture(&[("a.txt", "😀foo\n")]);
    let (_, v) = get(&f.app, "/api/v1/search?q=foo").await;
    let hit = &v["hits"][0];
    let text = hit["text"].as_str().unwrap();
    let (start, end) = (
        hit["highlight_start"].as_u64().unwrap() as u32,
        hit["highlight_end"].as_u64().unwrap() as u32,
    );
    assert_eq!(utf16_slice(text, start, end), "foo");
    assert_eq!(start, 2, "the emoji occupies two UTF-16 units");

    let long = format!("{}needle tail", "a".repeat(300));
    let f = fixture(&[("long.txt", &long)]);
    let (_, v) = get(&f.app, "/api/v1/search?q=needle").await;
    let hit = &v["hits"][0];
    let text = hit["text"].as_str().unwrap();
    assert!(text.starts_with('…'), "snippet should be cropped: {text}");
    let (start, end) = (
        hit["highlight_start"].as_u64().unwrap() as u32,
        hit["highlight_end"].as_u64().unwrap() as u32,
    );
    assert_eq!(utf16_slice(text, start, end), "needle");
}

#[tokio::test]
async fn full_search_rejects_ignored_clauses_and_filter_only_queries() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, v) = get(&f.app, "/api/v1/search?q=hello%20file%3Aa.txt").await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let (s, v) = get(&f.app, "/api/v1/search?q=hello%20sym%3Amain").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["code"], "bad_request");
    assert!(v["error"].as_str().unwrap().contains("sym:"));

    let (s, v) = get(&f.app, "/api/v1/search?q=file%3Aa.txt").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("at least one text pattern"));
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
    // More results exist (`next_offset`), but nothing was dropped by a cap.
    assert_eq!(over["complete"], false);
    assert_eq!(over["next_offset"], 1);
    assert_eq!(over["truncated"], false);
}

#[tokio::test]
async fn offset_past_the_limit_is_rejected() {
    let f = fixture(&[("a.txt", "hello\n")]);
    // 10_000 is the server limit: 10_001 is a clear 400, never a repeated page.
    let (s, v) = get(&f.app, "/api/v1/search?q=hello&offset=10001").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("offset"));
    let (s, _) = get(&f.app, "/api/v1/symbols?name=x&offset=10001").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = get(&f.app, "/api/v1/refs?symbol_id=1&offset=10001").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn last_page_at_the_offset_limit_has_no_next() {
    // 21 files x 500 matches (the per-file cap) = 10_500 hits, so the page
    // starting at the limit still has more data behind it.
    let one: String = (0..500).map(|_| "needle\n").collect();
    let files: Vec<(String, String)> = (0..21)
        .map(|i| (format!("f{i:02}.txt"), one.clone()))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let f = fixture(&refs);
    let (s, v) = get(&f.app, "/api/v1/search?q=needle&offset=10000").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["hits"].as_array().unwrap().len(), 100);
    // A token past the limit would be rejected: hand out none instead.
    assert_eq!(v["next_offset"], Value::Null);
    assert_eq!(v["complete"], false);
}

#[tokio::test]
async fn symbols_rejects_origin_instead_of_ignoring_it() {
    let f = fixture(&[("a.c", "int foo(void) { return 0; }\n")]);
    let (s, v) = get(&f.app, "/api/v1/symbols?name=foo&origin=scip-a").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("shared across origins"),
        "unexpected error: {v}"
    );
}

#[tokio::test]
async fn qualified_include_does_not_fall_back_to_basename() {
    let f = fixture(&[
        (
            "a.c",
            "#include <mach/port.h>\nint use(void) { return 0; }\n",
        ),
        ("osfmk/mach/port.h", "#pragma once\n"),
        ("osfmk/ipc/port.h", "#pragma once\n"),
    ]);
    let (s, resolved) = get(
        &f.app,
        "/api/v1/include?path=a.c&line=0&target=mach/port.h&quoted=false",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(resolved["status"], "resolved");
    let targets = resolved["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["path"], "osfmk/mach/port.h");
}

#[tokio::test]
async fn inconsistent_include_column_is_skipped() {
    let f = fixture(&[("a.c", "#include \"b.h\"\n"), ("b.h", "#pragma once\n")]);
    let current = fs::read_to_string(f._idx.path().join("CURRENT")).unwrap();
    let db = f
        ._idx
        .path()
        .join("generations")
        .join(current.trim())
        .join("index.sqlite");
    {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute("UPDATE includes SET col=1", []).unwrap();
    }
    let (s, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["includes"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn include_decorations_use_the_recorded_target_offset() {
    let f = fixture(&[
        (
            "a.c",
            "#include /* b.h */ \"b.h\"\nint use(void) { return 0; }\n",
        ),
        ("b.h", "#pragma once\n"),
    ]);
    let (s, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let include = &v["includes"][0];
    assert_eq!(include["target"], "b.h");
    // The target starts after the comment, not at its first textual match.
    assert_eq!(include["start_character"], 20);
    assert_eq!(include["end_character"], 23);

    // An arbitrary line that only echoes the target is rejected.
    let (s, rejected) = get(
        &f.app,
        "/api/v1/include?path=a.c&line=99&target=b.h&quoted=true",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rejected["status"], "unresolved");
    assert_eq!(
        rejected["reason"],
        "no indexed include occurrence at this line"
    );
}

#[tokio::test]
async fn include_occurrence_validation_accepts_second_same_line_import() {
    let f = fixture(&[
        ("use.py", "import a, b\n"),
        ("a.py", "x = 1\n"),
        ("b.py", "y = 2\n"),
    ]);
    for target in ["a", "b"] {
        let (s, v) = get(
            &f.app,
            &format!("/api/v1/include?path=use.py&line=0&target={target}&quoted=false"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            v["reason"].is_null(),
            "second same-line import must be indexed: {v}"
        );
    }
}

#[tokio::test]
async fn include_resolution_preserves_case_and_caps_candidates() {
    let owned: Vec<(String, String)> = (0..70)
        .map(|i| (format!("d{i}/x.h"), "#pragma once\n".to_string()))
        .collect();
    let mut files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    files.push(("case.c", "#include \"Foo.h\"\n"));
    files.push(("many.c", "#include <x.h>\n"));
    files.push(("Foo.h", "#pragma once\n"));
    files.push(("foo.h", "#pragma once\n"));
    let f = fixture(&files);

    // Exact case: Linux Foo.h and foo.h stay distinct.
    let (s, v) = get(
        &f.app,
        "/api/v1/include?path=case.c&line=0&target=Foo.h&quoted=true",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["status"], "resolved");
    assert_eq!(v["targets"].as_array().unwrap().len(), 1);
    assert_eq!(v["targets"][0]["path"], "Foo.h");

    // Unqualified basename: bounded and explicitly truncated.
    let (s, v) = get(
        &f.app,
        "/api/v1/include?path=many.c&line=0&target=x.h&quoted=false",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["truncated"], true);
    assert_eq!(v["status"], "ambiguous");
    assert_eq!(v["targets"].as_array().unwrap().len(), 64);
}

#[tokio::test]
async fn include_paths_are_exposed_and_resolved() {
    let f = fixture(&[
        ("a.c", "#include \"b.h\"\nint use(void) { return 0; }\n"),
        ("b.h", "#pragma once\n"),
    ]);
    let (s, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let include = &v["includes"][0];
    assert_eq!(include["target"], "b.h");
    assert_eq!(include["start_line"], 0);
    assert_eq!(include["start_character"], 10);

    let (s, resolved) = get(
        &f.app,
        "/api/v1/include?path=a.c&line=0&target=b.h&quoted=true",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["targets"][0]["path"], "b.h");
}

#[tokio::test]
async fn span_coordinates_are_utf16_crlf_and_multiline_safe() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    // Emoji is 4 UTF-8 bytes / 2 UTF-16 units; CRLF is two bytes.
    write(root.path(), "multi.txt", "😀x\r\nab😀\r\ncd");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let doc = Document {
        relative_path: "multi.txt".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 1, 1],
            symbol: "cxx . multi/ spanned#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip = root.path().join("multi.scip");
    fs::write(&scip, index.write_to_bytes().unwrap()).unwrap();
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip,
        origin: "ctx".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();

    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (s, v) = get(
        &app,
        "/api/v1/xref/spans?path=multi.txt&start_line=0&end_line=3&origin=ctx",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let span = &v["spans"][0];
    assert_eq!(span["start_line"], 0);
    assert_eq!(span["start_character"], 2, "emoji is two UTF-16 units");
    assert_eq!(span["end_line"], 1);
    assert_eq!(span["end_character"], 1);
}

#[tokio::test]
async fn xref_spans_page_cap_reports_more_spans_without_partial_evidence() {
    let f = fixture(&[("a.c", "void a(void) {}\nvoid b(void) {}\nvoid c(void) {}\n")]);
    let (s, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=3&cap=2",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["truncated"], true);
    assert_eq!(v["complete"], false);
    let spans = v["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 2);
    // The page cap hides later spans; it does not make these spans' evidence
    // partial. `incomplete` is reserved for a per-span evidence budget cut.
    assert!(spans.iter().all(|span| span["incomplete"] == false));
    assert!(spans.iter().all(|span| span["partial_reason"].is_null()));
    assert!(spans.iter().all(|span| span["primary_is_final"] == true));
}

#[tokio::test]
async fn xref_spans_cap_boundary_keeps_real_overlap_ambiguous() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "int a(void) { return 0; }\nint b(void) { return 0; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let b: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='b' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let insert = |start: u32, end: u32, sym: i64| {
            conn.execute(
                "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 VALUES(?1,?2,?3,1,1,1,?4,'x','function','resolved','l1')",
                rusqlite::params![fid, start, end, end],
            )
            .unwrap();
            let rid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,0,'l1','heuristic')",
                rusqlite::params![rid, sym],
            )
            .unwrap();
        };
        insert(0, 10, a);
        insert(5, 15, b);
    }
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (s, v) = get(
        &app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1&cap=1",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let spans = v["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(v["truncated"], true);
    assert_eq!(spans[0]["status"], "ambiguous");
    assert_eq!(spans[0]["candidate_count"], 2);
    assert_eq!(spans[0]["incomplete"], false);
    assert_eq!(spans[0]["primary_is_final"], true);
    assert!(spans[0]["partial_reason"].is_null());
}

#[tokio::test]
async fn refs_expose_partial_evidence_for_dense_untargeted_rows() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let a = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             VALUES(?1,0,1,1,1,1,2,'a','function','resolved','l1')",
            rusqlite::params![fid],
        )
        .unwrap();
        let rid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             VALUES(?1,?2,0,'l1','heuristic')",
            rusqlite::params![rid, a],
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<2000)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1,0,1,1,1,1,2,'x','function','unresolved','l1' FROM n",
            rusqlite::params![fid],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE r.origin!='l1'
                OR NOT EXISTS (SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('ref_occurrence_keys','1')",
            [],
        )
        .unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (s, v) = get(&app, &format!("/api/v1/refs?symbol_id={a}")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let reference = &v["references"][0];
    assert_eq!(reference["target_symbol_id"], a);
    assert_eq!(reference["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(reference["evidence_partial"], true);
    assert_eq!(reference["primary_is_final"], false);
    assert!(reference["partial_reason"]
        .as_str()
        .is_some_and(|r| r.contains("ref-row budget")));
    assert_eq!(reference["origins"], serde_json::json!(["l1"]));
    assert_eq!(reference["untargeted_origins"], serde_json::json!(["l1"]));
}

#[tokio::test]
async fn refs_response_byte_budget_preserves_continuation() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let long_origin = "o".repeat(2048);
    let a = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<1900)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic' FROM n",
            [],
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<99)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*10, x*10+1, x+1, 1, x+1, 2,
                    'a', 'function', 'resolved', ?2 FROM n",
            rusqlite::params![fid, long_origin],
        )
        .unwrap();
        // Every occurrence has 20 evidence tuples: the requested symbol plus
        // 19 unrelated targets. With a 2 KiB origin each occurrence is about
        // 44 KiB of JSON, so the page byte budget must split the 100 rows.
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT r.id, ?1, 0, 'l1', 'heuristic'
             FROM refs r WHERE r.name='a' AND r.origin=?2",
            rusqlite::params![a, long_origin],
        )
        .unwrap();
        conn.execute(
            "WITH t AS (
               SELECT r.id AS rid, s.id AS sid,
                      ROW_NUMBER() OVER (PARTITION BY r.id ORDER BY s.id) AS rn
               FROM refs r
               JOIN symbols s ON s.scheme='scip' AND s.key LIKE 'ev-%'
               WHERE r.name='a' AND r.origin=?1
             )
             INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT rid, sid, 1, 'l1', 'heuristic' FROM t WHERE rn<=19",
            rusqlite::params![long_origin],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT ?1, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM refs r JOIN files f ON f.id=r.file_id
             WHERE r.name='a' AND r.origin=?2",
            rusqlite::params![a, long_origin],
        )
        .unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let mut cursor: Option<String> = None;
    let mut seen: std::collections::HashSet<(String, i64, i64)> = Default::default();
    let mut pages = 0usize;
    let mut first_page = true;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/v1/refs?symbol_id={a}&limit=100&cursor={c}"),
            None => format!("/api/v1/refs?symbol_id={a}&limit=100"),
        };
        let (status, bytes, _) = get_raw(&app, &uri).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            bytes.len() <= 2 * 1024 * 1024 + 64 * 1024,
            "response body exceeded budget: {} bytes",
            bytes.len()
        );
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            v["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024,
            "serialized item budget: {v}"
        );
        let references = v["references"].as_array().unwrap();
        assert!(!references.is_empty(), "page must make progress: {v}");
        for reference in references {
            assert_eq!(reference["evidence"].as_array().unwrap().len(), 20);
            let key = (
                reference["path"].as_str().unwrap().to_string(),
                reference["start_byte"].as_i64().unwrap(),
                reference["end_byte"].as_i64().unwrap(),
            );
            assert!(seen.insert(key), "duplicate occurrence across pages: {v}");
        }
        pages += 1;
        if first_page {
            assert_eq!(v["complete"], false, "{v}");
            assert_eq!(v["evidence_budget_reached"], true, "{v}");
            assert!(v["next_cursor"].is_string(), "{v}");
            assert!(v["partial_reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("response byte budget")));
            eprintln!(
                "refs byte budget first page: refs={} item_bytes={} raw_bytes={}",
                references.len(),
                v["response_bytes"],
                bytes.len()
            );
            first_page = false;
        }
        if v["complete"] == true {
            break;
        }
        cursor = v["next_cursor"].as_str().map(str::to_owned);
        assert!(
            cursor.is_some(),
            "incomplete page without continuation: {v}"
        );
    }
    assert_eq!(seen.len(), 100, "continuation must not lose occurrences");
    assert!(pages >= 2, "byte budget should require more than one page");
    eprintln!(
        "refs byte budget traversal: pages={pages} occurrences={}",
        seen.len()
    );
}

#[tokio::test]
async fn spans_response_byte_budget_is_bounded() {
    // The line window is capped at 5000. Insert one long-named reference per
    // line so the response body must be trimmed even though the span count is
    // below MAX_SPANS.
    let content = ";\n".repeat(5_000);
    let f = fixture(&[("a.c", &content)]);
    let long_name = "n".repeat(600);
    {
        let conn = rusqlite::Connection::open(index_db_path(f._idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<4999)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*2, x*2+1, x+1, 1, x+1, 2,
                    ?2, 'function', 'unresolved', 'l1' FROM n",
            rusqlite::params![fid, long_name],
        )
        .unwrap();
    }
    let (status, bytes, content_type) = get_raw(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5000&cap=20000",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type
        .as_deref()
        .is_some_and(|t| t.starts_with("application/json")));
    assert!(
        bytes.len() <= 2 * 1024 * 1024,
        "spans response exceeded strict total budget: {} bytes",
        bytes.len()
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["truncated"], true, "{v}");
    assert!(
        v["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024,
        "{v}"
    );
    assert!(v["spans"].as_array().unwrap().len() < 5_000, "{v}");
    assert_eq!(v["includes_truncated"], false, "{v}");
    assert_eq!(v["spans_truncated"], true, "{v}");
    assert!(v["partial_reason"].is_string(), "{v}");
    eprintln!(
        "spans byte budget: spans={} item_bytes={} raw_bytes={}",
        v["spans"].as_array().unwrap().len(),
        v["response_bytes"],
        bytes.len()
    );
}

#[tokio::test]
async fn refs_item_budget_bounds_long_origin_arrays() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let long_origin = "o".repeat(1_813);
    let a = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<1023)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, 0, 1, 1, 1, 1, 2, 'a', 'function', 'resolved', ?2||x FROM n",
            rusqlite::params![fid, long_origin],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT id, ?1, 0, 'l1', 'heuristic'
             FROM refs WHERE file_id=?2 AND origin=?3||'0'",
            rusqlite::params![a, fid, long_origin],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT ?1, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM refs r JOIN files f ON f.id=r.file_id
             WHERE r.file_id=?2 AND r.origin=?3||'0'",
            rusqlite::params![a, fid, long_origin],
        )
        .unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let uri = format!("/api/v1/refs?symbol_id={a}&limit=10");
    let (status, bytes, _) = get_raw(&app, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        bytes.len() <= 2 * 1024 * 1024 + 64 * 1024,
        "item/page budget exceeded: {} bytes",
        bytes.len()
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    let references = v["references"].as_array().unwrap();
    assert_eq!(references.len(), 1, "{v}");
    assert_eq!(references[0]["origins_truncated"], true, "{v}");
    assert_eq!(
        references[0]["untargeted_origins_truncated"], true,
        "dense untargeted origins must be truncated explicitly: {v}"
    );
    assert_eq!(v["evidence_budget_reached"], true, "{v}");
    assert_eq!(v["evidence_complete"], false, "{v}");
    assert!(
        v["response_bytes"].as_u64().unwrap() <= 256 * 1024,
        "one occurrence should fit the item budget: {v}"
    );
    assert!(
        v["response_bytes"].as_u64().unwrap() > 250 * 1024,
        "fixture should exercise the near-cap boundary: {v}"
    );
    eprintln!(
        "refs long-origin item: item_bytes={} raw_bytes={} kept_origins={} kept_untargeted={}",
        v["response_bytes"],
        bytes.len(),
        references[0]["origins"].as_array().unwrap().len(),
        references[0]["untargeted_origins"]
            .as_array()
            .unwrap()
            .len()
    );
}

#[tokio::test]
async fn spans_and_includes_share_one_strict_byte_budget() {
    let target = "a".repeat(2_000);
    let content = (0..1_024)
        .map(|_| format!("#include \"{}\"\n", target))
        .collect::<String>();
    let f = fixture(&[("a.c", &content)]);
    let (status, bytes, _) = get_raw(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1024&cap=1",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        bytes.len() <= 2 * 1024 * 1024,
        "spans/includes response exceeded strict total budget: {} bytes",
        bytes.len()
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["truncated"], true, "{v}");
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["includes_truncated"], true, "{v}");
    assert_eq!(v["includes_skipped_invalid"], 0, "{v}");
    assert!(v["includes"].as_array().unwrap().len() < 1_024, "{v}");
    assert!(v["spans"].as_array().unwrap().is_empty(), "{v}");
    assert!(v["partial_reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("byte budget")));
    eprintln!(
        "spans/includes boundary: includes={} item_bytes={} raw_bytes={} work={}",
        v["includes"].as_array().unwrap().len(),
        v["response_bytes"],
        bytes.len(),
        v["work"]
    );
}

#[tokio::test]
async fn include_dense_header_keeps_spans_priority_and_separate_truncation_flags() {
    let target = "h".repeat(2_000);
    let mut content = String::new();
    for _ in 0..1_024 {
        content.push_str(&format!("#include \"{}\"\n", target));
    }
    content.push_str("int f(void) { return 0; }\n");
    let f = fixture(&[("a.c", &content)]);
    let (status, bytes, _) = get_raw(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1025&cap=20000",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        bytes.len() <= 2 * 1024 * 1024,
        "response body must fit the strict total budget: {} bytes",
        bytes.len()
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["truncated"], true, "{v}");
    assert_eq!(v["includes_truncated"], true, "{v}");
    assert_eq!(
        v["spans_truncated"], false,
        "includes truncation must not mark spans truncated or zero out spans: {v}"
    );
    assert!(v["partial_reason"].as_str().is_some_and(
        |reason| reason.contains("includes_budget") && !reason.contains("spans_budget")
    ));
    let spans = v["spans"].as_array().unwrap();
    assert!(
        !spans.is_empty(),
        "spans must be serialized before includes: {v}"
    );
    assert_eq!(spans[0]["status"], "resolved", "{v}");
    assert_eq!(spans[0]["candidate_count"], 1, "{v}");
    assert_eq!(spans[0]["candidate_count_raw"], 1, "{v}");
    assert!(v["includes"].as_array().unwrap().len() < 1_024, "{v}");
    assert_eq!(v["includes_skipped_invalid"], 0, "{v}");
}

#[tokio::test]
async fn spans_and_includes_can_both_truncate_without_zeroing_spans() {
    let target = "h".repeat(2_000);
    let mut content = String::new();
    for _ in 0..1_024 {
        content.push_str(&format!("#include \"{}\"\n", target));
    }
    let f = fixture(&[("a.c", &content)]);
    let long_name = "n".repeat(600);
    {
        let conn = rusqlite::Connection::open(index_db_path(f._idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<2999)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*2, x*2+1, (x%1024)+1, 1, (x%1024)+1, 2,
                    ?2, 'function', 'unresolved', 'l1' FROM n",
            rusqlite::params![fid, long_name],
        )
        .unwrap();
    }
    let (status, bytes, _) = get_raw(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1024&cap=20000",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        bytes.len() <= 2 * 1024 * 1024,
        "response body must fit the strict total budget: {} bytes",
        bytes.len()
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["truncated"], true, "{v}");
    assert_eq!(v["spans_truncated"], true, "{v}");
    assert_eq!(v["includes_truncated"], true, "{v}");
    let reason = v["partial_reason"].as_str().unwrap();
    assert!(reason.contains("spans_budget"), "{v}");
    assert!(reason.contains("includes_budget"), "{v}");
    assert!(
        !v["spans"].as_array().unwrap().is_empty(),
        "span priority must not be emptied by includes: {v}"
    );
}

#[tokio::test]
async fn empty_spans_and_empty_includes_stay_complete() {
    let f = fixture(&[("a.c", "int a(void) { return 0; }\n")]);
    let (status, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=1&end_line=2",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["truncated"], false, "{v}");
    assert_eq!(v["spans_truncated"], false, "{v}");
    assert_eq!(v["includes_truncated"], false, "{v}");
    assert!(v["partial_reason"].is_null(), "{v}");
    assert_eq!(v["spans"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(v["includes"].as_array().unwrap().len(), 0, "{v}");
}

#[tokio::test]
async fn refs_row_budget_bounds_untargeted_dense_occurrences_over_http() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let a = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE occ(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM occ WHERE x<9),
             origin(y) AS (SELECT 0 UNION ALL SELECT y+1 FROM origin WHERE y<1023)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*100, x*100+1, x+1, 1, x+1, 2,
                    'a', 'function', 'resolved', 'o'||y
             FROM occ, origin",
            rusqlite::params![fid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT id, ?1, 0, 'l1', 'heuristic'
             FROM refs WHERE file_id=?2 AND origin='o0'",
            rusqlite::params![a, fid],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT ?1, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM refs r JOIN files f ON f.id=r.file_id
             WHERE r.file_id=?2 AND r.origin='o0'",
            rusqlite::params![a, fid],
        )
        .unwrap();
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, bytes, _) = get_raw(&app, &format!("/api/v1/refs?symbol_id={a}&limit=100")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.len() <= 2 * 1024 * 1024 + 64 * 1024);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["references"].as_array().unwrap().len(), 8, "{v}");
    assert_eq!(v["complete"], false, "{v}");
    assert_eq!(v["evidence_budget_reached"], true, "{v}");
    assert!(v["partial_reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("ref-row")));
    assert_eq!(v["work"]["ref_rows"], 8_192, "{v}");
    assert_eq!(v["work"]["target_rows"], 8, "{v}");
    let cursor = v["next_cursor"].as_str().unwrap();
    let (status, bytes, _) = get_raw(
        &app,
        &format!("/api/v1/refs?symbol_id={a}&limit=100&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rest: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rest["references"].as_array().unwrap().len(), 2, "{rest}");
    assert_eq!(rest["complete"], true, "{rest}");
    eprintln!(
        "refs row budget: first_refs={} first_ref_rows={} raw_bytes={} remaining_refs={}",
        v["references"].as_array().unwrap().len(),
        v["work"]["ref_rows"],
        bytes.len(),
        rest["references"].as_array().unwrap().len()
    );
}

#[tokio::test]
async fn invalid_include_decorations_are_not_budget_truncation() {
    let f = fixture(&[("a.c", "#include \"a.h\"\n")]);
    {
        let conn = rusqlite::Connection::open(index_db_path(f._idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT INTO includes(file_id,target,quoted,kind,line,col)
             VALUES(?1,'not-on-the-line',0,'include',1,1)",
            rusqlite::params![fid],
        )
        .unwrap();
    }
    let (status, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1&cap=10",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["includes_skipped_invalid"], 1, "{v}");
    assert_eq!(v["includes_truncated"], false, "{v}");
    assert_eq!(v["spans_truncated"], false, "{v}");
    assert_eq!(v["truncated"], false, "{v}");
    assert_eq!(v["includes"].as_array().unwrap().len(), 1, "{v}");
}

#[tokio::test]
async fn include_only_row_cutoff_reports_incomplete_but_not_span_cutoff() {
    let content = (0..4_100)
        .map(|index| format!("#include \"h{index}.h\"\n"))
        .collect::<String>();
    let f = fixture(&[("a.c", &content)]);
    let (status, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=4100&cap=10",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["includes_truncated"], true, "{v}");
    assert_eq!(v["spans_truncated"], false, "{v}");
    assert_eq!(v["truncated"], true, "{v}");
    assert_eq!(v["complete"], false, "{v}");
    assert!(v["partial_reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("include row/byte budget")));
    assert_eq!(v["includes"].as_array().unwrap().len(), 4_096, "{v}");
}

#[tokio::test]
async fn refs_http_defers_page_boundary_partial_occurrence() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let a = {
        let conn = rusqlite::Connection::open(index_db_path(idx.path())).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
            .unwrap();
        let a: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='a' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<5000)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic'
             FROM n",
            [],
        )
        .unwrap();
        let counts = [512, 512, 512, 512, 512, 512, 512, 500, 20];
        for (index, count) in counts.iter().enumerate() {
            let start = (index as u32) * 10;
            conn.execute(
                "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 VALUES(?1,?2,?3,?4,1,?4,2,'a','function','resolved','l1')",
                rusqlite::params![fid, start, start + 1, index as u32 + 1],
            )
            .unwrap();
            let rid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,0,'l1','heuristic')",
                rusqlite::params![rid, a],
            )
            .unwrap();
            if *count > 1 {
                conn.execute(
                    "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                     SELECT ?1, id, 1, 'l1', 'heuristic' FROM symbols
                     WHERE scheme='scip' AND key LIKE 'ev-%' ORDER BY id LIMIT ?2",
                    rusqlite::params![rid, count - 1],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO ref_occurrence_keys(
                     symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
                 VALUES(?1,?2,'a.c',?3,?4,?5,1,?5,2)",
                rusqlite::params![a, fid, start, start + 1, index as u32 + 1],
            )
            .unwrap();
        }
        a
    };
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (status, v) = get(&app, &format!("/api/v1/refs?symbol_id={a}&limit=20")).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let first = v["references"].as_array().unwrap();
    assert_eq!(first.len(), 8, "{v}");
    assert!(first
        .iter()
        .all(|reference| reference["evidence_partial"] == false));
    assert_eq!(
        first
            .iter()
            .map(|reference| reference["evidence"].as_array().unwrap().len())
            .sum::<usize>(),
        4_084
    );
    assert_eq!(v["complete"], false, "{v}");
    assert!(v["partial_reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("evidence")));
    let cursor = v["next_cursor"].as_str().unwrap();
    let (status, rest) = get(
        &app,
        &format!("/api/v1/refs?symbol_id={a}&limit=20&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rest["references"].as_array().unwrap().len(), 1, "{rest}");
    assert_eq!(
        rest["references"][0]["evidence"].as_array().unwrap().len(),
        20,
        "{rest}"
    );
    assert_eq!(rest["complete"], true, "{rest}");
    eprintln!(
        "refs uneven budget: first_refs={} first_tuples=4084 remaining_refs=1 remaining_tuples=20",
        first.len()
    );
}

#[tokio::test]
async fn xref_spans_are_windowed_and_typed() {
    let f = fixture(&[(
        "a.c",
        "int helper(void) { return 1; }\nint main(void) { return helper(); }\n",
    )]);
    let (s, v) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=2",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["start_line"], 0);
    assert_eq!(v["end_line"], 2);
    assert_eq!(v["complete"], true);
    assert_eq!(v["truncated"], false);
    let spans = v["spans"].as_array().unwrap();
    assert!(!spans.is_empty(), "spans: {v}");

    let helper = spans
        .iter()
        .find(|s| s["name"] == "helper" && s["role"] == "definition")
        .expect("helper definition span");
    assert_eq!(helper["start_line"], 0);
    assert_eq!(helper["status"], "resolved");
    assert!(helper["symbol_id"].is_number());
    assert_eq!(helper["origins"], serde_json::json!(["l1"]));

    let call = spans
        .iter()
        .find(|s| s["name"] == "helper" && s["role"] == "reference")
        .expect("helper reference span");
    assert_eq!(call["start_line"], 1);
    assert_eq!(call["status"], "resolved");
    assert!(call["start_character"].as_u64().unwrap() > 0);

    // A narrower window drops the second line.
    let (s, narrow) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=1",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(narrow["spans"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["start_line"] == 0));

    let (s, _) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=0&end_line=2&snapshot_id=gen-nope",
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    let (s, _) = get(
        &f.app,
        "/api/v1/xref/spans?path=a.c&start_line=3&end_line=1",
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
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
async fn tree_keeps_contract_for_root_file_prefix_and_unicode_children() {
    let f = fixture(&[
        ("a/x.c", "int x(void) { return 0; }\n"),
        ("ab/y.c", "int y(void) { return 0; }\n"),
        ("中文/z.txt", "z\n"),
        ("root.txt", "root\n"),
    ]);
    let (s, root) = get(&f.app, "/api/v1/tree?path=/&depth=1").await;
    assert_eq!(s, StatusCode::OK, "{root}");
    assert_eq!(root["snapshot_id"], f.snapshot);
    let entries = root["entries"].as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|e| (e["path"].as_str().unwrap(), e["dir"].as_bool().unwrap()))
            .collect::<Vec<_>>(),
        vec![
            ("a", true),
            ("ab", true),
            ("中文", true),
            ("root.txt", false)
        ]
    );
    let file_entry = entries.last().unwrap();
    assert_eq!(file_entry["size"], 5);
    assert!(file_entry["mtime"].as_i64().unwrap() > 0);
    assert!(file_entry["lang"].is_string());

    let (s, a_only) = get(&f.app, "/api/v1/tree?path=a&depth=1").await;
    assert_eq!(s, StatusCode::OK, "{a_only}");
    assert_eq!(
        a_only["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/x.c"]
    );
    // A file-looking prefix returns an empty 200, never the file itself or ab/.
    for path in ["a/x.c", "root.txt", "missing", "a/"] {
        let (s, v) = get(&f.app, &format!("/api/v1/tree?path={path}&depth=1")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if path == "a/" {
            assert_eq!(v["entries"].as_array().unwrap().len(), 1);
            assert_eq!(v["entries"][0]["path"], "a/x.c");
        } else {
            assert!(
                v["entries"].as_array().unwrap().is_empty(),
                "prefix {path}: {v}"
            );
        }
    }
}

#[tokio::test]
async fn tree_pagination_is_opt_in_direct_children_and_cursor_bound() {
    let f = fixture(&[
        ("root.txt", "root\n"),
        ("README.md", "# readme\n"),
        ("a/x.c", "int x(void) { return 0; }\n"),
        ("a/sub/y.c", "int y(void) { return 0; }\n"),
        ("a/sub/中文.txt", "unicode\n"),
        ("ab/z.c", "int z(void) { return 0; }\n"),
        ("中文/文.txt", "unicode dir\n"),
        ("space dir/f.txt", "space\n"),
    ]);

    // Legacy response has no pagination keys and keeps full depth behavior.
    let (s, legacy_root) = get(&f.app, "/api/v1/tree?path=/&depth=1").await;
    assert_eq!(s, StatusCode::OK, "{legacy_root}");
    assert!(legacy_root.get("complete").is_none());
    assert!(legacy_root.get("next_cursor").is_none());
    assert_eq!(legacy_root["snapshot_id"], f.snapshot);
    let expected_root = legacy_root["entries"].as_array().unwrap().clone();

    // Explicit limit opt-in: every page stays <= limit, order is dirs then
    // files each sorted by path, and concatenating pages equals the legacy
    // unpaginated listing exactly (including Unicode and space directories).
    for path in [
        "/",
        "",
        "a",
        "a/",
        "/a/",
        "a/sub",
        "ab",
        "中文",
        "space dir",
        "missing",
        "root.txt",
    ] {
        let (s, legacy) = get(
            &f.app,
            &format!("/api/v1/tree?path={}&depth=1", query_encode(path)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{legacy}");
        let expected = legacy["entries"].as_array().unwrap().clone();
        for limit in [1usize, 2, 3, 500] {
            let mut collected: Vec<Value> = Vec::new();
            let mut cursor: Option<String> = None;
            let mut pages = 0usize;
            loop {
                pages += 1;
                assert!(pages < 1000);
                let mut uri = format!(
                    "/api/v1/tree?path={}&depth=1&limit={}",
                    query_encode(path),
                    limit
                );
                if let Some(c) = &cursor {
                    uri.push_str("&cursor=");
                    uri.push_str(&query_encode(c));
                }
                let (s, page) = get(&f.app, &uri).await;
                assert_eq!(s, StatusCode::OK, "path={path:?} limit={limit}: {page}");
                assert_eq!(page["snapshot_id"], f.snapshot);
                let entries = page["entries"].as_array().unwrap();
                assert!(entries.len() <= limit, "{page}");
                let complete = page["complete"].as_bool().expect("complete bool");
                if complete {
                    assert!(page["next_cursor"].is_null());
                } else {
                    let c = page["next_cursor"].as_str().expect("next_cursor string");
                    assert!(c.starts_with("tree1:"), "{c}");
                    assert!(!entries.is_empty(), "non-terminal page cannot be empty");
                    cursor = Some(c.to_string());
                }
                collected.extend(entries.iter().cloned());
                if complete {
                    break;
                }
            }
            assert_eq!(
                collected, expected,
                "path={path:?} limit={limit} pages={pages}"
            );
            assert!(pages >= 1);
        }
    }
    assert!(!expected_root.is_empty());

    // Cursor is bound to normalized directory: `/a/` and `a` are the same
    // directory, while sibling/root switches are rejected.
    let (s, first) = get(&f.app, "/api/v1/tree?path=/a/&limit=1").await;
    assert_eq!(s, StatusCode::OK, "{first}");
    assert_eq!(first["complete"], false);
    let cursor = first["next_cursor"].as_str().unwrap().to_string();
    let (s, same_dir) = get(
        &f.app,
        &format!(
            "/api/v1/tree?path=a&limit=2&cursor={}",
            query_encode(&cursor)
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{same_dir}");
    for wrong_dir in ["ab", "/", "a/sub"] {
        let (s, err) = get(
            &f.app,
            &format!(
                "/api/v1/tree?path={}&limit=1&cursor={}",
                query_encode(wrong_dir),
                query_encode(&cursor)
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "wrong_dir={wrong_dir}: {err}");
        assert_eq!(err["code"], "bad_request");
    }

    // Pagination validation: cursor requires limit; limit is bounded 1..=500;
    // depth != 1 is rejected while legacy depth > 1 without limit still works.
    for bad in [
        format!("/api/v1/tree?path=a&cursor={}", query_encode(&cursor)),
        "/api/v1/tree?path=a&limit=0".to_string(),
        "/api/v1/tree?path=a&limit=501".to_string(),
        "/api/v1/tree?path=a&depth=2&limit=1".to_string(),
        "/api/v1/tree?path=a&depth=99&limit=1".to_string(),
        "/api/v1/tree?path=a&limit=1&cursor=not-a-cursor".to_string(),
        "/api/v1/tree?path=a&limit=1&cursor=tree1%3Azz".to_string(),
    ] {
        let (s, err) = get(&f.app, &bad).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {err}");
        assert_eq!(err["code"], "bad_request");
    }
    let (s, legacy_depth) = get(&f.app, "/api/v1/tree?path=a&depth=2").await;
    assert_eq!(s, StatusCode::OK, "{legacy_depth}");
    assert!(legacy_depth.get("complete").is_none());
    assert!(legacy_depth["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["path"] == "a/sub/y.c"));
    // Missing path is a valid terminal empty page, not an error.
    let (s, empty_page) = get(&f.app, "/api/v1/tree?path=missing&limit=2").await;
    assert_eq!(s, StatusCode::OK, "{empty_page}");
    assert_eq!(empty_page["entries"], serde_json::json!([]));
    assert_eq!(empty_page["complete"], true);
    assert!(empty_page["next_cursor"].is_null());
}

#[tokio::test]
async fn tree_pagination_rejects_old_snapshot_cursor_and_pin() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/old.c", "int old(void) { return 0; }\n");
    write(root.path(), "a/other.c", "int other(void) { return 0; }\n");
    write(root.path(), "root.txt", "root\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let pool_a = SearcherPool::open(idx.path(), 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let (s, first) = get(&app_a, "/api/v1/tree?path=a&limit=1").await;
    assert_eq!(s, StatusCode::OK, "{first}");
    assert_eq!(first["complete"], false);
    let old_cursor = first["next_cursor"].as_str().unwrap().to_string();

    // Build B and serve it; the cursor created on A must be rejected for both
    // omitted and explicit snapshot pins.
    write(root.path(), "a/new.c", "int new(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let pool_b = SearcherPool::open(idx.path(), 2).unwrap();
    let app_b = xref_server::router_with_workers(pool_b, None, 2, Vec::new());
    for uri in [
        format!(
            "/api/v1/tree?path=a&limit=1&cursor={}",
            query_encode(&old_cursor)
        ),
        format!(
            "/api/v1/tree?path=a&limit=1&cursor={}&snapshot_id={}",
            query_encode(&old_cursor),
            gen_a
        ),
        format!(
            "/api/v1/tree?path=a&limit=1&cursor={}&snapshot_id={}",
            query_encode(&old_cursor),
            gen_b
        ),
        format!("/api/v1/tree?path=a&limit=1&snapshot_id={}", gen_a),
    ] {
        let (s, err) = get(&app_b, &uri).await;
        assert_eq!(s, StatusCode::CONFLICT, "{uri}: {err}");
        assert_eq!(err["code"], "snapshot_mismatch");
    }
    // The loaded A snapshot still accepts its own cursor and old contents.
    let (s, next_a) = get(
        &app_a,
        &format!(
            "/api/v1/tree?path=a&limit=1&cursor={}",
            query_encode(&old_cursor)
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{next_a}");
    assert_eq!(next_a["entries"][0]["path"], "a/other.c");
    // B's pagination uses the new snapshot contents.
    let (s, page_b) = get(&app_b, "/api/v1/tree?path=a&limit=10").await;
    assert_eq!(s, StatusCode::OK, "{page_b}");
    let paths_b: Vec<&str> = page_b["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths_b, vec!["a/new.c", "a/old.c", "a/other.c"]);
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
    let file = entries
        .iter()
        .find(|e| e["path"] == "a/b/c/d.txt")
        .expect("file entry");
    assert_eq!(file["dir"], false);
    assert_eq!(file["size"], 2);
    assert!(file["mtime"].as_i64().unwrap_or(0) > 0);
}

#[tokio::test]
async fn standalone_static_and_api_share_the_root_mount() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "hello\n");
    let idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let web = tempfile::tempdir().unwrap();
    fs::create_dir_all(web.path().join("assets")).unwrap();
    fs::write(
        web.path().join("index.html"),
        "<!doctype html><script src=\"/assets/app.js\"></script>\n",
    )
    .unwrap();
    fs::write(web.path().join("assets/app.js"), "console.log('root')\n").unwrap();

    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, Some(web.path().to_path_buf()), 2, Vec::new());

    let get_raw = |uri: &str| {
        let app = app.clone();
        let uri = uri.to_string();
        async move {
            let res = app
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = res.status();
            let body = res.into_body().collect().await.unwrap().to_bytes();
            (status, body)
        }
    };

    let (s, body) = get_raw("/").await;
    assert_eq!(s, StatusCode::OK);
    assert!(std::str::from_utf8(&body)
        .unwrap()
        .contains("/assets/app.js"));

    let (s, body) = get_raw("/assets/app.js").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(std::str::from_utf8(&body).unwrap(), "console.log('root')\n");

    let res = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        res.headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-cache"),
        "static HTML must revalidate instead of heuristic caching"
    );

    let (s, body) = get_raw("/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["snapshot_id"], snapshot);

    // The Rust server is root-mounted: it does not strip a project prefix.
    // A Tomcat-style `/openxref/...` URL falls back to the SPA entry instead
    // of silently serving a second copy of the API.
    let (s, body) = get_raw("/openxref/assets/app.js").await;
    assert_eq!(s, StatusCode::OK);
    assert!(std::str::from_utf8(&body)
        .unwrap()
        .contains("<!doctype html>"));
}

#[tokio::test]
async fn file_identity_is_exact_case_sensitive() {
    let f = fixture(&[("src/a.c", "int a(void) { return 0; }\n")]);
    let (s, exact) = get(&f.app, "/api/v1/file?path=src/a.c").await;
    assert_eq!(s, StatusCode::OK, "{exact}");
    assert_eq!(exact["path"], "src/a.c");
    for uri in [
        "/api/v1/file?path=SRC/A.C",
        "/api/v1/file/symbols?path=SRC/A.C",
    ] {
        let (s, v) = get(&f.app, uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {v}");
    }
}

#[tokio::test]
async fn file_symbols_gives_a_bounded_outline_with_utf16_ranges() {
    let f = fixture(&[(
        "a.c",
        "int alpha(void) { return 0; }\nint beta(void) { return alpha(); }\n",
    )]);
    let (s, v) = get(&f.app, "/api/v1/file/symbols?path=a.c&limit=1").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["truncated"], true);
    let symbols = v["symbols"].as_array().unwrap();
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0]["name"], "alpha");
    assert_eq!(symbols[0]["start_line"], 0);
    assert_eq!(symbols[0]["start_character"], 4);
    let (s, _) = get(&f.app, "/api/v1/file/symbols?path=missing.c").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn file_symbols_outline_hides_variables_and_fields_by_default() {
    let f = fixture(&[(
        "a.c",
        "int global_x;\nstruct box { int member_y; };\nint alpha(void) { return 0; }\n",
    )]);
    let (s, outline) = get(&f.app, "/api/v1/file/symbols?path=a.c").await;
    assert_eq!(s, StatusCode::OK, "{outline}");
    let names: Vec<&str> = outline["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| symbol["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"alpha"), "{names:?}");
    assert!(!names.contains(&"global_x"), "{names:?}");
    assert!(!names.contains(&"member_y"), "{names:?}");

    let (s, with_all) = get(
        &f.app,
        "/api/v1/file/symbols?path=a.c&include_variables=true&include_fields=true",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{with_all}");
    let names: Vec<&str> = with_all["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| symbol["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"global_x"), "{names:?}");
    assert!(names.contains(&"member_y"), "{names:?}");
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
    // References are never embedded: the client pages /api/v1/refs instead.
    assert!(v.get("references").is_none());
    assert_eq!(v["refs_for"], Value::Null);
    assert_eq!(v["primary_symbol_id"], Value::Null);
    assert_eq!(v["refs_endpoint"], "/api/v1/refs");
}

/// Independent UTF-16 oracle: char count plus one per non-BMP char.
fn utf16_len(s: &str) -> u32 {
    (s.chars().count() + s.chars().filter(|c| c.len_utf16() == 2).count()) as u32
}

#[tokio::test]
async fn xref_symbols_and_refs_report_utf16_positions() {
    let src = "int f(void) { /*中😀*/ int value = 1; int use = value; return use; }\n";
    let f = fixture(&[("u.c", src)]);
    let line = src.trim_end();
    let def_byte = line.find("value").unwrap();
    let ref_byte = line.rfind("value").unwrap();
    let def_char = utf16_len(&line[..def_byte]);
    let ref_char = utf16_len(&line[..ref_byte]);

    // symbols endpoint
    let (s, v) = get(&f.app, "/api/v1/symbols?name=value").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["symbols"][0]["start_line"], 0);
    assert_eq!(v["symbols"][0]["start_character"], def_char);
    let sym = v["symbols"][0]["symbol_id"].as_i64().unwrap();

    // refs endpoint
    let (s, v) = get(&f.app, &format!("/api/v1/refs?symbol_id={sym}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["references"][0]["start_line"], 0);
    assert_eq!(v["references"][0]["start_character"], ref_char);

    // xref endpoint, cursor inside the reference
    let (s, v) = get(
        &f.app,
        &format!("/api/v1/xref?path=u.c&line=0&character={}", ref_char + 1),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["status"], "resolved");
    assert_eq!(v["targets"][0]["location"]["start_character"], def_char);
    assert_eq!(v["primary_symbol_id"], sym);
    assert_eq!(v["refs_for"], sym);
    assert_eq!(v["targets"][0]["definition"]["start_character"], def_char);
}

#[tokio::test]
async fn click_declaration_exposes_the_real_definition() {
    let f = fixture(&[
        ("a.h", "void foo(void);\n"),
        ("a.c", "#include \"a.h\"\nvoid foo(void) { }\n"),
    ]);
    let (s, v) = get(&f.app, "/api/v1/xref?path=a.h&line=0&character=5").await;
    assert_eq!(s, StatusCode::OK, "body: {v}");
    assert_eq!(v["status"], "resolved");
    assert_eq!(v["primary_symbol_id"], v["refs_for"]);
    assert_eq!(v["targets"][0]["definition"]["path"], "a.c");
    assert_eq!(v["targets"][0]["definition"]["start_line"], 1);
    // A C prototype and its source definition share one symbol id; both must
    // be visible instead of only the primary navigation target.
    let locations = v["targets"][0]["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 2, "body: {v}");
    assert!(locations
        .iter()
        .any(|l| l["path"] == "a.h" && l["role"] == "declaration"));
    assert!(locations
        .iter()
        .any(|l| l["path"] == "a.c" && l["role"] == "definition"));
}

#[tokio::test]
async fn file_rejects_reverse_or_out_of_range_lines() {
    let f = fixture(&[("a.txt", "l0\r\nl1\r\nl2\r\n"), ("empty.txt", "")]);
    let (s, _) = get(&f.app, "/api/v1/file?path=a.txt&start_line=10&end_line=5").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = get(&f.app, "/api/v1/file?path=a.txt&start_line=99").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // CRLF content keeps the \r in the line but positions are byte-accurate.
    let (s, v) = get(&f.app, "/api/v1/file?path=a.txt&start_line=1&end_line=2").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["lines"][0], "l1\r");
    // Empty file: exactly one (empty) line.
    let (s, v) = get(&f.app, "/api/v1/file?path=empty.txt").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["lines"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn unsupported_regex_is_a_query_error() {
    let f = fixture(&[("a.txt", "hello\n")]);
    let (s, v) = get(&f.app, "/api/v1/search?q=%2Fhello(%3F%3Dx)%2F").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "body: {v}");
}

/// Follow next_offset until null, asserting progress and no duplicates.
async fn drain_pages(app: &axum::Router, base: &str) -> Vec<(String, u32, u32)> {
    let mut offset = 0usize;
    let mut seen: Vec<(String, u32, u32)> = Vec::new();
    loop {
        let (s, v) = get(app, &format!("{base}&offset={offset}")).await;
        assert_eq!(s, StatusCode::OK);
        let hits = v["hits"].as_array().unwrap();
        for h in hits {
            seen.push((
                h["path"].as_str().unwrap().to_string(),
                h["start_line"].as_u64().unwrap() as u32,
                h["start_character"].as_u64().unwrap() as u32,
            ));
        }
        let next = &v["next_offset"];
        if next.is_null() {
            break;
        }
        let n = next.as_u64().unwrap() as usize;
        assert_ne!(n, offset, "empty page with the same offset");
        assert!(n > offset);
        assert!(!hits.is_empty(), "non-null next_offset with an empty page");
        offset = n;
        assert!(offset < 10_000, "runaway pagination");
    }
    let uniq: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(uniq.len(), seen.len(), "duplicate hits across pages");
    seen
}

#[tokio::test]
async fn pagination_loop_matches_the_full_result() {
    let f = fixture(&[("a.txt", "x1\nx2\n"), ("b.txt", "x3\nx4\nx5\n")]);
    let full = drain_pages(&f.app, "/api/v1/search?q=x&limit=100").await;
    let paged = drain_pages(&f.app, "/api/v1/search?q=x&limit=2").await;
    assert_eq!(full.len(), 5);
    assert_eq!(full, paged);
}

#[tokio::test]
async fn per_file_cap_does_not_loop() {
    let content = "needle\n".repeat(501);
    let f = fixture(&[("a.txt", &content)]);
    // The API caps a page at 200, so the 500 per-file cap is reached across
    // pages; the exact 500/501 boundary is covered by the Searcher test.
    let seen = drain_pages(&f.app, "/api/v1/search?q=needle&limit=200").await;
    assert_eq!(seen.len(), 500);
    let (_, last) = get(&f.app, "/api/v1/search?q=needle&limit=200&offset=400").await;
    assert_eq!(last["complete"], false);
    assert_eq!(last["truncated"], true);
    assert_eq!(last["next_offset"], Value::Null);
}

#[tokio::test]
async fn cors_is_off_by_default_and_explicitly_allowlisted() {
    async fn origin_header(app: &axum::Router, origin: &str) -> Option<String> {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/stats")
                    .header("Origin", origin)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        res.headers()
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap().to_string())
    }

    let f = fixture(&[("a.txt", "x\n")]);
    assert_eq!(origin_header(&f.app, "http://any.example").await, None);
    let (_, caps) = get(&f.app, "/api/v1/capabilities").await;
    assert_eq!(caps["features"]["cors"], false);

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "x\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app =
        xref_server::router_with_workers(pool, None, 2, vec!["http://trusted.example".to_string()]);
    assert_eq!(
        origin_header(&app, "http://trusted.example")
            .await
            .as_deref(),
        Some("http://trusted.example")
    );
    assert_eq!(origin_header(&app, "http://evil.example").await, None);
    let (_, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(caps["features"]["cors"], true);

    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let invalid = xref_server::router_with_workers(pool, None, 1, vec!["not a url".to_string()]);
    assert_eq!(origin_header(&invalid, "http://any.example").await, None);
    let (_, caps) = get(&invalid, "/api/v1/capabilities").await;
    assert_eq!(
        caps["features"]["cors"], false,
        "invalid-only allowlist must not claim CORS"
    );
}

#[tokio::test]
async fn cors_preflight_is_allowlisted() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "x\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app =
        xref_server::router_with_workers(pool, None, 2, vec!["http://trusted.example".to_string()]);
    let preflight = |origin: &'static str| {
        Request::builder()
            .method("OPTIONS")
            .uri("/api/v1/stats")
            .header("Origin", origin)
            .header("Access-Control-Request-Method", "GET")
            .body(Body::empty())
            .unwrap()
    };
    let res = app
        .clone()
        .oneshot(preflight("http://trusted.example"))
        .await
        .unwrap();
    assert!(res.status().is_success());
    assert_eq!(
        res.headers().get("access-control-allow-origin").unwrap(),
        "http://trusted.example"
    );
    let res = app.oneshot(preflight("http://evil.example")).await.unwrap();
    assert!(res.headers().get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn stale_build_inputs_are_not_exposed_as_current_exact() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "config.h", "#define OLD 1\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 7],
            symbol: "cxx . a.c/ foo#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("a.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    let manifest = root.path().join("a.scip.source.json");
    let hash = blake3::hash(a.as_bytes()).to_hex().to_string();
    fs::write(
        &manifest,
        serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "rev-1",
            "build_inputs": "old-config",
            "documents": { "a.c": hash },
        })
        .to_string(),
    )
    .unwrap();

    let import = || {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: "ctx".into(),
            strict: false,
            trusted: true,
            source_manifest: None,
        })
        .unwrap()
    };
    import();

    // The old SCIP + unchanged a.c still carries import-time exact...
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let db_confidence: String = s
        .store()
        .conn()
        .query_row(
            "SELECT confidence FROM symbol_locations WHERE origin='ctx' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(db_confidence, "exact");
    drop(s);

    // ...but config.h changed outside the SCIP documents and the index was
    // rebuilt. Re-importing the same old SCIP must not be presented as a
    // current verified exact result.
    write(root.path(), "config.h", "#define OLD 2\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    import();

    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let (s, v) = get(&app, "/api/v1/xref?path=a.c&line=0&character=4").await;
    assert_eq!(s, StatusCode::OK, "body: {v}");
    assert_eq!(v["status"], "resolved");
    let target = &v["targets"][0];
    assert_eq!(target["confidence"], "heuristic");
    assert_eq!(target["confidence_scope"], "import");
}

#[tokio::test]
async fn shared_scip_key_filters_origins_before_definition_dedup() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let use_same = "call f_same here\n";
    let use_diff = "call f_diff here\n";
    let use_noloc = "call f_noloc here\n";
    let def_same = "int f_same(void) { return 0; }\n";
    let def_diff_a = "int f_diff(void) { return 1; }\n";
    let def_diff_b = "int f_diff(void) { return 2; }\n";
    let def_noloc = "int f_noloc(void) { return 3; }\n";
    for (path, text) in [
        ("use_same.c", use_same),
        ("use_diff.c", use_diff),
        ("use_noloc.c", use_noloc),
        ("def_same.c", def_same),
        ("def_diff_a.c", def_diff_a),
        ("def_diff_b.c", def_diff_b),
        ("def_noloc.c", def_noloc),
    ] {
        write(root.path(), path, text);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let doc = |relative: &str, symbol: &str, start: i32, len: i32, roles: i32| Document {
        relative_path: relative.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, start, 0, start + len],
            symbol: symbol.into(),
            symbol_roles: roles,
            ..Default::default()
        }],
        ..Default::default()
    };
    let import = |origin: &str, documents: Vec<Document>| {
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root.path().display()),
                ..Default::default()
            })
            .into(),
            documents,
            ..Default::default()
        };
        let scip = root.path().join(format!("{origin}.scip"));
        fs::write(&scip, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip,
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    };
    let same = "cxx . shared/ f_same#";
    let diff = "cxx . shared/ f_diff#";
    let noloc = "cxx . shared/ f_noloc#";
    let docs_a = vec![
        doc("use_same.c", same, 5, 6, 8),
        doc("def_same.c", same, 4, 6, 1),
        doc("use_diff.c", diff, 5, 6, 8),
        doc("def_diff_a.c", diff, 4, 6, 1),
        doc("use_noloc.c", noloc, 5, 7, 8),
    ];
    let docs_b = vec![
        doc("use_same.c", same, 5, 6, 8),
        doc("def_same.c", same, 4, 6, 1),
        doc("use_diff.c", diff, 5, 6, 8),
        doc("def_diff_b.c", diff, 4, 6, 1),
        doc("use_noloc.c", noloc, 5, 7, 8),
        doc("def_noloc.c", noloc, 4, 7, 1),
    ];
    import("A", docs_a.clone());
    import("B", docs_b.clone());

    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    // Same key, same location: an explicit B query must not lose the
    // definition to A's earlier dedup row.
    let (s, a) = get(
        &app,
        "/api/v1/xref?path=use_same.c&line=0&character=5&origin=A",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{a}");
    assert_eq!(a["status"], "resolved");
    assert_eq!(a["targets"][0]["definition"]["path"], "def_same.c");
    assert_eq!(
        a["targets"][0]["definitions"][0]["origins"],
        serde_json::json!(["A"])
    );

    let (s, b) = get(
        &app,
        "/api/v1/xref?path=use_same.c&line=0&character=5&origin=B",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["status"], "resolved");
    assert_eq!(b["targets"][0]["definition"]["path"], "def_same.c");
    assert_eq!(
        b["targets"][0]["definitions"][0]["origins"],
        serde_json::json!(["B"])
    );

    let (s, merged) = get(&app, "/api/v1/xref?path=use_same.c&line=0&character=5").await;
    assert_eq!(s, StatusCode::OK, "{merged}");
    assert_eq!(merged["status"], "resolved");
    assert_eq!(
        merged["targets"][0]["definitions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        merged["targets"][0]["definitions"][0]["origins"],
        serde_json::json!(["A", "B"])
    );

    // Same key, different locations: default view exposes both, explicit
    // origin exposes only its own.
    let (s, all) = get(&app, "/api/v1/xref?path=use_diff.c&line=0&character=5").await;
    assert_eq!(s, StatusCode::OK, "{all}");
    assert_eq!(
        all["targets"][0]["definitions"].as_array().unwrap().len(),
        2
    );
    let (s, only_a) = get(
        &app,
        "/api/v1/xref?path=use_diff.c&line=0&character=5&origin=A",
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{only_a}");
    assert_eq!(only_a["targets"][0]["definition"]["path"], "def_diff_a.c");

    // A has no location, B has one. Definitions must be derived from B's
    // evidence even though A supplied the representative target first.
    let (s, noloc_all) = get(&app, "/api/v1/xref?path=use_noloc.c&line=0&character=5").await;
    assert_eq!(s, StatusCode::OK, "{noloc_all}");
    assert_eq!(
        noloc_all["targets"][0]["definitions"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "B's definition must survive an A-first no-location target: {noloc_all}"
    );
    assert_eq!(noloc_all["targets"][0]["definition"]["path"], "def_noloc.c");

    // Reverse import order must produce the same definition evidence.
    let root2 = tempfile::tempdir().unwrap();
    let idx2 = tempfile::tempdir().unwrap();
    for (path, text) in [
        ("use_same.c", use_same),
        ("use_diff.c", use_diff),
        ("use_noloc.c", use_noloc),
        ("def_same.c", def_same),
        ("def_diff_a.c", def_diff_a),
        ("def_diff_b.c", def_diff_b),
        ("def_noloc.c", def_noloc),
    ] {
        write(root2.path(), path, text);
    }
    build_index(&IndexOptions::new(root2.path(), idx2.path())).unwrap();
    let import2 = |origin: &str, documents: Vec<Document>| {
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root2.path().display()),
                ..Default::default()
            })
            .into(),
            documents,
            ..Default::default()
        };
        let scip = root2.path().join(format!("{origin}.scip"));
        fs::write(&scip, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx2.path().to_path_buf(),
            scip_path: scip,
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    };
    import2("B", docs_b);
    import2("A", docs_a);
    let pool2 = SearcherPool::open(idx2.path(), 2).unwrap();
    let app2 = xref_server::router_with_workers(pool2, None, 2, Vec::new());
    let (s, reversed) = get(&app2, "/api/v1/xref?path=use_noloc.c&line=0&character=5").await;
    assert_eq!(s, StatusCode::OK, "{reversed}");
    assert_eq!(reversed["targets"][0]["definition"]["path"], "def_noloc.c");
}

#[tokio::test]
async fn real_scip_origins_expose_distinct_definitions_over_http() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "call f here\n");
    write(root.path(), "d1.txt", "def one\n");
    write(root.path(), "d2.txt", "def two\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let doc = |relative: &str, occurrences: Vec<Occurrence>| Document {
        relative_path: relative.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences,
        ..Default::default()
    };
    let occ = |start: i32, end: i32, symbol: &str, roles: i32| Occurrence {
        range: vec![0, start, 0, end],
        symbol: symbol.into(),
        symbol_roles: roles,
        ..Default::default()
    };
    let import = |origin: &str, documents: Vec<Document>| {
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root.path().display()),
                ..Default::default()
            })
            .into(),
            documents,
            ..Default::default()
        };
        let scip = root.path().join(format!("{origin}.scip"));
        fs::write(&scip, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip,
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    };
    // Two real analysis contexts disagree about what `f` resolves to. Both
    // cover the same call site, so the merged view must stay ambiguous.
    import(
        "ctx-a",
        vec![
            doc("a.txt", vec![occ(5, 6, "cxx . ctx-a/ f#", 8)]),
            doc("d1.txt", vec![occ(0, 1, "cxx . ctx-a/ f#", 1)]),
        ],
    );
    import(
        "ctx-b",
        vec![
            doc("a.txt", vec![occ(5, 6, "cxx . ctx-b/ f#", 8)]),
            doc("d2.txt", vec![occ(0, 1, "cxx . ctx-b/ f#", 1)]),
        ],
    );

    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    let (s, all) = get(&app, "/api/v1/xref?path=a.txt&line=0&character=5").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(all["status"], "ambiguous");
    let targets = all["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 2, "both origins must be visible: {all}");
    let mut def_paths: Vec<&str> = targets
        .iter()
        .map(|t| {
            let defs = t["definitions"].as_array().unwrap();
            assert_eq!(defs.len(), 1, "one definition per origin: {t}");
            defs[0]["path"].as_str().unwrap()
        })
        .collect();
    def_paths.sort_unstable();
    assert_eq!(def_paths, ["d1.txt", "d2.txt"]);

    let (s, a) = get(
        &app,
        "/api/v1/xref?path=a.txt&line=0&character=5&origin=ctx-a",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(a["status"], "resolved");
    assert_eq!(a["targets"][0]["definition"]["path"], "d1.txt");
    assert_eq!(a["targets"][0]["origins"], serde_json::json!(["ctx-a"]));
    let a_symbol = a["refs_for"].as_i64().unwrap();

    let (s, b) = get(
        &app,
        "/api/v1/xref?path=a.txt&line=0&character=5&origin=ctx-b",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["status"], "resolved");
    assert_eq!(b["targets"][0]["definition"]["path"], "d2.txt");
    assert_eq!(b["targets"][0]["origins"], serde_json::json!(["ctx-b"]));
    let b_symbol = b["refs_for"].as_i64().unwrap();
    assert_ne!(a_symbol, b_symbol, "origins must not share a primary");

    for (symbol, other, origin, other_origin) in [
        (a_symbol, b_symbol, "ctx-a", "ctx-b"),
        (b_symbol, a_symbol, "ctx-b", "ctx-a"),
    ] {
        let (s, refs) = get(&app, &format!("/api/v1/refs?symbol_id={symbol}")).await;
        assert_eq!(s, StatusCode::OK, "{refs}");
        let references = refs["references"].as_array().unwrap();
        assert_eq!(references.len(), 1, "refs must not leak across occurrences");
        let reference = &references[0];
        assert_eq!(reference["path"], "a.txt");
        assert_eq!(reference["relation"], "primary");
        assert_eq!(reference["target_symbol_id"], symbol);
        assert_eq!(reference["target_rank"], 0);
        assert_eq!(reference["confidence"], "heuristic");
        assert_eq!(
            reference["origins"],
            serde_json::json!(["ctx-a", "ctx-b"]),
            "both evidence origins must be visible"
        );
        assert_eq!(reference["primary_conflict"], true);
        assert_eq!(reference["primary_is_final"], true);
        assert_eq!(reference["evidence"].as_array().unwrap().len(), 2);
        assert!(reference["evidence"].as_array().unwrap().iter().any(|e| {
            e["origin"] == other_origin
                && e["target_symbol_id"] == other
                && e["relation"] == "other"
        }));

        let (s, only) = get(
            &app,
            &format!("/api/v1/refs?symbol_id={symbol}&origin={origin}"),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{only}");
        let only_ref = &only["references"][0];
        assert_eq!(only_ref["origins"], serde_json::json!([origin]));
        assert_eq!(only_ref["primary_conflict"], false);
        assert_eq!(only_ref["evidence"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn symbol_definition_and_file_path_search_contracts() {
    let f = fixture(&[
        ("a.h", "int foo(void);\nint only_decl(void);\n"),
        (
            "a.c",
            "#include \"a.h\"\nint foo(void) { return 0; }\nint only_def(void) { return 1; }\n",
        ),
    ]);

    let (s, defs) = get(&f.app, "/api/v1/symbols?name=foo&role=definition&limit=10").await;
    assert_eq!(s, StatusCode::OK, "{defs}");
    let definitions = defs["symbols"].as_array().unwrap();
    assert_eq!(definitions.len(), 1, "{defs}");
    let foo_id = definitions[0]["symbol_id"].as_i64().unwrap();
    assert_eq!(definitions[0]["role"], "definition");
    assert_eq!(definitions[0]["path"], "a.c");
    assert_eq!(definitions[0]["start_line"], 1);

    let (s, decl) = get(&f.app, "/api/v1/symbols?name=foo&role=declaration&limit=10").await;
    assert_eq!(s, StatusCode::OK, "{decl}");
    let declarations = decl["symbols"].as_array().unwrap();
    assert_eq!(declarations.len(), 1, "declaration missing: {decl}");
    assert_eq!(declarations[0]["symbol_id"], foo_id);
    assert_eq!(declarations[0]["role"], "declaration");
    assert_eq!(declarations[0]["path"], "a.h");
    assert_eq!(declarations[0]["start_line"], 0);

    // No role: one representative row, still definition-first.
    let (s, any) = get(&f.app, "/api/v1/symbols?name=foo&limit=10").await;
    assert_eq!(s, StatusCode::OK, "{any}");
    let rows = any["symbols"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{any}");
    assert_eq!(rows[0]["symbol_id"], foo_id);
    assert_eq!(rows[0]["role"], "definition");
    assert_eq!(rows[0]["path"], "a.c");

    // Single-role symbols must not disappear when the other role is absent.
    let (_, only_decl) = get(
        &f.app,
        "/api/v1/symbols?name=only_decl&role=declaration&limit=10",
    )
    .await;
    assert_eq!(only_decl["symbols"][0]["path"], "a.h");
    let (_, no_def) = get(
        &f.app,
        "/api/v1/symbols?name=only_decl&role=definition&limit=10",
    )
    .await;
    assert_eq!(no_def["symbols"].as_array().unwrap().len(), 0);

    let (_, only_def) = get(
        &f.app,
        "/api/v1/symbols?name=only_def&role=definition&limit=10",
    )
    .await;
    assert_eq!(only_def["symbols"][0]["path"], "a.c");
    let (_, no_decl) = get(
        &f.app,
        "/api/v1/symbols?name=only_def&role=declaration&limit=10",
    )
    .await;
    assert_eq!(no_decl["symbols"].as_array().unwrap().len(), 0);

    let (s, bad) = get(&f.app, "/api/v1/symbols?name=foo&role=bogus&limit=10").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");

    let (s, files) = get(&f.app, "/api/v1/files?path=a.c&limit=10").await;
    assert_eq!(s, StatusCode::OK, "{files}");
    assert_eq!(files["files"][0]["path"], "a.c");
    assert!(files["files"][0]["size"].is_number());
}

#[tokio::test]
async fn external_target_is_visible_over_http() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int x = ext();\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    // SCIP document for a.c referencing a symbol defined elsewhere.
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 8, 0, 11],
            symbol: "cxx std ext#".into(),
            symbol_roles: 8,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("ext.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    let report = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();

    let pool = SearcherPool::open(idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    // Call site of ext() at 0-based line 0, character 8.
    let (s, v) = get(&app, "/api/v1/xref?path=a.c&line=0&character=8").await;
    assert_eq!(s, StatusCode::OK, "body: {v}");
    assert_eq!(v["status"], "resolved");
    let t = &v["targets"][0];
    assert_eq!(t["scheme"], "scip");
    assert_eq!(t["raw_symbol"], "cxx std ext#");
    assert_eq!(
        t["location"],
        Value::Null,
        "external target has no location"
    );

    // The API reports the same published generation and counts.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(current.trim())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let (_, stats) = get(&app, "/api/v1/stats").await;
    assert_eq!(stats["generation"], report.generation);
    assert_eq!(stats["generation"], manifest["generation"]);
    assert_eq!(stats["files"], manifest["files"]);
    assert_eq!(stats["symbols"], manifest["symbols"]);
    assert_eq!(stats["refs"], manifest["refs"]);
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

#[tokio::test]
async fn context_batch_matches_file_and_xref_routes_with_utf16_and_typed_item_errors() {
    let f = fixture(&[
        (
            "utf16.c",
            "/* 😀 */ int alpha(void) { return 1; }\nint beta(void) { return alpha(); }\n",
        ),
        ("b.c", "int b(void) { return 2; }\n"),
    ]);
    let snap = f.snapshot.as_str();
    let (s, file_get) = get(
        &f.app,
        &format!("/api/v1/file?path=utf16.c&start_line=0&end_line=2&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{file_get}");
    // The emoji contributes 2 UTF-16 units; alpha starts at UTF-16 column 13.
    let (s, xref_get) = get(
        &f.app,
        &format!("/api/v1/xref?path=utf16.c&line=0&character=13&origin=l1&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{xref_get}");
    assert_eq!(xref_get["status"], "resolved");
    assert_eq!(xref_get["targets"][0]["definition"]["start_character"], 13);

    let body = serde_json::json!({
        "snapshot_id": snap,
        "items": [
            {"kind": "file", "path": "utf16.c", "start_line": 0, "end_line": 2},
            {"kind": "xref", "path": "utf16.c", "line": 0, "character": 13, "origin": "l1"},
            {"kind": "file", "path": "missing.c"},
            {"kind": "file", "path": "b.c", "start_line": 0, "end_line": 1},
            {"kind": "xref", "path": "utf16.c", "line": 99, "character": 0},
        ]
    });
    let (s, v) = post_json(&f.app, "/api/v1/context", &body).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["snapshot_id"], snap);
    assert_eq!(v["complete"], true);
    assert_eq!(v["limit_status"]["hit"], false);
    assert!(v["limit_status"]["kind"].is_null());
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(
            item["kind"],
            if index == 1 || index == 4 {
                "xref"
            } else {
                "file"
            }
        );
    }
    // Successful items are field-equal to the single-route responses.
    assert_eq!(items[0]["ok"], true);
    assert_eq!(items[0]["data"], file_get);
    assert_eq!(items[0]["data"]["lines"][0], file_get["lines"][0]);
    assert_eq!(items[1]["ok"], true);
    assert_eq!(items[1]["data"], xref_get);
    assert_eq!(
        items[1]["data"]["targets"][0]["definition"]["start_character"],
        13
    );

    // One failed item never becomes an empty success and does not stop others.
    assert_eq!(items[2]["ok"], false);
    assert_eq!(items[2]["error"]["code"], "not_found");
    assert!(items[2].get("data").is_none());
    assert_eq!(items[3]["ok"], true);
    assert_eq!(items[3]["data"]["path"], "b.c");
    assert_eq!(
        items[3]["data"]["lines"],
        serde_json::json!(["int b(void) { return 2; }"])
    );
    assert_eq!(items[4]["ok"], false);
    assert_eq!(items[4]["error"]["code"], "bad_request");
    assert!(items[4].get("data").is_none());

    assert_eq!(v["work"]["items_requested"], 5);
    assert_eq!(v["work"]["items_processed"], 5);
    assert_eq!(v["work"]["successful_items"], 3);
    assert_eq!(v["work"]["failed_items"], 2);
    assert_eq!(v["work"]["file_items_ok"], 2);
    assert_eq!(v["work"]["xref_items_ok"], 1);
    assert!(v["work"]["file_bytes_read"].as_u64().unwrap() > 0);
    assert!(v["response_bytes"].as_u64().unwrap() > 0);

    // Request-level validation happens before any item read: missing snapshot,
    // empty items, too many items, bad kind, malformed JSON and huge body.
    let (s, err) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"items": [{"kind": "file", "path": "b.c"}]}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "bad_request");
    let (s, err) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"snapshot_id": snap, "items": []}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "bad_request");
    let too_many: Vec<Value> = (0..17)
        .map(|_| serde_json::json!({"kind": "file", "path": "b.c"}))
        .collect();
    let (s, err) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"snapshot_id": snap, "items": too_many}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "bad_request");
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("no items were read"));
    let (s, err) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"snapshot_id": snap, "items": [{"kind": "graph", "q": "alpha"}]}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "bad_request");
    let (s, raw) = post_json_raw(&f.app, "/api/v1/context", b"{not json".to_vec()).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let err: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(err["code"], "bad_request");
    let huge_body = serde_json::to_vec(&serde_json::json!({
        "snapshot_id": snap,
        "items": [{"kind": "file", "path": "x".repeat(300 * 1024)}]
    }))
    .unwrap();
    let (s, raw) = post_json_raw(&f.app, "/api/v1/context", huge_body).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    let err: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(err["code"], "request_too_large");
    assert!(err["error"]
        .as_str()
        .unwrap()
        .contains("no items were read"));

    // Wrong snapshot pin is typed 409 and never reads the item.
    let (s, err) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({
            "snapshot_id": "gen-wrong",
            "items": [{"kind": "file", "path": "b.c"}]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(err["code"], "snapshot_mismatch");
}

#[tokio::test]
async fn context_batch_enforces_cumulative_work_and_output_limits() {
    // ~2.2 MiB L0 text file: one small requested line still reads the whole
    // file, so repeated items consume the cumulative work budget.
    let work_line = "x".repeat(1000);
    let work_file = format!("{}\n", vec![work_line.as_str(); 2200].join("\n"));
    // 5000 lines x ~100 chars: one file-window result is ~500 KiB, so a few
    // repeated items exceed the 2 MiB output budget while work stays small.
    let huge_line = "y".repeat(100);
    let huge_file = format!("{}\n", vec![huge_line.as_str(); 5000].join("\n"));
    let f = fixture(&[("work.txt", &work_file), ("huge.txt", &huge_file)]);
    let snap = f.snapshot.as_str();

    let output_items: Vec<Value> = (0..5)
        .map(|_| {
            serde_json::json!({
                "kind": "file", "path": "huge.txt", "start_line": 0, "end_line": 5000
            })
        })
        .collect();
    let (s, out) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"snapshot_id": snap, "items": output_items}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{}", out["error"]);
    assert_eq!(out["complete"], false);
    assert_eq!(out["limit_status"]["hit"], true);
    assert_eq!(out["limit_status"]["kind"], "response_bytes");
    assert_eq!(out["limit_status"]["limit"], 2 * 1024 * 1024);
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    let successes = items.iter().filter(|i| i["ok"] == true).count();
    assert!((1..5).contains(&successes), "{items:?}");
    let limit_errors: Vec<&Value> = items
        .iter()
        .filter(|i| i["ok"] == false && i["error"]["code"] == "batch_limit_exceeded")
        .collect();
    assert!(!limit_errors.is_empty());
    assert_eq!(limit_errors[0]["error"]["limit"]["kind"], "response_bytes");
    assert!(limit_errors[0]["error"]["limit"]["limit"]
        .as_u64()
        .is_some());
    assert!(limit_errors[0]["error"]["limit"]["used"].as_u64().is_some());
    assert!(out["partial_reason"]
        .as_str()
        .unwrap()
        .contains("response_bytes"));

    let work_items: Vec<Value> = (0..5)
        .map(|_| {
            serde_json::json!({
                "kind": "file", "path": "work.txt", "start_line": 0, "end_line": 1
            })
        })
        .collect();
    let (s, work) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"snapshot_id": snap, "items": work_items}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{work}");
    assert_eq!(work["complete"], false);
    assert_eq!(work["limit_status"]["hit"], true);
    assert_eq!(work["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(work["limit_status"]["limit"], 8 * 1024 * 1024);
    let work_list = work["items"].as_array().unwrap();
    assert_eq!(work_list.len(), 5);
    let work_successes = work_list.iter().filter(|i| i["ok"] == true).count();
    assert!((1..5).contains(&work_successes), "{work_list:?}");
    let first_limit = work_list
        .iter()
        .find(|i| i["ok"] == false && i["error"]["code"] == "batch_limit_exceeded")
        .unwrap();
    assert_eq!(first_limit["error"]["limit"]["kind"], "request_work_bytes");
    let unprocessed = work_list
        .iter()
        .filter(|i| {
            i["ok"] == false
                && i["error"]["error"]
                    .as_str()
                    .unwrap()
                    .contains("not processed")
        })
        .count();
    assert!(unprocessed >= 1, "{work_list:?}");
    assert!(work["work"]["file_bytes_read"].as_u64().unwrap() <= 8 * 1024 * 1024);
    assert!(work["work"]["items_processed"].as_u64().unwrap() < 5);
}

#[tokio::test]
async fn context_batch_charges_cross_file_xref_reads_to_work_budget() {
    let a_h = "void foo(void);\n";
    let a_c = "#include \"a.h\"\nvoid foo(void) { }\n";
    let b_c = "#include \"a.h\"\nvoid caller(void) { foo(); }\n";
    let f = fixture(&[("a.h", a_h), ("a.c", a_c), ("b.c", b_c)]);
    let line = "void caller(void) { foo(); }";
    let character = line.find("foo").unwrap() as u32 + 1;
    let snap = f.snapshot.as_str();

    // Single-route parity for a real cross-file declaration + definition.
    let (s, single_get) = get(
        &f.app,
        &format!("/api/v1/xref?path=b.c&line=1&character={character}&snapshot_id={snap}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{single_get}");
    assert_eq!(single_get["status"], "resolved");
    let locations = single_get["targets"][0]["locations"].as_array().unwrap();
    assert!(
        locations.iter().any(|l| l["path"] == "a.h"),
        "expected cross-file declaration in a.h: {single_get}"
    );
    assert!(
        locations.iter().any(|l| l["path"] == "a.c"),
        "expected cross-file definition in a.c: {single_get}"
    );

    let body = serde_json::json!({
        "snapshot_id": snap,
        "items": [
            {"kind": "xref", "path": "b.c", "line": 1, "character": character},
            {"kind": "file", "path": "b.c", "start_line": 0, "end_line": 1}
        ]
    });
    let (s, v) = post_json(&f.app, "/api/v1/context", &body).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["complete"], true);
    assert_eq!(v["items"][0]["data"], single_get);
    // xref item reads its input file plus both cross-file coordinate files;
    // the following file item re-reads b.c in its own item cache.
    let expected = (a_h.len() + a_c.len() + b_c.len() + b_c.len()) as u64;
    assert_eq!(v["work"]["file_bytes_read"], expected);
    assert!(
        expected > (b_c.len() * 2) as u64,
        "cross-file reads must contribute beyond input files"
    );
}

#[tokio::test]
async fn context_batch_rejects_cross_file_xref_read_before_exceeding_work_budget() {
    // ~300 KB cross-file declaration and definition; b.c input is tiny. Each
    // xref item reads b.c + a.h + a.c through its own cache. After 13 items
    // the shared batch budget is nearly exhausted, so the 14th item must be
    // refused when it tries to read a cross-file coordinate file (not only
    // when reading its tiny input file).
    let pad = "x".repeat(300_000);
    let a_h = format!("/* {pad} */\nvoid bigfoo(void);\n");
    let a_c = format!("#include \"a.h\"\n/* {pad} */\nvoid bigfoo(void) {{ }}\n");
    let b_c = "#include \"a.h\"\nvoid caller(void) { bigfoo(); }\n";
    let f = fixture(&[("a.h", a_h.as_str()), ("a.c", a_c.as_str()), ("b.c", b_c)]);
    let line = "void caller(void) { bigfoo(); }";
    let character = line.find("bigfoo").unwrap() as u32 + 1;
    let snap = f.snapshot.as_str();
    let items: Vec<Value> = (0..16)
        .map(|_| {
            serde_json::json!({
                "kind": "xref", "path": "b.c", "line": 1, "character": character
            })
        })
        .collect();
    let (s, v) = post_json(
        &f.app,
        "/api/v1/context",
        &serde_json::json!({"snapshot_id": snap, "items": items}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["complete"], false);
    assert_eq!(v["limit_status"]["hit"], true);
    assert_eq!(v["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(v["limit_status"]["limit"], 8 * 1024 * 1024);
    let listed = v["items"].as_array().unwrap();
    assert_eq!(listed.len(), 16);
    for (index, item) in listed.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    let first_limit_index = listed
        .iter()
        .position(|i| i["ok"] == false)
        .expect("budget must trigger");
    // Earlier items succeeded; the triggering item is an xref item whose tiny
    // input file fit, so the refusal happened at a cross-file read. All later
    // items stay ordered and are explicitly not processed.
    assert!(first_limit_index > 0, "{v}");
    let limit_items: Vec<&Value> = listed[first_limit_index..].iter().collect();
    assert!(limit_items.iter().all(|i| i["ok"] == false
        && i["error"]["code"] == "batch_limit_exceeded"
        && i["error"]["limit"]["kind"] == "request_work_bytes"));
    assert!(limit_items[0]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("source-file read"));
    assert!(limit_items[1..].iter().all(|i| i["error"]["error"]
        .as_str()
        .unwrap()
        .contains("not processed")));
    let used = v["work"]["file_bytes_read"].as_u64().unwrap();
    assert!(used <= 8 * 1024 * 1024, "{used}");
    assert!(
        used > 7 * 1024 * 1024,
        "cross-file reads must consume work: {used}"
    );
    assert_eq!(v["limit_status"]["used"], used);
    // If only input files were charged, 16 tiny b.c reads would be ~1 KiB.
    assert!(used > b_c.len() as u64 * 100);
}

#[tokio::test]
async fn context_batch_pin_does_not_cross_generations() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    write(root.path(), "a.c", "int a(void) { return 2; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);

    let pool_b = SearcherPool::open(idx.path(), 2).unwrap();
    let app_b = xref_server::router_with_workers(pool_b, None, 2, Vec::new());
    let body = serde_json::json!({
        "snapshot_id": gen_a,
        "items": [{"kind": "file", "path": "a.c"}]
    });
    let (s, err) = post_json(&app_b, "/api/v1/context", &body).await;
    assert_eq!(s, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    let body_b = serde_json::json!({
        "snapshot_id": gen_b,
        "items": [{"kind": "file", "path": "a.c"}]
    });
    let (s, ok_b) = post_json(&app_b, "/api/v1/context", &body_b).await;
    assert_eq!(s, StatusCode::OK, "{ok_b}");
    assert_eq!(
        ok_b["items"][0]["data"]["lines"],
        serde_json::json!(["int a(void) { return 2; }", ""])
    );

    // A process explicitly serving retained generation A only accepts A.
    let pool_a = SearcherPool::open_generation(idx.path(), &gen_a, 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let body_a = serde_json::json!({
        "snapshot_id": gen_a,
        "items": [{"kind": "file", "path": "a.c"}]
    });
    let (s, ok_a) = post_json(&app_a, "/api/v1/context", &body_a).await;
    assert_eq!(s, StatusCode::OK, "{ok_a}");
    assert_eq!(
        ok_a["items"][0]["data"]["lines"],
        serde_json::json!(["int a(void) { return 1; }", ""])
    );
    let (s, err) = post_json(&app_a, "/api/v1/context", &body_b).await;
    assert_eq!(s, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    // B data was never read on A: no cross-generation mixing.
    assert!(ok_a["snapshot_id"] == gen_a);
}

#[tokio::test]
async fn context_content_type_is_required_with_415_unsupported_media_type() {
    let f = fixture(&[("a.c", "int a(void) { return 0; }\n")]);
    let snap = f.snapshot.as_str();
    let body = serde_json::to_vec(&serde_json::json!({
        "snapshot_id": snap,
        "items": [{"kind": "file", "path": "a.c"}]
    }))
    .unwrap();
    for content_type in [
        None,
        Some(""),
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
        Some("application/json-patch+json"),
    ] {
        let (s, raw) =
            post_raw_with_content_type(&f.app, "/api/v1/context", content_type, body.clone()).await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{content_type:?}");
        let err: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(err["code"], "unsupported_media_type");
        assert_eq!(err["retryable"], false);
    }
    // Content-Type is checked before reading a huge body.
    let huge = vec![b'x'; 256 * 1024 + 10];
    let (s, raw) =
        post_raw_with_content_type(&f.app, "/api/v1/context", Some("text/plain"), huge).await;
    assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let err: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(err["code"], "unsupported_media_type");

    for content_type in [
        "application/json",
        "APPLICATION/JSON; charset=UTF-8",
        "application/json;charset=utf-8",
    ] {
        let (s, raw) =
            post_raw_with_content_type(&f.app, "/api/v1/context", Some(content_type), body.clone())
                .await;
        assert_eq!(s, StatusCode::OK, "{content_type}: {raw:?}");
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["complete"], true);
        assert_eq!(
            v["response_bytes"].as_u64().unwrap() as usize,
            raw.len(),
            "response_bytes must equal serialized response bytes"
        );
        assert_eq!(v["items"][0]["ok"], true);
    }
}

#[tokio::test]
async fn context_limit_accounting_partitions_items_and_matches_response_bytes() {
    let huge_line = "y".repeat(100);
    let huge_file = format!("{}\n", vec![huge_line.as_str(); 5000].join("\n"));
    let f = fixture(&[
        ("huge.txt", &huge_file),
        ("a.c", "int a(void) { return 0; }\n"),
    ]);
    let snap = f.snapshot.as_str();

    // Normal batch: successful + failed + skipped partitions requested and
    // response_bytes equals the actual response JSON length.
    let body = serde_json::to_vec(&serde_json::json!({
        "snapshot_id": snap,
        "items": [
            {"kind": "file", "path": "a.c"},
            {"kind": "file", "path": "missing.c"},
            {"kind": "xref", "path": "a.c", "line": 0, "character": 4}
        ]
    }))
    .unwrap();
    let (s, raw) =
        post_raw_with_content_type(&f.app, "/api/v1/context", Some("application/json"), body).await;
    assert_eq!(s, StatusCode::OK);
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["response_bytes"].as_u64().unwrap() as usize, raw.len());
    assert_eq!(v["work"]["successful_items"], 2);
    assert_eq!(v["work"]["failed_items"], 1);
    assert_eq!(v["work"]["skipped_items"], 0);
    assert_eq!(v["work"]["items_processed"], 3);
    assert_eq!(v["items"][1]["error"]["code"], "not_found");

    // Output-byte limit: triggering item is attempted/failed, later items are
    // skipped, every item is still present/order-preserving, response is 200.
    let items: Vec<Value> = (0..6)
        .map(|_| {
            serde_json::json!({
                "kind": "file", "path": "huge.txt", "start_line": 0, "end_line": 5000
            })
        })
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({
        "snapshot_id": snap,
        "items": items
    }))
    .unwrap();
    let (s, raw) =
        post_raw_with_content_type(&f.app, "/api/v1/context", Some("application/json"), body).await;
    assert_eq!(
        s,
        StatusCode::OK,
        "limit partial must stay 200: {:?}",
        String::from_utf8_lossy(&raw)
    );
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["complete"], false);
    assert_eq!(v["limit_status"]["hit"], true);
    assert_eq!(v["limit_status"]["kind"], "response_bytes");
    assert_eq!(v["items"].as_array().unwrap().len(), 6);
    for (index, item) in v["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    let successful = v["work"]["successful_items"].as_u64().unwrap();
    let failed = v["work"]["failed_items"].as_u64().unwrap();
    let skipped = v["work"]["skipped_items"].as_u64().unwrap();
    assert!(successful >= 1 && failed >= 1 && skipped >= 1, "{v}");
    assert_eq!(successful + failed + skipped, 6, "{v}");
    assert_eq!(v["work"]["items_requested"], 6);
    assert_eq!(v["work"]["items_processed"], successful + failed);
    assert!(
        v["work"]["items_processed"].as_u64().unwrap() < 6,
        "skipped items must not be counted as processed: {v}"
    );
    assert_eq!(v["response_bytes"].as_u64().unwrap() as usize, raw.len());
    assert!(raw.len() <= 2 * 1024 * 1024);
    for item in v["items"].as_array().unwrap() {
        if item["ok"] == false {
            let error = &item["error"];
            assert_eq!(error["code"], "batch_limit_exceeded");
            assert_eq!(error["retryable"], false);
            assert_eq!(error["limit"]["kind"], "response_bytes");
            assert!(error["limit"]["limit"].as_u64().is_some());
            assert!(error["limit"]["used"].as_u64().is_some());
        }
    }
}

struct RelationshipBase {
    root: tempfile::TempDir,
    idx: tempfile::TempDir,
    snapshot: String,
    source_id: i64,
    target_id: i64,
    local_a_id: i64,
    local_b_id: i64,
}

fn import_relationship_scip(root: &Path, idx: &Path, origin: &str) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };

    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 7],
            symbol: "cxx . demo/ Source#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: "cxx . demo/ Source#".into(),
            relationships: vec![
                Relationship {
                    symbol: "cxx . demo/ Target#".into(),
                    is_reference: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Other#".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "local 0".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . external/ Missing#".into(),
                    is_reference: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.join(format!("relationships-{origin}.scip"));
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.to_path_buf(),
        scip_path,
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
}

fn relationship_base() -> RelationshipBase {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "demo.c", "int src(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    import_relationship_scip(root.path(), idx.path(), "A");
    import_relationship_scip(root.path(), idx.path(), "B");
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let snapshot = searcher.snapshot_id().to_string();
    let rows_a = searcher.store().scip_relationships(Some("A")).unwrap();
    let rows_b = searcher.store().scip_relationships(Some("B")).unwrap();
    let row_a = rows_a
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin A local edge");
    let row_b = rows_b
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin B local edge");
    let target_id = rows_a
        .iter()
        .find(|row| row.target_symbol == "cxx . demo/ Target#")
        .expect("target edge")
        .target_symbol_id;
    assert_eq!(row_a.source_symbol_id, row_b.source_symbol_id);
    assert_ne!(row_a.target_symbol_id, row_b.target_symbol_id);
    RelationshipBase {
        root,
        idx,
        snapshot,
        source_id: row_a.source_symbol_id,
        target_id,
        local_a_id: row_a.target_symbol_id,
        local_b_id: row_b.target_symbol_id,
    }
}

fn relationship_page_json(page: &xref_index::store::RelationshipPage) -> Value {
    serde_json::json!({
        "snapshot_id": page.snapshot_id,
        "symbol_id": page.symbol_id,
        "direction": page.direction.as_str(),
        "origin": page.origin,
        "limit": page.limit,
        "edges": page.edges.iter().map(|edge| serde_json::json!({
            "relationship_id": edge.relationship_id,
            "origin": edge.origin,
            "source_symbol": edge.source_symbol,
            "target_symbol": edge.target_symbol,
            "source_symbol_id": edge.source_symbol_id,
            "target_symbol_id": edge.target_symbol_id,
            "source_file_id": edge.source_file_id,
            "source_file": edge.source_file,
            "is_reference": edge.is_reference,
            "is_implementation": edge.is_implementation,
            "is_type_definition": edge.is_type_definition,
            "is_definition": edge.is_definition,
        })).collect::<Vec<_>>(),
        "truncated": page.truncated,
    })
}

#[tokio::test]
async fn relationships_endpoint_matches_library_contract_with_two_origins_and_errors() {
    use xref_index::store::RelationshipDirection;

    let base = relationship_base();
    let snap = base.snapshot.as_str();
    let pool = SearcherPool::open(base.idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let library = Searcher::open(base.root.path(), base.idx.path()).unwrap();

    let cases = [
        (
            "outgoing A limit 2",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=outgoing&origin=A&limit=2",
                base.source_id
            ),
            base.source_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            Some(2),
        ),
        (
            "outgoing B limit 2",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=outgoing&origin=B&limit=2",
                base.source_id
            ),
            base.source_id,
            RelationshipDirection::Outgoing,
            Some("B"),
            Some(2),
        ),
        (
            "outgoing A default limit",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=outgoing&origin=A",
                base.source_id
            ),
            base.source_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        ),
        (
            "incoming target without origin",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=incoming",
                base.target_id
            ),
            base.target_id,
            RelationshipDirection::Incoming,
            None,
            None,
        ),
        (
            "incoming target origin B",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=incoming&origin=B",
                base.target_id
            ),
            base.target_id,
            RelationshipDirection::Incoming,
            Some("B"),
            None,
        ),
        (
            "incoming local A origin A",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=incoming&origin=A",
                base.local_a_id
            ),
            base.local_a_id,
            RelationshipDirection::Incoming,
            Some("A"),
            None,
        ),
        (
            "incoming local A wrong origin B is empty",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=incoming&origin=B",
                base.local_a_id
            ),
            base.local_a_id,
            RelationshipDirection::Incoming,
            Some("B"),
            None,
        ),
        (
            "empty outgoing target is empty success",
            format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=outgoing&origin=A",
                base.target_id
            ),
            base.target_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        ),
    ];

    for (label, uri, symbol_id, direction, origin, limit) in cases {
        let (status, body) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{label}: {body}");
        let library_page = library
            .relationships_one_hop(snap, symbol_id, direction, origin, limit)
            .unwrap();
        assert_eq!(
            body,
            relationship_page_json(&library_page),
            "{label}: HTTP and library must agree"
        );
        if label == "outgoing A limit 2" || label == "outgoing B limit 2" {
            assert_eq!(body["truncated"], true, "{label}");
            assert_eq!(body["edges"].as_array().unwrap().len(), 2, "{label}");
            let expected_origin = if label.contains(" A ") { "A" } else { "B" };
            assert!(body["edges"]
                .as_array()
                .unwrap()
                .iter()
                .all(|edge| edge["origin"] == expected_origin));
        }
        if label == "outgoing A default limit" {
            assert_eq!(body["limit"], 20);
            assert_eq!(body["truncated"], false);
            assert_eq!(body["edges"].as_array().unwrap().len(), 4);
        }
        if label == "incoming target without origin" {
            assert_eq!(body["edges"].as_array().unwrap().len(), 2);
            assert!(body["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["origin"] == "A"));
            assert!(body["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["origin"] == "B"));
        }
        if label == "empty outgoing target is empty success"
            || label == "incoming local A wrong origin B is empty"
        {
            assert_eq!(body["edges"], serde_json::json!([]));
            assert_eq!(body["truncated"], false);
        }
    }
    assert_ne!(base.local_a_id, base.local_b_id);

    // Explicit pin is mandatory; malformed/unknown handles and limits are
    // typed errors rather than empty successes or clamps.
    let base_uri = format!(
        "/api/v1/relationships?symbol_id={}&direction=outgoing&origin=A",
        base.source_id
    );
    let (status, err) = get(&app, &base_uri).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "bad_request");
    assert!(err["error"].as_str().unwrap().contains("snapshot_id"));
    let (status, err) = get(&app, &format!("{base_uri}&snapshot_id=")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "bad_request");
    let (status, err) = get(&app, &format!("{base_uri}&snapshot_id=wrong")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    let (status, err) = get(
        &app,
        &format!(
            "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=sideways",
            base.source_id
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "bad_request");
    let (status, err) = get(
        &app,
        &format!("/api/v1/relationships?snapshot_id={snap}&symbol_id=999999999&direction=outgoing"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    assert_eq!(err["code"], "not_found");
    for limit in [0, 101] {
        let (status, err) = get(
            &app,
            &format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=outgoing&limit={limit}",
                base.source_id
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "limit={limit}: {err}");
        assert_eq!(err["code"], "bad_request");
    }

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "/api/v1/relationships"));
    assert_eq!(caps["limits"]["relationship_limit_default"], 20);
    assert_eq!(caps["limits"]["relationship_limit_max"], 100);
    assert_eq!(caps["features"]["relationships"], true);
}

#[tokio::test]
async fn relationships_endpoint_maps_missing_origin_index_to_explicit_error() {
    use xref_index::store::RelationshipDirection;

    let base = relationship_base();
    let snap = base.snapshot.as_str();
    let db_path = base
        .idx
        .path()
        .join("generations")
        .join(&base.snapshot)
        .join("index.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_relationships_source_origin;
             DROP INDEX idx_relationships_target_origin;",
        )
        .unwrap();
    }
    let pool = SearcherPool::open(base.idx.path(), 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());

    for (direction, origin) in [("outgoing", "A"), ("incoming", "A")] {
        let symbol_id = if direction == "outgoing" {
            base.source_id
        } else {
            base.target_id
        };
        let (status, err) = get(
            &app,
            &format!(
                "/api/v1/relationships?snapshot_id={snap}&symbol_id={symbol_id}&direction={direction}&origin={origin}"
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{direction}: {err}");
        assert_eq!(err["code"], "relationship_origin_index_missing");
        assert_eq!(err["retryable"], false);
        assert!(err.get("edges").is_none(), "must not be an empty success");
        let message = err["error"].as_str().unwrap();
        let expected_index = if direction == "outgoing" {
            "idx_relationships_source_origin"
        } else {
            "idx_relationships_target_origin"
        };
        assert!(message.contains(expected_index), "{message}");
        assert!(message.contains("fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
    }

    // Unfiltered queries still work on the old snapshot (old indexes remain).
    let library = Searcher::open(base.root.path(), base.idx.path()).unwrap();
    let (status, body) = get(
        &app,
        &format!(
            "/api/v1/relationships?snapshot_id={snap}&symbol_id={}&direction=outgoing",
            base.source_id
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let library_page = library
        .relationships_one_hop(
            snap,
            base.source_id,
            RelationshipDirection::Outgoing,
            None,
            None,
        )
        .unwrap();
    assert_eq!(body, relationship_page_json(&library_page));
    assert_eq!(body["edges"].as_array().unwrap().len(), 8);
}
