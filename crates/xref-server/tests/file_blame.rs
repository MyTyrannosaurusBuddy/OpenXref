//! HTTP contract tests for pinned single-file line-range blame (#78).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::history::{
    pinned_file_blame_for_snapshot, BlameIncompleteReason, FileBlameOptions,
};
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
    git(root, &["config", "user.email", "http-blame@example.com"]);
    git(root, &["config", "user.name", "HTTP Blame Test"]);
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

fn blame_uri(
    snapshot_id: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
    extra: &str,
) -> String {
    format!(
        "/api/v1/file/blame?snapshot_id={snapshot_id}&path={}&start_line={start_line}&end_line={end_line}{extra}",
        query_encode(path)
    )
}

fn tree_snapshot(root: &Path) -> std::collections::BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, String>) {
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
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn assert_matches_library(
    body: &Value,
    snapshot: &str,
    repo: &Path,
    manifest: &Value,
    path: &str,
    start_line: usize,
    end_line: usize,
) {
    let library = pinned_file_blame_for_snapshot(
        repo,
        manifest,
        path,
        start_line,
        end_line,
        FileBlameOptions::default(),
    )
    .unwrap();
    assert_eq!(body["snapshot_id"], snapshot);
    assert_eq!(body["recorded_commit"], library.recorded_commit);
    assert_eq!(body["path"], library.path);
    assert_eq!(body["start_line"], library.start_line as u64);
    assert_eq!(body["end_line"], library.end_line as u64);
    assert_eq!(body["max_lines"], library.max_lines as u64);
    assert_eq!(body["max_output_bytes"], library.max_output_bytes as u64);
    assert_eq!(body["timeout_ms"], library.timeout_ms);
    assert_eq!(body["output_bytes"], library.output_bytes as u64);
    assert_eq!(body["complete"], library.complete);
    assert_eq!(body["truncated"], library.truncated);
    assert_eq!(body["shallow"], library.shallow);
    assert_eq!(body["moves_copies_followed"], library.moves_copies_followed);
    assert_eq!(body["attribution_note"], library.attribution_note);
    assert_eq!(
        body["incomplete_reasons"],
        json!(library
            .incomplete_reasons
            .iter()
            .map(BlameIncompleteReason::as_str)
            .collect::<Vec<_>>())
    );
    let http_lines = body["lines"].as_array().expect("lines array");
    assert_eq!(http_lines.len(), library.lines.len());
    for (http_line, library_line) in http_lines.iter().zip(&library.lines) {
        assert_eq!(http_line["line_number"], library_line.line_number as u64);
        assert_eq!(http_line["commit"], library_line.commit);
        assert_eq!(http_line["source_path"], library_line.source_path);
        assert_eq!(
            http_line["original_line"],
            library_line.original_line as u64
        );
        let mut keys = http_line
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        assert_eq!(
            keys,
            vec!["commit", "line_number", "original_line", "source_path"]
        );
    }
    // No source text/author/commit message or cursor is exposed.
    for forbidden in [
        "source",
        "source_content",
        "content",
        "text",
        "author_name",
        "author_email",
        "subject",
        "commit_message",
        "next_cursor",
        "next_offset",
        "cursor",
    ] {
        assert!(
            body.get(forbidden).is_none(),
            "blame response must not expose {forbidden}: {body}"
        );
        for line in http_lines {
            assert!(
                line.get(forbidden).is_none(),
                "blame line must not expose {forbidden}: {line}"
            );
        }
    }
}

const PINNED_PATH: &str = "src/中文 空格 file.c";

#[tokio::test]
async fn file_blame_http_matches_pinned_library_for_a_and_b_and_ignores_c_dirty() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    let content_a = "line1 alpha\nline2 bravo\nline3 charlie\nline4 delta\n";
    let content_b = "line1 alpha\nline2 bravo B\nline3 charlie\nline4 delta B\nline5 echo B\n";
    let content_c =
        "line1 alpha C\nline2 bravo B\nline3 charlie C\nline4 delta B\nline5 echo B\nline6 foxtrot C\n";

    write(&repo, PINNED_PATH, content_a);
    let commit_a = commit_all(&repo, "A add pinned path");
    let (gen_a, manifest_a) = build_generation(&repo, &index);
    assert_eq!(manifest_a["source_revision"]["status"], "clean");
    assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

    write(&repo, PINNED_PATH, content_b);
    let commit_b = commit_all(&repo, "B modify some lines");
    let (gen_b, manifest_b) = build_generation(&repo, &index);
    assert_eq!(manifest_b["source_revision"]["status"], "clean");
    assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
    assert_ne!(gen_a, gen_b);

    // Unpinned C + live dirty worktree + untracked file must not affect A/B.
    write(&repo, PINNED_PATH, content_c);
    let commit_c = commit_all(&repo, "C unpinned newer commit");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
    write(&repo, PINNED_PATH, "DIRTY WORKTREE MUST NOT APPEAR\n");
    write(&repo, "untracked-dirty.txt", "untracked\n");
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);

    let (app_a, snap_a) = app_for_generation(&index, Some(&gen_a), Some(repo.clone()));
    let (app_b, snap_b) = app_for_generation(&index, Some(&gen_b), Some(repo.clone()));
    assert_eq!(snap_a, gen_a);
    assert_eq!(snap_b, gen_b);

    for (start, end) in [(2usize, 2usize), (1, 4)] {
        let (status, body) = get(&app_a, &blame_uri(&snap_a, PINNED_PATH, start, end, "")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_matches_library(&body, &snap_a, &repo, &manifest_a, PINNED_PATH, start, end);
        assert_eq!(body["recorded_commit"], commit_a.as_str());
        for line in body["lines"].as_array().unwrap() {
            assert_eq!(line["commit"], commit_a.as_str());
            assert_eq!(line["source_path"], PINNED_PATH);
        }
    }
    for (start, end) in [(2usize, 2usize), (3, 3), (1, 5)] {
        let (status, body) = get(&app_b, &blame_uri(&snap_b, PINNED_PATH, start, end, "")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_matches_library(&body, &snap_b, &repo, &manifest_b, PINNED_PATH, start, end);
        assert_eq!(body["recorded_commit"], commit_b.as_str());
        for line in body["lines"].as_array().unwrap() {
            assert_eq!(line["source_path"], PINNED_PATH);
            assert_ne!(line["commit"], commit_c);
        }
    }
    let (_, line2) = get(&app_b, &blame_uri(&snap_b, PINNED_PATH, 2, 2, "")).await;
    assert_eq!(line2["lines"][0]["commit"], commit_b.as_str());
    assert_eq!(line2["lines"][0]["original_line"], 2);
    let (_, line3) = get(&app_b, &blame_uri(&snap_b, PINNED_PATH, 3, 3, "")).await;
    assert_eq!(line3["lines"][0]["commit"], commit_a.as_str());
    assert_eq!(line3["lines"][0]["original_line"], 3);
    assert_eq!(line2["complete"], true);
    assert_eq!(line2["truncated"], false);
    assert_eq!(line2["shallow"], false);
    assert_eq!(line2["incomplete_reasons"], json!([]));
    assert_eq!(line2["moves_copies_followed"], false);

    // Wrong pins are typed 409 snapshot_mismatch, never fallback to loaded pin.
    for (app, wrong) in [(&app_b, gen_a.as_str()), (&app_a, gen_b.as_str())] {
        let (status, error) = get(app, &blame_uri(wrong, PINNED_PATH, 1, 1, "")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "snapshot_mismatch");
        assert_eq!(error["retryable"], false);
        assert!(error.get("lines").is_none());
    }

    // HTTP reads stay read-only: dirty worktree/HEAD and git tree unchanged.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
    assert_eq!(
        fs::read_to_string(repo.join(PINNED_PATH)).unwrap(),
        "DIRTY WORKTREE MUST NOT APPEAR\n"
    );
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Capability advertisement includes the new endpoint and fixed budgets.
    let (status, caps) = get(&app_b, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/blame"));
    assert_eq!(caps["limits"]["blame_max_lines"], 200);
    assert_eq!(caps["limits"]["blame_max_output_bytes"], 262_144);
    assert_eq!(caps["limits"]["blame_timeout_ms"], 5_000);
    assert_eq!(caps["features"]["file_blame"], true);
}

#[tokio::test]
async fn file_blame_http_validates_query_range_eof_budget_params_and_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "one\ntwo\nthree\nfour\n");
    let _commit = commit_all(&repo, "base");
    let (generation, _manifest) = build_generation(&repo, &index);
    let (app, snap) = app_for_generation(&index, None, Some(repo.clone()));
    assert_eq!(snap, generation);

    // Missing/empty required parameters and malformed numbers are typed 400.
    for uri in [
        format!(
            "/api/v1/file/blame?path={}&start_line=1&end_line=1",
            query_encode("src/a.c")
        ),
        format!(
            "/api/v1/file/blame?snapshot_id={snap}&path={}&start_line=1",
            query_encode("src/a.c")
        ),
        format!(
            "/api/v1/file/blame?snapshot_id={snap}&path={}&end_line=1",
            query_encode("src/a.c")
        ),
        format!("/api/v1/file/blame?snapshot_id={snap}&start_line=1&end_line=1"),
        format!(
            "/api/v1/file/blame?snapshot_id={snap}&path={}&start_line=abc&end_line=1",
            query_encode("src/a.c")
        ),
        format!(
            "/api/v1/file/blame?path={}&start_line=1&end_line=1",
            query_encode("src/a.c")
        ),
        blame_uri("", "src/a.c", 1, 1, ""),
    ] {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert_eq!(error["retryable"], false);
        assert!(error.get("lines").is_none(), "{error}");
    }

    // Invalid 1-based closed ranges, max_lines overflow and past-EOF ranges are
    // explicit 400 errors, never silent partial/empty complete 200.
    for (start, end, expected_fragment) in [
        (0usize, 1usize, "1-based"),
        (1, 0, "1-based"),
        (4, 2, "start_line"),
        (1, 201, "max_lines=200"),
        (99, 100, "past EOF"),
        (3, 9, "past EOF"),
    ] {
        let (status, error) = get(&app, &blame_uri(&snap, "src/a.c", start, end, "")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{start}..{end}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(
            error["error"].as_str().unwrap().contains(expected_fragment),
            "unexpected error message for {start}..{end}: {error}"
        );
        assert!(error.get("lines").is_none(), "{error}");
    }

    // Budget/custom-root/revision/unknown query parameters are rejected.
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
        let (status, error) = get(&app, &blame_uri(&snap, "src/a.c", 1, 1, extra)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(
            error["error"].as_str().unwrap().contains("not accepted"),
            "unexpected error for {extra}: {error}"
        );
        assert!(error.get("lines").is_none(), "{error}");
    }
    let duplicate = format!(
        "/api/v1/file/blame?snapshot_id={snap}&path={}&path={}&start_line=1&end_line=1",
        query_encode("src/a.c"),
        query_encode("src/a.c")
    );
    let (status, error) = get(&app, &duplicate).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");

    for bad_path in ["../escape", "/abs/src/a.c", "src/missing.c"] {
        let (status, error) = get(&app, &blame_uri(&snap, bad_path, 1, 1, "")).await;
        if bad_path == "src/missing.c" {
            assert_eq!(status, StatusCode::NOT_FOUND, "{bad_path}: {error}");
            assert_eq!(error["code"], "not_found");
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_path}: {error}");
            assert_eq!(error["code"], "bad_request");
        }
        assert!(error.get("lines").is_none(), "{error}");
    }
}

#[tokio::test]
async fn file_blame_http_maps_dirty_legacy_non_git_root_unsupported_and_missing_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/p.c", "one\ntwo\nthree\n");
    let _commit = commit_all(&repo, "base");
    let (_, _) = build_generation(&repo, &index);

    // Dirty snapshot (worktree differs from captured clean commit).
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write(&dirty_repo, "src/p.c", "one\ntwo\n");
    let _dirty_base = commit_all(&dirty_repo, "clean base");
    write(&dirty_repo, "src/p.c", "dirty worktree bytes\n");
    let (_, dirty_manifest) = build_generation(&dirty_repo, &dirty_index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    let (dirty_app, dirty_snap) = app_for_generation(&dirty_index, None, Some(dirty_repo));
    let (status, error) = get(&dirty_app, &blame_uri(&dirty_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");
    assert!(error.get("lines").is_none());

    // Legacy manifest without source_revision.
    let legacy_repo = tmp.path().join("legacy-repo");
    let legacy_index = tmp.path().join("legacy-index");
    init_repo(&legacy_repo);
    write(&legacy_repo, "src/p.c", "one\ntwo\n");
    let _legacy_base = commit_all(&legacy_repo, "legacy base");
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
    let (legacy_app, legacy_snap) = app_for_generation(&legacy_index, None, None);
    let (status, error) = get(&legacy_app, &blame_uri(&legacy_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");
    assert!(error.get("lines").is_none());

    // Non-Git directory snapshot.
    let plain = tmp.path().join("plain");
    let plain_index = tmp.path().join("plain-index");
    write(&plain, "src/p.c", "one\ntwo\n");
    let (plain_gen, plain_manifest) = build_generation(&plain, &plain_index);
    assert_eq!(plain_manifest["source_revision"]["kind"], "directory");
    let (plain_app, plain_snap) = app_for_generation(&plain_index, None, Some(plain));
    let (status, error) = get(&plain_app, &blame_uri(&plain_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_revision_unavailable");
    assert_eq!(plain_snap, plain_gen);

    // Explicit non-Git authorized root.
    let non_git = tmp.path().join("not-a-repo");
    fs::create_dir_all(&non_git).unwrap();
    let (non_git_app, non_git_snap) = app_for_generation(&index, None, Some(non_git));
    let (status, error) = get(&non_git_app, &blame_uri(&non_git_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");

    // No configured root and no manifest root -> explicit repository unavailable.
    let no_root_repo = tmp.path().join("no-root-repo");
    let no_root_index = tmp.path().join("no-root-index");
    init_repo(&no_root_repo);
    write(&no_root_repo, "src/p.c", "one\ntwo\n");
    let _no_root_commit = commit_all(&no_root_repo, "no root base");
    let (no_root_gen, _) = build_generation(&no_root_repo, &no_root_index);
    let no_root_manifest_path = no_root_index
        .join("generations")
        .join(&no_root_gen)
        .join("manifest.json");
    let mut no_root_manifest: Value =
        serde_json::from_slice(&fs::read(&no_root_manifest_path).unwrap()).unwrap();
    no_root_manifest.as_object_mut().unwrap().remove("root");
    fs::write(
        &no_root_manifest_path,
        serde_json::to_vec_pretty(&no_root_manifest).unwrap(),
    )
    .unwrap();
    let (no_root_app, no_root_snap) = app_for_generation(&no_root_index, None, None);
    let (status, error) = get(&no_root_app, &blame_uri(&no_root_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");

    // Partial/promisor and effective blame.* configuration are explicit 409
    // unsupported (never 200 complete) and do not fetch or mutate the repo.
    git(&repo, &["config", "extensions.partialClone", "origin"]);
    let (partial_app, partial_snap) = app_for_generation(&index, None, Some(repo.clone()));
    let before = tree_snapshot(&repo);
    let (status, error) = get(&partial_app, &blame_uri(&partial_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unsupported");
    assert!(error["error"].as_str().unwrap().contains("partialClone"));
    assert_eq!(tree_snapshot(&repo), before);
    git(&repo, &["config", "--unset", "extensions.partialClone"]);
    write(&repo, "worktree-ignore-revs.txt", "");
    git(
        &repo,
        &["config", "blame.ignoreRevsFile", "worktree-ignore-revs.txt"],
    );
    let (config_app, config_snap) = app_for_generation(&index, None, Some(repo.clone()));
    let (status, error) = get(&config_app, &blame_uri(&config_snap, "src/p.c", 1, 1, "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unsupported");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("blame"),
        "configuration error should mention blame config: {error}"
    );
    assert!(error.get("lines").is_none());
    git(&repo, &["config", "--unset", "blame.ignoreRevsFile"]);

    // Missing tree object at the recorded commit -> typed object-missing.
    let missing_repo = tmp.path().join("missing-tree-repo");
    let missing_index = tmp.path().join("missing-tree-index");
    init_repo(&missing_repo);
    write(&missing_repo, "src/tree.c", "one\ntwo\n");
    let missing_commit = commit_all(&missing_repo, "tree base");
    let (missing_gen, _) = build_generation(&missing_repo, &missing_index);
    let tree_oid = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_commit}^{{tree}}")],
    );
    let tree_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(tree_object.is_file());
    fs::remove_file(&tree_object).unwrap();
    let (missing_app, missing_snap) = app_for_generation(&missing_index, None, Some(missing_repo));
    assert_eq!(missing_snap, missing_gen);
    let (status, error) = get(
        &missing_app,
        &blame_uri(&missing_snap, "src/tree.c", 1, 1, ""),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert!(error.get("lines").is_none());
}

#[tokio::test]
async fn file_blame_http_shallow_and_output_cap_are_explicit_partial_not_complete() {
    // Shallow repository: incomplete with shallow_repository even though not
    // truncated; never complete.
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("shallow-repo");
    let index = tmp.path().join("shallow-index");
    init_repo(&repo);
    write(&repo, "src/p.c", "one\ntwo\nthree\n");
    let _c1 = commit_all(&repo, "A add p.c");
    write(&repo, "src/p.c", "one\ntwo B\nthree\n");
    let c2 = commit_all(&repo, "B edit p.c");
    write(&repo, "src/q.c", "other\n");
    let c3 = commit_all(&repo, "C add q.c");
    fs::write(repo.join(".git").join("shallow"), format!("{c3}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let (generation, manifest) = build_generation(&repo, &index);
    assert_eq!(manifest["source_revision"]["commit"], c3.as_str());
    assert_ne!(c2, c3);
    // None root exercises the loaded manifest's fixed source root.
    let (app, snap) = app_for_generation(&index, None, None);
    assert_eq!(snap, generation);
    let (status, body) = get(&app, &blame_uri(&snap, "src/p.c", 1, 3, "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_matches_library(&body, &snap, &repo, &manifest, "src/p.c", 1, 3);
    assert_eq!(body["shallow"], true);
    assert_eq!(body["complete"], false);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["incomplete_reasons"], json!(["shallow_repository"]));
    assert!(!body["lines"].as_array().unwrap().is_empty());

    // Fixed output byte cap (256 KiB) partial is HTTP 200 with complete=false
    // and truncated=true, never a complete marker or cursor.
    let big_repo = tmp.path().join("big-repo");
    let big_index = tmp.path().join("big-index");
    init_repo(&big_repo);
    let long = "x".repeat(3_000);
    let mut big_content = String::new();
    for line in 1..=150 {
        big_content.push_str(&format!("line_{line:03}_{long}\n"));
    }
    write(&big_repo, "src/big.txt", &big_content);
    let _big_commit = commit_all(&big_repo, "large line fixture");
    let (big_gen, big_manifest) = build_generation(&big_repo, &big_index);
    let (big_app, big_snap) = app_for_generation(&big_index, None, Some(big_repo.clone()));
    assert_eq!(big_snap, big_gen);
    let (status, body) = get(&big_app, &blame_uri(&big_snap, "src/big.txt", 1, 150, "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_matches_library(
        &body,
        &big_snap,
        &big_repo,
        &big_manifest,
        "src/big.txt",
        1,
        150,
    );
    assert_eq!(body["complete"], false);
    assert_eq!(body["truncated"], true);
    assert_eq!(body["shallow"], false);
    assert_eq!(
        body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    let lines = body["lines"].as_array().unwrap();
    assert!(!lines.is_empty());
    assert!(lines.len() < 150);
    for (index, line) in lines.iter().enumerate() {
        assert_eq!(line["line_number"], (index + 1) as u64);
    }
    assert!(body.get("next_cursor").is_none());
    assert!(body.get("next_offset").is_none());
    assert!(body.get("cursor").is_none());
}
