//! Single-process GIT_TRACE proof for bounded paged directory-history
//! sessions (#95): one rev-list at open, no re-query of already inspected
//! commits across pages, no rev-list rerun, bounded tree lookups/metadata-only
//! reads for hits, strict mutual exclusion with blob/diff/status/fetch, and
//! zero Git calls on terminal repeats.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::history::{
    open_directory_history_session, DirectoryHistorySessionOptions, HistoryIncompleteReason,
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
        &["config", "user.email", "directory-paged-trace@example.test"],
    );
    git(root, &["config", "user.name", "Directory Paged Trace Test"]);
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

fn count_for_commit(lines: &[String], command: &str, commit: &str) -> usize {
    command_lines(lines, command)
        .into_iter()
        .filter(|line| line.contains(commit))
        .count()
}

#[test]
fn trace_proves_paged_directory_history_never_requeries_inspected_commits() {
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

    let mut session = open_directory_history_session(
        &repo,
        &head,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    let lines = built_in_lines(&trace_path);
    let rev_lists = command_lines(&lines, "rev-list");
    assert_eq!(
        rev_lists.len(),
        1,
        "open must run exactly one rev-list: {lines:#?}"
    );
    assert!(rev_lists[0].contains("--first-parent"));
    assert!(rev_lists[0].contains("--max-count=257"));
    assert!(rev_lists[0].contains(head.as_str()));
    let open_ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(
        open_ls_trees.len(),
        1,
        "open performs only the anchor directory lookup; no page commits are prefetched"
    );
    assert!(open_ls_trees[0].contains(" ls-tree -z "));
    assert!(open_ls_trees[0].contains(" -- area"));
    assert_eq!(command_lines(&lines, "diff-tree").len(), 0);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &head), 0);

    // Page 1 (page_size=1): only c5 inspected; c4 tree is its required parent
    // comparison (one lookahead), c3 is NOT touched.
    let page1 = session.next_page(1).unwrap();
    assert_eq!(page1.entries.len(), 1);
    assert_eq!(page1.entries[0].commit, head);
    assert!(page1.has_next);
    assert_eq!(page1.commits_scanned, 1);
    let lines = built_in_lines(&trace_path);
    assert_eq!(command_lines(&lines, "rev-list").len(), 1);
    let ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(ls_trees.len(), 2, "anchor + parent c4 only");
    assert_eq!(count_for_commit(&lines, "ls-tree", &head), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c4), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c3), 0);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &head), 1);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &c4), 0);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &c2), 0);

    // Page 2: c4 uses cached tree and parent c3; must not re-run ls-tree or
    // rev-list and must not touch c2 yet.
    let page2 = session.next_page(1).unwrap();
    assert_eq!(page2.entries.len(), 1);
    assert_eq!(page2.entries[0].commit, c4);
    assert_eq!(page2.commits_scanned, 2);
    let lines = built_in_lines(&trace_path);
    assert_eq!(command_lines(&lines, "rev-list").len(), 1);
    let ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(
        ls_trees.len(),
        3,
        "only parent c3 added; c4 reused from cache"
    );
    assert_eq!(count_for_commit(&lines, "ls-tree", &c4), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c3), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c2), 0);
    assert_eq!(count_for_commit(&lines, "ls-tree", &head), 1);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &c4), 1);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &head), 1);

    // Page 3: c3 uses cached tree and parent c2; must not requery c4/head.
    let page3 = session.next_page(1).unwrap();
    assert_eq!(page3.entries.len(), 1);
    assert_eq!(page3.entries[0].commit, c3);
    assert_eq!(page3.commits_scanned, 3);
    let lines = built_in_lines(&trace_path);
    assert_eq!(command_lines(&lines, "rev-list").len(), 1);
    let ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(ls_trees.len(), 4, "only parent c2 added");
    assert_eq!(count_for_commit(&lines, "ls-tree", &head), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c4), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c3), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c2), 1);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &c3), 1);
    assert_eq!(count_for_commit(&lines, "cat-file commit", &c4), 1);

    // Page 4 (page_size=1): scans c2 (non-hit, no commit metadata read; c1
    // tree is its required parent comparison) then c1 root (cached tree +
    // own parent-header check; metadata fetched once and reused for the
    // entry), so the page fills with c1 and marks complete.
    let page4 = session.next_page(1).unwrap();
    assert_eq!(page4.entries.len(), 1);
    assert_eq!(page4.entries[0].commit, c1);
    assert!(!page4.has_next);
    assert!(page4.range_exhausted);
    assert!(page4.complete);
    assert!(!page4.truncated);
    assert_eq!(page4.commits_scanned, 5);
    let lines = built_in_lines(&trace_path);
    assert_eq!(command_lines(&lines, "rev-list").len(), 1);
    let ls_trees = command_lines(&lines, "ls-tree");
    assert_eq!(
        ls_trees.len(),
        5,
        "every commit tree OID looked up at most once"
    );
    let cat_files = command_lines(&lines, "cat-file");
    let commit_metadata_reads = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file commit "))
        .count();
    assert_eq!(
        commit_metadata_reads, 4,
        "only the four hits read commit metadata"
    );
    for commit in [&head, &c4, &c3, &c1] {
        assert_eq!(count_for_commit(&lines, "cat-file commit", commit), 1);
    }
    assert_eq!(count_for_commit(&lines, "cat-file commit", &c2), 0);
    assert_eq!(count_for_commit(&lines, "ls-tree", &head), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c4), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c3), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c2), 1);
    assert_eq!(count_for_commit(&lines, "ls-tree", &c1), 1);
    let tree_type_checks = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file -t "))
        .count();
    assert!(
        tree_type_checks >= 2 && tree_type_checks <= 1 + commit_metadata_reads + ls_trees.len()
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

    // Terminal repeat and invalid page size after terminal spawn zero Git.
    fs::write(&trace_path, b"").unwrap();
    let repeat = session.next_page(1).unwrap();
    assert!(repeat.entries.is_empty());
    assert_eq!(repeat.commits_scanned, 5);
    assert_eq!(repeat.output_bytes, page4.output_bytes);
    assert_eq!(repeat.incomplete_reasons, page4.incomplete_reasons);
    assert!(!repeat.has_next && repeat.complete);
    let invalid = session.next_page(0).unwrap_err();
    assert!(matches!(
        invalid,
        xref_index::history::DirectoryHistoryError::History(
            xref_index::history::HistoryError::InvalidLimit { .. }
        )
    ));
    assert!(
        built_in_lines(&trace_path).is_empty(),
        "terminal repeat and invalid page size must not spawn Git"
    );

    // Output-cap terminal repeat also spawns zero Git calls.
    let mut capped = open_directory_history_session(
        &repo,
        &head,
        "area",
        DirectoryHistorySessionOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(&trace_path, b"").unwrap();
    let capped_page = capped.next_page(1).unwrap();
    assert!(capped_page.entries.is_empty());
    assert!(capped_page.truncated);
    assert!(!capped_page.complete);
    assert_eq!(
        capped_page.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );
    fs::write(&trace_path, b"").unwrap();
    let capped_repeat = capped.next_page(1).unwrap();
    assert!(capped_repeat.entries.is_empty());
    assert_eq!(capped_repeat.commits_scanned, capped_page.commits_scanned);
    assert_eq!(
        capped_repeat.incomplete_reasons,
        capped_page.incomplete_reasons
    );
    assert!(!capped_repeat.has_next && !capped_repeat.complete);
    assert!(built_in_lines(&trace_path).is_empty());

    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
}
