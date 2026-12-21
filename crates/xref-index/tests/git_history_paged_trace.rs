//! Single-process GIT_TRACE proof that a paged history session never
//! re-scans or re-queries commits already inspected by earlier pages (#83).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::history::{open_file_history_session, FileHistorySessionOptions};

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
    git(root, &["config", "user.email", "history-trace@example.com"]);
    git(root, &["config", "user.name", "History Trace Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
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

fn lines_matching(trace_path: &Path, needle: &str) -> Vec<String> {
    fs::read_to_string(trace_path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(needle))
        .map(str::to_string)
        .collect()
}

fn command_count(trace_path: &Path, command: &str) -> usize {
    let marker = format!(" {command} ");
    lines_matching(trace_path, "trace: built-in: git ")
        .into_iter()
        .filter(|line| line.contains(&marker))
        .count()
}

#[test]
fn trace_proves_later_pages_only_query_unseen_commits_without_rev_list_rerun() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let trace_path = tmp.path().join("git-trace.log");
    init_repo(&repo);

    // Newest -> oldest rev-list order:
    //   c7 non-hit, c6 hit, c5 non-hit, c4 hit, c3 non-hit, c2 hit, c1 non-hit.
    write(&repo, "other.txt", "prelude\n");
    let c1 = commit_all(&repo, "prelude");
    write(&repo, "src/a.c", "v1\n");
    let c2 = commit_all(&repo, "hit 1");
    write(&repo, "other.txt", "other 2\n");
    let c3 = commit_all(&repo, "other 2");
    write(&repo, "src/a.c", "v2\n");
    let c4 = commit_all(&repo, "hit 2");
    write(&repo, "other.txt", "other 3\n");
    let c5 = commit_all(&repo, "other 3");
    write(&repo, "src/a.c", "v3\n");
    let c6 = commit_all(&repo, "hit 3");
    write(&repo, "other.txt", "other 4\n");
    let c7 = commit_all(&repo, "other 4");
    let commits = [&c7, &c6, &c5, &c4, &c3, &c2, &c1];
    let hits = [&c2, &c4, &c6];

    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let _env_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    let mut session =
        open_file_history_session(&repo, &c7, "src/a.c", FileHistorySessionOptions::default())
            .unwrap();
    assert_eq!(command_count(&trace_path, "rev-list"), 1);
    assert_eq!(command_count(&trace_path, "diff-tree"), 0);
    assert_eq!(command_count(&trace_path, "cat-file commit"), 0);

    // Page 1: scans unseen c7 (non-hit) then c6 (hit).
    let page1 = session.next_page(1).unwrap();
    assert_eq!(page1.entries.len(), 1);
    assert_eq!(page1.entries[0].commit, c6);
    assert!(page1.has_next);
    assert_eq!(page1.commits_scanned, 2);
    assert!(!page1.truncated);
    assert!(page1.incomplete_reasons.is_empty());
    assert_eq!(command_count(&trace_path, "rev-list"), 1);
    assert_eq!(command_count(&trace_path, "diff-tree"), 2);
    for commit in &commits[..2] {
        assert_eq!(
            lines_matching(&trace_path, " diff-tree ")
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            1,
            "commit {commit} should be diff-tree-inspected exactly once after page 1"
        );
    }
    assert_eq!(command_count(&trace_path, "cat-file commit"), 1);
    assert_eq!(lines_matching(&trace_path, &c6).len(), 2); // one diff-tree + one cat-file

    // Page 2: only c5/c4 are queried; c7/c6 must never be re-run.
    let page2 = session.next_page(1).unwrap();
    assert_eq!(page2.entries.len(), 1);
    assert_eq!(page2.entries[0].commit, c4);
    assert!(page2.has_next);
    assert_eq!(page2.commits_scanned, 4);
    assert_eq!(command_count(&trace_path, "rev-list"), 1);
    assert_eq!(command_count(&trace_path, "diff-tree"), 4);
    assert_eq!(command_count(&trace_path, "cat-file commit"), 2);
    for commit in &commits[..4] {
        assert_eq!(
            lines_matching(&trace_path, " diff-tree ")
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            1,
            "commit {commit} should still have exactly one diff-tree query after page 2"
        );
    }
    assert_eq!(
        lines_matching(&trace_path, " cat-file commit ")
            .iter()
            .filter(|line| line.contains(c6.as_str()))
            .count(),
        1,
        "page 2 must not re-read c6 commit metadata"
    );
    assert_eq!(
        lines_matching(&trace_path, " cat-file commit ")
            .iter()
            .filter(|line| line.contains(c7.as_str()))
            .count(),
        0,
        "non-hit commits must not be cat-file commit-read"
    );

    // Page 3: only c3/c2 are queried; page 4 scans only c1 and is an empty
    // complete terminal page. Every commit is queried once, hits once.
    let page3 = session.next_page(1).unwrap();
    assert_eq!(page3.entries.len(), 1);
    assert_eq!(page3.entries[0].commit, c2);
    assert!(page3.has_next);
    assert_eq!(page3.commits_scanned, 6);
    let page4 = session.next_page(1).unwrap();
    assert!(page4.entries.is_empty());
    assert!(!page4.has_next);
    assert!(page4.range_exhausted);
    assert!(page4.complete);
    assert!(!page4.truncated);
    assert!(!page4.shallow);
    assert!(page4.incomplete_reasons.is_empty());
    assert_eq!(page4.commits_scanned, 7);

    assert_eq!(command_count(&trace_path, "rev-list"), 1);
    assert_eq!(command_count(&trace_path, "diff-tree"), 7);
    assert_eq!(command_count(&trace_path, "cat-file commit"), 3);
    for commit in &commits {
        assert_eq!(
            lines_matching(&trace_path, " diff-tree ")
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            1,
            "commit {commit} must be diff-tree-inspected exactly once across all pages"
        );
    }
    for commit in &hits {
        assert_eq!(
            lines_matching(&trace_path, " cat-file commit ")
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            1,
            "hit commit {commit} must be cat-file commit-read exactly once"
        );
    }
    for commit in [&c1, &c3, &c5, &c7] {
        assert_eq!(
            lines_matching(&trace_path, " cat-file commit ")
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            0,
            "non-hit commit {commit} must never have commit metadata read"
        );
    }

    // Terminal repeat performs no Git query and does not advance budgets.
    let lines_before_repeat = fs::read_to_string(&trace_path).unwrap();
    let repeat = session.next_page(1).unwrap();
    assert!(repeat.entries.is_empty());
    assert!(!repeat.has_next);
    assert!(repeat.range_exhausted);
    assert!(repeat.complete);
    assert_eq!(repeat.commits_scanned, page4.commits_scanned);
    assert_eq!(repeat.output_bytes, page4.output_bytes);
    assert_eq!(
        fs::read_to_string(&trace_path).unwrap(),
        lines_before_repeat,
        "terminal repeat must not spawn any Git query"
    );

    let trace = fs::read_to_string(&trace_path).unwrap();
    let lower = trace.to_ascii_lowercase();
    assert!(
        !lower.contains("fetch"),
        "trace must not contain fetch: {trace}"
    );
    assert!(
        !lower.contains("git-remote-"),
        "trace must not use a remote helper: {trace}"
    );
    assert!(
        !trace.contains("rev-parse HEAD"),
        "paged session must not read live HEAD: {trace}"
    );
    assert_eq!(command_count(&trace_path, "status"), 0, "{trace}");
    assert_eq!(command_count(&trace_path, "checkout"), 0, "{trace}");
    assert_eq!(command_count(&trace_path, "fetch"), 0, "{trace}");
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert_eq!(fs::read_to_string(repo.join("src/a.c")).unwrap(), "v3\n");
    assert!(!repo.join(".git").join("index.lock").exists());
}
