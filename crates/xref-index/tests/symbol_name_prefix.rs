//! Library-only fixed-snapshot symbol-name prefix Top-K tests (#102).

use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    Searcher, SymbolPrefixEntry, SymbolPrefixQueryError, DEFAULT_SYMBOL_PREFIX_LIMIT,
    MAX_SYMBOL_PREFIX_BYTES, MAX_SYMBOL_PREFIX_LIMIT,
};
use xref_index::store::Store;

fn build_minimal_index(root: &Path, idx: &Path) -> String {
    build_index(&IndexOptions::new(root, idx)).unwrap();
    fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn all_symbol_entries(store: &Store) -> Vec<SymbolPrefixEntry> {
    let mut stmt = store
        .conn()
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok(SymbolPrefixEntry {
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
    all: &[SymbolPrefixEntry],
    prefix: &str,
    limit: usize,
) -> (Vec<SymbolPrefixEntry>, bool, usize) {
    let mut matches: Vec<SymbolPrefixEntry> = all
        .iter()
        .filter(|entry| entry.name.as_bytes().starts_with(prefix.as_bytes()))
        .cloned()
        .collect();
    matches.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    let total = matches.len();
    let truncated = total > limit;
    matches.truncate(limit);
    (matches, truncated, total)
}

fn assert_matches_oracle(
    searcher: &Searcher,
    all: &[SymbolPrefixEntry],
    prefix: &str,
    limit: Option<usize>,
    label: &str,
) {
    let pin = searcher.snapshot_id();
    let page = searcher
        .symbol_name_prefix_top_k(pin, prefix, limit)
        .unwrap_or_else(|error| panic!("{label} prefix={prefix:?} limit={limit:?}: {error}"));
    let requested = limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
    assert_eq!(page.snapshot_id, pin, "{label}");
    assert_eq!(page.prefix, prefix, "{label}");
    assert_eq!(page.limit, requested, "{label}");
    let (expected, truncated, total) = oracle_entries(all, prefix, requested);
    assert_eq!(
        page.entries, expected,
        "{label} prefix={prefix:?} limit={requested}"
    );
    assert_eq!(
        page.truncated, truncated,
        "{label} prefix={prefix:?} total={total}"
    );
    assert_eq!(
        page.work.candidate_rows_accessed,
        total.min(requested + 1),
        "{label} accessed rows"
    );
    assert!(
        page.work.candidate_rows_accessed <= requested + 1,
        "{label} candidate access must be at most K+1"
    );
    assert_eq!(page.work.entries_returned, page.entries.len());
    assert_eq!(page.work.algorithm, "sqlite_symbols_name_range_index");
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
fn symbol_prefix_top_k_matches_full_literal_oracle_for_duplicates_unicode_punctuation_and_boundaries(
) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("seed.c"), "int seed(void) { return 0; }\n").unwrap();
    let gen = build_minimal_index(root.path(), idx.path());
    let db = idx
        .path()
        .join("generations")
        .join(&gen)
        .join("index.sqlite");
    let orphan_id;
    {
        let mut store = Store::open_rw(&db).unwrap();
        // Same-name identities with different scheme/kind/lang/container plus
        // enough rows to exercise default K=20 and exact K/K+1 boundaries.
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
            ("k_alpha_upper", "c", "Alpha", "function", None),
            ("k_alpha_caps", "c", "ALPHA", "function", None),
            ("k_alph", "c", "alph", "function", None),
            ("k_alpha_pct", "c", "alpha%_lit", "function", None),
            ("k_alpha_x", "c", "alphaX", "function", None),
            ("k_pct_literal", "c", "%_literal", "function", None),
            ("k_pct_next", "c", "%_next", "function", None),
            ("k_a_pct_b", "c", "a%b", "function", None),
            ("k_a_under_b", "c", "a_b", "function", None),
            ("k_a_x_b", "c", "axb", "function", None),
            ("k_star", "c", "star*name", "function", None),
            ("k_star_x", "c", "starXname", "function", None),
            ("k_plus", "cpp", "foo+bar", "function", Some("space")),
            ("k_plus2", "cpp", "foo+bar2", "function", Some("space")),
            ("k_op", "cpp", "operator++", "function", Some("ns")),
            ("k_nfc", "c", "caf\u{e9}", "function", None),
            ("k_nfd", "c", "cafe\u{0301}", "function", None),
            ("k_cafeteria", "c", "cafeteria", "function", None),
            ("k_zh", "c", "中文名字", "function", Some("模块")),
            ("k_zh2", "c", "中文名", "function", None),
            ("k_zh_space", "c", "中文 空格", "function", None),
            ("k_zh_punct", "c", "中文%_字面", "function", None),
            ("k_spaces", "c", "  spaces  ", "variable", None),
        ] {
            add_symbol(&mut store, "l1", key, lang, name, kind, container);
        }
        // Re-loading the same (scheme,key) identity updates metadata in place
        // and never creates a second symbol id.
        let reload_id = add_symbol(
            &mut store,
            "l1",
            "k_reload",
            "c",
            "reload_name",
            "function",
            None,
        );
        let reload_id_again = add_symbol(
            &mut store,
            "l1",
            "k_reload",
            "c",
            "reload_name",
            "function",
            Some("Reloaded"),
        );
        assert_eq!(reload_id, reload_id_again);
        // External placeholder identity without a symbol_locations row.
        orphan_id = store.upsert_external_symbol("scip", "ext_orphan").unwrap();
    }
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
    let pin = searcher.snapshot_id().to_string();
    let all = all_symbol_entries(searcher.store());
    assert!(all.iter().any(|entry| entry.name == "reload_name"));
    assert_eq!(
        all.iter()
            .filter(|entry| entry.name == "reload_name")
            .count(),
        1,
        "same identity reload must not duplicate candidates"
    );
    let reload = searcher
        .symbol_name_prefix_top_k(&pin, "reload", None)
        .unwrap();
    assert_eq!(reload.entries.len(), 1);
    assert_eq!(reload.entries[0].container.as_deref(), Some("Reloaded"));

    let prefixes = [
        "seed",
        "alpha",
        "Alpha",
        "ALPHA",
        "al",
        "Al",
        "alph",
        "alpha%_",
        "%_",
        "%",
        "a_b",
        "a%b",
        "ax",
        "star*",
        "star",
        "foo+",
        "operator",
        "caf",
        "café",
        "cafe",
        "中文",
        "中文名",
        "中文 空格",
        "中文%_",
        "  spaces  ",
        "reload",
        "ext_orphan",
        "no_such_prefix",
        "dup",
    ];
    for prefix in prefixes {
        for limit in [None, Some(1), Some(2), Some(7), Some(20), Some(100)] {
            assert_matches_oracle(&searcher, &all, prefix, limit, "oracle");
        }
    }

    let dup_default = searcher
        .symbol_name_prefix_top_k(&pin, "dup", None)
        .unwrap();
    assert_eq!(dup_default.limit, DEFAULT_SYMBOL_PREFIX_LIMIT);
    assert_eq!(dup_default.entries.len(), 20);
    assert!(dup_default.truncated);
    assert_eq!(dup_default.work.candidate_rows_accessed, 21);
    let dup_k24 = searcher
        .symbol_name_prefix_top_k(&pin, "dup", Some(24))
        .unwrap();
    assert_eq!(dup_k24.entries.len(), 24);
    assert!(dup_k24.truncated);
    assert_eq!(dup_k24.work.candidate_rows_accessed, 25);
    let dup_k25 = searcher
        .symbol_name_prefix_top_k(&pin, "dup", Some(25))
        .unwrap();
    assert_eq!(dup_k25.entries.len(), 25);
    assert!(!dup_k25.truncated);
    assert_eq!(dup_k25.work.candidate_rows_accessed, 25);
    assert_eq!(
        dup_k25
            .entries
            .iter()
            .map(|entry| entry.symbol_id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        25,
        "equal-name identities must not be merged"
    );
    assert_eq!(dup_k25.entries[0].scheme, "scip");
    assert_eq!(dup_k25.entries[0].kind, "external");
    assert_eq!(dup_k25.entries[0].container.as_deref(), Some("ns"));
    assert_eq!(dup_k25.entries[1].lang, "cpp");
    assert_eq!(dup_k25.entries[1].kind, "method");
    assert_eq!(dup_k25.entries[1].container.as_deref(), Some("ClassDup"));

    // Literal case-sensitive byte prefix; no wildcard/Unicode folding.
    let pct = searcher
        .symbol_name_prefix_top_k(&pin, "%_", Some(10))
        .unwrap();
    assert_eq!(
        pct.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["%_literal", "%_next"]
    );
    let under = searcher
        .symbol_name_prefix_top_k(&pin, "a_b", Some(10))
        .unwrap();
    assert_eq!(
        under
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a_b"]
    );
    let star = searcher
        .symbol_name_prefix_top_k(&pin, "star*", Some(10))
        .unwrap();
    assert_eq!(
        star.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["star*name"]
    );
    let lower = searcher.symbol_name_prefix_top_k(&pin, "al", None).unwrap();
    assert!(lower.entries.iter().all(|entry| entry.name != "Alpha"));
    assert!(lower.entries.iter().all(|entry| entry.name != "ALPHA"));
    let nfc = searcher
        .symbol_name_prefix_top_k(&pin, "café", None)
        .unwrap();
    assert_eq!(
        nfc.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["café"]
    );
    let cafe = searcher
        .symbol_name_prefix_top_k(&pin, "cafe", None)
        .unwrap();
    assert!(cafe.entries.iter().all(|entry| entry.name != "café"));
    assert!(cafe
        .entries
        .iter()
        .any(|entry| entry.name == "cafe\u{0301}"));

    // Orphan/external identity without a location row is returned as a
    // candidate identity; candidates are not filtered by navigability.
    let orphan = searcher
        .symbol_name_prefix_top_k(&pin, "ext_orphan", None)
        .unwrap();
    assert_eq!(orphan.entries.len(), 1);
    assert_eq!(orphan.entries[0].symbol_id, orphan_id);
    assert_eq!(orphan.entries[0].name, "ext_orphan");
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

    let empty = searcher
        .symbol_name_prefix_top_k(&pin, "no_such_prefix", None)
        .unwrap();
    assert!(empty.entries.is_empty());
    assert!(!empty.truncated);
    assert_eq!(empty.work.candidate_rows_accessed, 0);
    assert_eq!(empty.work.entries_returned, 0);

    for bad_limit in [0usize, MAX_SYMBOL_PREFIX_LIMIT + 1] {
        assert!(matches!(
            searcher.symbol_name_prefix_top_k(&pin, "dup", Some(bad_limit)),
            Err(SymbolPrefixQueryError::InvalidLimit { limit, max })
                if limit == bad_limit && max == MAX_SYMBOL_PREFIX_LIMIT
        ));
    }
    for bad in ["", "alpha\0x"] {
        assert!(matches!(
            searcher.symbol_name_prefix_top_k(&pin, bad, None),
            Err(SymbolPrefixQueryError::InvalidPrefix { .. })
        ));
    }
    assert!(matches!(
        searcher.symbol_name_prefix_top_k(&pin, &"x".repeat(MAX_SYMBOL_PREFIX_BYTES + 1), None,),
        Err(SymbolPrefixQueryError::InvalidPrefix { .. })
    ));
    let max_len = searcher
        .symbol_name_prefix_top_k(&pin, &"x".repeat(MAX_SYMBOL_PREFIX_BYTES), Some(10))
        .unwrap();
    assert!(max_len.entries.is_empty());
    assert!(!max_len.truncated);
    assert_eq!(max_len.work.candidate_rows_accessed, 0);

    // Wrong/empty pin is distinguishable and checked before input validation.
    for wrong in [
        String::new(),
        "wrong-snapshot-pin".to_string(),
        format!("{pin}-other"),
    ] {
        match searcher.symbol_name_prefix_top_k(&wrong, "dup", None) {
            Err(SymbolPrefixQueryError::SnapshotMismatch { requested, loaded }) => {
                assert_eq!(requested, wrong);
                assert_eq!(loaded, pin);
            }
            other => panic!("expected typed SnapshotMismatch for {wrong:?}, got {other:?}"),
        }
    }
    assert!(matches!(
        searcher.symbol_name_prefix_top_k("wrong-pin", "dup", Some(0)),
        Err(SymbolPrefixQueryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        searcher.symbol_name_prefix_top_k("wrong-pin", "", None),
        Err(SymbolPrefixQueryError::SnapshotMismatch { .. })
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
        &["config", "user.email", "symbol-prefix@example.test"],
    );
    run_git(root, &["config", "user.name", "Symbol Prefix Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

#[test]
fn symbol_prefix_top_k_real_git_generations_isolate_new_renamed_removed_and_pins() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    init_git_repo(root.path());
    fs::write(
        root.path().join("a.c"),
        "int alpha_old(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("b.c"),
        "int alpha_remove(void) { return 3; }\n",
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
        "int alpha_new(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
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

    let all_old = all_symbol_entries(old.store());
    let all_new = all_symbol_entries(new.store());
    let old_alpha = old
        .symbol_name_prefix_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    let new_alpha = new
        .symbol_name_prefix_top_k(&gen_b, "alpha", Some(20))
        .unwrap();
    assert_matches_oracle(&old, &all_old, "alpha", Some(20), "A alpha");
    assert_matches_oracle(&new, &all_new, "alpha", Some(20), "B alpha");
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
        vec!["alpha_extra", "alpha_keep", "alpha_old", "alpha_remove"]
    );
    assert_eq!(
        new_names,
        vec!["alpha_added", "alpha_extra", "alpha_keep", "alpha_new"]
    );
    assert!(!old_names.contains(&"alpha_added"));
    assert!(!old_names.contains(&"alpha_new"));
    assert!(!new_names.contains(&"alpha_old"));
    assert!(!new_names.contains(&"alpha_remove"));
    assert!(old_alpha
        .entries
        .iter()
        .all(|entry| entry.name != "Alpha_case"));
    assert!(new_alpha
        .entries
        .iter()
        .all(|entry| entry.name != "Alpha_case"));

    // Old search_symbols substring API is unchanged.
    let old_symbol_search = old.store().search_symbols("alpha_old", 10, None).unwrap();
    let new_symbol_search = new.store().search_symbols("alpha_old", 10, None).unwrap();
    assert!(!old_symbol_search.is_empty());
    assert!(new_symbol_search.is_empty());

    // Explicit wrong pins never fall back to CURRENT/another generation.
    match old.symbol_name_prefix_top_k(&gen_b, "alpha", None) {
        Err(SymbolPrefixQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected old-on-B mismatch, got {other:?}"),
    }
    match new.symbol_name_prefix_top_k(&gen_a, "alpha", None) {
        Err(SymbolPrefixQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected new-on-A mismatch, got {other:?}"),
    }
    let current_b = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(matches!(
        current_b.symbol_name_prefix_top_k(&gen_a, "alpha", None),
        Err(SymbolPrefixQueryError::SnapshotMismatch { .. })
    ));
    // Old searcher still reads A after B was published.
    let old_after_b = old
        .symbol_name_prefix_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    assert_eq!(old_after_b.entries, old_alpha.entries);

    // Dirty worktree after B must not leak into either fixed snapshot.
    fs::write(
        root.path().join("dirty.c"),
        "int alpha_dirty(void) { return 9; }\n",
    )
    .unwrap();
    assert!(old
        .symbol_name_prefix_top_k(&gen_a, "alpha_dirty", None)
        .unwrap()
        .entries
        .is_empty());
    assert!(new
        .symbol_name_prefix_top_k(&gen_b, "alpha_dirty", None)
        .unwrap()
        .entries
        .is_empty());

    // Roll CURRENT back to A: reopen yields A and rejects pin B.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(reloaded.snapshot_id(), gen_a);
    let reloaded_alpha = reloaded
        .symbol_name_prefix_top_k(&gen_a, "alpha", Some(20))
        .unwrap();
    assert_eq!(reloaded_alpha.entries, old_alpha.entries);
    assert!(matches!(
        reloaded.symbol_name_prefix_top_k(&gen_b, "alpha", None),
        Err(SymbolPrefixQueryError::SnapshotMismatch { .. })
    ));
}
