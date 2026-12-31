//! Snapshot-bound offline trigram probe integration tests (#113).
//!
//! Real Git A/B fixed snapshots are indexed into two retained generations; the
//! bound offline index must serve only its own pinned generation, reject wrong
//! query pins and missing/mismatched generation opens with typed errors, and
//! match an independent SQLite symbol-table oracle on complete/truncated
//! results.

use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;
use xref_index::store::Store;
use xref_index::symbol_substring::SymbolSubstringEntry;
use xref_index::symbol_trigram_offline::{
    OfflineTrigramError, OfflineTrigramIndex, OfflineTrigramOutcome,
    OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED, OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
    OFFLINE_MAX_TOTAL_POSTINGS_READS, OFFLINE_TRIGRAM_K,
};

fn run_git(root: &Path, args: &[&str]) -> String {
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

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.email", "trigram@example.test"]);
    run_git(root, &["config", "user.name", "Trigram Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

fn write_file(root: &Path, name: &str, content: &str) {
    fs::write(root.join(name), content).unwrap();
}

fn all_symbols(db_path: &Path) -> Vec<SymbolSubstringEntry> {
    let store = Store::open(db_path).unwrap();
    let mut stmt = store
        .conn()
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok(SymbolSubstringEntry {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                scheme: row.get(2)?,
                kind: row.get(3)?,
                lang: row.get(4)?,
                container: row.get(5)?,
            })
        })
        .unwrap();
    let mut symbols: Vec<SymbolSubstringEntry> =
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap();
    symbols.sort_by(|left, right| {
        left.name
            .as_bytes()
            .cmp(right.name.as_bytes())
            .then_with(|| left.symbol_id.cmp(&right.symbol_id))
    });
    symbols
}

fn oracle_top_k(all_sorted: &[SymbolSubstringEntry], query: &str) -> Vec<SymbolSubstringEntry> {
    all_sorted
        .iter()
        .filter(|entry| entry.name.contains(query))
        .take(OFFLINE_TRIGRAM_K)
        .cloned()
        .collect()
}

fn assert_public_query_matches_oracle(
    index: &OfflineTrigramIndex,
    all_sorted: &[SymbolSubstringEntry],
    query: &str,
    label: &str,
) {
    let page = index
        .query(index.snapshot_id(), query)
        .unwrap_or_else(|error| panic!("{label} query {query:?}: {error}"));
    assert_eq!(page.snapshot_id, index.snapshot_id(), "{label}");
    assert_eq!(page.query, query, "{label}");
    let work = &page.work;
    assert_eq!(
        work.max_total_postings_reads, OFFLINE_MAX_TOTAL_POSTINGS_READS,
        "{label}"
    );
    assert_eq!(
        work.max_postings_entries_accessed, OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
        "{label}"
    );
    assert_eq!(
        work.max_candidate_rows_accessed, OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED,
        "{label}"
    );
    assert_eq!(work.k, OFFLINE_TRIGRAM_K, "{label}");
    assert_eq!(work.entries_returned, page.entries.len(), "{label}");
    assert_eq!(
        work.total_postings_reads,
        work.postings_entries_accessed
            + work.postings_membership_probes
            + work.postings_membership_equality_reads,
        "{label}"
    );
    assert!(
        work.total_postings_reads <= OFFLINE_MAX_TOTAL_POSTINGS_READS,
        "{label}"
    );
    assert!(
        work.postings_entries_accessed <= OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
        "{label}"
    );
    assert!(
        work.candidate_rows_accessed <= OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED,
        "{label}"
    );

    if query.len() < 3 {
        assert_eq!(page.outcome, OfflineTrigramOutcome::Unsupported, "{label}");
        assert!(page.partial_reason.is_none(), "{label}");
        assert!(page.entries.is_empty(), "{label}");
        assert_eq!(work.total_postings_reads, 0, "{label}");
        assert_eq!(work.candidate_rows_accessed, 0, "{label}");
        return;
    }
    let all_matches: Vec<SymbolSubstringEntry> = all_sorted
        .iter()
        .filter(|entry| entry.name.contains(query))
        .cloned()
        .collect();
    let expected_top = oracle_top_k(all_sorted, query);
    assert_eq!(
        page.entries,
        expected_top[..page.entries.len()],
        "{label}: entries must be an ordered oracle Top-K prefix"
    );
    match page.outcome {
        OfflineTrigramOutcome::Complete => {
            assert_eq!(all_matches.len(), page.entries.len(), "{label}");
            assert_eq!(work.exact_matches_seen, page.entries.len(), "{label}");
            assert!(page.partial_reason.is_none(), "{label}");
            assert_eq!(
                work.postings_entries_accessed, work.driver_postings_length,
                "{label}: complete consumes all driver postings"
            );
        }
        OfflineTrigramOutcome::Truncated => {
            assert_eq!(page.entries.len(), OFFLINE_TRIGRAM_K, "{label}");
            assert!(all_matches.len() > OFFLINE_TRIGRAM_K, "{label}");
            assert_eq!(work.exact_matches_seen, OFFLINE_TRIGRAM_K + 1, "{label}");
            assert!(page.partial_reason.is_none(), "{label}");
        }
        OfflineTrigramOutcome::Partial => {
            assert!(page.partial_reason.is_some(), "{label}");
            assert_eq!(work.exact_matches_seen, page.entries.len(), "{label}");
            match page.partial_reason.unwrap().as_str() {
                "postings_budget_exhausted" => {
                    assert_eq!(
                        work.total_postings_reads, OFFLINE_MAX_TOTAL_POSTINGS_READS,
                        "{label}"
                    );
                }
                "candidate_budget_exhausted" => {
                    assert_eq!(
                        work.candidate_rows_accessed, OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED,
                        "{label}"
                    );
                }
                other => panic!("unexpected partial reason {other}"),
            }
        }
        OfflineTrigramOutcome::Unsupported => {
            panic!("{label}: supported query cannot be unsupported")
        }
    }
}

#[test]
fn real_git_a_b_fixed_snapshots_bind_identity_and_reject_mismatch() {
    let repo = tempfile::tempdir().unwrap();
    let index = tempfile::tempdir().unwrap();
    init_git_repo(repo.path());
    write_file(
        repo.path(),
        "a.c",
        "int alpha_old_middle(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    );
    write_file(
        repo.path(),
        "b.c",
        "int alpha_remove_tail(void) { return 3; }\n",
    );
    write_file(
        repo.path(),
        "c.c",
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\n",
    );
    run_git(repo.path(), &["add", "-A"]);
    run_git(repo.path(), &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(repo.path(), index.path())).unwrap();
    let gen_a = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();

    write_file(
        repo.path(),
        "a.c",
        "int alpha_new_middle(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    );
    write_file(repo.path(), "b.c", "int beta_only(void) { return 3; }\n");
    write_file(
        repo.path(),
        "c.c",
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\nint alpha_added(void) { return 6; }\n",
    );
    run_git(repo.path(), &["add", "-A"]);
    run_git(repo.path(), &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(repo.path(), index.path())).unwrap();
    let gen_b = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);

    let db_a = index
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite");
    let db_b = index
        .path()
        .join("generations")
        .join(&gen_b)
        .join("index.sqlite");
    let all_a = all_symbols(&db_a);
    let all_b = all_symbols(&db_b);

    let bound_a = OfflineTrigramIndex::open_generation(index.path(), &gen_a).unwrap();
    let bound_b = OfflineTrigramIndex::open_generation(index.path(), &gen_b).unwrap();
    assert_eq!(bound_a.snapshot_id(), gen_a);
    assert_eq!(bound_b.snapshot_id(), gen_b);
    assert_eq!(bound_a.binding().symbol_count, all_a.len());
    assert_eq!(bound_b.binding().symbol_count, all_b.len());
    assert!(bound_a.binding().read_only);
    assert!(bound_b.binding().read_only);
    assert_eq!(
        bound_a.binding().database_path,
        fs::canonicalize(&db_a).unwrap().display().to_string()
    );
    assert_eq!(
        bound_b.binding().database_path,
        fs::canonicalize(&db_b).unwrap().display().to_string()
    );
    assert_ne!(
        bound_a.binding().symbol_table_fingerprint,
        bound_b.binding().symbol_table_fingerprint
    );
    let bound_a_again = OfflineTrigramIndex::open_generation(index.path(), &gen_a).unwrap();
    assert_eq!(
        bound_a.binding().symbol_table_fingerprint,
        bound_a_again.binding().symbol_table_fingerprint
    );

    for query in [
        "alpha", "middle", "tail", "case", "Alpha", "beta", "old", "new", "a", "ab", "\u{4e2d}",
    ] {
        assert_public_query_matches_oracle(&bound_a, &all_a, query, "A");
        assert_public_query_matches_oracle(&bound_b, &all_b, query, "B");
    }

    let a_names: Vec<String> = bound_a
        .query(&gen_a, "alpha")
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    let b_names: Vec<String> = bound_b
        .query(&gen_b, "alpha")
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(
        a_names,
        vec![
            "alpha_extra",
            "alpha_keep",
            "alpha_old_middle",
            "alpha_remove_tail"
        ]
    );
    assert_eq!(
        b_names,
        vec![
            "alpha_added",
            "alpha_extra",
            "alpha_keep",
            "alpha_new_middle"
        ]
    );

    // Explicit wrong pins are typed rejected before any work.
    match bound_a.query(&gen_b, "alpha") {
        Err(OfflineTrigramError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("A must reject B pin with typed SnapshotMismatch: {other:?}"),
    }
    match bound_b.query(&gen_a, "alpha") {
        Err(OfflineTrigramError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("B must reject A pin with typed SnapshotMismatch: {other:?}"),
    }
    match OfflineTrigramIndex::open_generation(index.path(), "missing-generation") {
        Err(OfflineTrigramError::BoundOpen {
            generation,
            index_dir,
            message,
        }) => {
            assert_eq!(generation, "missing-generation");
            assert!(!message.is_empty());
            assert_eq!(index_dir, index.path().display().to_string());
        }
        other => panic!("missing generation must be typed BoundOpen: {other:?}"),
    }

    // Existing #108 library behavior remains intact on the same generations.
    let searcher_a = Searcher::open_generation(Path::new(""), index.path(), &gen_a).unwrap();
    let old_page = searcher_a
        .symbol_name_substring_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    let old_names: Vec<String> = old_page
        .entries
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(old_names, a_names);

    // B published CURRENT; A still reads A, and dirty worktree files do not
    // leak into either bound snapshot.
    write_file(
        repo.path(),
        "dirty.c",
        "int alpha_dirty_middle(void) { return 9; }\n",
    );
    for (bound, pin, label) in [(&bound_a, &gen_a, "A"), (&bound_b, &gen_b, "B")] {
        let dirty = bound.query(pin, "dirty").unwrap();
        assert!(dirty.entries.is_empty(), "{label}");
        assert_eq!(dirty.outcome, OfflineTrigramOutcome::Complete, "{label}");
    }
    let a_after_b = bound_a.query(&gen_a, "alpha").unwrap();
    assert_eq!(a_after_b.entries.len(), 4);
    assert_eq!(
        a_after_b
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "alpha_extra",
            "alpha_keep",
            "alpha_old_middle",
            "alpha_remove_tail"
        ]
    );

    // Rolling CURRENT back to A must not let a B-bound instance read A.
    fs::write(index.path().join("CURRENT"), &gen_a).unwrap();
    assert!(matches!(
        bound_b.query(&gen_a, "alpha"),
        Err(OfflineTrigramError::SnapshotMismatch { .. })
    ));
    assert_eq!(
        bound_a.query(&gen_a, "alpha").unwrap().entries,
        a_after_b.entries
    );
}
