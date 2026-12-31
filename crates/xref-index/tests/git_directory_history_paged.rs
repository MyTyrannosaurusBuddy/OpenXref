//! Real temporary Git fixture tests for bounded paged directory-history
//! sessions (#95).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    directory_first_parent_history_for_snapshot, open_directory_history_session,
    open_directory_history_session_for_snapshot, DirectoryHistoryError, DirectoryHistoryOptions,
    DirectoryHistoryPage, DirectoryHistorySession, DirectoryHistorySessionOptions,
    FileHistoryEntry, HistoryError, HistoryIncompleteReason, DIRECTORY_RENAME_BOUNDARY_NOTE,
    MAX_COMMITS_SCANNED, MAX_DIRECTORY_HISTORY_PAGE_SIZE, MAX_OUTPUT_BYTES,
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
    git(
        root,
        &["config", "user.email", "directory-paged@example.test"],
    );
    git(root, &["config", "user.name", "Directory Paged Test"]);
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

fn collect_pages(
    session: &mut DirectoryHistorySession,
    page_size: usize,
) -> Vec<DirectoryHistoryPage> {
    let mut pages = Vec::new();
    loop {
        let page = session.next_page(page_size).unwrap();
        assert_eq!(page.page_size, page_size);
        assert_eq!(page.recorded_commit, session.recorded_commit());
        assert_eq!(page.path, session.path());
        assert_eq!(page.max_commits_scanned, session.max_commits_scanned());
        assert_eq!(page.max_output_bytes, session.max_output_bytes());
        assert_eq!(page.commits_scanned, session.commits_scanned());
        assert_eq!(page.output_bytes, session.output_bytes());
        assert!(!page.renames_followed);
        assert_eq!(page.rename_boundary_note, DIRECTORY_RENAME_BOUNDARY_NOTE);
        assert!(page.entries.len() <= page_size);
        assert!(page.commits_scanned <= page.max_commits_scanned);
        assert!(page.output_bytes <= page.max_output_bytes);
        assert_eq!(
            page.complete,
            page.range_exhausted && page.incomplete_reasons.is_empty()
        );
        assert!(!(page.has_next && page.complete));
        assert!(!(page.has_next && page.range_exhausted));
        let cap_reason = page.incomplete_reasons.iter().any(|reason| {
            matches!(
                reason,
                HistoryIncompleteReason::CommitScanLimitReached
                    | HistoryIncompleteReason::OutputByteLimitReached
            )
        });
        assert_eq!(page.truncated, cap_reason);
        let terminal = !page.has_next;
        pages.push(page);
        if terminal {
            break;
        }
    }
    pages
}

fn concat_entries(pages: &[DirectoryHistoryPage]) -> Vec<FileHistoryEntry> {
    pages
        .iter()
        .flat_map(|page| page.entries.iter().cloned())
        .collect()
}

fn build_linear_repo(root: &Path, with_oldest_prelude: bool) -> (String, Vec<String>) {
    init_repo(root);
    if with_oldest_prelude {
        write(root, "other.txt", "prelude\n");
        commit_all(root, "prelude unrelated");
    }
    let mut hits = Vec::new();
    write(root, "area/a.txt", "v0\n");
    hits.push(commit_all(root, "hit v0"));
    for version in 1..=5 {
        write(root, "other.txt", &format!("other {version}\n"));
        commit_all(root, &format!("unrelated {version}"));
        write(root, "area/a.txt", &format!("v{version}\n"));
        hits.push(commit_all(root, &format!("hit v{version}")));
    }
    let head = git(root, &["rev-parse", "HEAD"]);
    hits.reverse();
    (head, hits)
}

fn collect_via_manifest(
    repo: &Path,
    manifest: &Value,
    path: &str,
    options: DirectoryHistorySessionOptions,
    page_size: usize,
) -> Vec<DirectoryHistoryPage> {
    let mut session =
        open_directory_history_session_for_snapshot(repo, manifest, path, options).unwrap();
    collect_pages(&mut session, page_size)
}

#[test]
fn paged_directory_history_matches_one_shot_oracle_and_exact_page_end() {
    let tmp = tempfile::tempdir().unwrap();
    for with_prelude in [true, false] {
        let repo = tmp.path().join(if with_prelude {
            "repo-prelude"
        } else {
            "repo-exact"
        });
        let (head, hits) = build_linear_repo(&repo, with_prelude);
        let index = tmp
            .path()
            .join(if with_prelude { "idx-p" } else { "idx-e" });
        let manifest = build_manifest(&repo, &index);
        let oracle = directory_first_parent_history_for_snapshot(
            &repo,
            &manifest,
            "area",
            DirectoryHistoryOptions::default(),
        )
        .unwrap();
        assert!(oracle.complete);
        assert_eq!(oracle.entries.len(), 6);
        assert_eq!(
            oracle
                .entries
                .iter()
                .map(|entry| entry.commit.as_str())
                .collect::<Vec<_>>(),
            hits.iter().map(String::as_str).collect::<Vec<_>>()
        );

        for page_size in [1, 2, 3, 6, 20, MAX_DIRECTORY_HISTORY_PAGE_SIZE] {
            let pages = collect_via_manifest(
                &repo,
                &manifest,
                "area",
                DirectoryHistorySessionOptions::default(),
                page_size,
            );
            assert_eq!(
                concat_entries(&pages),
                oracle.entries,
                "prelude={with_prelude} page_size={page_size}"
            );
            let final_page = pages.last().unwrap();
            assert!(!final_page.has_next);
            assert!(final_page.range_exhausted);
            assert!(final_page.complete);
            assert!(!final_page.truncated);
            assert!(!final_page.shallow);
            assert!(final_page.incomplete_reasons.is_empty());
            assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
            assert_eq!(final_page.output_bytes, oracle.output_bytes);
            assert!(pages[..pages.len() - 1]
                .iter()
                .all(|page| page.has_next && !page.range_exhausted && !page.complete));
            if with_prelude && page_size == 1 {
                // Six hits arrive on pages 1..=6 while one non-hit prelude
                // commit remains uninspected; page 7 is an empty terminal
                // page, not a premature stop on page 6.
                assert_eq!(pages.len(), 7);
                assert!(pages[5].has_next);
                assert!(pages[5].entries.len() == 1);
                assert!(pages[6].entries.is_empty());
                assert!(pages[6].complete);
            }
            if !with_prelude && page_size == 6 {
                // Exactly filling the last page must immediately stop without
                // inspecting a nonexistent further candidate.
                assert_eq!(pages.len(), 1);
                assert_eq!(pages[0].entries.len(), 6);
                assert!(!pages[0].has_next);
                assert!(pages[0].complete);
            }
        }

        // Low-level relative-root opening canonicalizes the root once and
        // produces the same pages as the manifest entry point.
        let mut session = open_directory_history_session(
            &repo,
            &head,
            "area",
            DirectoryHistorySessionOptions::default(),
        )
        .unwrap();
        assert_eq!(session.recorded_commit(), head);
        assert_eq!(session.path(), "area");
        assert_eq!(session.max_commits_scanned(), 256);
        assert_eq!(session.max_output_bytes(), 262_144);
        assert_eq!(session.commits_scanned(), 0);
        assert_eq!(session.output_bytes(), 0);
        let pages = collect_pages(&mut session, 2);
        assert_eq!(concat_entries(&pages), oracle.entries);
        assert!(pages.last().unwrap().complete);
    }
}

#[test]
fn paged_directory_history_merge_delete_recreate_and_literal_paths_match_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    const TARGET: &str = "src/中文 空格%_[1]";
    const SIBLING: &str = "src/中文 空格%_[1]_extra";
    init_repo(&repo);
    write(&repo, &format!("{TARGET}/deep/alpha.txt"), "a0\n");
    write(&repo, &format!("{TARGET}/beta.txt"), "b0\n");
    write(&repo, &format!("{SIBLING}/noise.txt"), "n0\n");
    write(&repo, "other.txt", "o0\n");
    let root = commit_all(&repo, "root add target");
    write(&repo, &format!("{TARGET}/deep/alpha.txt"), "a1\n");
    let nested = commit_all(&repo, "modify nested");
    write(&repo, &format!("{SIBLING}/noise.txt"), "n1\n");
    let _sibling = commit_all(&repo, "sibling only");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_target"]);
    write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
    let feature = commit_all(&repo, "feature adds target file");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "o1\n");
    let main_edit = commit_all(&repo, "main edits other");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_target",
            "-m",
            "merge target change",
        ],
    );
    let merge = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["rm", "-r", "-q", "--", TARGET]);
    let deleted = commit_all(&repo, "delete target");
    write(&repo, &format!("{TARGET}/new.txt"), "new\n");
    let recreated = commit_all(&repo, "recreate target");
    write(&repo, "other.txt", "o2\n");
    let _other = commit_all(&repo, "unrelated after recreate");
    let manifest = build_manifest(&repo, &index);

    let oracle = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle.complete);
    assert_eq!(
        oracle
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![
            recreated.as_str(),
            deleted.as_str(),
            merge.as_str(),
            nested.as_str(),
            root.as_str()
        ]
    );
    assert!(!oracle.entries.iter().any(|entry| entry.commit == feature
        || entry.commit == main_edit
        || entry.commit == _sibling
        || entry.commit == _other));
    let merge_entry = oracle
        .entries
        .iter()
        .find(|entry| entry.commit == merge)
        .unwrap();
    assert_eq!(merge_entry.parents.len(), 2);
    assert!(merge_entry.parents.contains(&feature));
    assert!(merge_entry.parents.contains(&main_edit));

    for page_size in [1, 2, 3, 5, 20] {
        let pages = collect_via_manifest(
            &repo,
            &manifest,
            TARGET,
            DirectoryHistorySessionOptions::default(),
            page_size,
        );
        assert_eq!(
            concat_entries(&pages),
            oracle.entries,
            "page_size={page_size}"
        );
        assert!(pages.last().unwrap().complete);
        assert_eq!(
            pages.last().unwrap().commits_scanned,
            oracle.commits_scanned
        );
        assert_eq!(pages.last().unwrap().output_bytes, oracle.output_bytes);
    }
}

#[test]
fn paged_directory_history_scan_and_output_budgets_are_cumulative_and_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    let (head, _hits) = build_linear_repo(&repo, true);
    let manifest = build_manifest(&repo, &index);
    let oracle_full = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        "area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle_full.complete);
    assert_eq!(oracle_full.entries.len(), 6);
    let sizes: Vec<usize> = oracle_full
        .entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len())
        .collect();

    // Cumulative commit scan cap: non-hits consume budget too, small pages
    // cannot reset it, and the terminal page is explicitly partial.
    let oracle_scan = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        "area",
        DirectoryHistoryOptions {
            max_commits_scanned: 4,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!oracle_scan.complete && oracle_scan.truncated);
    for page_size in [1, 2, 4, 20] {
        let mut session = open_directory_history_session(
            &repo,
            &head,
            "area",
            DirectoryHistorySessionOptions {
                max_commits_scanned: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let pages = collect_pages(&mut session, page_size);
        assert_eq!(
            concat_entries(&pages),
            oracle_scan.entries,
            "scan cap page_size={page_size}"
        );
        let final_page = pages.last().unwrap();
        assert!(!final_page.has_next);
        assert!(!final_page.range_exhausted);
        assert!(!final_page.complete);
        assert!(final_page.truncated);
        assert_eq!(final_page.commits_scanned, 4);
        assert_eq!(
            final_page.incomplete_reasons,
            vec![HistoryIncompleteReason::CommitScanLimitReached]
        );
        assert!(pages.iter().all(|page| page.commits_scanned <= 4));
        // Terminal repeat is idempotent and never marks complete.
        let repeat = session.next_page(page_size).unwrap();
        assert!(repeat.entries.is_empty());
        assert_eq!(repeat.commits_scanned, final_page.commits_scanned);
        assert_eq!(repeat.output_bytes, final_page.output_bytes);
        assert_eq!(repeat.incomplete_reasons, final_page.incomplete_reasons);
        assert!(!repeat.has_next && !repeat.complete && !repeat.range_exhausted);
    }

    // Cumulative output byte cap across separate pages.
    let two_entry_cap = sizes[0] + sizes[1];
    let oracle_bytes = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        "area",
        DirectoryHistoryOptions {
            max_output_bytes: two_entry_cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(oracle_bytes.entries.len(), 2);
    assert_eq!(oracle_bytes.output_bytes, two_entry_cap);
    assert!(oracle_bytes.truncated && !oracle_bytes.complete);
    for page_size in [1, 2, 3, 20] {
        let mut session = open_directory_history_session(
            &repo,
            &head,
            "area",
            DirectoryHistorySessionOptions {
                max_output_bytes: two_entry_cap,
                ..Default::default()
            },
        )
        .unwrap();
        let pages = collect_pages(&mut session, page_size);
        assert_eq!(
            concat_entries(&pages),
            oracle_bytes.entries,
            "output cap page_size={page_size}"
        );
        for page in &pages {
            assert!(page.output_bytes <= two_entry_cap);
            assert_eq!(page.max_output_bytes, two_entry_cap);
        }
        let final_page = pages.last().unwrap();
        assert!(!final_page.has_next);
        assert!(!final_page.complete);
        assert!(final_page.truncated);
        assert_eq!(final_page.output_bytes, two_entry_cap);
        assert!(final_page
            .incomplete_reasons
            .contains(&HistoryIncompleteReason::OutputByteLimitReached));
        if page_size == 1 {
            // Page 1 and page 2 each return one entry; page 3 attempts the
            // next matching candidate, exceeds the cumulative cap, and becomes
            // an empty output-cap terminal page.
            assert_eq!(pages.len(), 3);
            assert_eq!(pages[0].entries.len(), 1);
            assert!(pages[0].has_next);
            assert!(!pages[0].truncated);
            assert_eq!(pages[1].entries.len(), 1);
            assert!(pages[1].has_next);
            assert_eq!(pages[1].output_bytes, two_entry_cap);
            assert!(!pages[1].truncated);
            assert!(pages[2].entries.is_empty());
            assert!(!pages[2].has_next);
            assert!(!pages[2].range_exhausted);
            assert!(pages[2].truncated);
        }
        let repeat = session.next_page(page_size).unwrap();
        assert!(repeat.entries.is_empty());
        assert_eq!(repeat.output_bytes, final_page.output_bytes);
        assert_eq!(repeat.commits_scanned, final_page.commits_scanned);
        assert_eq!(repeat.incomplete_reasons, final_page.incomplete_reasons);
        assert!(!repeat.has_next && !repeat.complete);
    }

    // One-byte cap: empty partial first page, never empty complete, and a
    // failed entry attempt still consumes scan budget.
    let mut tiny = open_directory_history_session(
        &repo,
        &head,
        "area",
        DirectoryHistorySessionOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let tiny_page = tiny.next_page(5).unwrap();
    assert!(tiny_page.entries.is_empty());
    assert_eq!(tiny_page.output_bytes, 0);
    assert_eq!(tiny_page.commits_scanned, 1);
    assert!(!tiny_page.has_next);
    assert!(!tiny_page.range_exhausted);
    assert!(!tiny_page.complete);
    assert!(tiny_page.truncated);
    assert_eq!(
        tiny_page.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );
    let tiny_repeat = tiny.next_page(5).unwrap();
    assert!(tiny_repeat.entries.is_empty());
    assert_eq!(tiny_repeat.commits_scanned, 1);
    assert_eq!(tiny_repeat.incomplete_reasons, tiny_page.incomplete_reasons);
    assert!(!tiny_repeat.complete);
}

#[test]
fn paged_directory_history_shallow_mixed_root_and_missing_tree_failures() {
    let tmp = tempfile::tempdir().unwrap();

    // True shallow boundary on the main first-parent chain: never fabricated
    // as a root, every page carries shallow_repository and never completes.
    let shallow_repo = tmp.path().join("shallow");
    init_repo(&shallow_repo);
    write(&shallow_repo, "area/file.txt", "v0\n");
    let _s1 = commit_all(&shallow_repo, "s1 real root");
    write(&shallow_repo, "area/file.txt", "v1\n");
    let boundary = commit_all(&shallow_repo, "s2 boundary");
    write(&shallow_repo, "other.txt", "other\n");
    let _s3 = commit_all(&shallow_repo, "s3 unrelated");
    write(&shallow_repo, "area/file.txt", "v2\n");
    let s4 = commit_all(&shallow_repo, "s4 hit");
    write(&shallow_repo, "area/file.txt", "v3\n");
    let head = commit_all(&shallow_repo, "s5 hit");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    let shallow_index = tmp.path().join("shallow-index");
    let shallow_manifest = build_manifest(&shallow_repo, &shallow_index);
    let oracle = directory_first_parent_history_for_snapshot(
        &shallow_repo,
        &shallow_manifest,
        "area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle.shallow && !oracle.complete);
    assert_eq!(
        oracle
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![head.as_str(), s4.as_str()]
    );
    for page_size in [1, 2, 20] {
        let mut session = open_directory_history_session(
            &shallow_repo,
            &head,
            "area",
            DirectoryHistorySessionOptions::default(),
        )
        .unwrap();
        let pages = collect_pages(&mut session, page_size);
        assert_eq!(concat_entries(&pages), oracle.entries);
        for page in &pages {
            assert!(page.shallow);
            assert!(!page.complete);
            assert!(!page.truncated);
            assert_eq!(
                page.incomplete_reasons,
                vec![HistoryIncompleteReason::ShallowRepository]
            );
        }
        let final_page = pages.last().unwrap();
        assert!(!final_page.has_next);
        assert!(final_page.range_exhausted);
        assert!(!final_page.complete);
        assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
    }
    let mut at_boundary = open_directory_history_session(
        &shallow_repo,
        &boundary,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    let boundary_page = at_boundary.next_page(20).unwrap();
    assert!(boundary_page.entries.is_empty());
    assert!(boundary_page.shallow && !boundary_page.complete);
    assert_eq!(
        boundary_page.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );

    // Mixed shallow repo: side branch is depth-1 but the main first-parent
    // chain is complete through its real root; root creation is recorded.
    let mixed_repo = tmp.path().join("mixed-shallow");
    init_repo(&mixed_repo);
    write(&mixed_repo, "area/a.txt", "v0\n");
    write(&mixed_repo, "other.txt", "0\n");
    let root = commit_all(&mixed_repo, "root adds area");
    write(&mixed_repo, "area/b.txt", "v1\n");
    let second = commit_all(&mixed_repo, "second edits area");
    let main_branch = git(&mixed_repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&mixed_repo, &["checkout", "-q", "-b", "side"]);
    write(&mixed_repo, "area/side.txt", "side\n");
    let side = commit_all(&mixed_repo, "side edits area");
    git(&mixed_repo, &["checkout", "-q", &main_branch]);
    write(&mixed_repo, "area/c.txt", "v2\n");
    let mixed_head = commit_all(&mixed_repo, "head edits area");
    fs::write(mixed_repo.join(".git").join("shallow"), format!("{side}\n")).unwrap();
    let mut mixed = open_directory_history_session(
        &mixed_repo,
        &mixed_head,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    let mixed_pages = collect_pages(&mut mixed, 1);
    assert_eq!(
        concat_entries(&mixed_pages)
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![mixed_head.as_str(), second.as_str(), root.as_str()]
    );
    assert!(mixed_pages
        .iter()
        .all(|page| page.shallow && !page.complete));

    // Missing directly compared target tree at open is typed MissingObject.
    let missing_repo = tmp.path().join("missing-tree");
    init_repo(&missing_repo);
    write(&missing_repo, "area/a.txt", "v1\n");
    write(&missing_repo, "other.txt", "x\n");
    let _m1 = commit_all(&missing_repo, "root area");
    write(&missing_repo, "area/b.txt", "v2\n");
    let missing_head = commit_all(&missing_repo, "second area");
    let target_tree = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_head}:area")],
    );
    let tree_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&target_tree[..2])
        .join(&target_tree[2..]);
    assert!(tree_object.is_file());
    fs::remove_file(&tree_object).unwrap();
    let open_missing = open_directory_history_session(
        &missing_repo,
        &missing_head,
        "area",
        DirectoryHistorySessionOptions::default(),
    );
    assert!(matches!(
        open_missing,
        Err(DirectoryHistoryError::History(HistoryError::MissingObject { ref object, .. }))
            if object == &target_tree
    ));

    // Missing ancestor tree during a later page poisons the session
    // permanently: same typed error for every later call, even invalid page
    // sizes or restored objects, never a later success/complete page.
    let poison_repo = tmp.path().join("poison");
    init_repo(&poison_repo);
    let mut commits = Vec::new();
    for version in 0..4 {
        write(&poison_repo, "area/a.txt", &format!("v{version}\n"));
        commits.push(commit_all(&poison_repo, &format!("hit {version}")));
    }
    let poison_head = commits[3].clone();
    let mut session = open_directory_history_session(
        &poison_repo,
        &poison_head,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    let first_page = session.next_page(1).unwrap();
    assert_eq!(first_page.entries.len(), 1);
    assert_eq!(first_page.entries[0].commit, poison_head);
    assert!(first_page.has_next);
    assert_eq!(first_page.commits_scanned, 1);
    // Page 2 needs the parent tree of commits[2], i.e. commits[1]'s tree.
    let second_tree = git(
        &poison_repo,
        &["rev-parse", &format!("{}:area", commits[1])],
    );
    let second_tree_object = poison_repo
        .join(".git")
        .join("objects")
        .join(&second_tree[..2])
        .join(&second_tree[2..]);
    assert!(second_tree_object.is_file());
    let saved = fs::read(&second_tree_object).unwrap();
    fs::remove_file(&second_tree_object).unwrap();
    let error = match session.next_page(1) {
        Ok(page) => panic!("missing parent tree must fail page, got {page:?}"),
        Err(error) => error,
    };
    assert!(matches!(
        &error,
        DirectoryHistoryError::History(HistoryError::MissingObject { object, .. })
            if object == &second_tree
    ));
    fs::write(&second_tree_object, saved).unwrap();
    assert_eq!(session.next_page(1), Err(error.clone()));
    assert_eq!(session.next_page(0), Err(error.clone()));
    assert_eq!(
        session.next_page(MAX_DIRECTORY_HISTORY_PAGE_SIZE + 1),
        Err(error.clone())
    );
    assert_eq!(session.commits_scanned(), 1);
    // Fresh session after restoring works and sees complete history.
    let mut fresh = open_directory_history_session(
        &poison_repo,
        &poison_head,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    let fresh_pages = collect_pages(&mut fresh, 2);
    assert_eq!(concat_entries(&fresh_pages).len(), 4);
    assert!(fresh_pages.last().unwrap().complete);
}

#[test]
fn paged_directory_history_open_validation_and_fixed_snapshots_ignore_later_c_and_dirty() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "area/a.txt", "v0\n");
    let a0 = commit_all(&repo, "A0 root");
    write(&repo, "area/b.txt", "v1\n");
    let a1 = commit_all(&repo, "A1 edit");
    let manifest_a = build_manifest(&repo, &index);
    write(&repo, "area/c.txt", "v2\n");
    let b1 = commit_all(&repo, "B1 edit");
    let manifest_b = build_manifest(&repo, &index);
    let oracle_a = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest_a,
        "area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let oracle_b = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest_b,
        "area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();

    // Advance HEAD to C, dirty the worktree, and publish a newer generation;
    // sessions opened from stored A/B manifests must ignore all of it.
    write(&repo, "area/d.txt", "v3\n");
    let c1 = commit_all(&repo, "C1 after pins");
    write(&repo, "area/a.txt", "dirty\n");
    write(&repo, "untracked.txt", "untracked\n");
    let _ = build_manifest(&repo, &index);
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let pages_a = collect_via_manifest(
        &repo,
        &manifest_a,
        "area",
        DirectoryHistorySessionOptions::default(),
        1,
    );
    let pages_b = collect_via_manifest(
        &repo,
        &manifest_b,
        "area",
        DirectoryHistorySessionOptions::default(),
        1,
    );
    assert_eq!(concat_entries(&pages_a), oracle_a.entries);
    assert_eq!(concat_entries(&pages_b), oracle_b.entries);
    assert!(!concat_entries(&pages_b)
        .iter()
        .any(|entry| entry.commit == c1));
    assert!(pages_a.last().unwrap().complete);
    assert!(pages_b.last().unwrap().complete);
    assert_eq!(
        concat_entries(&pages_b)
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![b1.as_str(), a1.as_str(), a0.as_str()]
    );
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Options, commit, path, page-size and manifest validation.
    for (options, label) in [
        (
            DirectoryHistorySessionOptions {
                max_commits_scanned: 0,
                ..Default::default()
            },
            "scan zero",
        ),
        (
            DirectoryHistorySessionOptions {
                max_commits_scanned: MAX_COMMITS_SCANNED + 1,
                ..Default::default()
            },
            "scan over max",
        ),
        (
            DirectoryHistorySessionOptions {
                max_output_bytes: 0,
                ..Default::default()
            },
            "output zero",
        ),
        (
            DirectoryHistorySessionOptions {
                max_output_bytes: MAX_OUTPUT_BYTES + 1,
                ..Default::default()
            },
            "output over max",
        ),
    ] {
        let result = open_directory_history_session(&repo, &a1, "area", options);
        match label {
            "scan zero" | "scan over max" => assert!(matches!(
                result,
                Err(DirectoryHistoryError::History(
                    HistoryError::InvalidCommitScanCap { .. }
                ))
            )),
            _ => assert!(matches!(
                result,
                Err(DirectoryHistoryError::History(
                    HistoryError::InvalidOutputByteCap { .. }
                ))
            )),
        }
    }
    assert!(matches!(
        open_directory_history_session(
            &repo,
            "not-a-commit",
            "area",
            DirectoryHistorySessionOptions::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::InvalidCommitId { .. }
        ))
    ));
    assert!(matches!(
        open_directory_history_session(&repo, &a1, "", DirectoryHistorySessionOptions::default()),
        Err(DirectoryHistoryError::History(
            HistoryError::InvalidPath { .. }
        ))
    ));
    assert!(matches!(
        open_directory_history_session(
            &repo,
            &a1,
            "area/a.txt",
            DirectoryHistorySessionOptions::default()
        ),
        Err(DirectoryHistoryError::DirectoryUnavailable { .. })
    ));
    assert!(matches!(
        open_directory_history_session(
            &repo,
            &a1,
            "area/missing",
            DirectoryHistorySessionOptions::default()
        ),
        Err(DirectoryHistoryError::DirectoryUnavailable { .. })
    ));
    let mut valid = open_directory_history_session(
        &repo,
        &a1,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    for bad_page in [0, MAX_DIRECTORY_HISTORY_PAGE_SIZE + 1, usize::MAX] {
        assert!(matches!(
            valid.next_page(bad_page),
            Err(DirectoryHistoryError::History(
                HistoryError::InvalidLimit { .. }
            ))
        ));
    }
    assert_eq!(valid.commits_scanned(), 0);
    let page = valid.next_page(1).unwrap();
    assert_eq!(page.entries[0].commit, a1);

    let mut legacy = manifest_a.clone();
    legacy.as_object_mut().unwrap().remove("source_revision");
    assert!(matches!(
        open_directory_history_session_for_snapshot(
            &repo,
            &legacy,
            "area",
            DirectoryHistorySessionOptions::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::SnapshotRevisionUnavailable { .. }
        ))
    ));
    write(&repo, "area/dirty2.txt", "dirty2\n");
    let dirty_manifest = build_manifest(&repo, &index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    assert!(matches!(
        open_directory_history_session_for_snapshot(
            &repo,
            &dirty_manifest,
            "area",
            DirectoryHistorySessionOptions::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::SnapshotRevisionUnavailable { .. }
        ))
    ));
    let partial_repo = tmp.path().join("partial");
    init_repo(&partial_repo);
    write(&partial_repo, "area/a.txt", "x\n");
    let partial_commit = commit_all(&partial_repo, "partial");
    git(
        &partial_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    assert!(matches!(
        open_directory_history_session(
            &partial_repo,
            &partial_commit,
            "area",
            DirectoryHistorySessionOptions::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::UnsupportedRepository { .. }
        ))
    ));
}

fn relative_root_child_scenario() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let repo = root.join("repo");
    let canary = root.join("canary");
    fs::create_dir_all(&canary).unwrap();
    init_repo(&repo);
    write(&repo, "area/a.txt", "v0\n");
    let first = commit_all(&repo, "first hit");
    write(&repo, "other.txt", "other\n");
    let _ = commit_all(&repo, "non-hit");
    write(&repo, "area/a.txt", "v1\n");
    let second = commit_all(&repo, "second hit");
    write(&repo, "other.txt", "other 2\n");
    let head = commit_all(&repo, "head non-hit");
    let absolute_repo = repo.canonicalize().unwrap();
    let idx = tmp.path().join("index");
    let manifest = build_manifest(&absolute_repo, &idx);
    let oracle = directory_first_parent_history_for_snapshot(
        &absolute_repo,
        &manifest,
        "area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        oracle
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![second.as_str(), first.as_str()]
    );
    let original_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root).unwrap();
    let mut session = open_directory_history_session(
        Path::new("repo"),
        &head,
        "area",
        DirectoryHistorySessionOptions::default(),
    )
    .unwrap();
    // Moving CWD after open must not break later pages: the session bound
    // the canonical absolute root at open.
    std::env::set_current_dir(&canary).unwrap();
    let pages = collect_pages(&mut session, 1);
    assert_eq!(concat_entries(&pages), oracle.entries);
    let final_page = pages.last().unwrap();
    assert!(final_page.complete);
    assert!(final_page.range_exhausted);
    assert!(!final_page.has_next);
    assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
    assert_eq!(final_page.output_bytes, oracle.output_bytes);
    std::env::set_current_dir(&original_cwd).unwrap();
}

#[test]
fn relative_repo_root_is_bound_at_open_across_cwd_changes_in_child_process() {
    if std::env::var_os("XREF_DIRECTORY_PAGED_RELATIVE_ROOT_CHILD").is_some() {
        relative_root_child_scenario();
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(&exe)
        .arg("--exact")
        .arg("relative_repo_root_is_bound_at_open_across_cwd_changes_in_child_process")
        .arg("--nocapture")
        .env("XREF_DIRECTORY_PAGED_RELATIVE_ROOT_CHILD", "1")
        .output()
        .expect("spawn independent child test process");
    assert!(
        output.status.success(),
        "relative-root child process failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
