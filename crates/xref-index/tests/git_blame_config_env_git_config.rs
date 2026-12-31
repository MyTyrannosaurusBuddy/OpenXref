//! Single-process regression for the old-style GIT_CONFIG selector (#77 review).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use xref_index::history::{
    pinned_file_blame, recent_file_history, BlameError, FileBlameOptions, FileHistoryOptions,
    HistoryError,
};

fn find_git_in_path() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(if cfg!(windows) { "git.exe" } else { "git" });
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("git executable not found in PATH");
}

fn run_git(git: &Path, cwd: &Path, args: &[&str]) -> String {
    let output = Command::new(git)
        .current_dir(cwd)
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

fn init_repo(git: &Path, repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    run_git(git, repo, &["init", "-q"]);
    run_git(
        git,
        repo,
        &["config", "user.email", "git-config-env@example.test"],
    );
    run_git(git, repo, &["config", "user.name", "Git Config Env"]);
    run_git(git, repo, &["config", "core.autocrlf", "false"]);
    run_git(git, repo, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(git: &Path, repo: &Path, message: &str) -> String {
    run_git(git, repo, &["add", "-A"]);
    run_git(git, repo, &["commit", "-q", "-m", message]);
    run_git(git, repo, &["rev-parse", "HEAD"])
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
    fn set(key: &'static str, value: &Path) -> Self {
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

#[test]
fn git_config_selector_cannot_split_config_check_from_blame_or_partial_protection() {
    let tmp = tempfile::tempdir().unwrap();
    let real_git = find_git_in_path();
    let empty_config = tmp.path().join("empty.gitconfig");
    fs::write(&empty_config, "").unwrap();

    // All setup runs with the normal environment before GIT_CONFIG is set.
    let normal = tmp.path().join("normal");
    init_repo(&real_git, &normal);
    fs::write(normal.join("a.c"), "one\ntwo\n").unwrap();
    let normal_a = commit_all(&real_git, &normal, "A");
    fs::write(normal.join("a.c"), "one\ntwo B\n").unwrap();
    let normal_b = commit_all(&real_git, &normal, "B");
    assert_ne!(normal_a, normal_b);

    let configured = tmp.path().join("configured");
    init_repo(&real_git, &configured);
    fs::write(configured.join("a.c"), "one\ntwo\n").unwrap();
    let configured_a = commit_all(&real_git, &configured, "A");
    fs::write(configured.join("a.c"), "one\ntwo B\n").unwrap();
    let configured_b = commit_all(&real_git, &configured, "B");
    assert_ne!(configured_a, configured_b);
    let ignore_rel = "worktree-ignore-revs.txt";
    run_git(
        &real_git,
        &configured,
        &["config", "blame.ignoreRevsFile", ignore_rel],
    );

    let marked = tmp.path().join("marked-partial");
    init_repo(&real_git, &marked);
    fs::write(marked.join("m.c"), "m\n").unwrap();
    let marked_commit = commit_all(&real_git, &marked, "marked");
    run_git(
        &real_git,
        &marked,
        &["config", "extensions.partialClone", "origin"],
    );

    let origin = tmp.path().join("origin");
    init_repo(&real_git, &origin);
    fs::create_dir_all(origin.join("src")).unwrap();
    fs::write(origin.join("src/a.c"), "int alpha(void) { return 0; }\n").unwrap();
    let _origin_first = commit_all(&real_git, &origin, "first");
    fs::write(origin.join("src/a.c"), "int alpha(void) { return 1; }\n").unwrap();
    let recorded = commit_all(&real_git, &origin, "second");
    run_git(
        &real_git,
        &origin,
        &["config", "uploadpack.allowFilter", "true"],
    );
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
    run_git(
        &real_git,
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
        run_git(
            &real_git,
            &partial,
            &["config", "--get", "remote.origin.promisor"]
        ),
        "true"
    );

    let _git_config_guard = EnvGuard::set("GIT_CONFIG", &empty_config);

    // 1. Normal repo + GIT_CONFIG pointing at an empty file still succeeds
    // because shared wrapper removes GIT_CONFIG from all child processes.
    let normal_result =
        pinned_file_blame(&normal, &normal_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap();
    assert!(normal_result.complete);
    assert_eq!(normal_result.lines[1].commit, normal_b);

    // 2. Repo-local blame.ignoreRevsFile must still be seen and rejected in
    // all three worktree-file states even while GIT_CONFIG points elsewhere.
    for (label, write_ignore) in [
        ("empty", String::new()),
        ("contains-b", format!("{configured_b}\n")),
    ] {
        fs::write(configured.join(ignore_rel), write_ignore).unwrap();
        let error = pinned_file_blame(
            &configured,
            &configured_b,
            "a.c",
            1,
            2,
            FileBlameOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(error, BlameError::UnsupportedConfiguration { ref key, .. } if key.to_ascii_lowercase().contains("blame.ignorerevsfile")),
            "{label} ignore state expected typed UnsupportedConfiguration, got {error:?}"
        );
    }
    fs::remove_file(configured.join(ignore_rel)).unwrap();
    let missing_error = pinned_file_blame(
        &configured,
        &configured_b,
        "a.c",
        1,
        2,
        FileBlameOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(missing_error, BlameError::UnsupportedConfiguration { ref key, .. } if key.to_ascii_lowercase().contains("blame.ignorerevsfile")),
        "missing ignore file expected typed UnsupportedConfiguration, got {missing_error:?}"
    );

    // 3. Partial/promisor clone + GIT_CONFIG pointing at empty file must still
    // be rejected via repo config and never fetch or modify the repository.
    let git_tree_before = tree_snapshot(&partial.join(".git"));
    let trace_path = tmp.path().join("git-trace.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);
    let partial_result = pinned_file_blame(
        &partial,
        &recorded,
        "src/a.c",
        1,
        1,
        FileBlameOptions::default(),
    );
    let history_result = recent_file_history(
        &partial,
        &recorded,
        "src/a.c",
        FileHistoryOptions::default(),
    );
    drop(_trace_guard);
    assert!(
        matches!(
            partial_result,
            Err(BlameError::History(HistoryError::UnsupportedRepository { ref reason }))
                if reason.contains("partialClone") || reason.contains("promisor")
        ),
        "partial clone expected UnsupportedRepository for blame, got {partial_result:?}"
    );
    assert!(
        matches!(
            history_result,
            Err(HistoryError::UnsupportedRepository { ref reason })
                if reason.contains("partialClone") || reason.contains("promisor")
        ),
        "partial clone expected UnsupportedRepository for history, got {history_result:?}"
    );
    let traced = fs::read_to_string(&trace_path).unwrap_or_default();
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
        tree_snapshot(&partial.join(".git")),
        git_tree_before,
        "partial clone .git must remain byte-identical"
    );

    // Also verify the extensions.partialClone marker path remains protected.
    let marked_result = pinned_file_blame(
        &marked,
        &marked_commit,
        "m.c",
        1,
        1,
        FileBlameOptions::default(),
    );
    assert!(
        matches!(
            marked_result,
            Err(BlameError::History(HistoryError::UnsupportedRepository { ref reason }))
                if reason.contains("extensions.partialClone")
        ),
        "extensions.partialClone expected UnsupportedRepository, got {marked_result:?}"
    );
}
