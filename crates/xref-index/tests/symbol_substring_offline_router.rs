//! Offline fixed-snapshot short/long substring routing tests (#115).
//!
//! Two real Git generations are indexed and augmented with deterministic
//! symbols covering: 2/3 UTF-8 byte boundary, 1-char/3-byte Unicode, NFC/NFD,
//! same-name distinct IDs, K+1 truncation, #108 budget-exhausted empty, #113
//! partial empty, invalid input, wrong pin, and A/B isolation. Each routed
//! result is compared itemwise with the original #108/#113 backend page and
//! per-query backend call deltas prove there is no cross-backend retry/merge.

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::params;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;
use xref_index::store::Store;
use xref_index::symbol_substring_offline_router::{
    OfflineBaseline108Reader, OfflineSubstringBackend, OfflineSubstringRouteError,
    OfflineSubstringRouter,
};
use xref_index::symbol_trigram_offline::OfflineTrigramIndex;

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
    run_git(root, &["config", "user.email", "router@example.test"]);
    run_git(root, &["config", "user.name", "Router Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

fn insert_symbols(db: &Path, rows: &[(i64, String, String)]) {
    let store = Store::open_rw(db).unwrap();
    store.conn().execute_batch("BEGIN").unwrap();
    {
        let mut stmt = store
            .conn()
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
            )
            .unwrap();
        for (id, key, name) in rows {
            stmt.execute(params![id, key, name]).unwrap();
        }
    }
    store.conn().execute_batch("COMMIT").unwrap();
    store
        .conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
}

fn generation_symbols(base_id: i64, unique_name: &str) -> Vec<(i64, String, String)> {
    let mut rows = Vec::new();
    let mut push = |id: i64, key: String, name: String| {
        rows.push((id, key, name));
    };
    // Same name, two distinct stable IDs.
    push(base_id + 1, "dup-1".to_string(), "dup_symbol".to_string());
    push(base_id + 2, "dup-2".to_string(), "dup_symbol".to_string());
    // Unicode NFC/NFD and 1-char/3-byte UTF-8.
    push(base_id + 3, "nfc".to_string(), "caf\u{e9}".to_string());
    push(base_id + 4, "nfd".to_string(), "cafe\u{301}".to_string());
    push(base_id + 5, "zh".to_string(), "\u{4e2d}_symbol".to_string());
    push(base_id + 6, "unique".to_string(), unique_name.to_string());
    // 2-byte short query truncated at K+1.
    for index in 0..21 {
        push(
            base_id + 100 + index,
            format!("ab-{index:02}"),
            format!("ab_short_{index:02}"),
        );
    }
    // 5-byte long query truncated at K+1.
    for index in 0..21 {
        push(
            base_id + 200 + index,
            format!("match-{index:02}"),
            format!("match_long_{index:02}"),
        );
    }
    // Long-query dense false candidates: all grams exist but literal `vwxyz`
    // does not -> #113 total postings-read partial with empty entries.
    for index in 0..600 {
        push(
            base_id + 1000 + index,
            format!("dense-{index:04}"),
            format!("vwx_wxy_xyz_{index:04}"),
        );
    }
    // >4096 sorted rows without `zq` -> #108 short budget exhausted empty.
    for index in 0..4200 {
        push(
            base_id + 5000 + index,
            format!("noise-{index:04}"),
            format!("zz_noise_{index:04}"),
        );
    }
    rows
}

fn build_generation(repo: &Path, index: &Path, content: &str) -> String {
    fs::write(repo.join("a.c"), content).unwrap();
    run_git(repo, &["add", "-A"]);
    run_git(repo, &["commit", "-q", "-m", "generation"]);
    build_index(&IndexOptions::new(repo, index)).unwrap();
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn router_boundaries_identity_exclusive_routing_and_no_cross_calls_on_two_real_generations() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    init_git_repo(&repo);
    let gen_a = build_generation(&repo, &index, "int alpha_git_symbol(void) { return 1; }\n");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let gen_b = build_generation(&repo, &index, "int beta_git_symbol(void) { return 2; }\n");
    assert_ne!(gen_a, gen_b);
    let db_a = index.join("generations").join(&gen_a).join("index.sqlite");
    let db_b = index.join("generations").join(&gen_b).join("index.sqlite");
    insert_symbols(&db_a, &generation_symbols(90_000, "alpha_unique_long"));
    insert_symbols(&db_b, &generation_symbols(93_000, "beta_unique_long"));

    let router_a = OfflineSubstringRouter::open_generation(&index, &gen_a).unwrap();
    let router_b = OfflineSubstringRouter::open_generation(&index, &gen_b).unwrap();
    assert_eq!(router_a.snapshot_id(), gen_a);
    assert_eq!(router_b.snapshot_id(), gen_b);
    assert_eq!(router_a.baseline_snapshot_id(), gen_a);
    assert_eq!(router_a.prototype_snapshot_id(), gen_a);
    assert_eq!(router_b.baseline_snapshot_id(), gen_b);
    assert_eq!(router_b.prototype_snapshot_id(), gen_b);
    assert_eq!(router_a.backend_call_counts(), (0, 0));
    assert_eq!(router_b.backend_call_counts(), (0, 0));
    assert_eq!(
        router_a.database_path(),
        fs::canonicalize(&db_a).unwrap().display().to_string()
    );
    assert_eq!(
        router_b.database_path(),
        fs::canonicalize(&db_b).unwrap().display().to_string()
    );
    assert_ne!(
        router_a.binding().symbol_table_fingerprint,
        router_b.binding().symbol_table_fingerprint
    );

    // Direct independent backend instances for itemwise equality checks.
    let direct_108_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let direct_113_a = OfflineTrigramIndex::open_generation(&index, &gen_a).unwrap();
    let direct_108_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let direct_113_b = OfflineTrigramIndex::open_generation(&index, &gen_b).unwrap();

    let cases: [(&str, OfflineSubstringBackend); 10] = [
        ("ab", OfflineSubstringBackend::Baseline108Short),
        ("du", OfflineSubstringBackend::Baseline108Short),
        ("\u{e9}", OfflineSubstringBackend::Baseline108Short),
        ("zq", OfflineSubstringBackend::Baseline108Short),
        ("abc", OfflineSubstringBackend::Prototype113Long),
        ("\u{4e2d}", OfflineSubstringBackend::Prototype113Long),
        ("caf\u{e9}", OfflineSubstringBackend::Prototype113Long),
        ("cafe\u{301}", OfflineSubstringBackend::Prototype113Long),
        ("dup", OfflineSubstringBackend::Prototype113Long),
        ("match", OfflineSubstringBackend::Prototype113Long),
    ];

    for (router, pin, direct_108, direct_113) in [
        (&router_a, gen_a.as_str(), &direct_108_a, &direct_113_a),
        (&router_b, gen_b.as_str(), &direct_108_b, &direct_113_b),
    ] {
        let mut expected_short = 0usize;
        let mut expected_long = 0usize;
        for (query, expected_backend) in cases {
            let (short_before, long_before) = router.backend_call_counts();
            let result = router.query(pin, query).unwrap();
            let (short_after, long_after) = router.backend_call_counts();
            assert_eq!(result.snapshot_id, pin);
            assert_eq!(result.query, query);
            assert_eq!(result.backend, expected_backend, "{query:?}");
            match expected_backend {
                OfflineSubstringBackend::Baseline108Short => {
                    expected_short += 1;
                    assert_eq!(short_after - short_before, 1, "{query:?}");
                    assert_eq!(long_after - long_before, 0, "{query:?}");
                    assert!(result.prototype_113.is_none());
                    let routed_page = result.baseline_108.as_ref().expect("short page");
                    let direct_page = direct_108
                        .symbol_name_substring_top_k(pin, query, Some(20))
                        .unwrap();
                    assert_eq!(routed_page, &direct_page, "{query:?}");
                    assert_eq!(result.entries(), routed_page.entries.as_slice());
                    assert_eq!(result.outcome_str(), match routed_page.outcome {
                        xref_index::symbol_substring::SymbolSubstringOutcome::Complete => "complete",
                        xref_index::symbol_substring::SymbolSubstringOutcome::Truncated => "truncated",
                        xref_index::symbol_substring::SymbolSubstringOutcome::BudgetExhausted => "budget_exhausted",
                    });
                    assert!(result.partial_reason_str().is_none());
                }
                OfflineSubstringBackend::Prototype113Long => {
                    expected_long += 1;
                    assert_eq!(long_after - long_before, 1, "{query:?}");
                    assert_eq!(short_after - short_before, 0, "{query:?}");
                    assert!(result.baseline_108.is_none());
                    let routed_page = result.prototype_113.as_ref().expect("long page");
                    let direct_page = direct_113.query(pin, query).unwrap();
                    assert_eq!(routed_page, &direct_page, "{query:?}");
                    assert_eq!(result.entries(), routed_page.entries.as_slice());
                    assert_eq!(result.outcome_str(), routed_page.outcome.as_str());
                    assert_eq!(
                        result.partial_reason_str(),
                        routed_page.partial_reason.map(|reason| reason.as_str())
                    );
                }
            }
        }
        assert_eq!(
            router.backend_call_counts(),
            (expected_short, expected_long)
        );
    }

    // Specific boundary/complete/partial state expectations.
    let short_truncated = router_a.query(&gen_a, "ab").unwrap();
    assert_eq!(short_truncated.outcome_str(), "truncated");
    assert_eq!(short_truncated.entries().len(), 20);
    let short_budget_empty = router_a.query(&gen_a, "zq").unwrap();
    assert_eq!(short_budget_empty.outcome_str(), "budget_exhausted");
    assert!(short_budget_empty.entries().is_empty());
    let unicode_3_byte = router_a.query(&gen_a, "\u{4e2d}").unwrap();
    assert_eq!(
        unicode_3_byte.backend,
        OfflineSubstringBackend::Prototype113Long
    );
    assert_eq!(unicode_3_byte.outcome_str(), "complete");
    assert_eq!(unicode_3_byte.entries().len(), 1);
    assert_eq!(unicode_3_byte.entries()[0].name, "\u{4e2d}_symbol");
    let nfc = router_a.query(&gen_a, "caf\u{e9}").unwrap();
    let nfd = router_a.query(&gen_a, "cafe\u{301}").unwrap();
    assert_eq!(nfc.entries().len(), 1);
    assert_eq!(nfd.entries().len(), 1);
    assert_ne!(nfc.entries()[0].symbol_id, nfd.entries()[0].symbol_id);
    let long_truncated = router_a.query(&gen_a, "match_long").unwrap();
    assert_eq!(long_truncated.outcome_str(), "truncated");
    assert_eq!(long_truncated.entries().len(), 20);
    let long_partial = router_a.query(&gen_a, "vwxyz").unwrap();
    assert_eq!(
        long_partial.backend,
        OfflineSubstringBackend::Prototype113Long
    );
    assert_eq!(long_partial.outcome_str(), "partial");
    assert_eq!(
        long_partial.partial_reason_str(),
        Some("postings_budget_exhausted")
    );
    assert!(long_partial.entries().is_empty());

    // Same-name IDs and A/B isolation.
    let dup_a = router_a.query(&gen_a, "dup").unwrap();
    assert_eq!(
        dup_a
            .entries()
            .iter()
            .map(|e| e.symbol_id)
            .collect::<Vec<_>>(),
        vec![90_001, 90_002]
    );
    let dup_b = router_b.query(&gen_b, "dup").unwrap();
    assert_eq!(
        dup_b
            .entries()
            .iter()
            .map(|e| e.symbol_id)
            .collect::<Vec<_>>(),
        vec![93_001, 93_002]
    );
    assert_eq!(
        router_a
            .query(&gen_a, "alpha_unique_long")
            .unwrap()
            .entries()
            .len(),
        1
    );
    assert!(router_a
        .query(&gen_a, "beta_unique_long")
        .unwrap()
        .entries()
        .is_empty());
    assert_eq!(
        router_b
            .query(&gen_b, "beta_unique_long")
            .unwrap()
            .entries()
            .len(),
        1
    );
    assert!(router_b
        .query(&gen_b, "alpha_unique_long")
        .unwrap()
        .entries()
        .is_empty());

    // Wrong pin and invalid input never call either backend or retry.
    let counts_a = router_a.backend_call_counts();
    for wrong_pin in ["", "wrong-pin", gen_b.as_str()] {
        match router_a.query(wrong_pin, "ab") {
            Err(OfflineSubstringRouteError::SnapshotMismatch { requested, loaded }) => {
                assert_eq!(requested, wrong_pin);
                assert_eq!(loaded, gen_a);
            }
            other => panic!("expected typed SnapshotMismatch for {wrong_pin:?}, got {other:?}"),
        }
    }
    let overlong = "x".repeat(4097);
    for (query, expected_message) in [
        ("", "symbol name substring must not be empty".to_string()),
        (
            "a\0b",
            "symbol name substring must not contain NUL".to_string(),
        ),
        (
            overlong.as_str(),
            "symbol name substring exceeds 4096 bytes".to_string(),
        ),
    ] {
        match router_a.query(&gen_a, query) {
            Err(OfflineSubstringRouteError::InvalidSubstring { message }) => {
                assert_eq!(message, expected_message);
            }
            other => panic!("expected InvalidSubstring for {query:?}, got {other:?}"),
        }
    }
    assert_eq!(router_a.backend_call_counts(), counts_a);
}

fn generation_sqlite_side_files(index: &Path, generation: &str) -> Vec<String> {
    let generation_dir = index.join("generations").join(generation);
    let mut names: Vec<String> = fs::read_dir(&generation_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| {
            name == "index.sqlite-wal"
                || name == "index.sqlite-shm"
                || name == "index.sqlite-journal"
        })
        .collect();
    names.sort();
    names
}

fn build_small_generation(repo: &Path, index: &Path) -> String {
    init_git_repo(repo);
    let generation = build_generation(repo, index, "int alpha_git_symbol(void) { return 1; }\n");
    let db = index
        .join("generations")
        .join(&generation)
        .join("index.sqlite");
    insert_symbols(&db, &generation_symbols(80_000, "alpha_unique_long"));
    for side in [
        "index.sqlite-wal",
        "index.sqlite-shm",
        "index.sqlite-journal",
    ] {
        let _ = fs::remove_file(index.join("generations").join(&generation).join(side));
    }
    assert!(
        generation_sqlite_side_files(index, &generation).is_empty(),
        "fixture generation must have no pre-existing SQLite side files"
    );
    generation
}

#[test]
fn router_and_baseline_reader_keep_writable_generation_free_of_wal_or_shm_while_open() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    let generation = build_small_generation(&repo, &index);

    let router = OfflineSubstringRouter::open_generation(&index, &generation).unwrap();
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());
    let short = router.query(&generation, "ab").unwrap();
    assert_eq!(short.backend, OfflineSubstringBackend::Baseline108Short);
    assert_eq!(short.outcome_str(), "truncated");
    let long = router.query(&generation, "dup").unwrap();
    assert_eq!(long.backend, OfflineSubstringBackend::Prototype113Long);
    assert_eq!(long.entries().len(), 2);
    // Neither connection wrote WAL/SHM while the router stayed alive.
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());

    let reader = OfflineBaseline108Reader::open_generation(&index, &generation).unwrap();
    let reader_page = reader
        .symbol_name_substring_top_k(&generation, "match_long", Some(20))
        .unwrap();
    assert_eq!(reader_page.entries.len(), 20);
    assert_eq!(
        reader_page.outcome,
        xref_index::symbol_substring::SymbolSubstringOutcome::Truncated
    );
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());
    drop(reader);
    drop(router);
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());
}

#[cfg(unix)]
#[test]
fn router_both_branches_work_on_readonly_generation_without_wal_shm_and_match_original() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreMode {
        path: std::path::PathBuf,
        mode: u32,
    }
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    let generation = build_small_generation(&repo, &index);
    let generation_dir = index.join("generations").join(&generation);

    // Capture expected original #108 and #113 pages while the tree is still
    // writable; drop both handles and remove any transient side files so the
    // read-only acceptance fixture has no pre-existing WAL/SHM.
    let expected_short = {
        let direct_108 = Searcher::open_generation(Path::new(""), &index, &generation).unwrap();
        direct_108
            .symbol_name_substring_top_k(&generation, "ab", Some(20))
            .unwrap()
    };
    let expected_long = {
        let direct_113 = OfflineTrigramIndex::open_generation(&index, &generation).unwrap();
        direct_113.query(&generation, "dup").unwrap()
    };
    for side in ["index.sqlite-wal", "index.sqlite-shm"] {
        let _ = fs::remove_file(generation_dir.join(side));
    }
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());

    let original_mode = fs::metadata(&generation_dir).unwrap().permissions().mode() & 0o7777;
    let _restore = RestoreMode {
        path: generation_dir.clone(),
        mode: original_mode,
    };
    fs::set_permissions(&generation_dir, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(
        fs::write(generation_dir.join("write-probe"), b"x").is_err(),
        "generation directory must actually be read-only"
    );

    let router = OfflineSubstringRouter::open_generation(&index, &generation).unwrap();
    let short = router.query(&generation, "ab").unwrap();
    assert_eq!(short.backend, OfflineSubstringBackend::Baseline108Short);
    assert_eq!(short.baseline_108.as_ref().unwrap(), &expected_short);
    let long = router.query(&generation, "dup").unwrap();
    assert_eq!(long.backend, OfflineSubstringBackend::Prototype113Long);
    assert_eq!(long.prototype_113.as_ref().unwrap(), &expected_long);
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());

    // The #108 comparison probe reader also opens/queries the read-only tree
    // through the same immutable connection and matches the original page.
    let reader = OfflineBaseline108Reader::open_generation(&index, &generation).unwrap();
    assert_eq!(
        reader
            .symbol_name_substring_top_k(&generation, "ab", Some(20))
            .unwrap(),
        expected_short
    );
    assert!(generation_sqlite_side_files(&index, &generation).is_empty());
}
