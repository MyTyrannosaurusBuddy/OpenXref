//! Real temporary Git fixture tests for the read-only file-history adapter (#45).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    recent_file_history, recent_file_history_for_snapshot, FileHistoryOptions, HistoryError,
    HistoryIncompleteReason, RENAME_BOUNDARY_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};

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
    git(root, &["config", "user.email", "history-test@example.com"]);
    git(root, &["config", "user.name", "History Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_manifest(root: &Path, index: &Path) -> Value {
    build_index(&IndexOptions::new(root, index)).unwrap();
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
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

fn pack_snapshot(repo: &Path) -> Vec<(String, String)> {
    let pack_dir = repo.join(".git").join("objects").join("pack");
    let mut out = Vec::new();
    if pack_dir.is_dir() {
        for entry in fs::read_dir(&pack_dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                let digest = blake3::hash(&fs::read(entry.path()).unwrap())
                    .to_hex()
                    .to_string();
                out.push((name, digest));
            }
        }
    }
    out.sort();
    out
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

#[test]
fn clean_snapshot_history_is_bounded_typed_and_metadata_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "int version(void) { return 1; }\n");
    let c1 = commit_all(&repo, "add a.c");
    write(&repo, "src/a.c", "int version(void) { return 2; }\n");
    let c2 = commit_all(&repo, "edit a.c to 2");
    write(&repo, "src/a.c", "int version(void) { return 3; }\n");
    let c3 = commit_all(&repo, "edit a.c to 3");
    let manifest = build_manifest(&repo, &index);

    let history = recent_file_history_for_snapshot(
        &repo,
        &manifest,
        "src/a.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(history.recorded_commit, c3);
    assert_eq!(history.path, "src/a.c");
    assert_eq!(history.limit, 20);
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![c3.as_str(), c2.as_str(), c1.as_str()]
    );
    assert!(history.complete);
    assert!(!history.truncated);
    assert!(!history.shallow);
    assert!(!history.renames_followed);
    assert_eq!(history.rename_boundary_note, RENAME_BOUNDARY_NOTE);
    assert!(history
        .rename_boundary_note
        .contains("renames are not followed"));
    assert!(history.rename_boundary_note.contains("earlier"));
    assert!(history.incomplete_reasons.is_empty());
    assert_eq!(history.commits_scanned, 3);
    assert!(history.output_bytes > 0);
    assert!(history.output_bytes <= history.max_output_bytes);

    let newest = &history.entries[0];
    assert_eq!(newest.parents, vec![c2.clone()]);
    assert_eq!(newest.author_name, "History Test");
    assert_eq!(newest.author_email, "history-test@example.com");
    assert!(newest.author_time > 0);
    assert!(newest.committer_time > 0);
    assert_eq!(newest.subject, "edit a.c to 3");
    assert!(history.entries[2].parents.is_empty());

    // Rename boundary is always explicit even when no rename exists.
    let limited = recent_file_history(
        &repo,
        &c3,
        "src/a.c",
        FileHistoryOptions {
            limit: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(limited.entries.len(), 2);
    assert!(limited.truncated);
    assert!(!limited.complete);
    assert!(limited
        .incomplete_reasons
        .contains(&HistoryIncompleteReason::LimitReached));
}

#[test]
fn newer_head_and_dirty_worktree_do_not_change_history_and_git_tree_is_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "a.c", "int value(void) { return 1; }\n");
    let recorded = commit_all(&repo, "snapshot commit");
    let manifest = build_manifest(&repo, &index);

    // Advance live HEAD and make the worktree dirty with tracked + untracked
    // changes. History must still start at the recorded snapshot commit.
    write(&repo, "a.c", "int value(void) { return 2; }\n");
    let newer = commit_all(&repo, "newer commit after snapshot");
    assert_ne!(newer, recorded);
    write(&repo, "a.c", "dirty live worktree bytes\n");
    write(&repo, "untracked.txt", "untracked\n");

    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let history =
        recent_file_history_for_snapshot(&repo, &manifest, "a.c", FileHistoryOptions::default())
            .unwrap();
    assert_eq!(history.recorded_commit, recorded);
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![recorded.as_str()]
    );
    assert!(history.complete);
    assert_eq!(history.entries[0].subject, "snapshot commit");
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert_eq!(
        fs::read_to_string(repo.join("a.c")).unwrap(),
        "dirty live worktree bytes\n"
    );
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[test]
fn cap_scan_output_and_shallow_states_are_explicit_and_never_complete_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "a.c", "v0\n");
    let _c1 = commit_all(&repo, "v0");
    for version in 1..=4 {
        write(&repo, "a.c", &format!("v{version}\n"));
        commit_all(&repo, &format!("v{version}"));
    }
    let latest = git(&repo, &["rev-parse", "HEAD"]);

    let capped = recent_file_history(
        &repo,
        &latest,
        "a.c",
        FileHistoryOptions {
            limit: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(capped.entries.len(), 2);
    assert!(capped.truncated);
    assert!(!capped.complete);
    assert_eq!(
        capped.incomplete_reasons,
        vec![HistoryIncompleteReason::LimitReached]
    );

    let budget_capped = recent_file_history(
        &repo,
        &latest,
        "a.c",
        FileHistoryOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(budget_capped.entries.is_empty());
    assert!(budget_capped.truncated);
    assert!(!budget_capped.complete);
    assert_eq!(
        budget_capped.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );

    // Scan cap stops before finding an older file change: empty entries must
    // still be explicitly incomplete (never "no history").
    let scan_tmp = tempfile::tempdir().unwrap();
    let scan_repo = scan_tmp.path().join("repo");
    init_repo(&scan_repo);
    write(&scan_repo, "a.c", "original\n");
    let old = commit_all(&scan_repo, "add a.c");
    for index in 0..4 {
        write(&scan_repo, "b.c", &format!("other {index}\n"));
        commit_all(&scan_repo, &format!("other {index}"));
    }
    let head = git(&scan_repo, &["rev-parse", "HEAD"]);
    let scan_capped = recent_file_history(
        &scan_repo,
        &head,
        "a.c",
        FileHistoryOptions {
            limit: 10,
            max_commits_scanned: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(scan_capped.entries.is_empty());
    assert!(scan_capped.truncated);
    assert!(!scan_capped.complete);
    assert_eq!(scan_capped.commits_scanned, 2);
    assert_eq!(
        scan_capped.incomplete_reasons,
        vec![HistoryIncompleteReason::CommitScanLimitReached]
    );
    let found = recent_file_history(
        &scan_repo,
        &head,
        "a.c",
        FileHistoryOptions {
            limit: 10,
            max_commits_scanned: 16,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(found.entries.len(), 1);
    assert_eq!(found.entries[0].commit, old);
    assert!(found.complete);

    // Manually mark the latest commit as a shallow boundary. The path exists
    // in that commit, but no history change is visible inside the truncated
    // ancestry; this must be incomplete/shallow, not complete empty history.
    let shallow_repo = scan_tmp.path().join("shallow");
    init_repo(&shallow_repo);
    write(&shallow_repo, "a.c", "one\n");
    commit_all(&shallow_repo, "add a.c");
    write(&shallow_repo, "a.c", "two\n");
    let hidden_parent = commit_all(&shallow_repo, "edit a.c");
    write(&shallow_repo, "b.c", "b\n");
    let shallow_head = commit_all(&shallow_repo, "edit b.c");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{shallow_head}\n"),
    )
    .unwrap();
    assert_eq!(
        git(&shallow_repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let shallow = recent_file_history(
        &shallow_repo,
        &shallow_head,
        "a.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        shallow
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![shallow_head.as_str()],
        "shallow boundary is treated as a root; hidden ancestor must not appear"
    );
    assert!(shallow.shallow);
    assert!(!shallow.truncated);
    assert!(!shallow.complete);
    assert_eq!(
        shallow.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );
    assert!(!shallow
        .entries
        .iter()
        .any(|entry| entry.commit == hidden_parent));
}

#[test]
fn rename_boundary_is_literal_and_missing_paths_or_dirty_snapshot_are_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "old.txt", "v1\n");
    let before_rename = commit_all(&repo, "add old.txt");
    git(&repo, &["mv", "old.txt", "new.txt"]);
    let rename_commit = commit_all(&repo, "rename old to new");
    write(&repo, "new.txt", "v2\n");
    let edit = commit_all(&repo, "edit new.txt");

    let history =
        recent_file_history(&repo, &edit, "new.txt", FileHistoryOptions::default()).unwrap();
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![edit.as_str(), rename_commit.as_str()]
    );
    assert!(!history.renames_followed);
    assert!(history
        .rename_boundary_note
        .contains("renames are not followed"));
    assert!(!history
        .entries
        .iter()
        .any(|entry| entry.commit == before_rename));
    assert!(history.complete, "literal path history is complete");

    // The old name is not present at the recorded commit; never return empty.
    assert!(matches!(
        recent_file_history(&repo, &edit, "old.txt", FileHistoryOptions::default()),
        Err(HistoryError::PathUnavailable { .. })
    ));
    assert!(matches!(
        recent_file_history(&repo, &edit, "../old.txt", FileHistoryOptions::default()),
        Err(HistoryError::InvalidPath { .. })
    ));
    assert!(matches!(
        recent_file_history(
            &repo,
            "not-a-commit",
            "new.txt",
            FileHistoryOptions::default()
        ),
        Err(HistoryError::InvalidCommitId { .. })
    ));

    // Dirty single-repo snapshot manifest is rejected rather than treated as
    // no history.
    let index = tmp.path().join("index");
    write(&repo, "new.txt", "dirty\n");
    let dirty_manifest = build_manifest(&repo, &index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    assert!(matches!(
        recent_file_history_for_snapshot(&repo, &dirty_manifest, "new.txt", Default::default()),
        Err(HistoryError::SnapshotRevisionUnavailable { .. })
    ));

    // Legacy manifest without source_revision is also rejected, not empty.
    let mut legacy = dirty_manifest.clone();
    legacy.as_object_mut().unwrap().remove("source_revision");
    assert!(matches!(
        recent_file_history_for_snapshot(&repo, &legacy, "new.txt", Default::default()),
        Err(HistoryError::SnapshotRevisionUnavailable { .. })
    ));
}

#[test]
fn missing_commit_missing_object_non_git_and_invalid_inputs_are_typed_errors() {
    let tmp = tempfile::tempdir().unwrap();

    // Non-Git directory (and a manifest captured from it) is never empty history.
    let plain = tmp.path().join("plain");
    write(&plain, "a.c", "int x;\n");
    let plain_index = tmp.path().join("plain-index");
    let plain_manifest = build_manifest(&plain, &plain_index);
    assert!(matches!(
        recent_file_history(
            &plain,
            &"a".repeat(40),
            "a.c",
            FileHistoryOptions::default()
        ),
        Err(HistoryError::NotGitRepository { .. })
    ));
    assert!(matches!(
        recent_file_history_for_snapshot(&plain, &plain_manifest, "a.c", Default::default()),
        Err(HistoryError::SnapshotRevisionUnavailable { .. })
    ));

    // Missing commit id and invalid option caps.
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "a.c", "one\n");
    let first = commit_all(&repo, "first");
    write(&repo, "a.c", "two\n");
    let second = commit_all(&repo, "second");
    assert!(matches!(
        recent_file_history(&repo, &"f".repeat(40), "a.c", FileHistoryOptions::default()),
        Err(HistoryError::CommitUnavailable { .. })
    ));
    assert!(matches!(
        recent_file_history(
            &repo,
            &second,
            "a.c",
            FileHistoryOptions {
                limit: 0,
                ..Default::default()
            }
        ),
        Err(HistoryError::InvalidLimit { .. })
    ));
    assert!(matches!(
        recent_file_history(
            &repo,
            &second,
            "a.c",
            FileHistoryOptions {
                max_commits_scanned: 0,
                ..Default::default()
            }
        ),
        Err(HistoryError::InvalidCommitScanCap { .. })
    ));
    assert!(matches!(
        recent_file_history(
            &repo,
            &second,
            "a.c",
            FileHistoryOptions {
                max_output_bytes: 0,
                ..Default::default()
            }
        ),
        Err(HistoryError::InvalidOutputByteCap { .. })
    ));

    // Missing recorded commit object.
    let objects = repo.join(".git").join("objects");
    let second_object = objects.join(&second[..2]).join(&second[2..]);
    let first_object = objects.join(&first[..2]).join(&first[2..]);
    assert!(second_object.is_file(), "expected loose commit object");
    fs::remove_file(&second_object).unwrap();
    assert!(matches!(
        recent_file_history(&repo, &second, "a.c", FileHistoryOptions::default()),
        Err(HistoryError::CommitUnavailable { .. })
    ));

    // Missing ancestor object also fails closed with a typed missing-object
    // error instead of returning a truncated "complete" empty history.
    let repo2 = tmp.path().join("repo2");
    init_repo(&repo2);
    write(&repo2, "a.c", "one\n");
    let parent = commit_all(&repo2, "parent");
    write(&repo2, "a.c", "two\n");
    let child = commit_all(&repo2, "child");
    let parent_object = repo2
        .join(".git")
        .join("objects")
        .join(&parent[..2])
        .join(&parent[2..]);
    assert!(parent_object.is_file());
    fs::remove_file(&parent_object).unwrap();
    let result = recent_file_history(&repo2, &child, "a.c", FileHistoryOptions::default());
    assert!(
        matches!(result, Err(HistoryError::MissingObject { ref object, .. }) if object == &child),
        "missing parent object must map to MissingObject, got {result:?}"
    );
    assert!(first_object.is_file());

    // Missing tree object in an ordinary repository fails closed as a typed
    // MissingObject (GIT_NO_LAZY_FETCH prevents any speculative replacement).
    let repo3 = tmp.path().join("repo3");
    init_repo(&repo3);
    write(&repo3, "src/tree.c", "int tree_value(void) { return 1; }\n");
    let tree_commit = commit_all(&repo3, "add tree.c");
    let tree_oid = git(&repo3, &["rev-parse", &format!("{tree_commit}^{{tree}}")]);
    let tree_object = repo3
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(tree_object.is_file(), "expected loose tree object");
    fs::remove_file(&tree_object).unwrap();
    let tree_result = recent_file_history(
        &repo3,
        &tree_commit,
        "src/tree.c",
        FileHistoryOptions::default(),
    );
    assert!(
        matches!(tree_result, Err(HistoryError::MissingObject { ref object, .. }) if object == &tree_commit),
        "missing tree must map to MissingObject, got {tree_result:?}"
    );
}

#[test]
fn partial_promisor_clone_is_rejected_without_fetch_or_object_store_change() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    init_repo(&origin);
    write(&origin, "src/a.c", "int alpha(void) { return 0; }\n");
    let _first = commit_all(&origin, "add a.c");
    write(&origin, "src/a.c", "int alpha(void) { return 1; }\n");
    let recorded = commit_all(&origin, "edit a.c");
    git(&origin, &["config", "uploadpack.allowFilter", "true"]);

    let origin_path = origin
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    let origin_path = origin_path
        .strip_prefix("//?/")
        .unwrap_or(&origin_path)
        .to_string();
    let origin_url = if origin_path.starts_with('/') {
        format!("file://{origin_path}")
    } else {
        format!("file:///{origin_path}")
    };
    let partial = tmp.path().join("partial");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--filter=tree:0",
            &origin_url,
            partial.to_str().unwrap(),
        ],
    );
    assert_eq!(
        git(&partial, &["config", "--get", "remote.origin.promisor"]),
        "true"
    );
    assert_eq!(
        git(
            &partial,
            &["config", "--get", "remote.origin.partialclonefilter"]
        ),
        "tree:0"
    );

    // Confirm the tree object really is absent while GIT_NO_LAZY_FETCH blocks
    // any on-demand fetch.
    let probe = Command::new("git")
        .current_dir(&partial)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["ls-tree", recorded.as_str()])
        .output()
        .unwrap();
    assert!(
        !probe.status.success(),
        "partial clone should lack the commit tree: {}",
        String::from_utf8_lossy(&probe.stderr)
    );

    let packs_before = pack_snapshot(&partial);
    assert!(!packs_before.is_empty(), "partial clone should have packs");
    let git_tree_before = tree_snapshot(&partial.join(".git"));
    let trace_path = tmp.path().join("git-trace.log");
    let previous_trace = std::env::var_os("GIT_TRACE");
    std::env::set_var("GIT_TRACE", &trace_path);
    let result = recent_file_history(
        &partial,
        &recorded,
        "src/a.c",
        FileHistoryOptions::default(),
    );
    let traced = fs::read_to_string(&trace_path).unwrap_or_default();
    match previous_trace {
        Some(value) => std::env::set_var("GIT_TRACE", value),
        None => std::env::remove_var("GIT_TRACE"),
    }
    assert!(
        matches!(result, Err(HistoryError::UnsupportedRepository { ref reason }) if reason.contains("partialClone") || reason.contains("promisor")),
        "partial clone must be rejected with typed UnsupportedRepository, got {result:?}"
    );
    assert!(
        trace_path.is_file(),
        "expected read-only config probes to produce git trace output"
    );
    let lower_trace = traced.to_ascii_lowercase();
    assert!(
        lower_trace.contains("config"),
        "trace should include read-only config probes: {traced}"
    );
    assert!(
        !lower_trace.contains("fetch"),
        "partial clone check must not invoke fetch: {traced}"
    );
    assert!(
        !lower_trace.contains("git-remote-"),
        "partial clone check must not invoke a remote helper: {traced}"
    );
    assert_eq!(
        pack_snapshot(&partial),
        packs_before,
        "pack files must remain byte-identical"
    );
    assert_eq!(
        tree_snapshot(&partial.join(".git")),
        git_tree_before,
        "partial clone git directory must remain byte-identical"
    );

    // Also reject the extensions.partialClone marker even without a promisor
    // remote entry (both partial-clone signals are checked explicitly).
    let marked = tmp.path().join("marked-partial");
    init_repo(&marked);
    write(&marked, "src/marked.c", "int marked(void) { return 0; }\n");
    let marked_commit = commit_all(&marked, "add marked.c");
    git(&marked, &["config", "extensions.partialClone", "origin"]);
    let marked_result = recent_file_history(
        &marked,
        &marked_commit,
        "src/marked.c",
        FileHistoryOptions::default(),
    );
    assert!(
        matches!(
            marked_result,
            Err(HistoryError::UnsupportedRepository { ref reason })
                if reason.contains("extensions.partialClone")
        ),
        "extensions.partialClone must be rejected, got {marked_result:?}"
    );
}

#[test]
fn promisor_config_uses_git_boolean_semantics_on_complete_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    init_repo(&origin);
    write(
        &origin,
        "src/bool.c",
        "int bool_value(void) { return 1; }\n",
    );
    let commit = commit_all(&origin, "add bool.c");

    let clone = tmp.path().join("complete-clone");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    for value in ["false", "no", "off", "0", ""] {
        git(&clone, &["config", "remote.origin.promisor", value]);
        let history =
            recent_file_history(&clone, &commit, "src/bool.c", FileHistoryOptions::default())
                .unwrap_or_else(|error| {
                    panic!("explicit boolean false value {value:?} must not be rejected: {error:?}")
                });
        assert!(history.complete);
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].commit, commit);
    }

    for value in ["true", "yes", "on", "1"] {
        git(&clone, &["config", "remote.origin.promisor", value]);
        let result =
            recent_file_history(&clone, &commit, "src/bool.c", FileHistoryOptions::default());
        assert!(
            matches!(
                result,
                Err(HistoryError::UnsupportedRepository { ref reason })
                    if reason.contains("promisor")
            ),
            "boolean true value {value:?} must be rejected, got {result:?}"
        );
    }

    git(&clone, &["config", "--unset", "remote.origin.promisor"]);
    let config_path = clone.join(".git").join("config");
    let mut config = fs::read_to_string(&config_path).unwrap();
    config.push_str("\n[remote \"implicit\"]\n\tpromisor\n");
    fs::write(&config_path, config).unwrap();
    let implicit_result =
        recent_file_history(&clone, &commit, "src/bool.c", FileHistoryOptions::default());
    assert!(
        matches!(
            implicit_result,
            Err(HistoryError::UnsupportedRepository { ref reason })
                if reason.contains("promisor")
        ),
        "implicit boolean true promisor config must be rejected, got {implicit_result:?}"
    );
}

#[test]
fn same_filename_in_two_repos_and_literal_special_paths_do_not_mix() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_one = tmp.path().join("repo-one");
    let repo_two = tmp.path().join("repo-two");
    init_repo(&repo_one);
    init_repo(&repo_two);
    write(&repo_one, "src/util.c", "one v1\n");
    let one_a = commit_all(&repo_one, "one v1");
    write(&repo_one, "src/util.c", "one v2\n");
    let one_b = commit_all(&repo_one, "one v2");
    write(&repo_two, "src/util.c", "two v1\n");
    let two_a = commit_all(&repo_two, "two v1");
    write(&repo_two, "src/util.c", "two v2\n");
    let two_b = commit_all(&repo_two, "two v2");
    assert_ne!(one_a, two_a);

    let one = recent_file_history(
        &repo_one,
        &one_b,
        "src/util.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    let two = recent_file_history(
        &repo_two,
        &two_b,
        "src/util.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        one.entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![one_b.as_str(), one_a.as_str()]
    );
    assert_eq!(
        two.entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![two_b.as_str(), two_a.as_str()]
    );

    // Literal pathspecs: a[1].txt must not match a1.txt, and a path starting
    // with '-' must not be parsed as a git option.
    let literal_repo = tmp.path().join("literal");
    init_repo(&literal_repo);
    write(&literal_repo, "a[1].txt", "bracket v1\n");
    write(&literal_repo, "a1.txt", "plain v1\n");
    write(&literal_repo, "-dash.txt", "dash v1\n");
    let base = commit_all(&literal_repo, "add special paths");
    write(&literal_repo, "a1.txt", "plain v2\n");
    let plain_edit = commit_all(&literal_repo, "edit a1");
    write(&literal_repo, "a[1].txt", "bracket v2\n");
    let bracket_edit = commit_all(&literal_repo, "edit bracket");
    write(&literal_repo, "-dash.txt", "dash v2\n");
    let dash_edit = commit_all(&literal_repo, "edit dash");

    let bracket = recent_file_history(
        &literal_repo,
        &dash_edit,
        "a[1].txt",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        bracket
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![bracket_edit.as_str(), base.as_str()]
    );
    assert!(!bracket
        .entries
        .iter()
        .any(|entry| entry.commit == plain_edit));
    let dash = recent_file_history(
        &literal_repo,
        &dash_edit,
        "-dash.txt",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        dash.entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![dash_edit.as_str(), base.as_str()]
    );
}

#[test]
fn merge_fixture_records_parents_metadata_and_bounds_history() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "f.txt", "base\n");
    write(&repo, "other.txt", "base other\n");
    let base = commit_all(&repo, "base");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    write(&repo, "f.txt", "feature\n");
    let feature = commit_all(&repo, "feature edit f");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "main other\n");
    let main_edit = commit_all(&repo, "main edit other");
    git(
        &repo,
        &["merge", "--no-ff", "-q", "feature", "-m", "merge feature"],
    );
    let merge = git(&repo, &["rev-parse", "HEAD"]);

    let history =
        recent_file_history(&repo, &merge, "f.txt", FileHistoryOptions::default()).unwrap();
    assert!(history.complete);
    let merge_entry = history
        .entries
        .iter()
        .find(|entry| entry.commit == merge)
        .expect("merge commit should be included when it changes f.txt vs a parent");
    assert_eq!(merge_entry.parents.len(), 2);
    assert!(merge_entry.parents.contains(&feature));
    assert!(merge_entry.parents.contains(&main_edit));
    assert!(history.entries.iter().any(|entry| entry.commit == feature));
    assert!(history.entries.iter().any(|entry| entry.commit == base));
    assert!(!history
        .entries
        .iter()
        .any(|entry| entry.commit == main_edit));

    let capped = recent_file_history(
        &repo,
        &merge,
        "f.txt",
        FileHistoryOptions {
            limit: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(capped.entries.len(), 1);
    assert!(capped.truncated);
    assert!(!capped.complete);
    assert!(capped
        .incomplete_reasons
        .contains(&HistoryIncompleteReason::LimitReached));
}
