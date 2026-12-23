//! Library-only fixed-snapshot qualified symbol exact Top-K tests (#118).
//!
//! Two real Git generations are indexed through the existing pipeline
//! (tree-sitter Python metadata actually populates `symbols.container`); the
//! independent oracle enumerates stored symbol metadata directly from SQLite
//! rather than calling the implementation under test.

use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    Searcher, SymbolQualifiedEntry, SymbolQualifiedOutcome, SymbolQualifiedQueryError,
    DEFAULT_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_BYTES, MAX_SYMBOL_QUALIFIED_LIMIT,
};
#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleRow {
    symbol_id: i64,
    name: String,
    scheme: String,
    kind: String,
    lang: String,
    container: Option<String>,
}

fn run_git(root: &Path, args: &[&str]) {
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
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.email", "qualified@example.test"]);
    run_git(root, &["config", "user.name", "Qualified Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_generation(root: &Path, index: &Path, message: &str) -> String {
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-q", "-m", message]);
    build_index(&IndexOptions::new(root, index)).unwrap();
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn oracle_all(searcher: &Searcher) -> Vec<OracleRow> {
    let mut stmt = searcher
        .store()
        .conn()
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols ORDER BY id")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok(OracleRow {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                scheme: row.get(2)?,
                kind: row.get(3)?,
                lang: row.get(4)?,
                container: row.get(5)?,
            })
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

fn oracle_entries(
    all: &[OracleRow],
    container: &str,
    name: &str,
    limit: usize,
) -> (Vec<OracleRow>, bool, usize) {
    let mut matches: Vec<OracleRow> = all
        .iter()
        .filter(|row| row.name == name && row.container.as_deref() == Some(container))
        .cloned()
        .collect();
    matches.sort_by_key(|row| row.symbol_id);
    let total = matches.len();
    let truncated = total > limit;
    matches.truncate(limit);
    (matches, truncated, total)
}

fn entry_tuple(entry: &SymbolQualifiedEntry) -> (i64, String, String, String, String, String) {
    (
        entry.symbol_id,
        entry.name.clone(),
        entry.scheme.clone(),
        entry.kind.clone(),
        entry.lang.clone(),
        entry.container.clone(),
    )
}

fn oracle_tuple(row: &OracleRow) -> (i64, String, String, String, String, String) {
    (
        row.symbol_id,
        row.name.clone(),
        row.scheme.clone(),
        row.kind.clone(),
        row.lang.clone(),
        row.container.clone().unwrap(),
    )
}

fn assert_page_matches_oracle(
    searcher: &Searcher,
    all: &[OracleRow],
    container: &str,
    name: &str,
    limit: Option<usize>,
    label: &str,
) {
    let pin = searcher.snapshot_id();
    let page = searcher
        .symbol_name_qualified_top_k(pin, container, name, limit)
        .unwrap_or_else(|error| panic!("{label} container={container:?} name={name:?}: {error}"));
    let requested = limit.unwrap_or(DEFAULT_SYMBOL_QUALIFIED_LIMIT);
    assert_eq!(page.snapshot_id, pin, "{label}");
    assert_eq!(page.container, container, "{label}");
    assert_eq!(page.name, name, "{label}");
    assert_eq!(page.limit, requested, "{label}");
    let (expected_rows, expected_truncated, total) =
        oracle_entries(all, container, name, requested);
    let expected_entries: Vec<(i64, String, String, String, String, String)> =
        expected_rows.iter().map(oracle_tuple).collect();
    let actual_entries: Vec<(i64, String, String, String, String, String)> =
        page.entries.iter().map(entry_tuple).collect();
    assert_eq!(actual_entries, expected_entries, "{label}");
    let expected_outcome = if expected_truncated {
        SymbolQualifiedOutcome::Truncated
    } else {
        SymbolQualifiedOutcome::Complete
    };
    assert_eq!(page.outcome, expected_outcome, "{label}");
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    assert_eq!(page.work.matches_seen, total.min(requested + 1), "{label}");
    assert_eq!(page.work.cursor_probes, 1, "{label}");
    assert!(page.work.sqlite_vm_steps > 0, "{label}");
    assert!(page.work.scanned_rows <= page.work.scan_budget, "{label}");
    assert_eq!(
        page.work.algorithm, "sqlite_symbols_name_index_qualified_cursor",
        "{label}"
    );
    for entry in &page.entries {
        assert_eq!(entry.container, container, "{label}");
        assert_eq!(entry.name, name, "{label}");
    }
}

#[test]
fn qualified_symbol_two_real_git_generations_oracle_k_plus_1_metadata_and_isolation() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    init_git_repo(&repo);

    fs::write(
        repo.join("a_outer.py"),
        "class Outer:\n    def run(self):\n        return 1\n",
    )
    .unwrap();
    fs::write(
        repo.join("a_other.py"),
        "class Other:\n    def run(self):\n        return 2\n",
    )
    .unwrap();
    fs::write(
        repo.join("a_unicode.py"),
        "class Caf\u{e9}:\n    def m\u{e9}todo(self):\n        return 3\nclass Cafe:\n    def m\u{e9}todo(self):\n        return 4\n",
    )
    .unwrap();
    fs::write(repo.join("a_free.py"), "def free_symbol():\n    return 5\n").unwrap();
    for position in 0..21 {
        fs::write(
            repo.join(format!("over_{position:02}.py")),
            format!("class Over:\n    def tick(self):\n        return {position}\n"),
        )
        .unwrap();
    }
    let gen_a = commit_generation(&repo, &index, "generation a");

    // Generation B advances CURRENT: adds Fresh.run and Outer.added_b, and
    // removes Other.run.
    fs::remove_file(repo.join("a_other.py")).unwrap();
    fs::write(
        repo.join("a_outer.py"),
        "class Outer:\n    def run(self):\n        return 1\n    def added_b(self):\n        return 9\n",
    )
    .unwrap();
    fs::write(
        repo.join("b_new.py"),
        "class Fresh:\n    def run(self):\n        return 7\n",
    )
    .unwrap();
    let gen_b = commit_generation(&repo, &index, "generation b");
    assert_ne!(gen_a, gen_b);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );

    let searcher_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let searcher_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let current_b = Searcher::open(Path::new(""), &index).unwrap();
    assert_eq!(searcher_a.snapshot_id(), gen_a);
    assert_eq!(searcher_b.snapshot_id(), gen_b);
    assert_eq!(current_b.snapshot_id(), gen_b);

    let all_a = oracle_all(&searcher_a);
    let all_b = oracle_all(&searcher_b);
    // Prove the existing indexer actually populated stored container metadata
    // in the real Git fixture; the oracle is derived from this stored data.
    assert!(
        all_a
            .iter()
            .any(|row| row.name == "run" && row.container.as_deref() == Some("Outer")),
        "real Git Python fixture must populate Outer.run container metadata: {all_a:?}"
    );
    assert!(
        all_a
            .iter()
            .any(|row| row.name == "run" && row.container.as_deref() == Some("Other")),
        "real Git Python fixture must populate Other.run container metadata"
    );
    let over_a: Vec<_> = all_a
        .iter()
        .filter(|row| row.name == "tick" && row.container.as_deref() == Some("Over"))
        .collect();
    assert_eq!(over_a.len(), 21, "same container/name identities preserved");
    assert!(all_a
        .iter()
        .any(|row| row.name == "free_symbol" && row.container.is_none()));

    // Same basename in different containers: exact literal match only.
    assert_page_matches_oracle(&searcher_a, &all_a, "Outer", "run", None, "A Outer.run");
    assert_page_matches_oracle(&searcher_a, &all_a, "Other", "run", None, "A Other.run");
    let outer_run = searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Outer", "run", None)
        .unwrap();
    let other_run = searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Other", "run", None)
        .unwrap();
    assert_eq!(outer_run.entries.len(), 1);
    assert_eq!(other_run.entries.len(), 1);
    assert_ne!(
        outer_run.entries[0].symbol_id,
        other_run.entries[0].symbol_id
    );

    // Same container, 21 different symbol IDs: default K=20 is truncated,
    // limit=21 is complete, limit=1 stops at the K+1th lookahead match.
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Over",
        "tick",
        None,
        "A Over.tick K=20",
    );
    let over_default = searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Over", "tick", None)
        .unwrap();
    assert_eq!(over_default.entries.len(), 20);
    assert_eq!(over_default.outcome, SymbolQualifiedOutcome::Truncated);
    assert!(over_default
        .entries
        .windows(2)
        .all(|pair| pair[0].symbol_id < pair[1].symbol_id));
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Over",
        "tick",
        Some(21),
        "A Over.tick K=21",
    );
    let over_21 = searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Over", "tick", Some(21))
        .unwrap();
    assert_eq!(over_21.entries.len(), 21);
    assert_eq!(over_21.outcome, SymbolQualifiedOutcome::Complete);
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Over",
        "tick",
        Some(1),
        "A Over.tick K=1",
    );

    // Case/Unicode exact literal matching; no trim/casefold/normalization.
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Caf\u{e9}",
        "m\u{e9}todo",
        None,
        "A Café.método",
    );
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Cafe",
        "m\u{e9}todo",
        None,
        "A Cafe.método",
    );
    for (container, name) in [
        ("caf\u{e9}", "m\u{e9}todo"),
        ("Caf\u{e9}", "metodo"),
        ("Cafe\u{301}", "m\u{e9}todo"),
        ("Outer.run", "run"),
        ("Outer", "Outer.run"),
    ] {
        assert_page_matches_oracle(
            &searcher_a,
            &all_a,
            container,
            name,
            None,
            "A literal negative",
        );
    }

    // Missing container metadata / unsupported normalization: top-level
    // free_symbol has container NULL; asking for a qualified container must
    // not silently return complete/no-match or fall back to name-only.
    let missing = searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Outer", "free_symbol", None)
        .unwrap();
    assert!(missing.entries.is_empty());
    assert_eq!(
        missing.outcome,
        SymbolQualifiedOutcome::MissingQualificationMetadata
    );
    assert_eq!(missing.work.matches_seen, 0);
    assert!(missing.work.unqualified_container_rows >= 1);
    assert!(missing.work.scanned_rows >= missing.work.unqualified_container_rows);
    // A name that exists only in other recorded containers is a complete
    // empty no-match (no missing metadata rows were encountered).
    let no_match = searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Missing", "run", None)
        .unwrap();
    assert!(no_match.entries.is_empty());
    assert_eq!(no_match.outcome, SymbolQualifiedOutcome::Complete);
    assert_eq!(no_match.work.unqualified_container_rows, 0);

    // Wrong pin is typed rejected before validation and never falls back to
    // CURRENT or the other generation.
    for (requested_pin, loaded_pin) in [(gen_b.as_str(), gen_a.as_str()), ("wrong", gen_a.as_str())]
    {
        match searcher_a.symbol_name_qualified_top_k(requested_pin, "", "", None) {
            Err(SymbolQualifiedQueryError::SnapshotMismatch { requested, loaded }) => {
                assert_eq!(requested, requested_pin);
                assert_eq!(loaded, loaded_pin);
            }
            other => panic!("expected typed SnapshotMismatch for {requested_pin:?}, got {other:?}"),
        }
    }
    match searcher_b.symbol_name_qualified_top_k(&gen_a, "Outer", "run", None) {
        Err(SymbolQualifiedQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected typed SnapshotMismatch, got {other:?}"),
    }

    // Input validation: missing/empty container never falls back to name-only;
    // invalid limits and oversized/NUL inputs are typed errors.
    for (container, name, limit, expected) in [
        ("", "run", None, "InvalidContainer"),
        ("a\0b", "run", None, "InvalidContainer"),
        ("Outer", "", None, "InvalidSymbolName"),
        ("Outer", "a\0b", None, "InvalidSymbolName"),
        ("Outer", "run", Some(0), "InvalidLimit"),
        (
            "Outer",
            "run",
            Some(MAX_SYMBOL_QUALIFIED_LIMIT + 1),
            "InvalidLimit",
        ),
    ] {
        let result = searcher_a.symbol_name_qualified_top_k(&gen_a, container, name, limit);
        match (expected, result) {
            ("InvalidContainer", Err(SymbolQualifiedQueryError::InvalidContainer { .. })) => {}
            ("InvalidSymbolName", Err(SymbolQualifiedQueryError::InvalidSymbolName { .. })) => {}
            ("InvalidLimit", Err(SymbolQualifiedQueryError::InvalidLimit { .. })) => {}
            (_, other) => {
                panic!("expected {expected} for {container:?}/{name:?}/{limit:?}, got {other:?}")
            }
        }
    }
    let overlong = "x".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1);
    assert!(matches!(
        searcher_a.symbol_name_qualified_top_k(&gen_a, &overlong, "run", None),
        Err(SymbolQualifiedQueryError::InvalidContainer { .. })
    ));
    assert!(matches!(
        searcher_a.symbol_name_qualified_top_k(&gen_a, "Outer", &overlong, None),
        Err(SymbolQualifiedQueryError::InvalidSymbolName { .. })
    ));
    // Exact 4096-byte boundary is accepted (no matches here).
    let boundary_container = "c".repeat(MAX_SYMBOL_QUALIFIED_BYTES);
    let boundary_name = "n".repeat(MAX_SYMBOL_QUALIFIED_BYTES);
    let boundary = searcher_a
        .symbol_name_qualified_top_k(&gen_a, &boundary_container, &boundary_name, None)
        .unwrap();
    assert!(boundary.entries.is_empty());
    assert_eq!(boundary.outcome, SymbolQualifiedOutcome::Complete);

    // Current advanced to B; old A and new B fixed snapshots are isolated.
    assert_page_matches_oracle(&searcher_b, &all_b, "Fresh", "run", None, "B Fresh.run");
    assert_page_matches_oracle(
        &searcher_b,
        &all_b,
        "Outer",
        "added_b",
        None,
        "B Outer.added_b",
    );
    assert_page_matches_oracle(&searcher_b, &all_b, "Outer", "run", None, "B Outer.run");
    assert_page_matches_oracle(
        &searcher_b,
        &all_b,
        "Other",
        "run",
        None,
        "B removed Other.run",
    );
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Fresh",
        "run",
        None,
        "A lacks Fresh.run",
    );
    assert_page_matches_oracle(
        &searcher_a,
        &all_a,
        "Outer",
        "added_b",
        None,
        "A lacks Outer.added_b",
    );
    // CURRENT=B searcher matches B, not old A, and old A searcher still finds
    // Other.run that was removed from B.
    assert_eq!(
        current_b
            .symbol_name_qualified_top_k(&gen_b, "Fresh", "run", None)
            .unwrap()
            .entries
            .len(),
        1
    );
    assert!(searcher_b
        .symbol_name_qualified_top_k(&gen_b, "Other", "run", None)
        .unwrap()
        .entries
        .is_empty());
    assert_eq!(
        searcher_a
            .symbol_name_qualified_top_k(&gen_a, "Other", "run", None)
            .unwrap()
            .entries
            .len(),
        1
    );
    assert!(searcher_a
        .symbol_name_qualified_top_k(&gen_a, "Fresh", "run", None)
        .unwrap()
        .entries
        .is_empty());
    // Retained old generation remains directly openable by its explicit pin.
    let retained_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    assert_eq!(retained_a.snapshot_id(), gen_a);
    assert_eq!(
        retained_a
            .symbol_name_qualified_top_k(&gen_a, "Other", "run", None)
            .unwrap()
            .entries
            .len(),
        1
    );
}
