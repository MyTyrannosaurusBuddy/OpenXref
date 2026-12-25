//! HTTP contract tests for the fixed-pair pinned single-file diff route (#81).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::history::{
    pinned_file_diff_for_snapshots, DiffIncompleteReason, FileDiffLineKind, FileDiffOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

const PINNED_PATH: &str = "src/中文 空格 file.c";

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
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
    git(root, &["config", "user.email", "http-diff@example.test"]);
    git(root, &["config", "user.name", "HTTP Diff Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    (generation, manifest)
}

fn app_with_pair(
    index: &Path,
    old_generation: Option<&str>,
    new_generation: Option<&str>,
    history_root: Option<PathBuf>,
) -> axum::Router {
    let new_pool = match new_generation {
        Some(generation) => SearcherPool::open_generation(index, generation, 2).unwrap(),
        None => SearcherPool::open(index, 2).unwrap(),
    };
    let old_pool = old_generation
        .map(|generation| SearcherPool::open_generation(index, generation, 2).unwrap());
    xref_server::router_with_workers_and_file_diff_pair(
        new_pool,
        old_pool,
        None,
        2,
        Vec::new(),
        history_root,
    )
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

fn diff_uri(old_pin: &str, new_pin: &str, path: &str, extra: &str) -> String {
    format!(
        "/api/v1/file/diff?old_snapshot_id={}&new_snapshot_id={}&path={}{extra}",
        query_encode(old_pin),
        query_encode(new_pin),
        query_encode(path)
    )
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

fn line_kind_str(kind: FileDiffLineKind) -> &'static str {
    match kind {
        FileDiffLineKind::Context => "context",
        FileDiffLineKind::Deletion => "deletion",
        FileDiffLineKind::Addition => "addition",
        FileDiffLineKind::NoNewline => "no_newline",
    }
}

fn assert_matches_library_diff(
    body: &Value,
    old_pin: &str,
    new_pin: &str,
    repo: &Path,
    old_manifest: &Value,
    new_manifest: &Value,
    path: &str,
) {
    let library = pinned_file_diff_for_snapshots(
        repo,
        old_manifest,
        new_manifest,
        path,
        FileDiffOptions::default(),
    )
    .unwrap_or_else(|error| panic!("library diff failed for {path:?}: {error:?}"));
    let mut keys = body
        .as_object()
        .expect("diff response object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    let mut expected_keys = vec![
        "old_snapshot_id",
        "new_snapshot_id",
        "path",
        "old_commit",
        "new_commit",
        "old_blob",
        "new_blob",
        "same_blob",
        "context_lines",
        "max_output_bytes",
        "max_lines",
        "timeout_ms",
        "hunks",
        "output_bytes",
        "line_count",
        "complete",
        "truncated",
        "shallow",
        "diff_note",
        "incomplete_reasons",
    ];
    expected_keys.sort();
    assert_eq!(
        keys, expected_keys,
        "unexpected/missing diff fields: {body}"
    );
    assert_eq!(body["old_snapshot_id"], old_pin);
    assert_eq!(body["new_snapshot_id"], new_pin);
    assert_eq!(body["path"], library.path);
    assert_eq!(body["old_commit"], library.old_commit);
    assert_eq!(body["new_commit"], library.new_commit);
    assert_eq!(body["old_blob"], library.old_blob);
    assert_eq!(body["new_blob"], library.new_blob);
    assert_eq!(body["same_blob"], library.same_blob);
    assert_eq!(body["context_lines"], library.context_lines as u64);
    assert_eq!(body["max_output_bytes"], library.max_output_bytes as u64);
    assert_eq!(body["max_lines"], library.max_lines as u64);
    assert_eq!(body["timeout_ms"], library.timeout_ms);
    assert_eq!(body["output_bytes"], library.output_bytes as u64);
    assert_eq!(body["line_count"], library.line_count as u64);
    assert_eq!(body["complete"], library.complete);
    assert_eq!(body["truncated"], library.truncated);
    assert_eq!(body["shallow"], library.shallow);
    assert_eq!(body["diff_note"], library.diff_note);
    assert_eq!(
        body["incomplete_reasons"],
        json!(library
            .incomplete_reasons
            .iter()
            .map(DiffIncompleteReason::as_str)
            .collect::<Vec<_>>())
    );
    let http_hunks = body["hunks"].as_array().expect("hunks array");
    assert_eq!(http_hunks.len(), library.hunks.len());
    for (http_hunk, lib_hunk) in http_hunks.iter().zip(&library.hunks) {
        let mut hunk_keys = http_hunk
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        hunk_keys.sort();
        assert_eq!(
            hunk_keys,
            vec![
                "header",
                "lines",
                "new_lines",
                "new_start",
                "old_lines",
                "old_start"
            ]
        );
        assert_eq!(http_hunk["old_start"], lib_hunk.old_start as u64);
        assert_eq!(http_hunk["old_lines"], lib_hunk.old_lines as u64);
        assert_eq!(http_hunk["new_start"], lib_hunk.new_start as u64);
        assert_eq!(http_hunk["new_lines"], lib_hunk.new_lines as u64);
        assert_eq!(http_hunk["header"], lib_hunk.header);
        let http_lines = http_hunk["lines"].as_array().unwrap();
        assert_eq!(http_lines.len(), lib_hunk.lines.len());
        for (http_line, lib_line) in http_lines.iter().zip(&lib_hunk.lines) {
            let mut line_keys = http_line
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            line_keys.sort();
            assert_eq!(line_keys, vec!["kind", "new_line", "old_line", "text"]);
            assert_eq!(http_line["kind"], line_kind_str(lib_line.kind));
            assert_eq!(
                http_line["old_line"],
                lib_line
                    .old_line
                    .map(|n| json!(n as u64))
                    .unwrap_or(Value::Null)
            );
            assert_eq!(
                http_line["new_line"],
                lib_line
                    .new_line
                    .map(|n| json!(n as u64))
                    .unwrap_or(Value::Null)
            );
            assert_eq!(http_line["text"], lib_line.text);
        }
    }
}

fn fixture_content_a() -> String {
    (1..=30)
        .map(|line| format!("line{line:02} alpha\n"))
        .collect()
}

fn fixture_content_b() -> String {
    let mut lines = Vec::new();
    for line in 1..=30 {
        match line {
            3 => lines.push("line03 bravo B".to_string()),
            4 => lines.push("line04 bravo B".to_string()),
            14 => {}
            20 => lines.push("line20 bravo B".to_string()),
            26 => {
                lines.push("line26 bravo B".to_string());
                lines.push("inserted after 26".to_string());
            }
            _ => lines.push(format!("line{line:02} alpha")),
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn build_diff_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    String,
    Value,
    String,
    Value,
) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, PINNED_PATH, &fixture_content_a());
    write(&repo, "src/stable.txt", "same in both\nsecond line\n");
    write_bytes(&repo, "src/no_lf.txt", b"one\nold");
    let commit_a = commit_all(&repo, "A: pinned diff fixture");
    let (gen_a, manifest_a) = build_generation(&repo, &index);
    assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

    write(&repo, PINNED_PATH, &fixture_content_b());
    write_bytes(&repo, "src/no_lf.txt", b"one\nnew");
    let commit_b = commit_all(&repo, "B: modify pinned diff fixture");
    let (gen_b, manifest_b) = build_generation(&repo, &index);
    assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
    assert_ne!(gen_a, gen_b);
    (tmp, repo, index, gen_a, manifest_a, gen_b, manifest_b)
}

#[tokio::test]
async fn file_diff_http_matches_library_for_fixed_pair_and_ignores_c_dirty_and_current_move() {
    let (_tmp, repo, index, gen_a, manifest_a, gen_b, manifest_b) = build_diff_fixture();
    let app = app_with_pair(&index, Some(&gen_a), Some(&gen_b), Some(repo.clone()));

    let (status, body) = get(&app, &diff_uri(&gen_a, &gen_b, PINNED_PATH, "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_matches_library_diff(
        &body,
        &gen_a,
        &gen_b,
        &repo,
        &manifest_a,
        &manifest_b,
        PINNED_PATH,
    );
    assert_eq!(body["old_commit"], manifest_a["source_revision"]["commit"]);
    assert_eq!(body["new_commit"], manifest_b["source_revision"]["commit"]);
    assert_eq!(body["same_blob"], false);
    assert_eq!(body["context_lines"], 3);
    assert_eq!(body["max_output_bytes"], 262_144);
    assert_eq!(body["max_lines"], 2_000);
    assert_eq!(body["timeout_ms"], 5_000);
    assert_eq!(body["complete"], true);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["shallow"], false);
    assert_eq!(body["incomplete_reasons"], json!([]));
    assert!(body["hunks"].as_array().unwrap().len() >= 2);

    // Same blob across the two snapshots is explicit no-text-diff.
    let (status, stable) = get(&app, &diff_uri(&gen_a, &gen_b, "src/stable.txt", "")).await;
    assert_eq!(status, StatusCode::OK, "{stable}");
    assert_matches_library_diff(
        &stable,
        &gen_a,
        &gen_b,
        &repo,
        &manifest_a,
        &manifest_b,
        "src/stable.txt",
    );
    assert_eq!(stable["same_blob"], true);
    assert_eq!(stable["hunks"], json!([]));
    assert_eq!(stable["output_bytes"], 0);
    assert_eq!(stable["complete"], true);

    // No-newline markers survive HTTP mapping verbatim.
    let (status, no_lf) = get(&app, &diff_uri(&gen_a, &gen_b, "src/no_lf.txt", "")).await;
    assert_eq!(status, StatusCode::OK, "{no_lf}");
    assert_matches_library_diff(
        &no_lf,
        &gen_a,
        &gen_b,
        &repo,
        &manifest_a,
        &manifest_b,
        "src/no_lf.txt",
    );
    assert_eq!(
        no_lf["hunks"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|line| line["kind"] == "no_newline")
            .count(),
        2
    );

    // Add unpinned C (and move CURRENT to it), dirty the worktree and add an
    // untracked file. The startup-captured fixed pair A->B must not drift.
    write(&repo, PINNED_PATH, "C DIRTY UNPINNED MUST NOT APPEAR\n");
    write(&repo, "src/c_only.txt", "only in C\n");
    let commit_c = commit_all(&repo, "C: unpinned newer commit");
    let (gen_c, manifest_c) = build_generation(&repo, &index);
    assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
    assert_ne!(gen_b, gen_c);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_c
    );
    write(&repo, PINNED_PATH, "DIRTY WORKTREE MUST NOT APPEAR\n");
    write(&repo, "untracked-dirty.txt", "untracked\n");
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);

    let (status, after) = get(&app, &diff_uri(&gen_a, &gen_b, PINNED_PATH, "")).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after, body);
    assert!(
        !serde_json::to_string(&after)
            .unwrap()
            .contains("C DIRTY UNPINNED"),
        "unpinned C or dirty worktree leaked into diff response: {after}"
    );

    // Swapped, moved-CURRENT, and unknown pins have explicit typed errors.
    for (old_pin, new_pin, expected_fragment) in [
        (gen_b.as_str(), gen_a.as_str(), "swapped"),
        (gen_a.as_str(), gen_c.as_str(), "fixed diff pair"),
        (gen_c.as_str(), gen_b.as_str(), "fixed diff pair"),
        ("gen-unknown", gen_b.as_str(), "fixed diff pair"),
        (gen_a.as_str(), "gen-unknown", "fixed diff pair"),
        (gen_a.as_str(), gen_a.as_str(), "fixed diff pair"),
    ] {
        let (status, error) = get(&app, &diff_uri(old_pin, new_pin, PINNED_PATH, "")).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{old_pin}->{new_pin}: {error}"
        );
        assert_eq!(error["code"], "snapshot_mismatch");
        assert_eq!(error["retryable"], false);
        assert!(
            error["error"].as_str().unwrap().contains(expected_fragment),
            "unexpected pin error for {old_pin}->{new_pin}: {error}"
        );
        assert!(error.get("hunks").is_none(), "{error}");
        assert!(error.get("complete").is_none(), "{error}");
    }

    // Requests remain read-only and leave HEAD/worktree/.git untouched.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Enabled capabilities advertise the route, fixed budgets and feature flag.
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/diff"));
    assert_eq!(caps["features"]["file_diff"], true);
    assert_eq!(caps["features"]["file_history"], true);
    assert_eq!(caps["features"]["file_blame"], true);
    assert_eq!(caps["limits"]["diff_context_lines"], 3);
    assert_eq!(caps["limits"]["diff_max_output_bytes"], 262_144);
    assert_eq!(caps["limits"]["diff_max_lines"], 2_000);
    assert_eq!(caps["limits"]["diff_timeout_ms"], 5_000);
    assert_eq!(
        caps["file_diff_pair"],
        json!({
            "old_snapshot_id": gen_a,
            "new_snapshot_id": gen_b,
        })
    );
    let pair_keys = caps["file_diff_pair"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(pair_keys.len(), 2);
    assert!(caps["file_diff_pair"].get("root").is_none());
    assert!(caps["file_diff_pair"].get("path").is_none());
}

#[tokio::test]
async fn file_diff_http_unconfigured_is_typed_unavailable_and_existing_routes_work() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "one\ntwo\n");
    let commit_a = commit_all(&repo, "A");
    let (gen_a, _) = build_generation(&repo, &index);
    write(&repo, "src/a.c", "one\ntwo B\n");
    let commit_b = commit_all(&repo, "B");
    let (gen_b, _) = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_ne!(commit_a, commit_b);

    let app = app_with_pair(&index, None, None, Some(repo.clone()));
    let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, "src/a.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_diff_unavailable");
    assert_eq!(error["retryable"], false);
    assert!(error.get("hunks").is_none(), "{error}");
    assert!(error.get("complete").is_none(), "{error}");

    // Strict query validation still runs before unavailable configuration.
    let (status, error) = get(&app, "/api/v1/file/diff?future=1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert_eq!(caps["features"]["file_diff"], false);
    assert!(caps.get("file_diff_pair").is_none());
    assert_eq!(caps["features"]["file_history"], true);
    assert_eq!(caps["features"]["file_blame"], true);
    assert_eq!(caps["limits"]["diff_max_output_bytes"], 262_144);
    assert_eq!(caps["limits"]["diff_max_lines"], 2_000);
    assert_eq!(caps["limits"]["diff_timeout_ms"], 5_000);

    // Existing file and history routes continue serving the loaded snapshot.
    let (status, file) = get(
        &app,
        &format!("/api/v1/file?snapshot_id={gen_b}&path=src/a.c"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert_eq!(file["snapshot_id"], gen_b);
    assert_eq!(file["lines"][1], "two B");

    let (status, history) = get(
        &app,
        &format!("/api/v1/file/history?snapshot_id={gen_b}&path=src/a.c"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["snapshot_id"], gen_b);
    assert!(history["entries"].as_array().unwrap().len() >= 2);
}

#[tokio::test]
async fn file_diff_http_validates_query_parameters_and_pins_strictly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "one\n");
    let _commit_a = commit_all(&repo, "A");
    let (gen_a, _) = build_generation(&repo, &index);
    write(&repo, "src/a.c", "two\n");
    let _commit_b = commit_all(&repo, "B");
    let (gen_b, _) = build_generation(&repo, &index);
    let app = app_with_pair(&index, Some(&gen_a), Some(&gen_b), Some(repo.clone()));
    let before = tree_snapshot(&repo);

    // Missing/empty required parameters -> 400 bad_request.
    for uri in [
        format!("/api/v1/file/diff?new_snapshot_id={gen_b}&path=src%2Fa.c"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&path=src%2Fa.c"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}"),
        format!("/api/v1/file/diff?old_snapshot_id=&new_snapshot_id={gen_b}&path=src%2Fa.c"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id=&path=src%2Fa.c"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path="),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        assert!(error.get("hunks").is_none());
    }

    // Unknown/budget/root/commit parameters, encoded unknown keys, duplicates
    // and malformed/invalid-UTF8 values are all strict typed 400.
    for extra in [
        "&max_lines=1",
        "&max_output_bytes=1",
        "&timeout=1",
        "&timeout_ms=1",
        "&max%5Flines=1",
        "&repo=/elsewhere",
        "&root=/elsewhere",
        "&commit=deadbeef",
        "&future=1",
    ] {
        let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, "src/a.c", extra)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(
            error["error"].as_str().unwrap().contains("not accepted"),
            "unexpected error for {extra}: {error}"
        );
    }
    let duplicate = format!(
        "/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&path=src%2Fa.c"
    );
    let (status, error) = get(&app, &duplicate).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");

    let bad_uris = [
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src/%ZZ.c"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src/t%FF.c"),
        format!("/api/v1/file/diff?old_snapshot_id=%FF&new_snapshot_id={gen_b}&path=src%2Fa.c"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&max%5Flines=1"),
        format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path=src%2Fa.c&x%ZZ=1"),
    ];
    for uri in bad_uris {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        let message = error["error"].as_str().unwrap();
        assert!(
            message.contains("percent-encoding") || message.contains("not accepted"),
            "unexpected strict encoding error for {uri}: {error}"
        );
        assert!(error.get("hunks").is_none());
    }

    // Swapped/unknown/equal pins are explicit 409 snapshot_mismatch.
    for (old_pin, new_pin, needle) in [
        (gen_b.as_str(), gen_a.as_str(), "swapped"),
        ("gen-missing", gen_b.as_str(), "fixed diff pair"),
        (gen_a.as_str(), "gen-missing", "fixed diff pair"),
        (gen_a.as_str(), gen_a.as_str(), "fixed diff pair"),
        (gen_b.as_str(), gen_b.as_str(), "fixed diff pair"),
    ] {
        let (status, error) = get(&app, &diff_uri(old_pin, new_pin, "src/a.c", "")).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{old_pin}->{new_pin}: {error}"
        );
        assert_eq!(error["code"], "snapshot_mismatch");
        assert!(
            error["error"].as_str().unwrap().contains(needle),
            "unexpected pin mismatch message: {error}"
        );
        assert!(error.get("hunks").is_none());
    }

    // Whitespace-only pins are still blank-required 400, while non-blank
    // padded pins are compared byte-literally (never trimmed) and stay typed
    // 409 snapshot_mismatch before any Git access, for existing and missing
    // valid paths.
    for blank in [" ", "   ", "\t", "\u{00a0}"] {
        for (old_pin, new_pin) in [
            (blank, gen_b.as_str()),
            (gen_a.as_str(), blank),
            (blank, blank),
        ] {
            let (status, error) = get(&app, &diff_uri(old_pin, new_pin, "src/a.c", "")).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{old_pin:?}->{new_pin:?}: {error}"
            );
            assert_eq!(error["code"], "bad_request");
            assert!(error.get("hunks").is_none());
        }
    }
    // A whitespace-only path is a literal one-space repository path (valid
    // normalized path, not a blank required pin): #81 path semantics stay
    // unchanged, so it reaches the diff library instead of becoming 400.
    let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, " ", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_diff_unsupported_change");
    let padded_pins = [
        format!(" {} ", gen_a),
        format!("\t{}\t", gen_a),
        format!("\u{00a0}{}\u{00a0}", gen_a),
        format!("{} ", gen_b),
        format!("\t{}", gen_b),
        format!("{}\u{00a0}", gen_b),
    ];
    for bad_old in &padded_pins {
        for path in ["src/a.c", "src/missing.c"] {
            let (status, error) = get(&app, &diff_uri(bad_old, &gen_b, path, "")).await;
            assert_eq!(status, StatusCode::CONFLICT, "{bad_old:?} {path}: {error}");
            assert_eq!(error["code"], "snapshot_mismatch");
            assert!(error["error"].as_str().unwrap().contains("fixed diff pair"));
            assert!(error.get("hunks").is_none());
        }
    }
    for bad_new in &padded_pins {
        for path in ["src/a.c", "src/missing.c"] {
            let (status, error) = get(&app, &diff_uri(&gen_a, bad_new, path, "")).await;
            assert_eq!(status, StatusCode::CONFLICT, "{bad_new:?} {path}: {error}");
            assert_eq!(error["code"], "snapshot_mismatch");
            assert!(error["error"].as_str().unwrap().contains("fixed diff pair"));
            assert!(error.get("hunks").is_none());
        }
    }
    // Swapped padded pins still report the swapped direction hint.
    for (old_pin, new_pin) in [
        (format!(" {} ", gen_b), gen_a.clone()),
        (gen_b.clone(), format!("\u{00a0}{}\u{00a0}", gen_a)),
    ] {
        let (status, error) = get(&app, &diff_uri(&old_pin, &new_pin, "src/missing.c", "")).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{old_pin:?}->{new_pin:?}: {error}"
        );
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    // Invalid normalized paths are 400; nothing mutated the repository.
    for path in ["../escape.c", "/abs.c", "a//b.c", "a\\b.c"] {
        let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, path, "")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(error.get("hunks").is_none());
    }
    assert_eq!(tree_snapshot(&repo), before);
}

#[tokio::test]
async fn file_diff_http_maps_change_text_config_and_identity_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "one\ntwo\n");
    write(&repo, "src/deleted.txt", "gone\n");
    write_bytes(&repo, "src/bin.dat", b"raw\0old\n");
    let _commit_a = commit_all(&repo, "A");
    let (gen_a, _) = build_generation(&repo, &index);
    write(&repo, "src/a.c", "one\ntwo B\n");
    write(&repo, "src/added.txt", "added in B\n");
    fs::remove_file(repo.join("src/deleted.txt")).unwrap();
    write_bytes(&repo, "src/bin.dat", b"raw\0new\n");
    let _commit_b = commit_all(&repo, "B");
    let (gen_b, _) = build_generation(&repo, &index);
    let app = app_with_pair(&index, Some(&gen_a), Some(&gen_b), Some(repo.clone()));

    // Additions/deletions/missing-both are typed UnsupportedChange.
    write(&repo, "src/added.txt", "untracked dirty\n");
    for path in ["src/added.txt", "src/deleted.txt", "src/never.txt"] {
        let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, path, "")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {error}");
        assert_eq!(
            error["code"], "file_diff_unsupported_change",
            "{path}: {error}"
        );
        assert!(error["error"].as_str().unwrap().contains(path));
        assert!(error.get("hunks").is_none());
    }

    // Non-text/binary blob is typed NonTextBlob mapping.
    let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, "src/bin.dat", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_diff_non_text_blob");
    assert!(error["error"].as_str().unwrap().contains("NUL"));
    assert!(error.get("hunks").is_none());

    // Effective diff configuration is rejected typed and restores cleanly.
    git(&repo, &["config", "diff.context", "0"]);
    let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, "src/a.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unsupported");
    assert!(error["error"].as_str().unwrap().contains("diff.context"));
    git(&repo, &["config", "--unset", "diff.context"]);
    git(&repo, &["config", "core.autocrlf", "true"]);
    let (status, error) = get(&app, &diff_uri(&gen_a, &gen_b, "src/a.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unsupported");
    assert!(error["error"].as_str().unwrap().contains("core.autocrlf"));
    git(&repo, &["config", "core.autocrlf", "false"]);
    let (status, ok) = get(&app, &diff_uri(&gen_a, &gen_b, "src/a.c", "")).await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    assert_eq!(ok["complete"], true);

    // Root/identity mismatch is typed RepositoryIdentityMismatch mapping.
    let other_root = tmp.path().join("other-root");
    fs::create_dir_all(&other_root).unwrap();
    let identity_app = app_with_pair(&index, Some(&gen_a), Some(&gen_b), Some(other_root));
    let (status, error) = get(&identity_app, &diff_uri(&gen_a, &gen_b, "src/a.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_diff_repository_identity_mismatch");
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("identity mismatch"));
    assert!(error.get("hunks").is_none());
}

#[tokio::test]
async fn file_diff_http_maps_dirty_legacy_non_git_and_missing_objects() {
    let tmp = tempfile::tempdir().unwrap();

    // Dirty serving snapshot -> SnapshotRevisionUnavailable.
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write(&dirty_repo, "src/p.c", "one\ntwo\n");
    let _dirty_commit = commit_all(&dirty_repo, "clean A");
    let (dirty_a, _) = build_generation(&dirty_repo, &dirty_index);
    write(&dirty_repo, "src/p.c", "dirty worktree\n");
    let (dirty_gen, dirty_manifest) = build_generation(&dirty_repo, &dirty_index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    assert_ne!(dirty_a, dirty_gen);
    let dirty_app = app_with_pair(
        &dirty_index,
        Some(&dirty_a),
        Some(&dirty_gen),
        Some(dirty_repo.clone()),
    );
    let (status, error) = get(&dirty_app, &diff_uri(&dirty_a, &dirty_gen, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");
    assert!(error.get("hunks").is_none());

    // Legacy manifest without source_revision (pair old == new is allowed as a
    // fixed same-snapshot pair; library rejects legacy provenance).
    let legacy_repo = tmp.path().join("legacy-repo");
    let legacy_index = tmp.path().join("legacy-index");
    init_repo(&legacy_repo);
    write(&legacy_repo, "src/p.c", "one\ntwo\n");
    let _legacy_commit = commit_all(&legacy_repo, "legacy");
    let (legacy_gen, _) = build_generation(&legacy_repo, &legacy_index);
    let manifest_path = legacy_index
        .join("generations")
        .join(&legacy_gen)
        .join("manifest.json");
    let mut legacy_manifest: Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    legacy_manifest
        .as_object_mut()
        .unwrap()
        .remove("source_revision");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();
    let legacy_app = app_with_pair(
        &legacy_index,
        Some(&legacy_gen),
        Some(&legacy_gen),
        Some(legacy_repo.clone()),
    );
    let (status, error) = get(
        &legacy_app,
        &diff_uri(&legacy_gen, &legacy_gen, "src/p.c", ""),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");

    // Non-Git directory snapshot -> same typed provenance rejection.
    let plain = tmp.path().join("plain");
    let plain_index = tmp.path().join("plain-index");
    write(&plain, "src/p.c", "one\ntwo\n");
    let (plain_gen, plain_manifest) = build_generation(&plain, &plain_index);
    assert_eq!(plain_manifest["source_revision"]["kind"], "directory");
    let plain_app = app_with_pair(
        &plain_index,
        Some(&plain_gen),
        Some(&plain_gen),
        Some(plain.clone()),
    );
    let (status, error) = get(&plain_app, &diff_uri(&plain_gen, &plain_gen, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");

    // Missing blob object at a recorded commit -> history_object_missing.
    let missing_repo = tmp.path().join("missing-repo");
    let missing_index = tmp.path().join("missing-index");
    init_repo(&missing_repo);
    write(&missing_repo, "src/m.c", "one\n");
    let missing_a = commit_all(&missing_repo, "A");
    let (missing_gen_a, _) = build_generation(&missing_repo, &missing_index);
    write(&missing_repo, "src/m.c", "two\n");
    let _missing_b = commit_all(&missing_repo, "B");
    let (missing_gen_b, _) = build_generation(&missing_repo, &missing_index);
    let missing_app = app_with_pair(
        &missing_index,
        Some(&missing_gen_a),
        Some(&missing_gen_b),
        Some(missing_repo.clone()),
    );
    let blob_oid = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_a}:src/m.c")],
    );
    let blob_path = missing_repo
        .join(".git")
        .join("objects")
        .join(&blob_oid[..2])
        .join(&blob_oid[2..]);
    fs::remove_file(&blob_path).unwrap();
    let before = tree_snapshot(&missing_repo);
    let (status, error) = get(
        &missing_app,
        &diff_uri(&missing_gen_a, &missing_gen_b, "src/m.c", ""),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert!(error.get("hunks").is_none());
    assert_eq!(tree_snapshot(&missing_repo), before);
}

#[tokio::test]
async fn file_diff_http_preserves_line_and_output_budget_truncation_and_shallow_partial() {
    let tmp = tempfile::tempdir().unwrap();

    // Line cap: 1100 separated one-line replacements -> 1100 small hunks
    // (8800 diff lines) but total diff bytes below 256 KiB, so only
    // line_limit_reached fires at max_lines=2000.
    let line_repo = tmp.path().join("line-repo");
    let line_index = tmp.path().join("line-index");
    init_repo(&line_repo);
    let mut a = String::new();
    for group in 0..1100 {
        for ctx in 0..7 {
            a.push_str(&format!("ctx {group} {ctx}\n"));
        }
        a.push_str(&format!("old {group}\n"));
    }
    write(&line_repo, "src/lines.txt", &a);
    let _line_a = commit_all(&line_repo, "A lines");
    let (line_gen_a, line_manifest_a) = build_generation(&line_repo, &line_index);
    let mut b = String::new();
    for group in 0..1100 {
        for ctx in 0..7 {
            b.push_str(&format!("ctx {group} {ctx}\n"));
        }
        b.push_str(&format!("new {group}\n"));
    }
    write(&line_repo, "src/lines.txt", &b);
    let _line_b = commit_all(&line_repo, "B lines");
    let (line_gen_b, line_manifest_b) = build_generation(&line_repo, &line_index);
    let line_app = app_with_pair(
        &line_index,
        Some(&line_gen_a),
        Some(&line_gen_b),
        Some(line_repo.clone()),
    );
    let (status, line_body) = get(
        &line_app,
        &diff_uri(&line_gen_a, &line_gen_b, "src/lines.txt", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{line_body}");
    assert_matches_library_diff(
        &line_body,
        &line_gen_a,
        &line_gen_b,
        &line_repo,
        &line_manifest_a,
        &line_manifest_b,
        "src/lines.txt",
    );
    assert_eq!(line_body["complete"], false);
    assert_eq!(line_body["truncated"], true);
    assert_eq!(line_body["shallow"], false);
    assert_eq!(
        line_body["incomplete_reasons"],
        json!(["line_limit_reached"])
    );
    assert_eq!(line_body["max_lines"], 2_000);
    assert!(line_body["line_count"].as_u64().unwrap() <= 2_000);
    assert!(!line_body["hunks"].as_array().unwrap().is_empty());
    assert!(line_body.get("next_cursor").is_none());

    // Output byte cap: 200 separated hunks each with a 700-byte changed line
    // (~280 KiB diff) but ~1600 diff lines (<2000), so only the fixed 256 KiB
    // output byte cap fires and HTTP returns the same complete-hunk prefix as
    // the library.
    let byte_repo = tmp.path().join("byte-repo");
    let byte_index = tmp.path().join("byte-index");
    init_repo(&byte_repo);
    let long_old = "o".repeat(700);
    let long_new = "n".repeat(700);
    let mut a = String::new();
    for group in 0..200 {
        for ctx in 0..7 {
            a.push_str(&format!("ctx {group} {ctx}\n"));
        }
        a.push_str(&format!("old {group} {long_old}\n"));
    }
    write(&byte_repo, "src/bytes.txt", &a);
    let _byte_a = commit_all(&byte_repo, "A bytes");
    let (byte_gen_a, byte_manifest_a) = build_generation(&byte_repo, &byte_index);
    let mut b = String::new();
    for group in 0..200 {
        for ctx in 0..7 {
            b.push_str(&format!("ctx {group} {ctx}\n"));
        }
        b.push_str(&format!("new {group} {long_new}\n"));
    }
    write(&byte_repo, "src/bytes.txt", &b);
    let _byte_b = commit_all(&byte_repo, "B bytes");
    let (byte_gen_b, byte_manifest_b) = build_generation(&byte_repo, &byte_index);
    let byte_app = app_with_pair(
        &byte_index,
        Some(&byte_gen_a),
        Some(&byte_gen_b),
        Some(byte_repo.clone()),
    );
    let (status, byte_body) = get(
        &byte_app,
        &diff_uri(&byte_gen_a, &byte_gen_b, "src/bytes.txt", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{byte_body}");
    assert_matches_library_diff(
        &byte_body,
        &byte_gen_a,
        &byte_gen_b,
        &byte_repo,
        &byte_manifest_a,
        &byte_manifest_b,
        "src/bytes.txt",
    );
    assert_eq!(byte_body["complete"], false);
    assert_eq!(byte_body["truncated"], true);
    assert_eq!(
        byte_body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    assert_eq!(byte_body["max_output_bytes"], 262_144);
    assert!(byte_body["output_bytes"].as_u64().unwrap() <= 262_144);
    assert!(byte_body["line_count"].as_u64().unwrap() <= 2_000);
    assert!(byte_body.get("next_cursor").is_none());

    // Shallow repository: 200 with shallow=true, complete=false,
    // truncated=false and shallow_repository (never complete).
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/s.c", "one\ntwo\nthree\n");
    let _shallow_a = commit_all(&shallow_repo, "A shallow");
    let (shallow_gen_a, shallow_manifest_a) = build_generation(&shallow_repo, &shallow_index);
    write(&shallow_repo, "src/s.c", "one\ntwo B\nthree\n");
    let _shallow_b = commit_all(&shallow_repo, "B shallow");
    write(&shallow_repo, "src/other.c", "other\n");
    let shallow_head = commit_all(&shallow_repo, "C shallow head");
    let (shallow_gen_b, shallow_manifest_b) = build_generation(&shallow_repo, &shallow_index);
    assert_eq!(
        shallow_manifest_b["source_revision"]["commit"],
        shallow_head.as_str()
    );
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{shallow_head}\n"),
    )
    .unwrap();
    assert_eq!(
        git(&shallow_repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let shallow_app = app_with_pair(
        &shallow_index,
        Some(&shallow_gen_a),
        Some(&shallow_gen_b),
        Some(shallow_repo.clone()),
    );
    let (status, shallow_body) = get(
        &shallow_app,
        &diff_uri(&shallow_gen_a, &shallow_gen_b, "src/s.c", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shallow_body}");
    assert_matches_library_diff(
        &shallow_body,
        &shallow_gen_a,
        &shallow_gen_b,
        &shallow_repo,
        &shallow_manifest_a,
        &shallow_manifest_b,
        "src/s.c",
    );
    assert_eq!(shallow_body["shallow"], true);
    assert_eq!(shallow_body["complete"], false);
    assert_eq!(shallow_body["truncated"], false);
    assert_eq!(
        shallow_body["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    assert!(!shallow_body["hunks"].as_array().unwrap().is_empty());
}
