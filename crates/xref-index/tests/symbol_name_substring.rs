//! Library-only fixed-snapshot symbol-name literal substring tests (#108).

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    Searcher, SymbolSubstringEntry, SymbolSubstringOutcome, SymbolSubstringQueryError,
    DEFAULT_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_BYTES, MAX_SYMBOL_SUBSTRING_LIMIT,
    MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
};
use xref_index::store::Store;

fn build_minimal_index(root: &Path, idx: &Path) -> String {
    build_index(&IndexOptions::new(root, idx)).unwrap();
    fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn insert_mass_symbols(
    store: &mut Store,
    start_id: i64,
    names: impl Iterator<Item = (i64, String, String)>,
) {
    let conn = store.conn();
    conn.execute_batch("BEGIN").unwrap();
    let mut stmt = conn
        .prepare(
            "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
             VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
        )
        .unwrap();
    let mut next_id = start_id;
    for (id_override, name, key) in names {
        let id = if id_override > 0 {
            id_override
        } else {
            next_id
        };
        next_id = next_id.max(id + 1);
        stmt.execute(rusqlite::params![id, key, name]).unwrap();
    }
    drop(stmt);
    conn.execute_batch("COMMIT").unwrap();
}

fn all_symbol_entries(store: &Store) -> Vec<SymbolSubstringEntry> {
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
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

fn sorted_all(all: &[SymbolSubstringEntry]) -> Vec<SymbolSubstringEntry> {
    let mut sorted = all.to_vec();
    sorted.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    sorted
}

fn oracle_entries(all: &[SymbolSubstringEntry], substring: &str) -> Vec<SymbolSubstringEntry> {
    let mut matches: Vec<SymbolSubstringEntry> = all
        .iter()
        .filter(|entry| entry.name.contains(substring))
        .cloned()
        .collect();
    matches.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    matches
}

fn nth_match_position(sorted: &[SymbolSubstringEntry], substring: &str, n: usize) -> usize {
    let mut seen = 0usize;
    for (index, entry) in sorted.iter().enumerate() {
        if entry.name.contains(substring) {
            seen += 1;
            if seen == n {
                return index + 1;
            }
        }
    }
    panic!("oracle has fewer than {n} matches for {substring:?}");
}

fn assert_matches_oracle(
    searcher: &Searcher,
    all_sorted: &[SymbolSubstringEntry],
    substring: &str,
    limit: Option<usize>,
    label: &str,
) {
    let pin = searcher.snapshot_id();
    let page = searcher
        .symbol_name_substring_top_k(pin, substring, limit)
        .unwrap_or_else(|error| panic!("{label} substring={substring:?} limit={limit:?}: {error}"));
    let requested = limit.unwrap_or(DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    assert_eq!(page.snapshot_id, pin, "{label}");
    assert_eq!(page.substring, substring, "{label}");
    assert_eq!(page.limit, requested, "{label}");
    let matches = oracle_entries(all_sorted, substring);
    let total = matches.len();
    if total > requested {
        assert_eq!(
            page.outcome,
            SymbolSubstringOutcome::Truncated,
            "{label} substring={substring:?} total={total} limit={requested}"
        );
        assert_eq!(
            page.entries,
            matches[..requested].to_vec(),
            "{label} substring={substring:?} limit={requested}"
        );
        assert_eq!(page.work.matches_seen, requested + 1, "{label}");
        assert_eq!(
            page.work.scanned_rows,
            nth_match_position(all_sorted, substring, requested + 1),
            "{label} truncated scanned rows"
        );
    } else {
        assert_eq!(
            page.outcome,
            SymbolSubstringOutcome::Complete,
            "{label} substring={substring:?} total={total} limit={requested}"
        );
        assert_eq!(
            page.entries, matches,
            "{label} substring={substring:?} limit={requested}"
        );
        assert_eq!(page.work.matches_seen, total, "{label}");
        // The small fixture fits in one ordered batch, so Complete must have
        // observed every symbol row before returning.
        assert_eq!(page.work.scanned_rows, all_sorted.len(), "{label}");
    }
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    assert_eq!(
        page.work.scan_budget, MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
        "{label}"
    );
    assert!(
        page.work.scanned_rows <= MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
        "{label}"
    );
    assert_eq!(
        page.work.algorithm, "sqlite_symbols_name_index_substring_cursor",
        "{label}"
    );
    assert!(page.work.cursor_probes >= 1, "{label}");
    assert!(
        page.work.sqlite_vm_steps > 0,
        "{label} SQLite VM steps must be populated"
    );
}

#[allow(clippy::too_many_arguments)]
fn add_symbol(
    store: &mut Store,
    scheme: &str,
    key: &str,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
) -> i64 {
    store
        .upsert_symbol(
            scheme, key, None, lang, name, kind, container, None, None, None, false, "l1",
        )
        .unwrap()
}

#[test]
fn symbol_substring_top_k_matches_naive_oracle_for_literal_unicode_special_and_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("seed.c"), "int seed(void) { return 0; }\n").unwrap();
    let gen = build_minimal_index(root.path(), idx.path());
    let db = idx
        .path()
        .join("generations")
        .join(&gen)
        .join("index.sqlite");
    let reload_id;
    let orphan_id;
    {
        let mut store = Store::open_rw(&db).unwrap();
        for index in 0..25 {
            let (scheme, lang, kind, container) = match index {
                0 => ("scip", "c", "external", Some("ns")),
                1 => ("l1", "cpp", "method", Some("ClassDup")),
                _ => ("l1", "c", "function", None),
            };
            add_symbol(
                &mut store,
                scheme,
                &format!("dup_key_{index:02}"),
                lang,
                "dup",
                kind,
                container,
            );
        }
        for (key, lang, name, kind, container) in [
            ("k_alpha", "c", "alpha", "function", None),
            ("k_alpha_beta", "c", "alpha_beta", "function", None),
            ("k_beta_alpha", "c", "beta_alpha", "function", None),
            ("k_gamma_tail", "c", "gamma_alpha_tail", "function", None),
            ("k_Alpha", "c", "Alpha", "function", None),
            ("k_ALPHA", "c", "ALPHA", "function", None),
            ("k_needle_mid", "c", "middle_needle_here", "function", None),
            ("k_needle_tail", "c", "tail_needle", "function", None),
            ("k_needle_start", "c", "needle_start", "function", None),
            ("k_NoNeedle", "c", "NoNeedle", "function", None),
            ("k_none", "c", "none", "function", None),
            ("k_cafe_nfc", "c", "caf\u{e9}_middle", "function", None),
            ("k_cafe_nfd", "c", "cafe\u{0301}_middle", "function", None),
            ("k_cafeteria", "c", "cafeteria", "function", None),
            ("k_zh_mid", "c", "中文_中间_名字", "function", None),
            ("k_zh_tail", "c", "名字_前", "function", None),
            ("k_zh_space", "c", "中文 空格", "function", None),
            ("k_emoji", "c", "emoji😀middle", "function", None),
            ("k_pct", "c", "pre%_post", "function", None),
            ("k_pct_x", "c", "preXpost", "function", None),
            ("k_plus_star", "cpp", "a+b*c", "function", Some("space")),
            ("k_op", "cpp", "operator++", "function", Some("ns")),
            ("k_star_tail", "c", "star*tail", "function", None),
            ("k_under", "c", "under_score", "function", None),
            ("k_100", "c", "100%_+literal", "function", None),
            ("k_space", "c", "space name", "function", None),
            ("k_lead", "c", "  leading", "function", None),
            ("k_trail", "c", "trailing  ", "function", None),
            ("k_middle", "c", "some_middle_value", "function", None),
        ] {
            add_symbol(&mut store, "l1", key, lang, name, kind, container);
        }
        // Same (scheme,key) reload updates metadata and never duplicates.
        reload_id = add_symbol(
            &mut store,
            "l1",
            "k_reload",
            "c",
            "reload_needle",
            "function",
            None,
        );
        let reload_id_again = add_symbol(
            &mut store,
            "l1",
            "k_reload",
            "c",
            "reload_needle",
            "function",
            Some("Reloaded"),
        );
        assert_eq!(reload_id, reload_id_again);
        orphan_id = store
            .upsert_external_symbol("scip", "ext_orphan_needle")
            .unwrap();
    }
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
    let pin = searcher.snapshot_id().to_string();
    let all = all_symbol_entries(searcher.store());
    let all_sorted = sorted_all(&all);
    assert!(all_sorted.len() < 256, "small fixture fits one scan batch");
    assert_eq!(
        all.iter()
            .filter(|entry| entry.name == "reload_needle")
            .count(),
        1
    );
    let reload = searcher
        .symbol_name_substring_top_k(&pin, "reload", None)
        .unwrap();
    assert_eq!(reload.entries.len(), 1);
    assert_eq!(reload.entries[0].symbol_id, reload_id);
    assert_eq!(reload.entries[0].container.as_deref(), Some("Reloaded"));

    let substrings = [
        "seed",
        "alpha",
        "Alpha",
        "ALPHA",
        "lph",
        "beta_alpha",
        "gamma",
        "tail",
        "needle",
        "Needle",
        "dle",
        "here",
        "start",
        "none",
        "caf\u{e9}",
        "\u{e9}",
        "cafe",
        "e\u{0301}",
        "\u{301}",
        "中文",
        "中间",
        "名字",
        "空格",
        "😀",
        "middle",
        "%_",
        "%_+",
        "pre%_",
        "preX",
        "a+b*",
        "+",
        "*",
        "operator+",
        "under",
        "_",
        "100%_+",
        "space ",
        "  leading",
        "trailing  ",
        "reload",
        "ext_orphan",
        "dup",
        "no_such_substring",
        "DUP",
    ];
    for substring in substrings {
        for limit in [None, Some(1), Some(2), Some(7), Some(20), Some(100)] {
            assert_matches_oracle(&searcher, &all_sorted, substring, limit, "oracle");
        }
    }

    // Same-name identities are never merged; K/K+1/default/max boundaries.
    let dup_default = searcher
        .symbol_name_substring_top_k(&pin, "dup", None)
        .unwrap();
    assert_eq!(dup_default.limit, DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    assert_eq!(dup_default.entries.len(), 20);
    assert_eq!(dup_default.outcome, SymbolSubstringOutcome::Truncated);
    assert_eq!(dup_default.work.matches_seen, 21);
    assert_eq!(
        dup_default
            .entries
            .iter()
            .map(|entry| entry.symbol_id)
            .collect::<HashSet<_>>()
            .len(),
        20
    );
    let dup_k24 = searcher
        .symbol_name_substring_top_k(&pin, "dup", Some(24))
        .unwrap();
    assert_eq!(dup_k24.entries.len(), 24);
    assert_eq!(dup_k24.outcome, SymbolSubstringOutcome::Truncated);
    assert_eq!(dup_k24.work.matches_seen, 25);
    let dup_k25 = searcher
        .symbol_name_substring_top_k(&pin, "dup", Some(25))
        .unwrap();
    assert_eq!(dup_k25.entries.len(), 25);
    assert_eq!(dup_k25.outcome, SymbolSubstringOutcome::Complete);
    assert_eq!(dup_k25.work.matches_seen, 25);
    assert_eq!(dup_k25.entries[0].scheme, "scip");
    assert_eq!(dup_k25.entries[0].kind, "external");
    assert_eq!(dup_k25.entries[0].container.as_deref(), Some("ns"));
    assert_eq!(dup_k25.entries[1].lang, "cpp");
    assert_eq!(dup_k25.entries[1].kind, "method");
    assert_eq!(dup_k25.entries[1].container.as_deref(), Some("ClassDup"));

    // Middle/tail/case/Unicode/special-character literal matching.
    let needle = searcher
        .symbol_name_substring_top_k(&pin, "needle", Some(100))
        .unwrap();
    let needle_names: Vec<&str> = needle
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert!(needle_names.contains(&"middle_needle_here"));
    assert!(needle_names.contains(&"tail_needle"));
    assert!(needle_names.contains(&"needle_start"));
    assert!(needle_names.contains(&"reload_needle"));
    assert!(needle_names.contains(&"ext_orphan_needle"));
    assert!(!needle_names.contains(&"NoNeedle"));
    let needle_upper = searcher
        .symbol_name_substring_top_k(&pin, "Needle", Some(100))
        .unwrap();
    assert_eq!(
        needle_upper
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["NoNeedle"]
    );
    let nfc = searcher
        .symbol_name_substring_top_k(&pin, "\u{e9}", None)
        .unwrap();
    assert_eq!(
        nfc.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["caf\u{e9}_middle"]
    );
    let nfd = searcher
        .symbol_name_substring_top_k(&pin, "e\u{0301}", None)
        .unwrap();
    assert_eq!(
        nfd.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["cafe\u{0301}_middle"]
    );
    let cafe = searcher
        .symbol_name_substring_top_k(&pin, "cafe", None)
        .unwrap();
    assert!(cafe
        .entries
        .iter()
        .any(|entry| entry.name == "cafe\u{0301}_middle"));
    assert!(cafe
        .entries
        .iter()
        .all(|entry| entry.name != "caf\u{e9}_middle"));
    let pct_under = searcher
        .symbol_name_substring_top_k(&pin, "%_", None)
        .unwrap();
    assert_eq!(
        pct_under
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["100%_+literal", "pre%_post"]
    );
    let plus_star = searcher
        .symbol_name_substring_top_k(&pin, "a+b*", None)
        .unwrap();
    assert_eq!(
        plus_star
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a+b*c"]
    );
    let star = searcher
        .symbol_name_substring_top_k(&pin, "*", None)
        .unwrap();
    assert_eq!(
        star.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a+b*c", "star*tail"]
    );
    let lower_alpha = searcher
        .symbol_name_substring_top_k(&pin, "alpha", Some(100))
        .unwrap();
    assert!(lower_alpha
        .entries
        .iter()
        .all(|entry| entry.name != "Alpha" && entry.name != "ALPHA"));

    // Orphan/external identity without a location row is returned as an
    // identity candidate; no location is joined or fabricated.
    let orphan = searcher
        .symbol_name_substring_top_k(&pin, "ext_orphan", None)
        .unwrap();
    assert_eq!(orphan.entries.len(), 1);
    assert_eq!(orphan.entries[0].symbol_id, orphan_id);
    assert_eq!(orphan.entries[0].name, "ext_orphan_needle");
    assert_eq!(orphan.entries[0].scheme, "scip");
    assert_eq!(orphan.entries[0].kind, "external");
    assert_eq!(orphan.entries[0].lang, "");
    assert_eq!(orphan.entries[0].container, None);
    let location_count: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
            rusqlite::params![orphan_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(location_count, 0);

    // No-hit query is Complete for this small fixture (< budget), not partial.
    let empty = searcher
        .symbol_name_substring_top_k(&pin, "no_such_substring", None)
        .unwrap();
    assert!(empty.entries.is_empty());
    assert_eq!(empty.outcome, SymbolSubstringOutcome::Complete);
    assert_eq!(empty.work.matches_seen, 0);
    assert_eq!(empty.work.scanned_rows, all_sorted.len());
    assert_eq!(empty.work.entries_returned, 0);

    for bad_limit in [0usize, MAX_SYMBOL_SUBSTRING_LIMIT + 1] {
        assert!(matches!(
            searcher.symbol_name_substring_top_k(&pin, "dup", Some(bad_limit)),
            Err(SymbolSubstringQueryError::InvalidLimit { limit, max })
                if limit == bad_limit && max == MAX_SYMBOL_SUBSTRING_LIMIT
        ));
    }
    for bad in ["", "alpha\0x"] {
        assert!(matches!(
            searcher.symbol_name_substring_top_k(&pin, bad, None),
            Err(SymbolSubstringQueryError::InvalidSubstring { .. })
        ));
    }
    assert!(matches!(
        searcher.symbol_name_substring_top_k(
            &pin,
            &"x".repeat(MAX_SYMBOL_SUBSTRING_BYTES + 1),
            None,
        ),
        Err(SymbolSubstringQueryError::InvalidSubstring { .. })
    ));
    let max_len = searcher
        .symbol_name_substring_top_k(&pin, &"x".repeat(MAX_SYMBOL_SUBSTRING_BYTES), Some(10))
        .unwrap();
    assert!(max_len.entries.is_empty());
    assert_eq!(max_len.outcome, SymbolSubstringOutcome::Complete);
    assert_eq!(max_len.work.matches_seen, 0);
    assert_eq!(max_len.work.scanned_rows, all_sorted.len());

    // Wrong/empty pin is distinguishable and checked before input validation.
    for wrong in [
        String::new(),
        "wrong-snapshot-pin".to_string(),
        format!("{pin}-other"),
    ] {
        match searcher.symbol_name_substring_top_k(&wrong, "dup", None) {
            Err(SymbolSubstringQueryError::SnapshotMismatch { requested, loaded }) => {
                assert_eq!(requested, wrong);
                assert_eq!(loaded, pin);
            }
            other => panic!("expected typed SnapshotMismatch for {wrong:?}, got {other:?}"),
        }
    }
    assert!(matches!(
        searcher.symbol_name_substring_top_k("wrong-pin", "dup", Some(0)),
        Err(SymbolSubstringQueryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        searcher.symbol_name_substring_top_k("wrong-pin", "", None),
        Err(SymbolSubstringQueryError::SnapshotMismatch { .. })
    ));
}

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
    run_git(
        root,
        &["config", "user.email", "symbol-substring@example.test"],
    );
    run_git(root, &["config", "user.name", "Symbol Substring Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

#[test]
fn public_searcher_10k_100k_sparse_and_no_hit_scans_stay_fixed_and_bounded() {
    let mut measurements = Vec::new();
    for count in [10_000usize, 100_000usize] {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        fs::write(root.path().join("seed.c"), "int seed(void) { return 0; }\n").unwrap();
        let gen = build_minimal_index(root.path(), idx.path());
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        {
            let mut store = Store::open_rw(&db).unwrap();
            let mut rows = Vec::with_capacity(count + 26);
            rows.push((0, "a_sparse_one".to_string(), "sparse_key".to_string()));
            for index in 0..count {
                rows.push((
                    0,
                    format!("noise_{index:06}"),
                    format!("noise_key_{index:06}"),
                ));
            }
            for index in 0..25 {
                rows.push((
                    0,
                    format!("zz_target_{index:02}"),
                    format!("target_key_{index:02}"),
                ));
            }
            insert_mass_symbols(&mut store, 1000, rows.into_iter());
        }
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        let pin = searcher.snapshot_id().to_string();
        let no_hit = searcher
            .symbol_name_substring_top_k(&pin, "target", None)
            .unwrap();
        assert!(no_hit.entries.is_empty());
        assert_eq!(no_hit.outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(no_hit.work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(no_hit.work.matches_seen, 0);
        assert_eq!(no_hit.work.entries_returned, 0);
        assert_eq!(no_hit.work.cursor_probes, 16);
        assert_eq!(no_hit.work.scan_budget, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert!(no_hit.work.sqlite_vm_steps > 0);

        let sparse = searcher
            .symbol_name_substring_top_k(&pin, "sparse", None)
            .unwrap();
        assert_eq!(sparse.entries.len(), 1);
        assert_eq!(sparse.entries[0].name, "a_sparse_one");
        assert_eq!(sparse.outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(sparse.work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(sparse.work.matches_seen, 1);
        assert_eq!(sparse.work.entries_returned, 1);

        let dense = searcher
            .symbol_name_substring_top_k(&pin, "noise_000", None)
            .unwrap();
        assert_eq!(dense.entries.len(), 20);
        assert_eq!(dense.outcome, SymbolSubstringOutcome::Truncated);
        assert_eq!(dense.work.scanned_rows, 22);
        assert_eq!(dense.work.matches_seen, 21);
        assert_eq!(dense.work.entries_returned, 20);
        assert_eq!(dense.work.cursor_probes, 1);
        measurements.push((
            count,
            no_hit.work.scanned_rows,
            no_hit.work.matches_seen,
            no_hit.work.sqlite_vm_steps,
            sparse.work.sqlite_vm_steps,
            dense.work.scanned_rows,
            dense.work.sqlite_vm_steps,
        ));
        eprintln!(
            "[symbol-substring-public] rows={count} no_hit_scanned={} no_hit_matches={} steps={} sparse_steps={} dense_scanned={} dense_steps={}",
            no_hit.work.scanned_rows,
            no_hit.work.matches_seen,
            no_hit.work.sqlite_vm_steps,
            sparse.work.sqlite_vm_steps,
            dense.work.scanned_rows,
            dense.work.sqlite_vm_steps
        );
    }
    let (
        small_count,
        small_scanned,
        small_matches,
        small_steps,
        small_sparse,
        small_dense_scanned,
        small_dense_steps,
    ) = measurements[0];
    let (
        large_count,
        large_scanned,
        large_matches,
        large_steps,
        large_sparse,
        large_dense_scanned,
        large_dense_steps,
    ) = measurements[1];
    assert_eq!((small_count, large_count), (10_000, 100_000));
    assert_eq!(small_scanned, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(large_scanned, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(small_matches, 0);
    assert_eq!(large_matches, 0);
    assert_eq!(small_dense_scanned, 22);
    assert_eq!(large_dense_scanned, 22);
    assert!(
        large_steps <= small_steps + 500,
        "10k->100k public no-hit VM steps stayed bounded: {small_steps} -> {large_steps}"
    );
    assert!(
        large_sparse <= small_sparse + 500,
        "10k->100k public sparse VM steps stayed bounded: {small_sparse} -> {large_sparse}"
    );
    assert!(
        large_dense_steps <= small_dense_steps + 200,
        "10k->100k public dense VM steps stayed bounded: {small_dense_steps} -> {large_dense_steps}"
    );
}

#[test]
fn symbol_substring_top_k_real_git_generations_isolate_new_renamed_removed_and_pins() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    init_git_repo(root.path());
    fs::write(
        root.path().join("a.c"),
        "int alpha_old_middle(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("b.c"),
        "int alpha_remove_tail(void) { return 3; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("c.c"),
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\n",
    )
    .unwrap();
    run_git(root.path(), &["add", "-A"]);
    run_git(root.path(), &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let old = Searcher::open_generation(Path::new(""), idx.path(), &gen_a).unwrap();

    fs::write(
        root.path().join("a.c"),
        "int alpha_new_middle(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("b.c"),
        "int beta_only(void) { return 3; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("c.c"),
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\nint alpha_added(void) { return 6; }\n",
    )
    .unwrap();
    run_git(root.path(), &["add", "-A"]);
    run_git(
        root.path(),
        &["commit", "-q", "-m", "generation B add/rename/remove"],
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let new = Searcher::open_generation(Path::new(""), idx.path(), &gen_b).unwrap();

    let all_old = sorted_all(&all_symbol_entries(old.store()));
    let all_new = sorted_all(&all_symbol_entries(new.store()));
    for substring in [
        "alpha", "middle", "tail", "case", "Alpha", "beta", "old", "new",
    ] {
        for limit in [None, Some(1), Some(2), Some(20)] {
            assert_matches_oracle(&old, &all_old, substring, limit, "A real");
            assert_matches_oracle(&new, &all_new, substring, limit, "B real");
        }
    }

    let old_alpha = old
        .symbol_name_substring_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    let new_alpha = new
        .symbol_name_substring_top_k(&gen_b, "alpha", Some(20))
        .unwrap();
    let old_names: Vec<&str> = old_alpha
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    let new_names: Vec<&str> = new_alpha
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        old_names,
        vec![
            "alpha_extra",
            "alpha_keep",
            "alpha_old_middle",
            "alpha_remove_tail"
        ]
    );
    assert_eq!(
        new_names,
        vec![
            "alpha_added",
            "alpha_extra",
            "alpha_keep",
            "alpha_new_middle"
        ]
    );
    assert!(!old_names.contains(&"alpha_added"));
    assert!(!old_names.contains(&"alpha_new_middle"));
    assert!(!new_names.contains(&"alpha_old_middle"));
    assert!(!new_names.contains(&"alpha_remove_tail"));
    assert!(old_alpha
        .entries
        .iter()
        .all(|entry| entry.name != "Alpha_case"));
    assert!(new_alpha
        .entries
        .iter()
        .all(|entry| entry.name != "Alpha_case"));

    // Old search_symbols substring API is unchanged.
    let old_symbol_search = old
        .store()
        .search_symbols("alpha_old_middle", 10, None)
        .unwrap();
    let new_symbol_search = new
        .store()
        .search_symbols("alpha_old_middle", 10, None)
        .unwrap();
    assert!(!old_symbol_search.is_empty());
    assert!(new_symbol_search.is_empty());

    // Explicit wrong pins never fall back to CURRENT/another generation.
    match old.symbol_name_substring_top_k(&gen_b, "alpha", None) {
        Err(SymbolSubstringQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected old-on-B mismatch, got {other:?}"),
    }
    match new.symbol_name_substring_top_k(&gen_a, "alpha", None) {
        Err(SymbolSubstringQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected new-on-A mismatch, got {other:?}"),
    }
    let current_b = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(current_b.snapshot_id(), gen_b);
    assert!(matches!(
        current_b.symbol_name_substring_top_k(&gen_a, "alpha", None),
        Err(SymbolSubstringQueryError::SnapshotMismatch { .. })
    ));

    // Old searcher still reads A after B was published.
    let old_after_b = old
        .symbol_name_substring_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    assert_eq!(old_after_b.entries, old_alpha.entries);
    assert_eq!(old_after_b.outcome, old_alpha.outcome);

    // Dirty worktree after B must not leak into either fixed snapshot.
    fs::write(
        root.path().join("dirty.c"),
        "int alpha_dirty_middle(void) { return 9; }\n",
    )
    .unwrap();
    for (searcher, pin, label) in [(&old, &gen_a, "A"), (&new, &gen_b, "B")] {
        let dirty = searcher
            .symbol_name_substring_top_k(pin, "dirty", None)
            .unwrap();
        assert!(dirty.entries.is_empty(), "{label}");
        assert_eq!(dirty.outcome, SymbolSubstringOutcome::Complete, "{label}");
        assert_eq!(dirty.work.matches_seen, 0, "{label}");
    }

    // Roll CURRENT back to A: reopen yields A and rejects pin B.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(reloaded.snapshot_id(), gen_a);
    let all_reloaded = sorted_all(&all_symbol_entries(reloaded.store()));
    assert_matches_oracle(&reloaded, &all_reloaded, "alpha", Some(20), "A rolled back");
    let reloaded_alpha = reloaded
        .symbol_name_substring_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    assert_eq!(reloaded_alpha.entries, old_alpha.entries);
    assert!(matches!(
        reloaded.symbol_name_substring_top_k(&gen_b, "alpha", None),
        Err(SymbolSubstringQueryError::SnapshotMismatch { .. })
    ));
}
