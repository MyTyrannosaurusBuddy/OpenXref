//! Single-process GIT_TRACE proof that fixed-snapshot directory history uses
//! one bounded `rev-list --first-parent`, bounded per-commit tree-OID
//! lookups, metadata reads only for matching commits, no blob/diff-tree/blob
//! queries and no repository mutations (#92).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::history::{
    directory_first_parent_history, DirectoryHistoryOptions, HistoryIncompleteReason,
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
    git(
        root,
        &["config", "user.email", "directory-trace@example.com"],
    );
    git(root, &["config", "user.name", "Directory Trace Test"]);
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

fn built_in_lines(trace_path: &Path) -> Vec<String> {
    fs::read_to_string(trace_path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("trace: built-in: git "))
        .map(str::to_string)
        .collect()
}

fn command_lines<'a>(lines: &'a [String], command: &str) -> Vec<&'a String> {
    let marker = format!(" {command} ");
    lines.iter().filter(|line| line.contains(&marker)).collect()
}

#[test]
fn trace_proves_one_bounded_first_parent_rev_list_and_tree_oid_only_access() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let trace_path = tmp.path().join("git-trace.log");
    init_repo(&repo);

    // Newest -> oldest first-parent order:
    //   c5 hit, c4 hit, c3 hit, c2 non-hit, c1 root hit.
    write(&repo, "area/a.txt", "v0\n");
    write(&repo, "other.txt", "o0\n");
    let c1 = commit_all(&repo, "root add area");
    write(&repo, "other.txt", "o1\n");
    let c2 = commit_all(&repo, "unrelated non-hit");
    write(&repo, "area/b.txt", "v1\n");
    let c3 = commit_all(&repo, "hit c3");
    write(&repo, "area/c.txt", "v2\n");
    let c4 = commit_all(&repo, "hit c4");
    write(&repo, "area/d.txt", "v3\n");
    let head = commit_all(&repo, "hit c5 head");

    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);

    let _guard = EnvGuard::set("GIT_TRACE", &trace_path);
    let full =
        directory_first_parent_history(&repo, &head, "area", DirectoryHistoryOptions::default())
            .unwrap();
    assert!(full.complete);
    assert_eq!(full.commits_scanned, 5);
    assert_eq!(
        full.entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![head.as_str(), c4.as_str(), c3.as_str(), c1.as_str()]
    );
    let lines = built_in_lines(&trace_path);
    let rev_lists = command_lines(&lines, "rev-list");
    assert_eq!(rev_lists.len(), 1, "expected one rev-list: {lines:#?}");
    assert!(rev_lists[0].contains("--first-parent"));
    assert!(rev_lists[0].contains("--max-count=257"));
    assert!(rev_lists[0].contains(head.as_str()));

    let ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(
        ls_trees.len(),
        full.commits_scanned,
        "one anchor tree lookup plus one parent lookup per non-root commit"
    );
    for line in &ls_trees {
        assert!(line.contains(" ls-tree -z "));
        assert!(line.contains(" -- area"));
        assert!(!line.contains(" -r "));
    }
    let cat_files = command_lines(&lines, "cat-file");
    let commit_metadata_reads = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file commit "))
        .count();
    assert_eq!(commit_metadata_reads, full.entries.len());
    assert_eq!(commit_metadata_reads, 4);
    let type_checks = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file -t "))
        .count();
    assert!(
        type_checks >= 2 && type_checks <= 1 + ls_trees.len(),
        "one recorded-commit type check plus at most one bounded existence check per distinct compared tree OID"
    );
    assert!(!lines
        .iter()
        .any(|line| line.contains("cat-file blob") || line.contains("cat-file -p")));
    assert!(command_lines(&lines, "diff-tree").is_empty());
    assert!(command_lines(&lines, "diff").is_empty());
    assert!(command_lines(&lines, "blame").is_empty());
    assert!(command_lines(&lines, "fetch").is_empty());
    assert!(command_lines(&lines, "checkout").is_empty());
    assert!(command_lines(&lines, "status").is_empty());
    // Non-hit c2 may be inspected for its tree OID as a parent, but must
    // never fetch commit metadata.
    assert!(!cat_files.iter().any(|line| line.contains(&c2)));
    assert!(ls_trees.iter().any(|line| line.contains(&c2)));

    // Bounded scan: one rev-list with max+1 lookahead, tree lookups bounded
    // by commits_scanned + 1 (anchor plus each needed parent including the
    // lookahead), metadata only for the three matching commits.
    fs::write(&trace_path, b"").unwrap();
    let bounded = directory_first_parent_history(
        &repo,
        &head,
        "area",
        DirectoryHistoryOptions {
            max_commits_scanned: 3,
            max_output_bytes: 256 * 1024,
        },
    )
    .unwrap();
    assert_eq!(bounded.commits_scanned, 3);
    assert_eq!(
        bounded
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![head.as_str(), c4.as_str(), c3.as_str()]
    );
    assert!(bounded.truncated);
    assert!(!bounded.complete);
    assert!(!bounded.range_exhausted);
    assert!(!bounded.has_next);
    assert_eq!(
        bounded.incomplete_reasons,
        vec![HistoryIncompleteReason::CommitScanLimitReached]
    );
    let lines = built_in_lines(&trace_path);
    let rev_lists = command_lines(&lines, "rev-list");
    assert_eq!(rev_lists.len(), 1);
    assert!(rev_lists[0].contains("--first-parent"));
    assert!(rev_lists[0].contains("--max-count=4"));
    let ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(ls_trees.len(), bounded.commits_scanned + 1);
    let cat_files = command_lines(&lines, "cat-file");
    let commit_metadata_reads = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file commit "))
        .count();
    assert_eq!(commit_metadata_reads, bounded.entries.len());
    let type_checks = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file -t "))
        .count();
    assert!(
        type_checks >= 2 && type_checks <= 1 + ls_trees.len(),
        "bounded run keeps tree type/existence checks bounded by distinct compared tree OIDs"
    );
    assert!(command_lines(&lines, "diff-tree").is_empty());
    assert!(lines
        .iter()
        .all(|line| !line.contains("cat-file blob") && !line.contains("cat-file -p")));

    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
}
