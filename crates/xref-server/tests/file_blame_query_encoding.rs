//! Strict blame query-value encoding tests (#78 review).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "encoding@example.test"]);
    git(root, &["config", "user.name", "Encoding Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn file_blame_http_strictly_validates_query_values_without_double_decoding() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    // Real files for paired positive/negative encoding controls.
    let percent_file = "src/liter%ZZ.c";
    let replacement_file = "src/t\u{fffd}.c";
    let double_percent_file = "src/double%25.c";
    let plus_file = "src/中文 空格+加号 file.c";
    for (path, content) in [
        (percent_file, "percent literal\n"),
        (replacement_file, "replacement char\n"),
        (double_percent_file, "double percent literal\n"),
        (plus_file, "unicode plus\n"),
    ] {
        write(&repo, path, content);
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "encoding fixtures"]);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let pool = SearcherPool::open(&index, 2).unwrap();
    let app = xref_server::router_with_workers_and_history_root(
        pool,
        None,
        2,
        Vec::new(),
        Some(repo.clone()),
    );
    let snap = generation;

    // %25 -> literal %, %EF%BF%BD -> U+FFFD; %2B -> literal + stays once-decoded.
    for (encoded_path, expected_path) in [
        ("src/liter%25ZZ.c", percent_file),
        ("src/t%EF%BF%BD.c", replacement_file),
        ("src/double%2525.c", double_percent_file),
        (
            "src/%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B%E5%8A%A0%E5%8F%B7+file.c",
            plus_file,
        ),
    ] {
        let uri = format!(
            "/api/v1/file/blame?snapshot_id={snap}&path={encoded_path}&start_line=1&end_line=1"
        );
        let (status, body) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{encoded_path}: {body}");
        assert_eq!(body["path"], expected_path);
        assert_eq!(body["complete"], true);
        assert_eq!(body["lines"][0]["line_number"], 1);
        assert_eq!(body["lines"][0]["source_path"], expected_path);
    }

    let before = tree_snapshot(&repo);
    // Malformed percent escapes and invalid UTF-8 in any value are typed 400
    // before Git and never silently produce an empty/complete or wrong file.
    for (bad_uri, expect_strict_value_message) in [
        (
            format!("/api/v1/file/blame?snapshot_id={snap}&path=src/liter%ZZ.c&start_line=1&end_line=1"),
            true,
        ),
        (
            format!("/api/v1/file/blame?snapshot_id={snap}&path=src/t%FF.c&start_line=1&end_line=1"),
            true,
        ),
        (
            "/api/v1/file/blame?snapshot_id=%FF&path=src/liter%25ZZ.c&start_line=1&end_line=1"
                .to_string(),
            true,
        ),
        (
            format!(
                "/api/v1/file/blame?snapshot_id={snap}&path=src/liter%25ZZ.c&start_line=1%ZZ&end_line=1"
            ),
            false,
        ),
        (
            format!(
                "/api/v1/file/blame?snapshot_id={snap}&path=src/liter%25ZZ.c&start_line=1&end_line=%FF"
            ),
            false,
        ),
        (
            format!("/api/v1/file/blame?snapshot_id={snap}&path=src/liter%2&start_line=1&end_line=1"),
            true,
        ),
    ] {
        let (status, error) = get(&app, &bad_uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        assert!(error.get("lines").is_none(), "{error}");
        if expect_strict_value_message {
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("percent-encoding or invalid UTF-8"),
                "unexpected error: {error}"
            );
        }
    }
    assert_eq!(tree_snapshot(&repo), before);

    // Malformed query values are rejected before root/Git resolution: an
    // otherwise unavailable repository root cannot turn them into a 409.
    let no_root_repo = tmp.path().join("no-root-repo");
    init_repo(&no_root_repo);
    write(&no_root_repo, "src/a.c", "one\n");
    git(&no_root_repo, &["add", "-A"]);
    git(&no_root_repo, &["commit", "-q", "-m", "base"]);
    let no_root_index = tmp.path().join("no-root-index");
    build_index(&IndexOptions::new(&no_root_repo, &no_root_index)).unwrap();
    let no_root_pool = SearcherPool::open(&no_root_index, 2).unwrap();
    let no_root_snap = no_root_pool.snapshot_id().to_string();
    let non_git_root = tmp.path().join("non-git-root");
    fs::create_dir_all(&non_git_root).unwrap();
    let no_root_app = xref_server::router_with_workers_and_history_root(
        no_root_pool,
        None,
        2,
        Vec::new(),
        Some(non_git_root),
    );
    let (status, error) = get(
        &no_root_app,
        &format!(
            "/api/v1/file/blame?snapshot_id={no_root_snap}&path=src/bad%ZZ.c&start_line=1&end_line=1"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");
}
