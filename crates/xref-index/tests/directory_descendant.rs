//! Library-only recursive descendant-directory Top-K tests (#120).
//!
//! Two real Git generations are indexed and compared against an independent
//! oracle derived directly from `git ls-tree -r --name-only -z <commit>`.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    DirectoryDescendantQueryError, Searcher, DEFAULT_DIRECTORY_DESCENDANT_LIMIT,
    MAX_DIRECTORY_DESCENDANT_LIMIT, MAX_DIRECTORY_DESCENDANT_PATH_BYTES,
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

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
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
    output.stdout
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "directory-descendant@example.test"],
    );
    git(root, &["config", "user.name", "Directory Descendant Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    build_index(&IndexOptions::new(root, index)).unwrap();
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn git_tree_directories(root: &Path, commit: &str) -> BTreeSet<String> {
    let raw = git_bytes(root, &["ls-tree", "-r", "--name-only", "-z", commit]);
    let mut dirs = BTreeSet::new();
    for entry in raw.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(entry).unwrap();
        let parts: Vec<&str> = path.split('/').collect();
        for end in 1..parts.len() {
            dirs.insert(parts[..end].join("/"));
        }
    }
    dirs
}

fn oracle_descendants(
    dirs: &BTreeSet<String>,
    canonical_directory: &str,
    limit: usize,
) -> (Vec<String>, bool) {
    let range = if canonical_directory.is_empty() {
        String::new()
    } else {
        format!("{canonical_directory}/")
    };
    let mut matches: Vec<String> = dirs
        .iter()
        .filter(|path| path.starts_with(&range))
        .cloned()
        .collect();
    matches.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let truncated = matches.len() > limit;
    matches.truncate(limit);
    (matches, truncated)
}

fn assert_matches_git_oracle(
    searcher: &Searcher,
    dirs: &BTreeSet<String>,
    directory: &str,
    limit: Option<usize>,
    label: &str,
) {
    let pin = searcher.snapshot_id();
    let page = searcher
        .directory_descendant_top_k(pin, directory, limit)
        .unwrap_or_else(|error| panic!("{label} directory={directory:?}: {error}"));
    let requested = limit.unwrap_or(DEFAULT_DIRECTORY_DESCENDANT_LIMIT);
    let canonical = xref_core::path::clean_rel_path(directory).unwrap();
    let (expected, truncated) = oracle_descendants(dirs, &canonical, requested);
    assert_eq!(page.snapshot_id, pin, "{label}");
    assert_eq!(page.directory, canonical, "{label}");
    assert_eq!(page.limit, requested, "{label}");
    let actual: Vec<String> = page
        .entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    assert_eq!(actual, expected, "{label}");
    assert_eq!(page.truncated, truncated, "{label}");
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    assert_eq!(
        page.work.algorithm,
        "sorted_directory_paths_prefix_binary_search"
    );
    assert_eq!(
        page.work.paths_accessed,
        page.work.binary_search_probes + page.work.sequential_paths_checked,
        "{label}"
    );
    assert!(
        page.work.sequential_paths_checked <= requested + 1,
        "{label}"
    );
    for entry in &page.entries {
        assert!(!entry.path.is_empty(), "{label}");
        assert!(!entry.path.ends_with('/'), "{label}");
        assert!(!entry.path.contains("/./"), "{label}");
        assert!(!entry.path.contains("//"), "{label}");
    }
}

#[test]
fn descendant_directory_two_real_git_generations_git_oracle_aliases_and_isolation() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    init_repo(&repo);

    for (rel, content) in [
        ("root.c", "int root_symbol(void) { return 0; }\n"),
        ("a/b/c/file.c", "int c(void) { return 1; }\n"),
        ("a/b/d/file.c", "int d(void) { return 2; }\n"),
        ("a/bc/file.c", "int bc(void) { return 3; }\n"),
        ("a/b2/file.c", "int b2(void) { return 4; }\n"),
        ("a/b!x/file.c", "int bang(void) { return 5; }\n"),
        (
            "space dir/sub dir/file.c",
            "int space(void) { return 6; }\n",
        ),
        (
            "中文 目录/子 目录/文件.c",
            "int unicode(void) { return 7; }\n",
        ),
        (
            "deep/one/two/three/four.c",
            "int deep(void) { return 8; }\n",
        ),
    ] {
        write(&repo, rel, content);
    }
    for position in 0..21 {
        write(
            &repo,
            &format!("a/many/m{position:02}/file.c"),
            &format!("int m{position}(void) {{ return {position}; }}\n"),
        );
    }
    let commit_a = commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    let dirs_a = git_tree_directories(&repo, &commit_a);
    assert!(dirs_a.contains("a/b/c"));
    assert!(dirs_a.contains("中文 目录/子 目录"));
    let searcher_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();

    // Segment-boundary descendants: a/b never includes a/bc, a/b2 or a/b!x.
    let a_b = searcher_a
        .directory_descendant_top_k(&gen_a, "a/b", None)
        .unwrap();
    assert_eq!(
        a_b.entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/d"]
    );
    assert!(!a_b.truncated);
    assert_matches_git_oracle(&searcher_a, &dirs_a, "a/b", None, "A a/b");
    assert_matches_git_oracle(&searcher_a, &dirs_a, "a", Some(100), "A a full");
    assert_matches_git_oracle(&searcher_a, &dirs_a, "space dir", None, "A space dir");
    assert_matches_git_oracle(&searcher_a, &dirs_a, "中文 目录", None, "A unicode dir");
    assert_matches_git_oracle(&searcher_a, &dirs_a, "deep/one", None, "A deep/one");

    // Root aliases include all directories (including nested descendants) and
    // never files or the root itself.
    let root = searcher_a
        .directory_descendant_top_k(&gen_a, "", Some(100))
        .unwrap();
    assert_eq!(root.directory, "");
    assert!(root.entries.iter().all(|entry| !entry.path.contains(".c")));
    assert!(root
        .entries
        .iter()
        .any(|entry| entry.path == "中文 目录/子 目录"));
    for alias in ["", "/", "///", ".", "./", ".//"] {
        let alias_page = searcher_a
            .directory_descendant_top_k(&gen_a, alias, Some(100))
            .unwrap();
        assert_eq!(alias_page, root, "root alias {alias:?}");
        assert_matches_git_oracle(&searcher_a, &dirs_a, alias, Some(100), "A root alias");
    }

    // Canonical directory aliases produce identical pages.
    let canonical_a_b = searcher_a
        .directory_descendant_top_k(&gen_a, "a/b", None)
        .unwrap();
    for alias in [
        "/a/b/", "a/b/", "a//b", "a/./b", "a/x/../b", "a/b/../b", "a\\b",
    ] {
        let page = searcher_a
            .directory_descendant_top_k(&gen_a, alias, None)
            .unwrap();
        assert_eq!(page, canonical_a_b, "directory alias {alias:?}");
        assert_eq!(page.directory, "a/b");
        assert_matches_git_oracle(&searcher_a, &dirs_a, alias, None, "A dir alias");
    }

    // K+1 early/late boundaries and exact K.
    let many = searcher_a
        .directory_descendant_top_k(&gen_a, "a/many", None)
        .unwrap();
    assert_eq!(many.entries.len(), 20);
    assert!(many.truncated);
    assert_eq!(many.entries[0].path, "a/many/m00");
    assert_eq!(many.entries[19].path, "a/many/m19");
    assert_matches_git_oracle(&searcher_a, &dirs_a, "a/many", None, "A many K=20");
    assert_matches_git_oracle(&searcher_a, &dirs_a, "a/many", Some(21), "A many K=21");
    let many_21 = searcher_a
        .directory_descendant_top_k(&gen_a, "a/many", Some(21))
        .unwrap();
    assert_eq!(many_21.entries.len(), 21);
    assert!(!many_21.truncated);
    assert_eq!(many_21.entries[20].path, "a/many/m20");
    let many_1 = searcher_a
        .directory_descendant_top_k(&gen_a, "a/many", Some(1))
        .unwrap();
    assert_eq!(many_1.entries.len(), 1);
    assert!(many_1.truncated);
    assert_eq!(many_1.work.sequential_paths_checked, 2);

    // Leaf, missing and file path return complete empty; self is excluded.
    for directory in ["a/b/c", "missing/dir", "root.c", "a/b"] {
        let page = searcher_a
            .directory_descendant_top_k(&gen_a, directory, None)
            .unwrap();
        assert_eq!(page.directory, directory);
        assert!(!page.entries.iter().any(|entry| entry.path == directory));
        if directory != "a/b" {
            assert!(page.entries.is_empty(), "{directory:?}");
            assert!(!page.truncated, "{directory:?}");
        }
    }

    // Errors: pin first; limit 1..=100; escaping .., NUL and overlong rejected.
    match searcher_a.directory_descendant_top_k("wrong-pin", "..", Some(0)) {
        Err(DirectoryDescendantQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, "wrong-pin");
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected SnapshotMismatch before validation, got {other:?}"),
    }
    for limit in [0usize, MAX_DIRECTORY_DESCENDANT_LIMIT + 1] {
        match searcher_a.directory_descendant_top_k(&gen_a, "a", Some(limit)) {
            Err(DirectoryDescendantQueryError::InvalidLimit { limit: got, max }) => {
                assert_eq!(got, limit);
                assert_eq!(max, MAX_DIRECTORY_DESCENDANT_LIMIT);
            }
            other => panic!("expected InvalidLimit for {limit}, got {other:?}"),
        }
    }
    for bad in ["..", "../x", "a/../../b", "a\0b"] {
        assert!(
            matches!(
                searcher_a.directory_descendant_top_k(&gen_a, bad, None),
                Err(DirectoryDescendantQueryError::InvalidDirectory { .. })
            ),
            "{bad:?}"
        );
    }
    let long = "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES + 1);
    assert!(matches!(
        searcher_a.directory_descendant_top_k(&gen_a, &long, None),
        Err(DirectoryDescendantQueryError::InvalidDirectory { .. })
    ));
    let boundary = "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES);
    let boundary_page = searcher_a
        .directory_descendant_top_k(&gen_a, &boundary, None)
        .unwrap();
    assert!(boundary_page.entries.is_empty());
    assert!(!boundary_page.truncated);

    // Old depth=1 tree behavior remains unchanged.
    let direct = searcher_a.tree("a/b", 1);
    let direct_paths: Vec<&str> = direct.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(direct_paths, vec!["a/b/c", "a/b/d"]);

    // Generation B: move a/b/d -> a/b/e, delete a/bc, add deeper/new dirs.
    fs::remove_file(repo.join("a/b/d/file.c")).unwrap();
    fs::remove_dir(repo.join("a/b/d")).unwrap();
    write(&repo, "a/b/e/file.c", "int e(void) { return 10; }\n");
    fs::remove_file(repo.join("a/bc/file.c")).unwrap();
    fs::remove_dir(repo.join("a/bc")).unwrap();
    write(&repo, "a/b/f/g/file.c", "int f(void) { return 11; }\n");
    write(
        &repo,
        "new dir/新 目录/file.c",
        "int new_dir(void) { return 12; }\n",
    );
    let commit_b = commit_all(&repo, "generation B");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    let dirs_b = git_tree_directories(&repo, &commit_b);
    let searcher_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let current_b = Searcher::open(Path::new(""), &index).unwrap();
    assert_eq!(current_b.snapshot_id(), gen_b);
    let generations_before = fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<BTreeSet<_>>();

    // B sees moved/deleted/added directories; old A searcher keeps A results.
    assert_matches_git_oracle(&searcher_b, &dirs_b, "a/b", None, "B a/b");
    let b_a_b = searcher_b
        .directory_descendant_top_k(&gen_b, "a/b", None)
        .unwrap();
    let b_a_b_paths: Vec<&str> = b_a_b
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(b_a_b_paths, vec!["a/b/c", "a/b/e", "a/b/f", "a/b/f/g"]);
    assert!(!b_a_b_paths.contains(&"a/b/d"));
    assert!(searcher_b
        .directory_descendant_top_k(&gen_b, "a/bc", None)
        .unwrap()
        .entries
        .is_empty());
    assert_matches_git_oracle(&searcher_b, &dirs_b, "a", Some(100), "B a full");
    assert_matches_git_oracle(&searcher_b, &dirs_b, "", None, "B root");
    assert_matches_git_oracle(&searcher_b, &dirs_b, "new dir", None, "B new dir");

    // Dirty worktree after B is invisible to both fixed snapshots.
    write(
        &repo,
        "dirty/new/file.c",
        "int dirty(void) { return 99; }\n",
    );
    assert!(searcher_b
        .directory_descendant_top_k(&gen_b, "dirty", None)
        .unwrap()
        .entries
        .is_empty());
    assert!(searcher_a
        .directory_descendant_top_k(&gen_a, "dirty", None)
        .unwrap()
        .entries
        .is_empty());

    // Old A still returns a/b/c and a/b/d (not e) after B publish/dirty.
    assert_matches_git_oracle(&searcher_a, &dirs_a, "a/b", None, "A a/b after B");
    let a_after_b = searcher_a
        .directory_descendant_top_k(&gen_a, "a/b", None)
        .unwrap();
    assert_eq!(
        a_after_b
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/d"]
    );
    // Retained A can be opened again by explicit pin; cross-generation pins
    // are typed SnapshotMismatch and never fall back to CURRENT.
    let retained_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    assert_eq!(retained_a.snapshot_id(), gen_a);
    assert_eq!(
        retained_a
            .directory_descendant_top_k(&gen_a, "a/b", None)
            .unwrap(),
        a_after_b
    );
    match searcher_a.directory_descendant_top_k(&gen_b, "a/b", None) {
        Err(DirectoryDescendantQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected SnapshotMismatch on old pin, got {other:?}"),
    }
    match searcher_b.directory_descendant_top_k(&gen_a, "a/b", None) {
        Err(DirectoryDescendantQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected SnapshotMismatch on new pin, got {other:?}"),
    }
    let current_result = current_b
        .directory_descendant_top_k(&gen_b, "a/b", None)
        .unwrap();
    assert_eq!(current_result, b_a_b);

    // No library query mutated CURRENT or added/switched generations.
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    let generations_after = fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(generations_after, generations_before);
}
