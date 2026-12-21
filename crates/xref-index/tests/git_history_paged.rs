//! Real temporary Git fixture tests for bounded paged file-history sessions (#83).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    open_file_history_session, open_file_history_session_for_snapshot, recent_file_history,
    recent_file_history_for_snapshot, FileHistoryEntry, FileHistoryOptions, FileHistoryPage,
    FileHistorySession, FileHistorySessionOptions, HistoryError, HistoryIncompleteReason,
    DEFAULT_HISTORY_PAGE_SIZE, MAX_COMMITS_SCANNED, MAX_HISTORY_LIMIT, MAX_HISTORY_PAGE_SIZE,
    RENAME_BOUNDARY_NOTE,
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
    git(root, &["config", "user.email", "history-paged@example.com"]);
    git(root, &["config", "user.name", "History Paged Test"]);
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

/// Build a linear repo with interleaved path hits and non-hits. With
/// `with_oldest_prelude`, the oldest commit only touches `other.txt`, so a
/// page that fills on the last hit still has an unseen non-hit commit and
/// the terminal page is empty. Without it, the oldest commit is the first
/// path hit, so a page can fill exactly on the final commit.
fn build_linear_repo(root: &Path, with_oldest_prelude: bool) -> (String, Vec<String>) {
    init_repo(root);
    if with_oldest_prelude {
        write(root, "other.txt", "prelude\n");
        commit_all(root, "prelude other");
    }
    let mut hits = Vec::new();
    write(root, "src/a.c", "v0\n");
    hits.push(commit_all(root, "hit v0"));
    for version in 1..=5 {
        write(root, "other.txt", &format!("other {version}\n"));
        commit_all(root, &format!("other {version}"));
        write(root, "src/a.c", &format!("v{version}\n"));
        hits.push(commit_all(root, &format!("hit v{version}")));
    }
    let head = git(root, &["rev-parse", "HEAD"]);
    hits.reverse(); // newest -> oldest
    (head, hits)
}

fn collect_session_pages(
    session: &mut FileHistorySession,
    page_size: usize,
) -> Vec<FileHistoryPage> {
    let mut pages = Vec::new();
    loop {
        let page = session.next_page(page_size).unwrap();
        assert_eq!(page.page_size, page_size);
        assert!(!page.renames_followed);
        assert_eq!(page.rename_boundary_note, RENAME_BOUNDARY_NOTE);
        assert_eq!(page.recorded_commit, session.recorded_commit());
        assert_eq!(page.path, session.path());
        assert_eq!(page.max_commits_scanned, session.max_commits_scanned());
        assert_eq!(page.max_output_bytes, session.max_output_bytes());
        assert_eq!(page.commits_scanned, session.commits_scanned());
        assert_eq!(page.output_bytes, session.output_bytes());
        assert!(page.entries.len() <= page_size);
        let expected_reasons: Vec<HistoryIncompleteReason> = {
            let mut reasons = Vec::new();
            if page.truncated
                && page
                    .incomplete_reasons
                    .contains(&HistoryIncompleteReason::CommitScanLimitReached)
            {
                reasons.push(HistoryIncompleteReason::CommitScanLimitReached);
            }
            if page
                .incomplete_reasons
                .contains(&HistoryIncompleteReason::OutputByteLimitReached)
            {
                reasons.push(HistoryIncompleteReason::OutputByteLimitReached);
            }
            if page.shallow {
                reasons.push(HistoryIncompleteReason::ShallowRepository);
            }
            reasons
        };
        assert_eq!(
            page.incomplete_reasons, expected_reasons,
            "reasons should be the ordered cap/shallow subset"
        );
        let expected_truncated = page.incomplete_reasons.iter().any(|reason| {
            matches!(
                reason,
                HistoryIncompleteReason::CommitScanLimitReached
                    | HistoryIncompleteReason::OutputByteLimitReached
            )
        });
        assert_eq!(page.truncated, expected_truncated);
        assert!(page.commits_scanned <= page.max_commits_scanned);
        assert!(page.output_bytes <= page.max_output_bytes);
        assert_eq!(
            page.complete,
            page.range_exhausted && page.incomplete_reasons.is_empty()
        );
        assert!(!(page.has_next && page.range_exhausted));
        assert!(!(page.has_next && page.complete));
        let terminal = !page.has_next;
        pages.push(page);
        if terminal {
            break;
        }
    }
    pages
}

fn concat_entries(pages: &[FileHistoryPage]) -> Vec<FileHistoryEntry> {
    pages
        .iter()
        .flat_map(|page| page.entries.iter().cloned())
        .collect()
}

#[test]
fn paged_history_matches_oracle_and_separates_page_end_from_exhaustion() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo-with-prelude");
    let (head, hits) = build_linear_repo(&repo, true);
    let oracle =
        recent_file_history(&repo, &head, "src/a.c", FileHistoryOptions::default()).unwrap();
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

    for page_size in [1, 2, 3, 6, DEFAULT_HISTORY_PAGE_SIZE, MAX_HISTORY_PAGE_SIZE] {
        let mut session = open_file_history_session(
            &repo,
            &head,
            "src/a.c",
            FileHistorySessionOptions::default(),
        )
        .unwrap();
        let pages = collect_session_pages(&mut session, page_size);
        assert_eq!(
            concat_entries(&pages),
            oracle.entries,
            "page_size={page_size}"
        );
        let final_page = pages.last().unwrap();
        assert!(!final_page.has_next, "page_size={page_size}");
        assert!(final_page.range_exhausted, "page_size={page_size}");
        assert!(final_page.complete, "page_size={page_size}");
        assert!(!final_page.truncated, "page_size={page_size}");
        assert!(!final_page.shallow, "page_size={page_size}");
        assert!(final_page.incomplete_reasons.is_empty());
        assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
        assert_eq!(final_page.output_bytes, oracle.output_bytes);
        assert!(pages[..pages.len() - 1]
            .iter()
            .all(|page| page.has_next && !page.range_exhausted && !page.complete));
        assert!(pages
            .iter()
            .all(|page| !page.truncated && page.incomplete_reasons.is_empty()));
    }

    // page_size=1: all six hits arrive on pages 1..=6, but page 6 still has
    // the older non-hit prelude unseen, so it must not claim range exhaustion.
    let mut session = open_file_history_session(
        &repo,
        &head,
        "src/a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    let pages = collect_session_pages(&mut session, 1);
    assert_eq!(pages.len(), 7);
    assert!(pages[..6].iter().all(|page| page.entries.len() == 1));
    assert!(pages[5].has_next);
    assert!(!pages[5].range_exhausted);
    assert!(!pages[5].complete);
    assert!(pages[6].entries.is_empty());
    assert!(!pages[6].has_next);
    assert!(pages[6].range_exhausted);
    assert!(pages[6].complete);
    assert_eq!(pages[6].commits_scanned, oracle.commits_scanned);

    // page_size=6 fills the page with all hits while the prelude remains: the
    // next page is an empty terminal page, not an exhausted first page.
    let mut session = open_file_history_session(
        &repo,
        &head,
        "src/a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    let pages = collect_session_pages(&mut session, 6);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].entries.len(), 6);
    assert!(pages[0].has_next);
    assert!(!pages[0].range_exhausted);
    assert!(!pages[0].complete);
    assert!(pages[1].entries.is_empty());
    assert!(!pages[1].has_next);
    assert!(pages[1].range_exhausted);
    assert!(pages[1].complete);

    // Terminal calls are idempotent empty pages with unchanged counters.
    let terminal = session.next_page(6).unwrap();
    assert!(terminal.entries.is_empty());
    assert!(!terminal.has_next);
    assert!(terminal.range_exhausted);
    assert!(terminal.complete);
    assert_eq!(terminal.commits_scanned, pages[1].commits_scanned);
    assert_eq!(terminal.output_bytes, pages[1].output_bytes);

    // Without the older prelude, a page can fill exactly on the final hit
    // commit and must report has_next=false + range_exhausted=true at once.
    let exact_repo = tmp.path().join("repo-exact-end");
    let (exact_head, exact_hits) = build_linear_repo(&exact_repo, false);
    let exact_oracle = recent_file_history(
        &exact_repo,
        &exact_head,
        "src/a.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert!(exact_oracle.complete);
    assert_eq!(exact_oracle.entries.len(), 6);
    assert_eq!(
        exact_oracle
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        exact_hits.iter().map(String::as_str).collect::<Vec<_>>()
    );
    let mut session = open_file_history_session(
        &exact_repo,
        &exact_head,
        "src/a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    let page = session.next_page(6).unwrap();
    assert_eq!(page.entries.len(), 6);
    assert!(!page.has_next);
    assert!(page.range_exhausted);
    assert!(page.complete);
    assert!(!page.truncated);
    assert_eq!(page.entries, exact_oracle.entries);
    assert_eq!(page.commits_scanned, exact_oracle.commits_scanned);
    assert_eq!(page.output_bytes, exact_oracle.output_bytes);
}

#[test]
fn paged_merge_history_matches_oracle_order_and_parents() {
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
    let oracle =
        recent_file_history(&repo, &merge, "f.txt", FileHistoryOptions::default()).unwrap();
    assert!(oracle.complete);
    assert!(oracle.entries.iter().any(|entry| entry.commit == merge));
    assert!(oracle.entries.iter().any(|entry| entry.commit == feature));
    assert!(oracle.entries.iter().any(|entry| entry.commit == base));
    assert!(!oracle.entries.iter().any(|entry| entry.commit == main_edit));

    for page_size in [1, 2, 3] {
        let mut session =
            open_file_history_session(&repo, &merge, "f.txt", FileHistorySessionOptions::default())
                .unwrap();
        let pages = collect_session_pages(&mut session, page_size);
        assert_eq!(
            concat_entries(&pages),
            oracle.entries,
            "page_size={page_size}"
        );
        let final_page = pages.last().unwrap();
        assert!(!final_page.has_next);
        assert!(final_page.range_exhausted);
        assert!(final_page.complete);
        assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
        assert_eq!(final_page.output_bytes, oracle.output_bytes);
        let merge_entry = concat_entries(&pages)
            .into_iter()
            .find(|entry| entry.commit == merge)
            .unwrap();
        assert_eq!(merge_entry.parents.len(), 2);
        assert!(merge_entry.parents.contains(&feature));
        assert!(merge_entry.parents.contains(&main_edit));
    }
}

#[test]
fn scan_cap_is_cumulative_across_pages_and_never_reported_complete() {
    let tmp = tempfile::tempdir().unwrap();

    // Path only changes at c2, older than a max_commits_scanned=3/5 window
    // when the head and newer commits only touch other.txt.
    let repo = tmp.path().join("repo-sparse");
    init_repo(&repo);
    write(&repo, "other.txt", "prelude\n");
    commit_all(&repo, "prelude");
    write(&repo, "src/a.c", "v1\n");
    let old_hit = commit_all(&repo, "add a.c");
    for version in 1..=4 {
        write(&repo, "other.txt", &format!("other {version}\n"));
        commit_all(&repo, &format!("other {version}"));
    }
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let oracle3 = recent_file_history(
        &repo,
        &head,
        "src/a.c",
        FileHistoryOptions {
            limit: MAX_HISTORY_LIMIT,
            max_commits_scanned: 3,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(oracle3.entries.is_empty());
    assert!(oracle3.truncated);
    assert!(!oracle3.complete);
    assert_eq!(oracle3.commits_scanned, 3);
    assert_eq!(
        oracle3.incomplete_reasons,
        vec![HistoryIncompleteReason::CommitScanLimitReached]
    );
    for page_size in [1, 3, MAX_HISTORY_PAGE_SIZE] {
        let mut session = open_file_history_session(
            &repo,
            &head,
            "src/a.c",
            FileHistorySessionOptions {
                max_commits_scanned: 3,
                ..Default::default()
            },
        )
        .unwrap();
        let pages = collect_session_pages(&mut session, page_size);
        assert!(concat_entries(&pages).is_empty());
        for page in &pages {
            assert!(page.commits_scanned <= 3);
        }
        let final_page = pages.last().unwrap();
        assert!(!final_page.has_next, "page_size={page_size}");
        assert!(!final_page.range_exhausted);
        assert!(!final_page.complete);
        assert!(final_page.truncated);
        assert_eq!(
            final_page.incomplete_reasons,
            vec![HistoryIncompleteReason::CommitScanLimitReached]
        );
        assert_eq!(final_page.commits_scanned, oracle3.commits_scanned);
        assert_eq!(final_page.output_bytes, oracle3.output_bytes);
    }

    // max_commits_scanned=5 includes the old hit as the last bounded commit,
    // but the prelude still exists beyond the cap -> partial, never complete.
    let oracle5 = recent_file_history(
        &repo,
        &head,
        "src/a.c",
        FileHistoryOptions {
            limit: MAX_HISTORY_LIMIT,
            max_commits_scanned: 5,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(oracle5.entries.len(), 1);
    assert_eq!(oracle5.entries[0].commit, old_hit);
    assert!(oracle5.truncated);
    assert!(!oracle5.complete);
    assert_eq!(oracle5.commits_scanned, 5);
    assert_eq!(
        oracle5.incomplete_reasons,
        vec![HistoryIncompleteReason::CommitScanLimitReached]
    );
    let mut session = open_file_history_session(
        &repo,
        &head,
        "src/a.c",
        FileHistorySessionOptions {
            max_commits_scanned: 5,
            ..Default::default()
        },
    )
    .unwrap();
    let pages = collect_session_pages(&mut session, 2);
    assert_eq!(concat_entries(&pages), oracle5.entries);
    let final_page = pages.last().unwrap();
    assert!(!final_page.has_next);
    assert!(!final_page.range_exhausted);
    assert!(!final_page.complete);
    assert!(final_page.truncated);
    assert_eq!(
        final_page.incomplete_reasons,
        vec![HistoryIncompleteReason::CommitScanLimitReached]
    );
    assert_eq!(final_page.commits_scanned, oracle5.commits_scanned);
    assert_eq!(final_page.output_bytes, oracle5.output_bytes);

    // max_commits_scanned=6 reaches the prelude as well: the exact same entry
    // becomes complete once the bounded scan budget covers the whole history.
    let oracle6 = recent_file_history(
        &repo,
        &head,
        "src/a.c",
        FileHistoryOptions {
            limit: MAX_HISTORY_LIMIT,
            max_commits_scanned: 6,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(oracle6.complete);
    assert!(!oracle6.truncated);
    assert_eq!(oracle6.entries.len(), 1);
    assert_eq!(oracle6.entries[0].commit, old_hit);
    let mut session = open_file_history_session(
        &repo,
        &head,
        "src/a.c",
        FileHistorySessionOptions {
            max_commits_scanned: 6,
            ..Default::default()
        },
    )
    .unwrap();
    let pages = collect_session_pages(&mut session, 2);
    assert_eq!(concat_entries(&pages), oracle6.entries);
    let final_page = pages.last().unwrap();
    assert!(!final_page.has_next);
    assert!(final_page.range_exhausted);
    assert!(final_page.complete);
    assert!(!final_page.truncated);
    assert!(final_page.incomplete_reasons.is_empty());
    assert_eq!(final_page.commits_scanned, oracle6.commits_scanned);
    assert_eq!(final_page.output_bytes, oracle6.output_bytes);

    // Head hit: page 1 returns the hit while bounded commits remain
    // (has_next=true, not yet partial); page 2 reaches the end of the bounded
    // sequence with hidden ancestry and becomes scan-cap partial.
    let head_hit_repo = tmp.path().join("repo-head-hit");
    init_repo(&head_hit_repo);
    write(&head_hit_repo, "other.txt", "prelude\n");
    commit_all(&head_hit_repo, "prelude");
    write(&head_hit_repo, "src/a.c", "v0\n");
    commit_all(&head_hit_repo, "add a.c");
    for version in 1..=3 {
        write(&head_hit_repo, "other.txt", &format!("other {version}\n"));
        commit_all(&head_hit_repo, &format!("other {version}"));
    }
    write(&head_hit_repo, "src/a.c", "v1\n");
    let head_hit = commit_all(&head_hit_repo, "edit a.c");
    let head_hit_oracle = recent_file_history(
        &head_hit_repo,
        &head_hit,
        "src/a.c",
        FileHistoryOptions {
            limit: MAX_HISTORY_LIMIT,
            max_commits_scanned: 3,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(head_hit_oracle.entries.len(), 1);
    assert_eq!(head_hit_oracle.entries[0].commit, head_hit);
    assert!(!head_hit_oracle.complete);
    assert_eq!(head_hit_oracle.commits_scanned, 3);
    let mut session = open_file_history_session(
        &head_hit_repo,
        &head_hit,
        "src/a.c",
        FileHistorySessionOptions {
            max_commits_scanned: 3,
            ..Default::default()
        },
    )
    .unwrap();
    let page1 = session.next_page(1).unwrap();
    assert_eq!(page1.entries.len(), 1);
    assert_eq!(page1.entries[0].commit, head_hit);
    assert!(page1.has_next);
    assert!(!page1.range_exhausted);
    assert!(!page1.complete);
    assert!(!page1.truncated);
    assert!(page1.incomplete_reasons.is_empty());
    assert_eq!(page1.commits_scanned, 1);
    let page2 = session.next_page(1).unwrap();
    assert!(page2.entries.is_empty());
    assert!(!page2.has_next);
    assert!(!page2.range_exhausted);
    assert!(!page2.complete);
    assert!(page2.truncated);
    assert_eq!(
        page2.incomplete_reasons,
        vec![HistoryIncompleteReason::CommitScanLimitReached]
    );
    assert_eq!(page2.commits_scanned, 3);
    assert_eq!(page1.output_bytes, page2.output_bytes);
    assert_eq!(page2.output_bytes, head_hit_oracle.output_bytes);
    let page3 = session.next_page(1).unwrap();
    assert!(page3.entries.is_empty());
    assert_eq!(page3.commits_scanned, page2.commits_scanned);
    assert_eq!(page3.incomplete_reasons, page2.incomplete_reasons);
    assert!(!page3.has_next);
}

#[test]
fn output_byte_budget_is_session_cumulative_across_small_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let (head, _hits) = build_linear_repo(&repo, true);
    let oracle_full =
        recent_file_history(&repo, &head, "src/a.c", FileHistoryOptions::default()).unwrap();
    assert!(oracle_full.complete);
    assert_eq!(oracle_full.entries.len(), 6);
    let sizes: Vec<usize> = oracle_full
        .entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len())
        .collect();
    let two_entry_cap = sizes[0] + sizes[1];
    let oracle_capped = recent_file_history(
        &repo,
        &head,
        "src/a.c",
        FileHistoryOptions {
            limit: MAX_HISTORY_LIMIT,
            max_output_bytes: two_entry_cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(oracle_capped.entries.len(), 2);
    assert_eq!(oracle_capped.output_bytes, two_entry_cap);
    assert!(oracle_capped.truncated);
    assert!(!oracle_capped.complete);
    assert_eq!(
        oracle_capped.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );
    for page_size in [1, 2, 3] {
        let mut session = open_file_history_session(
            &repo,
            &head,
            "src/a.c",
            FileHistorySessionOptions {
                max_output_bytes: two_entry_cap,
                ..Default::default()
            },
        )
        .unwrap();
        let pages = collect_session_pages(&mut session, page_size);
        assert_eq!(
            concat_entries(&pages),
            oracle_capped.entries,
            "page_size={page_size}"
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
            // Page 1 holds entry 1, page 2 holds entry 2 exactly at the cap
            // and still has unseen commits; page 3 attempts the next hit and
            // becomes an empty output-cap terminal page.
            assert_eq!(pages.len(), 3);
            assert_eq!(pages[0].entries.len(), 1);
            assert!(pages[0].has_next);
            assert_eq!(pages[0].output_bytes, sizes[0]);
            assert_eq!(pages[1].entries.len(), 1);
            assert!(pages[1].has_next);
            assert_eq!(pages[1].output_bytes, two_entry_cap);
            assert!(!pages[1].truncated);
            assert!(pages[2].entries.is_empty());
            assert!(!pages[2].has_next);
            assert!(!pages[2].range_exhausted);
            assert!(pages[2].truncated);
        }
        // Repeating a terminal page is idempotent and performs no new scan.
        let terminal_again = session.next_page(page_size).unwrap();
        assert!(terminal_again.entries.is_empty());
        assert_eq!(terminal_again.commits_scanned, final_page.commits_scanned);
        assert_eq!(terminal_again.output_bytes, final_page.output_bytes);
        assert_eq!(
            terminal_again.incomplete_reasons,
            final_page.incomplete_reasons
        );
        assert!(!terminal_again.has_next);
    }

    // A cap too small for even the first entry must return empty partial,
    // never an empty complete history.
    let mut tiny = open_file_history_session(
        &repo,
        &head,
        "src/a.c",
        FileHistorySessionOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let page = tiny.next_page(1).unwrap();
    assert!(page.entries.is_empty());
    assert_eq!(page.output_bytes, 0);
    assert_eq!(page.commits_scanned, 1);
    assert!(!page.has_next);
    assert!(!page.complete);
    assert!(page.truncated);
    assert_eq!(
        page.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );
}

#[test]
fn shallow_history_is_partial_on_every_page_and_never_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "src/a.c", "v0\n");
    commit_all(&repo, "add a.c");
    write(&repo, "src/a.c", "v1\n");
    commit_all(&repo, "edit a.c 1");
    write(&repo, "other.txt", "other\n");
    let boundary = commit_all(&repo, "add other");
    write(&repo, "src/a.c", "v2\n");
    commit_all(&repo, "edit a.c 2");
    write(&repo, "other.txt", "other 2\n");
    let head = commit_all(&repo, "edit other");
    fs::write(repo.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let oracle =
        recent_file_history(&repo, &head, "src/a.c", FileHistoryOptions::default()).unwrap();
    assert!(oracle.shallow);
    assert!(!oracle.complete);
    assert!(!oracle.truncated);
    assert_eq!(
        oracle.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );
    assert!(!oracle.entries.is_empty());

    for page_size in [1, 2, MAX_HISTORY_PAGE_SIZE] {
        let mut session = open_file_history_session(
            &repo,
            &head,
            "src/a.c",
            FileHistorySessionOptions::default(),
        )
        .unwrap();
        let pages = collect_session_pages(&mut session, page_size);
        assert_eq!(
            concat_entries(&pages),
            oracle.entries,
            "page_size={page_size}"
        );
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
        assert!(!final_page.truncated);
        assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
        assert_eq!(final_page.output_bytes, oracle.output_bytes);
    }
}

#[test]
fn established_session_does_not_reanchor_to_advanced_head_dirty_worktree_or_new_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "v1\n");
    let first = commit_all(&repo, "snapshot first");
    write(&repo, "src/a.c", "v2\n");
    let recorded = commit_all(&repo, "snapshot second");
    let manifest = build_manifest(&repo, &index);
    let original_generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let oracle = recent_file_history_for_snapshot(
        &repo,
        &manifest,
        "src/a.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle.complete);

    let mut session = open_file_history_session_for_snapshot(
        &repo,
        &manifest,
        "src/a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    assert_eq!(session.recorded_commit(), recorded);
    assert_eq!(session.path(), "src/a.c");

    // After the session is bound, advance live HEAD, dirty the worktree,
    // add untracked files, and publish a new generation/CURRENT.
    write(&repo, "src/a.c", "v3 after session\n");
    let newer = commit_all(&repo, "newer commit after session opened");
    assert_ne!(newer, recorded);
    write(&repo, "src/a.c", "dirty live bytes\n");
    write(&repo, "untracked.txt", "untracked\n");
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let changed_generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(changed_generation, original_generation);

    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let mut collected = Vec::new();
    loop {
        let page = session.next_page(1).unwrap();
        collected.extend(page.entries.clone());
        if !page.has_next {
            assert!(page.range_exhausted);
            assert!(page.complete);
            break;
        }
    }
    assert_eq!(collected, oracle.entries);
    assert_eq!(collected.len(), 2);
    assert_eq!(collected[0].commit, recorded);
    assert_eq!(collected[1].commit, first);
    assert!(!collected.iter().any(|entry| entry.commit == newer));
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert_eq!(
        fs::read_to_string(repo.join("src/a.c")).unwrap(),
        "dirty live bytes\n"
    );
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[test]
fn paged_rename_boundary_and_literal_special_paths_match_one_shot_semantics() {
    let tmp = tempfile::tempdir().unwrap();
    let rename_repo = tmp.path().join("rename-repo");
    init_repo(&rename_repo);
    write(&rename_repo, "old.txt", "v1\n");
    let before_rename = commit_all(&rename_repo, "add old.txt");
    git(&rename_repo, &["mv", "old.txt", "new.txt"]);
    let rename_commit = commit_all(&rename_repo, "rename old to new");
    write(&rename_repo, "new.txt", "v2\n");
    let edit = commit_all(&rename_repo, "edit new.txt");
    let oracle = recent_file_history(
        &rename_repo,
        &edit,
        "new.txt",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle.complete);
    assert_eq!(
        oracle
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![edit.as_str(), rename_commit.as_str()]
    );
    assert!(!oracle
        .entries
        .iter()
        .any(|entry| entry.commit == before_rename));
    let mut session = open_file_history_session(
        &rename_repo,
        &edit,
        "new.txt",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    let pages = collect_session_pages(&mut session, 1);
    assert_eq!(concat_entries(&pages), oracle.entries);
    let final_page = pages.last().unwrap();
    assert!(final_page.complete);
    assert!(final_page.range_exhausted);
    assert!(!final_page.renames_followed);
    assert!(final_page
        .rename_boundary_note
        .contains("renames are not followed"));
    assert!(!concat_entries(&pages)
        .iter()
        .any(|entry| entry.commit == before_rename));
    assert!(matches!(
        open_file_history_session(
            &rename_repo,
            &edit,
            "old.txt",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::PathUnavailable { .. })
    ));

    let literal_repo = tmp.path().join("literal-repo");
    init_repo(&literal_repo);
    write(&literal_repo, "a[1].txt", "bracket v1\n");
    write(&literal_repo, "a1.txt", "plain v1\n");
    write(&literal_repo, "-dash.txt", "dash v1\n");
    write(&literal_repo, "src/中文 空格%字面.c", "special v1\n");
    let base = commit_all(&literal_repo, "add special paths");
    write(&literal_repo, "a1.txt", "plain v2\n");
    let plain_edit = commit_all(&literal_repo, "edit plain");
    write(&literal_repo, "a[1].txt", "bracket v2\n");
    let bracket_edit = commit_all(&literal_repo, "edit bracket");
    write(&literal_repo, "src/中文 空格%字面.c", "special v2\n");
    let special_edit = commit_all(&literal_repo, "edit special");
    write(&literal_repo, "-dash.txt", "dash v2\n");
    let dash_edit = commit_all(&literal_repo, "edit dash");
    for (path, expected) in [
        ("a[1].txt", vec![bracket_edit.clone(), base.clone()]),
        (
            "src/中文 空格%字面.c",
            vec![special_edit.clone(), base.clone()],
        ),
        ("-dash.txt", vec![dash_edit.clone(), base.clone()]),
    ] {
        let oracle = recent_file_history(
            &literal_repo,
            &dash_edit,
            path,
            FileHistoryOptions::default(),
        )
        .unwrap();
        assert!(oracle.complete);
        assert_eq!(
            oracle
                .entries
                .iter()
                .map(|entry| entry.commit.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(!oracle
            .entries
            .iter()
            .any(|entry| entry.commit == plain_edit));
        let mut session = open_file_history_session(
            &literal_repo,
            &dash_edit,
            path,
            FileHistorySessionOptions::default(),
        )
        .unwrap();
        let pages = collect_session_pages(&mut session, 1);
        assert_eq!(concat_entries(&pages), oracle.entries, "path={path}");
        let final_page = pages.last().unwrap();
        assert!(final_page.complete, "path={path}");
        assert!(final_page.range_exhausted, "path={path}");
        assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
        assert_eq!(final_page.output_bytes, oracle.output_bytes);
    }
}

#[test]
fn failed_session_is_permanently_poisoned_after_missing_object_mid_page() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "src/a.c", "v1\n");
    let a = commit_all(&repo, "A oldest");
    write(&repo, "src/a.c", "v2\n");
    let b = commit_all(&repo, "B");
    write(&repo, "src/a.c", "v3\n");
    let c = commit_all(&repo, "C");
    write(&repo, "src/a.c", "v4\n");
    let d = commit_all(&repo, "D newest");
    let oracle = recent_file_history(&repo, &d, "src/a.c", FileHistoryOptions::default()).unwrap();
    assert!(oracle.complete);
    assert_eq!(
        oracle
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![d.as_str(), c.as_str(), b.as_str(), a.as_str()]
    );
    let sizes: Vec<usize> = oracle
        .entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len())
        .collect();

    // Open binds the bounded commit sequence while all four objects exist.
    let mut session =
        open_file_history_session(&repo, &d, "src/a.c", FileHistorySessionOptions::default())
            .unwrap();
    let a_object = repo
        .join(".git")
        .join("objects")
        .join(&a[..2])
        .join(&a[2..]);
    assert!(a_object.is_file());
    let a_bytes = fs::read(&a_object).unwrap();
    fs::remove_file(&a_object).unwrap();

    // One page processes D and C successfully, then diff-tree for B needs its
    // missing parent A and fails. The failing page is not returned; consumed
    // counters cover only D/C, even though D/C were collected locally.
    let first_error = match session.next_page(4) {
        Ok(page) => panic!("missing A must fail the page, got {page:?}"),
        Err(error) => error,
    };
    assert!(
        matches!(&first_error, HistoryError::MissingObject { reason, .. } if reason.contains(&a)),
        "expected MissingObject mentioning missing {a}, got {first_error:?}"
    );
    assert_eq!(session.commits_scanned(), 2);
    assert_eq!(session.output_bytes(), sizes[0] + sizes[1]);

    // Restoring the missing object must NOT make the poisoned session resume
    // or return a success page: every later call returns the same typed error
    // without spawning Git, even for invalid/other page sizes.
    fs::write(&a_object, &a_bytes).unwrap();
    assert_eq!(session.next_page(4), Err(first_error.clone()));
    assert_eq!(session.next_page(1), Err(first_error.clone()));
    assert_eq!(session.next_page(0), Err(first_error.clone()));
    assert_eq!(session.commits_scanned(), 2);
    assert_eq!(session.output_bytes(), sizes[0] + sizes[1]);

    // A fresh session after restoring A is complete and includes D/C/B/A, so
    // D/C were never silently skipped into a later complete page.
    let mut fresh =
        open_file_history_session(&repo, &d, "src/a.c", FileHistorySessionOptions::default())
            .unwrap();
    let pages = collect_session_pages(&mut fresh, 2);
    assert_eq!(concat_entries(&pages), oracle.entries);
    let final_page = pages.last().unwrap();
    assert!(final_page.complete);
    assert!(final_page.range_exhausted);
    assert!(!final_page.has_next);
    assert_eq!(final_page.commits_scanned, oracle.commits_scanned);
    assert_eq!(final_page.output_bytes, oracle.output_bytes);
}

fn relative_repo_root_child_scenario() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let repo = root.join("repo");
    let canary = root.join("canary");
    fs::create_dir_all(&canary).unwrap();
    init_repo(&repo);
    write(&repo, "src/a.c", "v1\n");
    let first = commit_all(&repo, "first hit");
    write(&repo, "other.txt", "other\n");
    commit_all(&repo, "sparse non-hit");
    write(&repo, "src/a.c", "v2\n");
    let second = commit_all(&repo, "second hit");
    write(&repo, "other.txt", "other 2\n");
    let head = commit_all(&repo, "head non-hit");
    let absolute_repo = repo.canonicalize().unwrap();
    let oracle = recent_file_history(
        &absolute_repo,
        &head,
        "src/a.c",
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle.complete);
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
    let mut session = open_file_history_session(
        Path::new("repo"),
        &head,
        "src/a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    // Moving CWD after open must not break later pages: the session bound the
    // canonical absolute root at open.
    std::env::set_current_dir(&canary).unwrap();
    let pages = collect_session_pages(&mut session, 1);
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
    if std::env::var_os("XREF_PAGED_RELATIVE_ROOT_CHILD").is_some() {
        relative_repo_root_child_scenario();
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(&exe)
        .arg("--exact")
        .arg("relative_repo_root_is_bound_at_open_across_cwd_changes_in_child_process")
        .arg("--nocapture")
        .env("XREF_PAGED_RELATIVE_ROOT_CHILD", "1")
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

#[test]
fn session_rejects_invalid_inputs_dirty_legacy_non_git_and_missing_objects() {
    let tmp = tempfile::tempdir().unwrap();

    // Non-Git directory and its manifest are typed errors, never empty pages.
    let plain = tmp.path().join("plain");
    write(&plain, "a.c", "int x;\n");
    let plain_index = tmp.path().join("plain-index");
    let plain_manifest = build_manifest(&plain, &plain_index);
    assert!(matches!(
        open_file_history_session(
            &plain,
            &"a".repeat(40),
            "a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::NotGitRepository { .. })
    ));
    assert!(matches!(
        open_file_history_session_for_snapshot(
            &plain,
            &plain_manifest,
            "a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::SnapshotRevisionUnavailable { .. })
    ));

    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "src/a.c", "v1\n");
    let _first = commit_all(&repo, "first");
    write(&repo, "src/a.c", "v2\n");
    let second = commit_all(&repo, "second");

    // Invalid options, page sizes, commit ids, and literal paths.
    assert!(matches!(
        open_file_history_session(
            &repo,
            &second,
            "src/a.c",
            FileHistorySessionOptions {
                max_commits_scanned: 0,
                ..Default::default()
            }
        ),
        Err(HistoryError::InvalidCommitScanCap { .. })
    ));
    assert!(matches!(
        open_file_history_session(
            &repo,
            &second,
            "src/a.c",
            FileHistorySessionOptions {
                max_output_bytes: 0,
                ..Default::default()
            }
        ),
        Err(HistoryError::InvalidOutputByteCap { .. })
    ));
    assert!(matches!(
        open_file_history_session(
            &repo,
            &second,
            "src/a.c",
            FileHistorySessionOptions {
                max_commits_scanned: MAX_COMMITS_SCANNED + 1,
                ..Default::default()
            }
        ),
        Err(HistoryError::InvalidCommitScanCap { .. })
    ));
    assert!(matches!(
        open_file_history_session(
            &repo,
            "not-a-commit",
            "src/a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::InvalidCommitId { .. })
    ));
    for bad_path in [
        "",
        "../escape",
        "src/../a.c",
        "src//a.c",
        "src\\a.c",
        "src/\0a.c",
    ] {
        assert!(
            matches!(
                open_file_history_session(
                    &repo,
                    &second,
                    bad_path,
                    FileHistorySessionOptions::default()
                ),
                Err(HistoryError::InvalidPath { .. })
            ),
            "path {bad_path:?} should be InvalidPath"
        );
    }
    assert!(matches!(
        open_file_history_session(
            &repo,
            &second,
            "src/missing.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::PathUnavailable { .. })
    ));
    assert!(matches!(
        open_file_history_session(
            &repo,
            &"f".repeat(40),
            "src/a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::CommitUnavailable { .. })
    ));

    let mut valid_session = open_file_history_session(
        &repo,
        &second,
        "src/a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    for bad_page in [0, MAX_HISTORY_PAGE_SIZE + 1, usize::MAX] {
        assert!(matches!(
            valid_session.next_page(bad_page),
            Err(HistoryError::InvalidLimit { .. })
        ));
    }
    assert_eq!(valid_session.commits_scanned(), 0);
    let page = valid_session.next_page(1).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].commit, second);

    // Dirty and legacy snapshot manifests are rejected explicitly.
    let index = tmp.path().join("index");
    write(&repo, "src/a.c", "dirty\n");
    let dirty_manifest = build_manifest(&repo, &index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    assert!(matches!(
        open_file_history_session_for_snapshot(
            &repo,
            &dirty_manifest,
            "src/a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::SnapshotRevisionUnavailable { .. })
    ));
    let mut legacy = dirty_manifest.clone();
    legacy.as_object_mut().unwrap().remove("source_revision");
    assert!(matches!(
        open_file_history_session_for_snapshot(
            &repo,
            &legacy,
            "src/a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::SnapshotRevisionUnavailable { .. })
    ));

    // Partial/promisor markers share the existing fail-closed protection.
    let partial_repo = tmp.path().join("partial-marker");
    init_repo(&partial_repo);
    write(&partial_repo, "a.c", "v1\n");
    let partial_commit = commit_all(&partial_repo, "add a.c");
    git(
        &partial_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    assert!(matches!(
        open_file_history_session(
            &partial_repo,
            &partial_commit,
            "a.c",
            FileHistorySessionOptions::default()
        ),
        Err(HistoryError::UnsupportedRepository { .. })
    ));

    // Missing tree/ancestor at open and missing object while paging later.
    let missing_repo = tmp.path().join("missing-open");
    init_repo(&missing_repo);
    write(&missing_repo, "a.c", "v1\n");
    let missing_parent = commit_all(&missing_repo, "parent");
    write(&missing_repo, "a.c", "v2\n");
    let missing_child = commit_all(&missing_repo, "child");
    let parent_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&missing_parent[..2])
        .join(&missing_parent[2..]);
    assert!(parent_object.is_file());
    fs::remove_file(&parent_object).unwrap();
    let open_missing =
        open_file_history_session(&missing_repo, &missing_child, "a.c", Default::default());
    assert!(
        matches!(open_missing, Err(HistoryError::MissingObject { .. })),
        "missing ancestor at open must be MissingObject, got {open_missing:?}"
    );

    let mid_repo = tmp.path().join("missing-mid-page");
    init_repo(&mid_repo);
    write(&mid_repo, "a.c", "v1\n");
    let oldest = commit_all(&mid_repo, "oldest");
    write(&mid_repo, "a.c", "v2\n");
    let middle = commit_all(&mid_repo, "middle");
    write(&mid_repo, "a.c", "v3\n");
    let newest = commit_all(&mid_repo, "newest");
    let mut session = open_file_history_session(
        &mid_repo,
        &newest,
        "a.c",
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    let first_page = session.next_page(1).unwrap();
    assert_eq!(first_page.entries.len(), 1);
    assert_eq!(first_page.entries[0].commit, newest);
    assert_eq!(first_page.commits_scanned, 1);
    let middle_object = mid_repo
        .join(".git")
        .join("objects")
        .join(&middle[..2])
        .join(&middle[2..]);
    assert!(middle_object.is_file());
    fs::remove_file(&middle_object).unwrap();
    let mid_result = session.next_page(1);
    assert!(
        matches!(mid_result, Err(HistoryError::MissingObject { ref object, .. }) if object == &middle),
        "missing object during a later page must be typed MissingObject for {middle}, got {mid_result:?}"
    );
    assert!(mid_repo
        .join(".git")
        .join("objects")
        .join(&oldest[..2])
        .join(&oldest[2..])
        .is_file());
}
