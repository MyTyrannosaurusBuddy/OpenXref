//! HTTP contract tests for fixed-snapshot directory first-parent history (#93).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::history::{
    directory_first_parent_history_for_snapshot, DirectoryHistory, DirectoryHistoryOptions,
    DIRECTORY_RENAME_BOUNDARY_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

const TARGET: &str = "src/中文 空格%目录";
const SIBLING: &str = "src/中文 空格%目录_extra";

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

fn git_optional(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "directory-http@example.test"],
    );
    git(root, &["config", "user.name", "Directory HTTP Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn read_manifest(index: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = read_manifest(index, &generation);
    (generation, manifest)
}

fn app_for_generation(
    index: &Path,
    generation: Option<&str>,
    history_root: Option<PathBuf>,
) -> (axum::Router, String) {
    let pool = match generation {
        Some(generation) => SearcherPool::open_generation(index, generation, 2).unwrap(),
        None => SearcherPool::open(index, 2).unwrap(),
    };
    let snapshot = pool.snapshot_id().to_string();
    let app =
        xref_server::router_with_workers_and_history_root(pool, None, 2, Vec::new(), history_root);
    (app, snapshot)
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

fn directory_uri(snapshot_id: &str, path: &str, extra: &str) -> String {
    format!(
        "/api/v1/directory/history?snapshot_id={snapshot_id}&path={}{extra}",
        query_encode(path)
    )
}

async fn request(
    app: &axum::Router,
    method: Method,
    uri: &str,
) -> (StatusCode, Option<String>, Vec<u8>) {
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
    let allow = res
        .headers()
        .get("allow")
        .map(|value| value.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, allow, bytes.to_vec())
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, _, bytes) = request(app, Method::GET, uri).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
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

fn expected_history_json(snapshot_id: &str, history: &DirectoryHistory) -> Value {
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": history.recorded_commit,
        "path": history.path,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries,
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "has_next": history.has_next,
        "range_exhausted": history.range_exhausted,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })
}

fn oracle_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let spec = format!("{commit}:{path}");
    let oid = git_optional(repo, &["rev-parse", "--verify", &spec])?;
    let kind = git_optional(repo, &["cat-file", "-t", &oid])?;
    (kind == "tree").then_some(oid)
}

fn oracle_first_parent_hits(repo: &Path, anchor: &str, path: &str) -> Vec<String> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut hits = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = oracle_tree_oid(repo, commit, path);
        let first_parent = if index + 1 < commits.len() {
            oracle_tree_oid(repo, commits[index + 1], path)
        } else {
            None
        };
        if current != first_parent {
            hits.push((*commit).to_string());
        }
    }
    hits
}

fn entry_commits(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect()
}

fn assert_directory_response_contract(body: &Value) {
    for forbidden in ["root", "repo", "next_page_token", "cursor", "next_cursor"] {
        assert!(
            body.get(forbidden).is_none(),
            "unexpected {forbidden}: {body}"
        );
    }
}

struct MergeFixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    manifest_a: Value,
    gen_b: String,
    manifest_b: Value,
    gen_c: String,
    manifest_c: Value,
    _commit_c: String,
}

fn merge_fixture() -> MergeFixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, &format!("{TARGET}/deep/one.txt"), "v0\n");
    write(&repo, &format!("{SIBLING}/noise.txt"), "n0\n");
    write(&repo, "other.txt", "o0\n");
    let _c0 = commit_all(&repo, "root add target");
    write(&repo, &format!("{TARGET}/deep/one.txt"), "v1\n");
    let _c1 = commit_all(&repo, "edit target nested");
    let (gen_a, manifest_a) = build_generation(&repo, &index);

    write(&repo, &format!("{SIBLING}/noise.txt"), "n1\n");
    let _c2 = commit_all(&repo, "edit sibling prefix only");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_target"]);
    write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
    let _feature = commit_all(&repo, "side branch adds target file");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "o1\n");
    let _m1 = commit_all(&repo, "main edits other");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_target",
            "-m",
            "merge target change",
        ],
    );
    let merge = git(&repo, &["rev-parse", "HEAD"]);
    assert!(!merge.is_empty());
    let (gen_b, manifest_b) = build_generation(&repo, &index);

    git(&repo, &["rm", "-r", "-q", "--", TARGET]);
    let _deleted = commit_all(&repo, "delete target directory");
    write(&repo, &format!("{TARGET}/new.txt"), "new\n");
    let _recreated = commit_all(&repo, "recreate target directory");
    write(&repo, "other.txt", "o2\n");
    let commit_c = commit_all(&repo, "edit unrelated after recreate");
    let (gen_c, manifest_c) = build_generation(&repo, &index);

    // Dirty worktree and untracked file after the pinned C generation.
    write(&repo, &format!("{TARGET}/dirty.txt"), "dirty\n");
    write(&repo, "untracked.txt", "untracked\n");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
    MergeFixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
        manifest_a,
        gen_b,
        manifest_b,
        gen_c,
        manifest_c,
        _commit_c: commit_c,
    }
}

#[tokio::test]
async fn directory_history_http_matches_same_pin_library_oracle_with_merge_delete_recreate_and_budgets(
) {
    let fx = merge_fixture();
    let oracle_a = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let oracle_b = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let oracle_c = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_c,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle_a.complete);
    assert!(oracle_b.complete);
    assert!(oracle_c.complete);

    // Independent Git oracle for commit lists.
    assert_eq!(
        oracle_a
            .entries
            .iter()
            .map(|entry| entry.commit.clone())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&fx.repo, &oracle_a.recorded_commit, TARGET)
    );
    assert_eq!(
        oracle_b
            .entries
            .iter()
            .map(|entry| entry.commit.clone())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&fx.repo, &oracle_b.recorded_commit, TARGET)
    );
    assert_eq!(
        oracle_c
            .entries
            .iter()
            .map(|entry| entry.commit.clone())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&fx.repo, &oracle_c.recorded_commit, TARGET)
    );
    // Merge changes the target relative to its first parent and is recorded
    // once; the side branch commit itself is not listed.
    assert!(oracle_b
        .entries
        .iter()
        .any(|entry| entry.commit == oracle_b.recorded_commit));
    assert_eq!(oracle_b.entries.len(), 3);
    // Delete and recreate are both explicit tree changes in C; C's head commit
    // itself only edited an unrelated file, so it is not an entry.
    assert_eq!(oracle_c.entries.len(), 5);
    assert!(!oracle_c
        .entries
        .iter()
        .any(|entry| entry.commit == oracle_c.recorded_commit));

    let before_git = tree_snapshot(&fx.repo.join(".git"));
    let before_repo = tree_snapshot(&fx.repo);

    let fixed_root = Some(fx.repo.clone());
    let (app_a, snap_a) = app_for_generation(&fx.index, Some(&fx.gen_a), fixed_root.clone());
    let (app_b, snap_b) = app_for_generation(&fx.index, Some(&fx.gen_b), fixed_root.clone());
    let (app_c, snap_c) = app_for_generation(&fx.index, None, fixed_root.clone());
    assert_eq!(snap_a, fx.gen_a);
    assert_eq!(snap_b, fx.gen_b);
    assert_eq!(snap_c, fx.gen_c);

    for (app, snap, oracle, label) in [
        (&app_a, &snap_a, &oracle_a, "A"),
        (&app_b, &snap_b, &oracle_b, "B"),
        (&app_c, &snap_c, &oracle_c, "C"),
    ] {
        let (status, body) = get(app, &directory_uri(snap, TARGET, "")).await;
        assert_eq!(status, StatusCode::OK, "{label}: {body}");
        assert_eq!(
            body,
            expected_history_json(snap, oracle),
            "{label}: exact #92 oracle parity"
        );
        assert_directory_response_contract(&body);
        assert_eq!(body["path"], TARGET);
        assert_eq!(body["max_commits_scanned"], 256);
        assert_eq!(body["max_output_bytes"], 262_144);
        assert_eq!(body["complete"], true);
        assert_eq!(body["truncated"], false);
        assert_eq!(body["shallow"], false);
        assert_eq!(body["has_next"], false);
        assert_eq!(body["range_exhausted"], true);
        assert_eq!(body["renames_followed"], false);
        assert_eq!(body["rename_boundary_note"], DIRECTORY_RENAME_BOUNDARY_NOTE);
        assert_eq!(body["incomplete_reasons"], json!([]));
        assert_eq!(
            entry_commits(&body),
            entry_commits(&json!({"entries": oracle.entries}))
        );
    }
    let (_, body_a) = get(&app_a, &directory_uri(&snap_a, TARGET, "")).await;
    assert_eq!(entry_commits(&body_a).len(), 2);
    let (_, body_b) = get(&app_b, &directory_uri(&snap_b, TARGET, "")).await;
    assert_eq!(body_b["recorded_commit"], oracle_b.recorded_commit.as_str());
    assert_eq!(entry_commits(&body_b).len(), 3);
    // B legitimately includes A's recorded commit in its ancestry, but none
    // of later C's commits (C's head/oracle recorded commit is unrelated).
    assert!(entry_commits(&body_b).contains(&oracle_a.recorded_commit));
    assert!(!entry_commits(&body_b).contains(&oracle_c.recorded_commit));
    let (_, body_c) = get(&app_c, &directory_uri(&snap_c, TARGET, "")).await;
    assert_eq!(entry_commits(&body_c).len(), 5);
    assert!(!body_c
        .to_string()
        .contains(&fx.repo.to_string_lossy().to_string()));

    // Budget combinations return explicit partial 200 responses matching #92.
    for (extra, options) in [
        (
            "&max_commits_scanned=2",
            DirectoryHistoryOptions {
                max_commits_scanned: 2,
                ..Default::default()
            },
        ),
        (
            "&max_output_bytes=1",
            DirectoryHistoryOptions {
                max_output_bytes: 1,
                ..Default::default()
            },
        ),
        (
            "&max_commits_scanned=2&max_output_bytes=1",
            DirectoryHistoryOptions {
                max_commits_scanned: 2,
                max_output_bytes: 1,
            },
        ),
    ] {
        let oracle =
            directory_first_parent_history_for_snapshot(&fx.repo, &fx.manifest_c, TARGET, options)
                .unwrap();
        assert!(!oracle.complete);
        let (status, body) = get(&app_c, &directory_uri(&snap_c, TARGET, extra)).await;
        assert_eq!(status, StatusCode::OK, "{extra}: {body}");
        assert_eq!(
            body,
            expected_history_json(&snap_c, &oracle),
            "{extra}: #92 oracle parity for partial budgets"
        );
        assert_eq!(body["max_commits_scanned"], options.max_commits_scanned);
        assert_eq!(body["max_output_bytes"], options.max_output_bytes);
        assert_eq!(body["complete"], false);
        assert_eq!(body["truncated"], true);
        assert_directory_response_contract(&body);
    }
    let (_, scan_body) = get(
        &app_c,
        &directory_uri(&snap_c, TARGET, "&max_commits_scanned=2"),
    )
    .await;
    assert_eq!(scan_body["commits_scanned"], 2);
    assert_eq!(scan_body["has_next"], false);
    assert_eq!(scan_body["range_exhausted"], false);
    assert_eq!(
        scan_body["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    // C's head edits only an unrelated file (scanned non-hit), then the
    // recreate commit is the only hit inside the first two scanned commits.
    assert_eq!(scan_body["entries"].as_array().unwrap().len(), 1);

    let (_, byte_body) = get(
        &app_c,
        &directory_uri(&snap_c, TARGET, "&max_output_bytes=1"),
    )
    .await;
    assert_eq!(byte_body["entries"], json!([]));
    assert_eq!(byte_body["output_bytes"], 0);
    assert_eq!(byte_body["has_next"], true);
    assert_eq!(byte_body["range_exhausted"], false);
    assert_eq!(byte_body["complete"], false);
    assert_eq!(byte_body["truncated"], true);
    assert_eq!(
        byte_body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );

    let (_, both_body) = get(
        &app_c,
        &directory_uri(&snap_c, TARGET, "&max_commits_scanned=2&max_output_bytes=1"),
    )
    .await;
    assert_eq!(
        both_body["incomplete_reasons"],
        json!(["commit_scan_limit_reached", "output_byte_limit_reached"])
    );
    assert_eq!(both_body["complete"], false);
    assert_eq!(both_body["truncated"], true);

    // Wrong/old pins are typed 409 snapshot_mismatch and never switch readers.
    for (app, wrong) in [
        (&app_c, fx.gen_a.as_str()),
        (&app_c, fx.gen_b.as_str()),
        (&app_b, fx.gen_c.as_str()),
        (&app_a, fx.gen_b.as_str()),
    ] {
        let (status, error) = get(app, &directory_uri(wrong, TARGET, "")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{wrong}: {error}");
        assert_eq!(error["code"], "snapshot_mismatch");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
    }
    assert_eq!(tree_snapshot(&fx.repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&fx.repo), before_repo);
    assert!(!fx.repo.join(".git").join("index.lock").exists());
}

#[tokio::test]
async fn directory_history_http_query_encoding_types_head_and_capabilities() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    // Two distinct literal directories to prove single decoding/no double
    // decoding: "pct%dir" and "pct%25dir".
    write(&repo, "src/pct%dir/a.txt", "single percent\n");
    write(&repo, "src/pct%25dir/b.txt", "double percent\n");
    write(&repo, "src/readable/file.txt", "file\n");
    let _first = commit_all(&repo, "root add literal dirs and file");
    write(&repo, "src/pct%25dir/c.txt", "second edit\n");
    let _second = commit_all(&repo, "edit pct%25dir");
    write(&repo, "src/readable/file.txt", "file 2\n");
    let _third = commit_all(&repo, "edit readable dir");
    let (_gen, manifest) = build_generation(&repo, &index);
    let oracle = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        "src/pct%25dir",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let oracle_single = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        "src/pct%dir",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let (app, snap) = app_for_generation(&index, None, Some(repo.clone()));

    // One-time form decoding: `%2525` -> `%25` (not `%`).
    let uri_double = format!(
        "/api/v1/directory/history?snapshot_id={snap}&path={}",
        query_encode("src/pct%25dir")
    );
    let (status, body) = get(&app, &uri_double).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, expected_history_json(&snap, &oracle));
    assert_eq!(body["path"], "src/pct%25dir");
    let uri_single = format!(
        "/api/v1/directory/history?snapshot_id={snap}&path={}",
        query_encode("src/pct%dir")
    );
    let (status, body_single) = get(&app, &uri_single).await;
    assert_eq!(status, StatusCode::OK, "{body_single}");
    assert_eq!(body_single, expected_history_json(&snap, &oracle_single));
    assert_eq!(body_single["path"], "src/pct%dir");

    // Required params, invalid paths and typed DirectoryUnavailable are 400/404.
    for uri in [
        format!("/api/v1/directory/history?path={}", query_encode(TARGET)),
        format!("/api/v1/directory/history?snapshot_id={snap}&path="),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=..%2Fescape"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=%2Fabs"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=."),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2F..%2Fx"),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false, "{uri}: {error}");
        assert!(error.get("entries").is_none());
    }
    let (status, error) = get(&app, &directory_uri("wrong-pin", "src/readable", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
    for (bad_path, expected_error) in [
        ("src/readable/file.txt", "not a tree"),
        ("src/missing", "does not exist"),
    ] {
        let (status, error) = get(&app, &directory_uri(&snap, bad_path, "")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad_path}: {error}");
        assert_eq!(error["code"], "not_found", "{bad_path}: {error}");
        assert!(error["error"].as_str().unwrap().contains(expected_error));
        assert!(error.get("entries").is_none());
    }
    // Missing path field (vs empty value) is 400.
    let (status, error) = get(
        &app,
        &format!("/api/v1/directory/history?snapshot_id={snap}"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");
    // Path missing on the recorded commit is 404.
    let (status, error) = get(&app, &directory_uri(&snap, TARGET, "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");

    // Strict budget parsing and bounds: no clamp, non-decimal rejected.
    for (name, bad) in [
        ("max_commits_scanned", "0"),
        ("max_commits_scanned", "4097"),
        ("max_commits_scanned", "abc"),
        ("max_commits_scanned", "+1"),
        ("max_commits_scanned", "%2B1"),
        ("max_commits_scanned", "1.0"),
        ("max_commits_scanned", "-1"),
        ("max_commits_scanned", ""),
        (
            "max_commits_scanned",
            "9999999999999999999999999999999999999999",
        ),
        ("max_output_bytes", "0"),
        ("max_output_bytes", "1048577"),
        ("max_output_bytes", "abc"),
        ("max_output_bytes", "+1"),
        ("max_output_bytes", "%2B1"),
        ("max_output_bytes", "1.0"),
        ("max_output_bytes", "-1"),
        ("max_output_bytes", ""),
    ] {
        let uri = directory_uri(&snap, "src/readable", &format!("&{name}={bad}"));
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}={bad:?}: {error}");
        assert_eq!(error["code"], "bad_request", "{name}={bad:?}: {error}");
        assert_eq!(error["retryable"], false, "{name}={bad:?}: {error}");
        assert!(error.get("entries").is_none());
    }
    // Valid strict bounds at both endpoints are echoed and partial/complete
    // according to the #92 library semantics.
    let (status, body) = get(
        &app,
        &directory_uri(
            &snap,
            "src/readable",
            "&max_commits_scanned=1&max_output_bytes=1",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["max_commits_scanned"], 1);
    assert_eq!(body["max_output_bytes"], 1);
    assert_eq!(body["complete"], false);
    assert_eq!(body["truncated"], true);
    assert_eq!(
        body["incomplete_reasons"],
        json!(["commit_scan_limit_reached", "output_byte_limit_reached"])
    );

    // Strict query whitelist, duplicates (including encoded variants),
    // unknown/encoded keys and malformed percent/UTF-8 are typed 400.
    for uri in [
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&limit=1"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&cursor=x"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&repo=x"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&root=x"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&commit=x"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&max%5Flimit=1"),
        format!("/api/v1/directory/history?snapshot_id={snap}&snapshot_id={snap}&path=src%2Freadable"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&path=src%2Freadable"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&max_commits_scanned=1&max_commits_scanned=2"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&max_output_bytes=1&max_output_bytes=2"),
        format!("/api/v1/directory/history?snapshot_id={snap}&snapshot%5Fid={snap}&path=src%2Freadable"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=%E4"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=%"),
        format!("/api/v1/directory/history?snapshot_id={snap}&path=%ZZ"),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false, "{uri}: {error}");
    }
    let (status, error) = get(
        &app,
        &format!("/api/v1/directory/history?snapshot_id={snap}&path=src%2Freadable&%ZZ=1"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");

    // HEAD is explicitly 405 + Allow: GET, empty body, and performs no
    // history work: on a non-Git authorized root HEAD still 405 while GET
    // reports typed repository-unavailable.
    let head_uri = directory_uri(&snap, "src/readable", "");
    let (status, allow, body) = request(&app, Method::HEAD, &head_uri).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));
    assert!(body.is_empty());
    let (status, _, body) = request(&app, Method::HEAD, &format!("{head_uri}&path=%E4")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(body.is_empty());
    let (status, body) = get(&app, &head_uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        expected_history_json(&snap, &oracle_single_path(&repo, &manifest))
    );
    let plain = tmp.path().join("plain-root");
    fs::create_dir_all(&plain).unwrap();
    let (plain_app, plain_snap) = app_for_generation(&index, None, Some(plain));
    let plain_uri = directory_uri(&plain_snap, "src/readable", "");
    let (status, allow, body) = request(&plain_app, Method::HEAD, &plain_uri).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));
    assert!(body.is_empty());
    let (status, error) = get(&plain_app, &plain_uri).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");

    // Capabilities advertise the independent feature/endpoint/limits and keep
    // existing history fields; existing #70 route still works and #84 remains
    // disabled by default.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/directory/history"));
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/history"));
    assert_eq!(caps["features"]["directory_history"], true);
    assert_eq!(caps["features"]["file_history"], true);
    assert_eq!(caps["limits"]["directory_history_commit_scan_default"], 256);
    assert_eq!(caps["limits"]["directory_history_commit_scan_max"], 4096);
    assert_eq!(
        caps["limits"]["directory_history_output_bytes_default"],
        262_144
    );
    assert_eq!(
        caps["limits"]["directory_history_output_bytes_max"],
        1_048_576
    );
    assert_eq!(caps["limits"]["history_commit_scan_default"], 256);
    assert_eq!(caps["limits"]["history_commit_scan_max"], 4096);
    assert_eq!(caps["limits"]["history_output_bytes_default"], 262_144);
    assert_eq!(caps["limits"]["history_output_bytes_max"], 1_048_576);

    let (status, file_history) = get(
        &app,
        &format!(
            "/api/v1/file/history?snapshot_id={snap}&path={}",
            query_encode("src/readable/file.txt")
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file_history}");
    let (status, pages_error) = get(
        &app,
        &format!(
            "/api/v1/file/history/pages?snapshot_id={snap}&path={}",
            query_encode("src/readable/file.txt")
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{pages_error}");
    assert_eq!(pages_error["code"], "file_history_pages_unavailable");

    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[tokio::test]
async fn directory_history_http_pin_compare_keeps_raw_pin_byte_literal() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/readable/file.txt", "v1\n");
    let _ = commit_all(&repo, "add readable dir");
    let (_gen, _manifest) = build_generation(&repo, &index);
    let (app, snap) = app_for_generation(&index, None, Some(repo.clone()));

    let (status, ok) = get(&app, &directory_uri(&snap, "src/readable", "")).await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    let (status, error) = get(&app, &directory_uri(&snap, "src/readable/file.txt", "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");

    // Non-empty padded pins never trim into a match, for both existing and
    // missing directories; blank-only pins remain 400.
    for wrapped in [
        format!(" {snap}"),
        format!("{snap} "),
        format!(" {snap} "),
        format!("\t{snap}\t"),
        format!("\u{00a0}{snap}\u{00a0}"),
    ] {
        for path in ["src/readable", "src/missing-dir"] {
            let uri = format!(
                "/api/v1/directory/history?snapshot_id={}&path={}",
                query_encode(&wrapped),
                query_encode(path)
            );
            let (status, error) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::CONFLICT, "{wrapped:?} {path}: {error}");
            assert_eq!(error["code"], "snapshot_mismatch");
            assert_eq!(error["retryable"], false);
            assert!(error.get("entries").is_none());
        }
    }
    for blank in ["", " ", "\t", "\u{00a0}"] {
        let uri = format!(
            "/api/v1/directory/history?snapshot_id={}&path={}",
            query_encode(blank),
            query_encode("src/readable")
        );
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blank:?}: {error}");
        assert_eq!(error["code"], "bad_request");
    }
}

fn oracle_single_path(repo: &Path, manifest: &Value) -> DirectoryHistory {
    directory_first_parent_history_for_snapshot(
        repo,
        manifest,
        "src/readable",
        DirectoryHistoryOptions::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn directory_history_http_shallow_and_missing_tree_are_explicit_partial_or_typed() {
    let tmp = tempfile::tempdir().unwrap();

    // Shallow repo: manifest fallback root (history_root=None), boundary not
    // misreported as root creation, partial budgets preserve all distinctions.
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/area/file.txt", "v0\n");
    let _s1 = commit_all(&shallow_repo, "s1 root");
    write(&shallow_repo, "src/area/file.txt", "v1\n");
    let boundary = commit_all(&shallow_repo, "s2 boundary");
    write(&shallow_repo, "other.txt", "other\n");
    let _s3 = commit_all(&shallow_repo, "s3 unrelated");
    write(&shallow_repo, "src/area/file.txt", "v2\n");
    let _s4 = commit_all(&shallow_repo, "s4 edit area");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    assert_eq!(
        git(&shallow_repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let (gen_shallow, manifest_shallow) = build_generation(&shallow_repo, &shallow_index);
    let shallow_oracle = directory_first_parent_history_for_snapshot(
        &shallow_repo,
        &manifest_shallow,
        "src/area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(shallow_oracle.shallow);
    assert!(!shallow_oracle.complete);
    let (shallow_app, shallow_snap) = app_for_generation(&shallow_index, None, None);
    assert_eq!(shallow_snap, gen_shallow);
    let (status, shallow_body) =
        get(&shallow_app, &directory_uri(&shallow_snap, "src/area", "")).await;
    assert_eq!(status, StatusCode::OK, "{shallow_body}");
    assert_eq!(
        shallow_body,
        expected_history_json(&shallow_snap, &shallow_oracle)
    );
    assert_eq!(shallow_body["shallow"], true);
    assert_eq!(shallow_body["complete"], false);
    assert_eq!(shallow_body["truncated"], false);
    assert_eq!(
        shallow_body["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    assert_directory_response_contract(&shallow_body);

    for (extra, options) in [
        (
            "&max_commits_scanned=1",
            DirectoryHistoryOptions {
                max_commits_scanned: 1,
                ..Default::default()
            },
        ),
        (
            "&max_output_bytes=1",
            DirectoryHistoryOptions {
                max_output_bytes: 1,
                ..Default::default()
            },
        ),
        (
            "&max_commits_scanned=1&max_output_bytes=1",
            DirectoryHistoryOptions {
                max_commits_scanned: 1,
                max_output_bytes: 1,
            },
        ),
    ] {
        let oracle = directory_first_parent_history_for_snapshot(
            &shallow_repo,
            &manifest_shallow,
            "src/area",
            options,
        )
        .unwrap();
        assert!(!oracle.complete && !oracle.incomplete_reasons.is_empty());
        let (status, body) = get(
            &shallow_app,
            &directory_uri(&shallow_snap, "src/area", extra),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{extra}: {body}");
        assert_eq!(body, expected_history_json(&shallow_snap, &oracle));
        assert_eq!(body["complete"], false);
        assert!(body["incomplete_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "shallow_repository"));
        assert_directory_response_contract(&body);
    }
    let (_, shallow_scan) = get(
        &shallow_app,
        &directory_uri(&shallow_snap, "src/area", "&max_commits_scanned=1"),
    )
    .await;
    assert_eq!(
        shallow_scan["incomplete_reasons"],
        json!(["commit_scan_limit_reached", "shallow_repository"])
    );
    let (_, shallow_bytes) = get(
        &shallow_app,
        &directory_uri(&shallow_snap, "src/area", "&max_output_bytes=1"),
    )
    .await;
    assert_eq!(
        shallow_bytes["incomplete_reasons"],
        json!(["output_byte_limit_reached", "shallow_repository"])
    );

    // Missing directly compared target tree object is typed 409
    // history_object_missing; a valid sibling directory remains 200.
    let missing_repo = tmp.path().join("missing-tree-repo");
    let missing_index = tmp.path().join("missing-tree-index");
    init_repo(&missing_repo);
    write(&missing_repo, "src/target/a.txt", "target\n");
    write(&missing_repo, "src/other/b.txt", "other\n");
    let _m1 = commit_all(&missing_repo, "add target and other");
    write(&missing_repo, "src/target/c.txt", "target 2\n");
    let missing_head = commit_all(&missing_repo, "edit target");
    let (missing_gen, _) = build_generation(&missing_repo, &missing_index);
    let target_tree = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_head}:src/target")],
    );
    let tree_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&target_tree[..2])
        .join(&target_tree[2..]);
    assert!(tree_object.is_file(), "expected loose target tree object");
    fs::remove_file(&tree_object).unwrap();
    let (missing_app, missing_snap) =
        app_for_generation(&missing_index, None, Some(missing_repo.clone()));
    assert_eq!(missing_snap, missing_gen);
    let (status, error) = get(
        &missing_app,
        &directory_uri(&missing_snap, "src/target", ""),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    let (status, other) = get(&missing_app, &directory_uri(&missing_snap, "src/other", "")).await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["complete"], true);
    assert_eq!(entry_commits(&other).len(), 1);

    // Dirty snapshot, partial marker, and non-Git root use existing typed
    // mappings; none turns into 200 empty.
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write(&dirty_repo, "src/area/a.txt", "v1\n");
    let _ = commit_all(&dirty_repo, "clean base");
    write(&dirty_repo, "src/area/a.txt", "dirty\n");
    let (dirty_gen, _) = build_generation(&dirty_repo, &dirty_index);
    let (dirty_app, dirty_snap) = app_for_generation(&dirty_index, None, Some(dirty_repo.clone()));
    assert_eq!(dirty_snap, dirty_gen);
    let (status, error) = get(&dirty_app, &directory_uri(&dirty_snap, "src/area", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");

    let partial_repo = tmp.path().join("partial-repo");
    let partial_index = tmp.path().join("partial-index");
    init_repo(&partial_repo);
    write(&partial_repo, "src/area/a.txt", "v1\n");
    let _ = commit_all(&partial_repo, "partial marker");
    let (partial_gen, _) = build_generation(&partial_repo, &partial_index);
    git(
        &partial_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    let (partial_app, partial_snap) =
        app_for_generation(&partial_index, None, Some(partial_repo.clone()));
    assert_eq!(partial_snap, partial_gen);
    let (status, error) = get(&partial_app, &directory_uri(&partial_snap, "src/area", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unsupported");
}
