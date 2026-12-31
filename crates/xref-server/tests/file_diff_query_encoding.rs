//! Strict diff query key/value encoding tests (#81).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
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
    git(
        root,
        &["config", "user.email", "diff-encoding@example.test"],
    );
    git(root, &["config", "user.name", "Diff Encoding Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn build_generation(root: &Path, index: &Path) -> String {
    build_index(&IndexOptions::new(root, index)).unwrap();
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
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

fn app_with_pair(index: &Path, gen_a: &str, gen_b: &str, root: Option<PathBuf>) -> axum::Router {
    let new_pool = SearcherPool::open_generation(index, gen_b, 2).unwrap();
    let old_pool = SearcherPool::open_generation(index, gen_a, 2).unwrap();
    xref_server::router_with_workers_and_file_diff_pair(
        new_pool,
        Some(old_pool),
        None,
        2,
        Vec::new(),
        root,
    )
}

#[tokio::test]
async fn file_diff_http_strictly_validates_query_keys_and_values_without_double_decoding() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    let percent_file = "src/liter%ZZ.c";
    let replacement_file = "src/t\u{fffd}.c";
    let double_percent_file = "src/double%25.c";
    let plus_file = "src/中文 空格+加号 file.c";
    for (path, content) in [
        (percent_file, "percent old\n"),
        (replacement_file, "replacement old\n"),
        (double_percent_file, "double percent old\n"),
        (plus_file, "unicode plus old\n"),
    ] {
        write(&repo, path, content);
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "encoding A"]);
    let gen_a = build_generation(&repo, &index);
    for (path, content) in [
        (percent_file, "percent new\n"),
        (replacement_file, "replacement new\n"),
        (double_percent_file, "double percent new\n"),
        (plus_file, "unicode plus new\n"),
    ] {
        write(&repo, path, content);
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "encoding B"]);
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);

    let app = app_with_pair(&index, &gen_a, &gen_b, Some(repo.clone()));
    let before = tree_snapshot(&repo);

    // %25 -> literal %, %EF%BF%BD -> U+FFFD, %2B -> literal + and unencoded +
    // -> space; all are decoded exactly once for matching.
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
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path={encoded_path}"
        );
        let (status, body) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{encoded_path}: {body}");
        assert_eq!(body["old_snapshot_id"], gen_a);
        assert_eq!(body["new_snapshot_id"], gen_b);
        assert_eq!(body["path"], expected_path);
        assert_eq!(body["complete"], true);
        assert_eq!(body["truncated"], false);
        assert!(!body["hunks"].as_array().unwrap().is_empty(), "{body}");
    }

    // Malformed percent escapes, invalid UTF-8, malformed keys, duplicates and
    // unknown/percent-encoded budget keys are strict typed 400 before Git.
    for bad_uri in [
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src/liter%ZZ.c"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src/t%FF.c"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id=%FF&new_snapshot_id={gen_b}&path=src/liter%25ZZ.c"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src/%2"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&max%5Flines=1"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&root=%2Felsewhere"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&commit=deadbeef"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&x%ZZ=1"
        ),
        format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&path=src%2Fb.c"
        ),
    ] {
        let (status, error) = get(&app, &bad_uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        let message = error["error"].as_str().unwrap();
        assert!(
            message.contains("percent-encoding")
                || message.contains("not accepted")
                || message.contains("duplicate"),
            "unexpected strict encoding error for {bad_uri}: {error}"
        );
        assert!(error.get("hunks").is_none(), "{error}");
    }
    assert_eq!(tree_snapshot(&repo), before);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Malformed query values are rejected before unavailable-pair resolution:
    // an unconfigured app returns 400 for malformed encoding, not 409.
    let unconfigured_pool = SearcherPool::open_generation(&index, &gen_b, 2).unwrap();
    let unconfigured = xref_server::router_with_workers_and_file_diff_pair(
        unconfigured_pool,
        None,
        None,
        2,
        Vec::new(),
        Some(repo.clone()),
    );
    let (status, error) = get(
        &unconfigured,
        &format!(
            "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src/bad%ZZ.c"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("percent-encoding"));
}
