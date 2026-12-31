//! Single-process GIT_TRACE offline/read-only regression for pinned diff (#80).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use xref_index::history::{
    pinned_file_diff_for_snapshots, DiffError, DiffIncompleteReason, FileDiffOptions, HistoryError,
};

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
    git(root, &["config", "user.email", "diff-trace@example.com"]);
    git(root, &["config", "user.name", "Diff Trace"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn manifest(repo: &Path, commit: &str) -> Value {
    json!({
        "root": repo.canonicalize().unwrap().to_string_lossy().to_string(),
        "source_revision": {
            "kind": "git",
            "status": "clean",
            "commit": commit,
            "reason": "clean fixture snapshot",
        }
    })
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

struct EnvGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn assert_trace_is_offline(trace: &str) {
    let lower = trace.to_ascii_lowercase();
    assert!(
        lower.contains("config"),
        "trace should include read-only config probes: {trace}"
    );
    assert!(
        !lower.contains("fetch"),
        "pinned diff must not invoke fetch: {trace}"
    );
    assert!(
        !lower.contains("git-remote-"),
        "pinned diff must not invoke a remote helper: {trace}"
    );
    assert!(
        !lower.contains(" checkout"),
        "pinned diff must not invoke checkout: {trace}"
    );
}

#[test]
fn normal_shallow_and_partial_diff_paths_are_offline_and_leave_repository_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "src/a.c", "one\ntwo\nthree\nfour\nfive\n");
    let commit_a = commit_all(&repo, "A");
    write(&repo, "src/a.c", "one\ntwo changed\nthree\nfour\nfive\n");
    let commit_b = commit_all(&repo, "B");
    assert_ne!(commit_a, commit_b);
    let manifest_a = manifest(&repo, &commit_a);
    let manifest_b = manifest(&repo, &commit_b);

    let normal_trace = tmp.path().join("normal-trace.log");
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let normal = {
        let _trace_guard = EnvGuard::set("GIT_TRACE", &normal_trace);
        pinned_file_diff_for_snapshots(
            &repo,
            &manifest_a,
            &manifest_b,
            "src/a.c",
            FileDiffOptions::default(),
        )
        .unwrap()
    };
    assert!(normal.complete);
    assert!(!normal.truncated);
    assert!(!normal.shallow);
    assert!(!normal.hunks.is_empty());
    assert_trace_is_offline(&fs::read_to_string(&normal_trace).unwrap_or_default());
    assert!(fs::read_to_string(&normal_trace)
        .unwrap_or_default()
        .contains("diff"));
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Mark the current HEAD as a shallow boundary: the snapshot objects are
    // still present, so the diff can be computed, but it must be explicit
    // incomplete (shallow_repository) and still read-only/offline.
    fs::write(repo.join(".git").join("shallow"), format!("{commit_b}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let shallow_git_before = tree_snapshot(&repo.join(".git"));
    let shallow_repo_before = tree_snapshot(&repo);
    let shallow_trace = tmp.path().join("shallow-trace.log");
    let shallow = {
        let _trace_guard = EnvGuard::set("GIT_TRACE", &shallow_trace);
        pinned_file_diff_for_snapshots(
            &repo,
            &manifest_a,
            &manifest_b,
            "src/a.c",
            FileDiffOptions::default(),
        )
        .unwrap()
    };
    assert!(shallow.shallow);
    assert!(!shallow.complete);
    assert!(!shallow.truncated);
    assert_eq!(
        shallow.incomplete_reasons,
        vec![DiffIncompleteReason::ShallowRepository]
    );
    assert_eq!(shallow.incomplete_reasons[0].as_str(), "shallow_repository");
    assert_eq!(shallow.hunks, normal.hunks);
    assert_eq!(shallow.line_count, normal.line_count);
    assert_eq!(shallow.output_bytes, normal.output_bytes);
    assert_trace_is_offline(&fs::read_to_string(&shallow_trace).unwrap_or_default());
    assert_eq!(tree_snapshot(&repo.join(".git")), shallow_git_before);
    assert_eq!(tree_snapshot(&repo), shallow_repo_before);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Real partial/promisor clone: rejected before diff without fetching or
    // modifying the clone's .git directory.
    let origin = tmp.path().join("origin");
    init_repo(&origin);
    write(&origin, "src/a.c", "alpha\n");
    let _origin_a = commit_all(&origin, "origin A");
    write(&origin, "src/a.c", "beta\n");
    let recorded = commit_all(&origin, "origin B");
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
    let partial_manifest_old = manifest(&partial, &recorded);
    let partial_manifest_new = manifest(&partial, &recorded);
    let partial_git_before = tree_snapshot(&partial.join(".git"));
    let partial_repo_before = tree_snapshot(&partial);
    let partial_trace = tmp.path().join("partial-trace.log");
    let partial_result = {
        let _trace_guard = EnvGuard::set("GIT_TRACE", &partial_trace);
        pinned_file_diff_for_snapshots(
            &partial,
            &partial_manifest_old,
            &partial_manifest_new,
            "src/a.c",
            FileDiffOptions::default(),
        )
    };
    assert!(
        matches!(
            partial_result,
            Err(DiffError::History(HistoryError::UnsupportedRepository { ref reason }))
                if reason.contains("partialClone") || reason.contains("promisor")
        ),
        "partial clone expected typed UnsupportedRepository, got {partial_result:?}"
    );
    let partial_traced = fs::read_to_string(&partial_trace).unwrap_or_default();
    assert!(
        partial_traced.to_ascii_lowercase().contains("config"),
        "partial trace should include config probes: {partial_traced}"
    );
    assert_trace_is_offline(&partial_traced);
    assert_eq!(
        tree_snapshot(&partial.join(".git")),
        partial_git_before,
        "partial clone .git must remain byte-identical"
    );
    assert_eq!(tree_snapshot(&partial), partial_repo_before);
}
