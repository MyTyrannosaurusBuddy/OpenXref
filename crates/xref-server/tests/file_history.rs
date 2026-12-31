//! HTTP contract tests for pinned single-file Git history (#70).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    git(root, &["config", "user.email", "http-history@example.com"]);
    git(root, &["config", "user.name", "HTTP History Test"]);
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

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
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

/// Independent oracle: drive Git's own log/show for the recorded commit and
/// literal path, without calling the OpenXref history adapter.
fn git_history_oracle(repo: &Path, commit: &str, path: &str) -> Vec<Value> {
    let list = git(
        repo,
        &[
            "--literal-pathspecs",
            "log",
            "--format=%H",
            commit,
            "--",
            path,
        ],
    );
    let mut entries = Vec::new();
    for selected in list.lines().filter(|line| !line.is_empty()) {
        // `git show %P` hides parents at a shallow boundary; the raw commit
        // object (which OpenXref exposes as stored metadata) still records
        // them. Read raw parent headers from Git's own cat-file output.
        let raw_commit = git(repo, &["cat-file", "commit", selected]);
        let parents: Vec<String> = raw_commit
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix("parent ").map(str::to_string))
            .collect();
        let raw = git(
            repo,
            &[
                "show",
                "-s",
                "--format=%H%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                selected,
            ],
        );
        let fields: Vec<&str> = raw.split('\0').collect();
        assert_eq!(fields.len(), 6, "unexpected oracle output: {raw:?}");
        entries.push(json!({
            "commit": fields[0],
            "parents": parents,
            "author_name": fields[1],
            "author_email": fields[2],
            "author_time": fields[3].parse::<i64>().unwrap(),
            "committer_time": fields[4].parse::<i64>().unwrap(),
            "subject": fields[5],
        }));
    }
    entries
}

fn oracle_commits(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect()
}

fn history_uri(snapshot_id: &str, path: &str, extra: &str) -> String {
    format!(
        "/api/v1/file/history?snapshot_id={}&path={}{extra}",
        query_encode(snapshot_id),
        query_encode(path)
    )
}

#[tokio::test]
async fn file_history_http_matches_git_oracle_for_pinned_b_c_and_old_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    // A adds P and Q; B changes only Q; C changes P; D changes P again.
    write(&repo, "src/p.c", "int p(void) { return 1; }\n");
    write(&repo, "src/q.c", "int q(void) { return 1; }\n");
    let commit_a = commit_all(&repo, "A add p and q");

    write(&repo, "src/q.c", "int q(void) { return 2; }\n");
    let commit_b = commit_all(&repo, "B change q only");
    let (gen_b, manifest_b) = build_generation(&repo, &index);
    assert_eq!(manifest_b["source_revision"]["status"], "clean");
    assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());

    write(&repo, "src/p.c", "int p(void) { return 2; }\n");
    let commit_c = commit_all(&repo, "C change p to 2");
    let (gen_c, manifest_c) = build_generation(&repo, &index);
    assert_eq!(manifest_c["source_revision"]["status"], "clean");
    assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
    assert_ne!(gen_b, gen_c);

    write(&repo, "src/p.c", "int p(void) { return 3; }\n");
    let commit_d = commit_all(&repo, "D change p to 3");
    let (gen_d, manifest_d) = build_generation(&repo, &index);
    assert_eq!(manifest_d["source_revision"]["status"], "clean");
    assert_eq!(manifest_d["source_revision"]["commit"], commit_d.as_str());
    assert_ne!(gen_c, gen_d);

    let oracle_b = git_history_oracle(&repo, &commit_b, "src/p.c");
    let oracle_c = git_history_oracle(&repo, &commit_c, "src/p.c");
    let oracle_d = git_history_oracle(&repo, &commit_d, "src/p.c");
    assert_eq!(oracle_commits(&oracle_b), vec![commit_a.clone()]);
    assert_eq!(
        oracle_commits(&oracle_c),
        vec![commit_c.clone(), commit_a.clone()]
    );
    assert_eq!(
        oracle_commits(&oracle_d),
        vec![commit_d.clone(), commit_c.clone(), commit_a.clone()]
    );

    let fixed_root = Some(repo.clone());
    let (app_b, snap_b) = app_for_generation(&index, Some(&gen_b), fixed_root.clone());
    let (app_c, snap_c) = app_for_generation(&index, Some(&gen_c), fixed_root.clone());
    let (app_d, snap_d) = app_for_generation(&index, None, fixed_root.clone());
    assert_eq!(snap_b, gen_b);
    assert_eq!(snap_c, gen_c);
    assert_eq!(snap_d, gen_d);

    // Pin B sees only A (B itself touched Q, never P; C/D are invisible).
    let (status, body_b) = get(&app_b, &history_uri(&snap_b, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::OK, "{body_b}");
    assert_eq!(body_b["snapshot_id"], snap_b);
    assert_eq!(body_b["recorded_commit"], commit_b.as_str());
    assert_eq!(body_b["path"], "src/p.c");
    assert_eq!(body_b["limit"], 20);
    assert_eq!(body_b["max_commits_scanned"], 256);
    assert_eq!(body_b["max_output_bytes"], 262_144);
    assert_eq!(body_b["entries"], json!(oracle_b));
    assert_eq!(body_b["complete"], true);
    assert_eq!(body_b["truncated"], false);
    assert_eq!(body_b["shallow"], false);
    assert_eq!(body_b["renames_followed"], false);
    assert!(body_b["rename_boundary_note"]
        .as_str()
        .unwrap()
        .contains("renames are not followed"));
    assert_eq!(body_b["incomplete_reasons"], json!([]));
    assert!(body_b["output_bytes"].as_u64().unwrap() > 0);
    assert!(!body_b["commits_scanned"].as_u64().unwrap().eq(&0));

    // Pin C sees C/A (not B, not live HEAD D).
    let (status, body_c) = get(&app_c, &history_uri(&snap_c, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::OK, "{body_c}");
    assert_eq!(body_c["snapshot_id"], snap_c);
    assert_eq!(body_c["recorded_commit"], commit_c.as_str());
    assert_eq!(body_c["entries"], json!(oracle_c));
    assert_eq!(body_c["complete"], true);
    assert_eq!(body_c["truncated"], false);
    assert_eq!(body_c["incomplete_reasons"], json!([]));

    // Pin D (CURRENT loaded) sees D/C/A and no old-name interference.
    let (status, body_d) = get(&app_d, &history_uri(&snap_d, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::OK, "{body_d}");
    assert_eq!(body_d["recorded_commit"], commit_d.as_str());
    assert_eq!(body_d["entries"], json!(oracle_d));

    // Limit cap is an explicit 200 partial, not an error or complete prefix.
    let capped_limit = git_history_oracle(&repo, &commit_c, "src/p.c");
    let (status, limit_body) = get(&app_c, &history_uri(&snap_c, "src/p.c", "&limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{limit_body}");
    assert_eq!(limit_body["entries"], json!(capped_limit[..1]));
    assert_eq!(limit_body["limit"], 1);
    assert_eq!(limit_body["truncated"], true);
    assert_eq!(limit_body["complete"], false);
    assert_eq!(limit_body["incomplete_reasons"], json!(["limit_reached"]));

    // Commit scan cap is an explicit 200 partial with exact scan count.
    let (status, scan_body) = get(
        &app_c,
        &history_uri(&snap_c, "src/p.c", "&limit=10&max_commits_scanned=2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scan_body}");
    assert_eq!(scan_body["commits_scanned"], 2);
    assert_eq!(scan_body["entries"], json!(capped_limit[..1]));
    assert_eq!(scan_body["truncated"], true);
    assert_eq!(scan_body["complete"], false);
    assert_eq!(
        scan_body["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );

    // Output byte cap is also explicit partial and never complete/empty.
    let (status, bytes_body) = get(
        &app_c,
        &history_uri(&snap_c, "src/p.c", "&max_output_bytes=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bytes_body}");
    assert_eq!(bytes_body["entries"], json!([]));
    assert_eq!(bytes_body["output_bytes"], 0);
    assert_eq!(bytes_body["truncated"], true);
    assert_eq!(bytes_body["complete"], false);
    assert_eq!(
        bytes_body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );

    // Old/wrong snapshot pins are typed 409 snapshot_mismatch, never a silent
    // switch to the loaded snapshot or live HEAD.
    for (app, wrong) in [
        (&app_c, gen_b.as_str()),
        (&app_b, gen_c.as_str()),
        (&app_d, gen_c.as_str()),
    ] {
        let (status, error) = get(app, &history_uri(wrong, "src/p.c", "")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "snapshot_mismatch");
        assert_eq!(error["retryable"], false);
    }
    for missing in [
        format!("/api/v1/file/history?path={}", query_encode("src/p.c")),
        history_uri("", "src/p.c", ""),
    ] {
        let (status, error) = get(&app_c, &missing).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}: {error}");
        assert_eq!(error["code"], "bad_request");
        assert!(error["error"].as_str().unwrap().contains("snapshot_id"));
    }
    // Whitespace/tab-only pins are still local 400, but a non-blank pin is
    // compared byte-literally: surrounding whitespace must never be trimmed
    // into the loaded pin, for both existing and absent paths.
    for blank in [" ", "   ", "\t", " \t "] {
        let (status, error) = get(&app_c, &history_uri(blank, "src/p.c", "")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blank:?}: {error}");
        assert_eq!(error["code"], "bad_request");
    }
    let wrapped_pins = [
        format!(" {snap_c}"),
        format!("{snap_c} "),
        format!(" {snap_c} "),
        format!("\t{snap_c}\t"),
    ];
    for bad_pin in &wrapped_pins {
        for path in ["src/p.c", "src/missing.c"] {
            let (status, error) = get(&app_c, &history_uri(bad_pin, path, "")).await;
            assert_eq!(status, StatusCode::CONFLICT, "{bad_pin:?} {path}: {error}");
            assert_eq!(error["code"], "snapshot_mismatch");
            assert_eq!(error["retryable"], false);
        }
    }
    // The exact pin check must precede authorized_root/Git access: even with a
    // missing history root, wrapped/wrong pins stay 409 snapshot_mismatch.
    let (no_root_app, _) = app_for_generation(
        &index,
        Some(&snap_c),
        Some(tmp.path().join("missing-history-root")),
    );
    for bad_pin in &wrapped_pins {
        for path in ["src/p.c", "src/missing.c"] {
            let (status, error) = get(&no_root_app, &history_uri(bad_pin, path, "")).await;
            assert_eq!(status, StatusCode::CONFLICT, "{bad_pin:?} {path}: {error}");
            assert_eq!(error["code"], "snapshot_mismatch");
        }
    }
    let (status, error) = get(&no_root_app, &history_uri(&snap_c, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");

    // Input validation errors are typed 400; absent paths at the recorded
    // commit are typed 404, never empty complete history.
    for extra in [
        "&limit=0",
        "&limit=101",
        "&max_commits_scanned=0",
        "&max_commits_scanned=4097",
        "&max_output_bytes=0",
        "&max_output_bytes=1048577",
        "&limit=not-a-number",
    ] {
        let (status, error) = get(&app_c, &history_uri(&snap_c, "src/p.c", extra)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}: {error}");
        assert_eq!(error["code"], "bad_request");
    }
    for bad_path in ["", "../escape", "/abs/src/p.c", "src/missing.c"] {
        let (status, error) = get(&app_c, &history_uri(&snap_c, bad_path, "")).await;
        if bad_path == "src/missing.c" {
            assert_eq!(status, StatusCode::NOT_FOUND, "{bad_path}: {error}");
            assert_eq!(error["code"], "not_found");
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_path}: {error}");
            assert_eq!(error["code"], "bad_request");
        }
    }
    let (status, error) = get(
        &app_c,
        &format!("/api/v1/file/history?snapshot_id={snap_c}"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");

    // No request may leave Git/worktree state dirty or change HEAD.
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_d);
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[tokio::test]
async fn file_history_http_shallow_repository_is_explicit_partial() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/p.c", "int p(void) { return 1; }\n");
    let _commit_a = commit_all(&repo, "A add p");
    write(&repo, "src/p.c", "int p(void) { return 2; }\n");
    let commit_b = commit_all(&repo, "B edit p");
    write(&repo, "src/q.c", "int q(void) { return 1; }\n");
    let commit_c = commit_all(&repo, "C add q");
    fs::write(repo.join(".git").join("shallow"), format!("{commit_b}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );

    let (generation, manifest) = build_generation(&repo, &index);
    assert_eq!(manifest["source_revision"]["status"], "clean");
    assert_eq!(manifest["source_revision"]["commit"], commit_c.as_str());
    let oracle = git_history_oracle(&repo, &commit_c, "src/p.c");
    assert_eq!(oracle_commits(&oracle), vec![commit_b.clone()]);

    // None history root exercises the loaded manifest's fixed source root.
    let (app, snapshot) = app_for_generation(&index, None, None);
    assert_eq!(snapshot, generation);
    let (status, body) = get(&app, &history_uri(&snapshot, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["recorded_commit"], commit_c.as_str());
    assert_eq!(body["entries"], json!(oracle));
    assert_eq!(body["shallow"], true);
    assert_eq!(body["complete"], false);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["incomplete_reasons"], json!(["shallow_repository"]));
}

#[tokio::test]
async fn file_history_http_maps_dirty_legacy_and_non_git_snapshots_explicitly() {
    let tmp = tempfile::tempdir().unwrap();

    // Dirty single-repo snapshot: captured commit is null; history must be a
    // typed error rather than empty successful history.
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write(&dirty_repo, "src/p.c", "int p(void) { return 1; }\n");
    let _dirty_head = commit_all(&dirty_repo, "clean base");
    write(&dirty_repo, "src/p.c", "int p(void) { return 999; }\n");
    let (_dirty_gen, dirty_manifest) = build_generation(&dirty_repo, &dirty_index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    assert!(dirty_manifest["source_revision"]["commit"].is_null());
    let (dirty_app, dirty_snap) = app_for_generation(&dirty_index, None, Some(dirty_repo.clone()));
    let (status, dirty_error) = get(&dirty_app, &history_uri(&dirty_snap, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{dirty_error}");
    assert_eq!(dirty_error["code"], "snapshot_revision_unavailable");
    assert_eq!(dirty_error["retryable"], false);
    assert!(dirty_error["error"].as_str().unwrap().contains("dirty"));
    assert!(dirty_error.get("entries").is_none());

    // Legacy manifest missing source_revision is also unavailable, not empty.
    let legacy_repo = tmp.path().join("legacy-repo");
    let legacy_index = tmp.path().join("legacy-index");
    init_repo(&legacy_repo);
    write(&legacy_repo, "src/p.c", "int p(void) { return 1; }\n");
    let _legacy_head = commit_all(&legacy_repo, "legacy base");
    let (legacy_gen, _) = build_generation(&legacy_repo, &legacy_index);
    let manifest_path = legacy_index
        .join("generations")
        .join(&legacy_gen)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("source_revision");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let (legacy_app, legacy_snap) = app_for_generation(&legacy_index, None, None);
    let (status, legacy_error) = get(&legacy_app, &history_uri(&legacy_snap, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{legacy_error}");
    assert_eq!(legacy_error["code"], "snapshot_revision_unavailable");
    assert!(legacy_error["error"]
        .as_str()
        .unwrap()
        .contains("source_revision"));

    // Non-Git directory snapshot (kind=directory/status=unknown) is explicit.
    let plain = tmp.path().join("plain");
    let plain_index = tmp.path().join("plain-index");
    write(&plain, "src/p.c", "int p(void) { return 1; }\n");
    let (plain_gen, plain_manifest) = build_generation(&plain, &plain_index);
    assert_eq!(plain_manifest["source_revision"]["kind"], "directory");
    assert_eq!(plain_manifest["source_revision"]["status"], "unknown");
    let (plain_app, plain_snap) = app_for_generation(&plain_index, None, Some(plain.clone()));
    let (status, plain_error) = get(&plain_app, &history_uri(&plain_snap, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{plain_error}");
    assert_eq!(plain_error["code"], "snapshot_revision_unavailable");
    assert_eq!(plain_snap, plain_gen);
}

#[tokio::test]
async fn file_history_http_maps_missing_objects_and_repository_state_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let object_path = |repo: &Path, oid: &str| {
        repo.join(".git")
            .join("objects")
            .join(&oid[..2])
            .join(&oid[2..])
    };

    // Missing ancestor object -> typed history_object_missing (not partial
    // complete history).
    let repo = tmp.path().join("missing-ancestor");
    let index = tmp.path().join("missing-ancestor-index");
    init_repo(&repo);
    write(&repo, "src/p.c", "int p(void) { return 1; }\n");
    let parent = commit_all(&repo, "parent");
    write(&repo, "src/p.c", "int p(void) { return 2; }\n");
    let child = commit_all(&repo, "child");
    let (gen, _) = build_generation(&repo, &index);
    let parent_object = object_path(&repo, &parent);
    assert!(parent_object.is_file(), "expected loose parent object");
    fs::remove_file(&parent_object).unwrap();
    let (app, snap) = app_for_generation(&index, None, Some(repo.clone()));
    assert_eq!(snap, gen);
    let (status, error) = get(&app, &history_uri(&snap, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(!error["error"].as_str().unwrap().is_empty());

    // Missing tree object of the recorded commit -> same typed error.
    let repo2 = tmp.path().join("missing-tree");
    let index2 = tmp.path().join("missing-tree-index");
    init_repo(&repo2);
    write(&repo2, "src/tree.c", "int tree_value(void) { return 1; }\n");
    let tree_commit = commit_all(&repo2, "add tree.c");
    let (gen2, _) = build_generation(&repo2, &index2);
    let tree_oid = git(&repo2, &["rev-parse", &format!("{tree_commit}^{{tree}}")]);
    let tree_object = object_path(&repo2, &tree_oid);
    assert!(tree_object.is_file(), "expected loose tree object");
    fs::remove_file(&tree_object).unwrap();
    let (app2, snap2) = app_for_generation(&index2, None, Some(repo2.clone()));
    assert_eq!(snap2, gen2);
    let (status, error) = get(&app2, &history_uri(&snap2, "src/tree.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert_eq!(error["retryable"], false);

    // Partial/promisor marker after a clean capture -> typed unsupported
    // repository error, never a silent fetch or success.
    let repo3 = tmp.path().join("partial-marker");
    let index3 = tmp.path().join("partial-marker-index");
    init_repo(&repo3);
    write(&repo3, "src/p.c", "int p(void) { return 1; }\n");
    let _marker_commit = commit_all(&repo3, "marker base");
    let (gen3, _) = build_generation(&repo3, &index3);
    git(&repo3, &["config", "extensions.partialClone", "origin"]);
    let (app3, snap3) = app_for_generation(&index3, None, Some(repo3.clone()));
    assert_eq!(snap3, gen3);
    let (status, error) = get(&app3, &history_uri(&snap3, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unsupported");
    assert!(error["error"].as_str().unwrap().contains("partialClone"));

    // Explicit history root that is not a single git worktree root -> typed
    // repository-unavailable error (no fallback to manifest root).
    let repo4 = tmp.path().join("valid-repo");
    let index4 = tmp.path().join("valid-repo-index");
    init_repo(&repo4);
    write(&repo4, "src/p.c", "int p(void) { return 1; }\n");
    let _valid_commit = commit_all(&repo4, "valid base");
    let (gen4, _) = build_generation(&repo4, &index4);
    let non_git = tmp.path().join("not-a-repo");
    fs::create_dir_all(&non_git).unwrap();
    let (app4, snap4) = app_for_generation(&index4, None, Some(non_git));
    assert_eq!(snap4, gen4);
    let (status, error) = get(&app4, &history_uri(&snap4, "src/p.c", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");
    let _ = child;
}

#[tokio::test]
async fn file_history_http_uses_only_fixed_authorized_repo_root_and_advertises_capabilities() {
    let tmp = tempfile::tempdir().unwrap();

    // Authorized repo has A -> B history for same.c.
    let authorized = tmp.path().join("authorized");
    let index = tmp.path().join("index");
    init_repo(&authorized);
    write(&authorized, "same.c", "int same(void) { return 1; }\n");
    let auth_a = commit_all(&authorized, "authorized A");
    write(&authorized, "same.c", "int same(void) { return 2; }\n");
    let auth_b = commit_all(&authorized, "authorized B");
    let (gen, manifest) = build_generation(&authorized, &index);
    assert_eq!(manifest["source_revision"]["commit"], auth_b.as_str());
    let oracle = git_history_oracle(&authorized, &auth_b, "same.c");
    assert_eq!(
        oracle_commits(&oracle),
        vec![auth_b.clone(), auth_a.clone()]
    );

    // Unauthorized second repo has the same filename but distinct history.
    let other = tmp.path().join("other");
    init_repo(&other);
    write(&other, "same.c", "int same(void) { return 100; }\n");
    let other_a = commit_all(&other, "other A");
    write(&other, "same.c", "int same(void) { return 200; }\n");
    let other_b = commit_all(&other, "other B");
    assert_ne!(auth_a, other_a);

    let pool = SearcherPool::open(&index, 2).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    assert_eq!(snapshot, gen);
    let app = xref_server::router_with_workers_and_history_root(
        pool,
        None,
        2,
        Vec::new(),
        Some(authorized.clone()),
    );
    // Unknown repo/root query parameters cannot select another repository.
    let extra = format!(
        "&repo={}&root={}&commit={other_b}",
        query_encode(&other.to_string_lossy()),
        query_encode(&other.to_string_lossy()),
    );
    let (status, body) = get(&app, &history_uri(&snapshot, "same.c", &extra)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entries"], json!(oracle));
    assert_eq!(body["recorded_commit"], auth_b.as_str());
    assert!(!body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["commit"] == other_a || entry["commit"] == other_b));

    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/history"));
    assert_eq!(caps["limits"]["history_limit_default"], 20);
    assert_eq!(caps["limits"]["history_limit_max"], 100);
    assert_eq!(caps["limits"]["history_commit_scan_default"], 256);
    assert_eq!(caps["limits"]["history_commit_scan_max"], 4096);
    assert_eq!(caps["limits"]["history_output_bytes_default"], 262_144);
    assert_eq!(caps["limits"]["history_output_bytes_max"], 1_048_576);
    assert_eq!(caps["features"]["file_history"], true);
}
