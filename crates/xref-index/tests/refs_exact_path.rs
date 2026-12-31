//! Exact-path reference filtering (library-level).

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
use xref_index::store::{
    FileInsert, RefOccurrenceCursor, RefPathCursor, RefPathQueryError, Resolution, Store,
    STATUS_RESOLVED,
};

fn add_file(s: &mut Store, path: &str, doc_id: u32) -> i64 {
    s.insert_file(&FileInsert {
        doc_id,
        path,
        repo: None,
        lang: "c",
        size: 64,
        mtime: 1,
        hash: "h",
        is_ascii: true,
        content_pack: "gen-1",
        content_offset: 0,
        content_length: 64,
    })
    .unwrap()
}

fn add_symbol(s: &mut Store, key: &str, name: &str) -> i64 {
    s.upsert_symbol(
        "l1", key, None, "c", name, "function", None, None, None, None, false, "l1",
    )
    .unwrap()
}

fn add_occ(
    s: &mut Store,
    file_id: i64,
    start: u32,
    end: u32,
    origin: &str,
    target: Option<i64>,
    name: &str,
) -> i64 {
    let rid = s
        .insert_ref(
            file_id,
            start,
            end,
            start / 2 + 1,
            1,
            end / 2 + 1,
            2,
            name,
            "function",
            None,
            if target.is_some() {
                STATUS_RESOLVED
            } else {
                "unresolved"
            },
        )
        .unwrap();
    s.conn()
        .execute(
            "UPDATE refs SET origin=?1 WHERE id=?2",
            rusqlite::params![origin, rid],
        )
        .unwrap();
    if let Some(target_id) = target {
        s.apply_resolutions(&[Resolution {
            ref_id: rid,
            symbol_id: target_id,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
    }
    rid
}

fn collect_path_pages(
    ro: &Store,
    snapshot: &str,
    symbol_id: i64,
    origin: Option<&str>,
    path: &str,
    page_size: usize,
) -> Vec<xref_index::store::XrefLocation> {
    let mut all = Vec::new();
    let mut page = ro
        .refs_for_symbol_page_with_exact_path(snapshot, symbol_id, page_size, 0, origin, path)
        .unwrap();
    let mut guard = 0usize;
    loop {
        guard += 1;
        assert!(guard < 200, "pagination must terminate");
        assert_eq!(
            page.algorithm,
            "sqlite_ref_occurrence_keys_exact_path_pk_seek"
        );
        assert_eq!(page.snapshot_id, snapshot);
        assert_eq!(page.symbol_id, symbol_id);
        assert_eq!(page.origin.as_deref(), origin);
        assert_eq!(page.path, path);
        assert_eq!(page.limit, page_size);
        assert!(!page.budget_reached);
        assert!(!page.partial);
        assert!(
            page.posting_rows_fetched <= page_size.saturating_add(1) * 2,
            "posting fetch must be page bounded: {}",
            page.posting_rows_fetched
        );
        if !page.locations.is_empty() {
            assert!(page.sqlite_vm_steps > 0, "VM steps must be measured");
        }
        let next = page.next_cursor.clone();
        all.extend(page.locations);
        match next {
            None => {
                assert!(page.terminal, "no cursor must mean terminal");
                break;
            }
            Some(cursor) => {
                assert!(!page.terminal, "cursor must imply continuation");
                assert_eq!(cursor.snapshot_id, snapshot);
                assert_eq!(cursor.symbol_id, symbol_id);
                assert_eq!(cursor.origin.as_deref(), origin);
                assert_eq!(cursor.path, path);
                page = ro
                    .refs_for_symbol_page_after_with_exact_path(
                        snapshot, symbol_id, page_size, origin, path, &cursor,
                    )
                    .unwrap();
            }
        }
    }
    all
}

fn full_unfiltered_path_filtered(
    ro: &Store,
    symbol_id: i64,
    origin: Option<&str>,
    path: &str,
) -> Vec<xref_index::store::XrefLocation> {
    let mut all = Vec::new();
    let mut cursor: Option<RefOccurrenceCursor> = None;
    loop {
        let page = match &cursor {
            None => ro
                .refs_for_symbol_page_with_origin(symbol_id, 500, 0, origin)
                .unwrap(),
            Some(cursor) => ro
                .refs_for_symbol_page_after(symbol_id, 500, origin, cursor)
                .unwrap(),
        };
        assert!(!page.budget_reached);
        all.extend(
            page.locations
                .iter()
                .filter(|loc| loc.path == path)
                .cloned(),
        );
        if page.locations.len() < 500 {
            break;
        }
        let last = page.locations.last().unwrap();
        cursor = Some(RefOccurrenceCursor {
            path: last.path.clone(),
            start_byte: last.start_byte,
            end_byte: last.end_byte,
        });
    }
    all
}

fn assert_same_locations(
    actual: &[xref_index::store::XrefLocation],
    expected: &[xref_index::store::XrefLocation],
) {
    assert_eq!(
        format!("{actual:?}"),
        format!("{expected:?}"),
        "exact-path result must match unfiltered filtered oracle field by field"
    );
}

fn build_oracle_store() -> (tempfile::TempDir, std::path::PathBuf, Store, i64) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("exact.db");
    let mut s = Store::create(&db).unwrap();
    s.set_meta("generation", "gen-exact").unwrap();
    let f_a = add_file(&mut s, "src/a.c", 0);
    let f_bak = add_file(&mut s, "src/a.c.bak", 1);
    let f_nfc = add_file(&mut s, "src/caf\u{00e9}.c", 2);
    let f_nfd = add_file(&mut s, "src/cafe\u{0301}.c", 3);
    let f_weird = add_file(&mut s, "src/with space+100%.c", 4);
    let f_d1 = add_file(&mut s, "dir1/same.c", 5);
    let f_d2 = add_file(&mut s, "dir2/same.c", 6);
    let f_scip = add_file(&mut s, "src/scip.c", 7);
    let f_covered_l1 = add_file(&mut s, "src/covered_l1.c", 8);
    let f_fallback = add_file(&mut s, "src/l1_fallback.c", 9);
    let f_only_b = add_file(&mut s, "src/only_b.c", 10);
    let f_untargeted = add_file(&mut s, "src/untargeted_only.c", 11);

    let l1 = add_symbol(&mut s, "l1::a", "a");
    let scip = s
        .upsert_symbol(
            "scip",
            "scip|test|a",
            Some("cxx . a.c/ a#"),
            "c",
            "a",
            "function",
            None,
            None,
            None,
            None,
            false,
            "scip:test",
        )
        .unwrap();
    s.insert_symbol_location(l1, f_a, 0, 1, 1, 1, 1, 2, "definition")
        .unwrap();
    s.insert_symbol_location(scip, f_a, 0, 1, 1, 1, 1, 2, "definition")
        .unwrap();

    // a.c: multiple occurrences (l1, A origin, direct scip target) + alias.
    add_occ(&mut s, f_a, 10, 11, "l1", Some(l1), "a");
    add_occ(&mut s, f_a, 20, 21, "ctx-a", Some(l1), "a");
    add_occ(&mut s, f_a, 30, 31, "l1", Some(scip), "a");
    // Same-prefix different file.
    add_occ(&mut s, f_bak, 10, 11, "l1", Some(l1), "a");
    // NFC / NFD distinct paths.
    add_occ(&mut s, f_nfc, 12, 13, "ctx-b", Some(scip), "a");
    add_occ(&mut s, f_nfd, 14, 15, "ctx-b", Some(scip), "a");
    // Literal space / + / %.
    add_occ(&mut s, f_weird, 16, 17, "ctx-a", Some(l1), "a");
    // Same basename in different directories.
    add_occ(&mut s, f_d1, 18, 19, "l1", Some(l1), "a");
    add_occ(&mut s, f_d2, 18, 19, "l1", Some(l1), "a");
    // Overlapping A targeted + B untargeted evidence on same occurrence.
    s.set_coverage(f_scip, "ctx-a", "covered").unwrap();
    s.set_coverage(f_scip, "ctx-b", "covered").unwrap();
    add_occ(&mut s, f_scip, 22, 23, "ctx-a", Some(scip), "a");
    add_occ(&mut s, f_scip, 22, 23, "ctx-b", None, "a");
    // Covered L1 file: hidden for A/default, visible as fallback for B/unknown.
    s.set_coverage(f_covered_l1, "ctx-a", "covered").unwrap();
    add_occ(&mut s, f_covered_l1, 24, 25, "l1", Some(l1), "a");
    // L1 fallback for A (covered only by B), hidden for B/default.
    s.set_coverage(f_fallback, "ctx-b", "covered").unwrap();
    add_occ(&mut s, f_fallback, 26, 27, "l1", Some(l1), "a");
    // Explicit B producer on B-covered file.
    s.set_coverage(f_only_b, "ctx-b", "covered").unwrap();
    add_occ(&mut s, f_only_b, 28, 29, "ctx-b", Some(l1), "a");
    // Untargeted-only ref yields no occurrence posting.
    add_occ(&mut s, f_untargeted, 30, 31, "l1", None, "a");

    s.rebuild_ref_occurrence_keys().unwrap();
    (dir, db, s, l1)
}

#[test]
fn exact_path_matches_unfiltered_all_origins_weird_paths_prefix_and_pages() {
    let (_dir, db, s, l1) = build_oracle_store();
    let ro = Store::open(&db).unwrap();
    assert!(ro.is_read_only());
    let paths = [
        "src/a.c",
        "src/a.c.bak",
        "src/caf\u{00e9}.c",
        "src/cafe\u{0301}.c",
        "src/with space+100%.c",
        "dir1/same.c",
        "dir2/same.c",
        "src/scip.c",
        "src/covered_l1.c",
        "src/l1_fallback.c",
        "src/only_b.c",
        "src/untargeted_only.c",
        "src/does-not-exist.c",
        "src/a",
    ];
    let origins: [Option<&str>; 6] = [
        None,
        Some("ctx-a"),
        Some("ctx-b"),
        Some("l1"),
        Some("unknown-ctx"),
        Some(""),
    ];
    for origin in origins {
        for path in paths {
            let expected = full_unfiltered_path_filtered(&ro, l1, origin, path);
            for page_size in [1usize, 2, 5, 10] {
                let actual = collect_path_pages(&ro, "gen-exact", l1, origin, path, page_size);
                assert_same_locations(&actual, &expected);
                let unique: HashSet<(String, u32, u32)> = actual
                    .iter()
                    .map(|loc| (loc.path.clone(), loc.start_byte, loc.end_byte))
                    .collect();
                assert_eq!(unique.len(), actual.len(), "no duplicate occurrences");
            }
        }
    }

    // Prefix, NFC/NFD and directory isolation are literal, not prefix/normalized.
    let nfc = ro
        .refs_for_symbol_page_with_exact_path(
            "gen-exact",
            l1,
            10,
            0,
            Some("ctx-b"),
            "src/caf\u{00e9}.c",
        )
        .unwrap();
    let nfd = ro
        .refs_for_symbol_page_with_exact_path(
            "gen-exact",
            l1,
            10,
            0,
            Some("ctx-b"),
            "src/cafe\u{0301}.c",
        )
        .unwrap();
    assert_eq!(nfc.len(), 1);
    assert_eq!(nfd.len(), 1);
    assert_eq!(nfc[0].path, "src/caf\u{00e9}.c");
    assert_eq!(nfd[0].path, "src/cafe\u{0301}.c");
    assert_ne!(nfc[0].start_byte, nfd[0].start_byte);
    assert!(ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, "src/a")
        .unwrap()
        .is_empty());

    // Alias / overlapping evidence retained by exact-path expansion.
    let a_default = ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, "src/a.c")
        .unwrap();
    assert_eq!(a_default.locations.len(), 3);
    assert!(a_default.locations.iter().any(|loc| {
        loc.evidence
            .iter()
            .any(|ev| ev.via_alias && ev.target_symbol_id != l1)
    }));
    let overlap = ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, "src/scip.c")
        .unwrap();
    assert_eq!(overlap.locations.len(), 1);
    assert!(overlap.locations[0]
        .untargeted_origins
        .contains(&"ctx-b".to_string()));

    // L1 fallback: A sees B-covered l1, B/unknown sees A-covered l1, default hides both.
    let fallback_a = ro
        .refs_for_symbol_page_with_exact_path(
            "gen-exact",
            l1,
            10,
            0,
            Some("ctx-a"),
            "src/l1_fallback.c",
        )
        .unwrap();
    assert_eq!(fallback_a.len(), 1);
    assert_eq!(fallback_a[0].origins, vec!["l1"]);
    let fallback_b = ro
        .refs_for_symbol_page_with_exact_path(
            "gen-exact",
            l1,
            10,
            0,
            Some("ctx-b"),
            "src/covered_l1.c",
        )
        .unwrap();
    assert_eq!(fallback_b.len(), 1);
    let unknown = ro
        .refs_for_symbol_page_with_exact_path(
            "gen-exact",
            l1,
            10,
            0,
            Some("unknown-ctx"),
            "src/covered_l1.c",
        )
        .unwrap();
    assert_same_locations(&unknown.locations, &fallback_b.locations);
    assert!(ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, "src/covered_l1.c")
        .unwrap()
        .is_empty());
    assert!(ro
        .refs_for_symbol_page_with_exact_path(
            "gen-exact",
            l1,
            10,
            0,
            Some("ctx-a"),
            "src/covered_l1.c"
        )
        .unwrap()
        .is_empty());

    // Offset + keyset continuation remains consistent and terminal/no-hit distinct.
    let first = ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 1, 1, None, "src/a.c")
        .unwrap();
    assert_eq!(first.len(), 1);
    assert!(!first.terminal);
    assert!(first.next_cursor.is_some());
    let cursor = first.next_cursor.clone().unwrap();
    let second = ro
        .refs_for_symbol_page_after_with_exact_path("gen-exact", l1, 1, None, "src/a.c", &cursor)
        .unwrap();
    assert_eq!(second.len(), 1);
    assert!(second.terminal);
    assert!(second.next_cursor.is_none());
    let beyond = ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 1, 99, None, "src/a.c")
        .unwrap();
    assert!(beyond.is_empty());
    assert!(beyond.terminal);
    assert!(!beyond.partial);
    assert!(!beyond.budget_reached);
    assert!(beyond.next_cursor.is_none());
    let no_hit = ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, "src/does-not-exist.c")
        .unwrap();
    assert!(no_hit.is_empty());
    assert!(no_hit.terminal);
    assert!(!no_hit.partial);
    assert!(!no_hit.budget_reached);
    assert!(no_hit.next_cursor.is_none());
    assert_eq!(no_hit.posting_rows_fetched, 0);
    assert_eq!(no_hit.ref_rows_scanned, 0);
    assert_eq!(no_hit.target_rows_scanned, 0);
    assert_eq!(no_hit.evidence_tuples_scanned, 0);

    // Mutable store always rejects exact-path queries (no write path).
    let err = s
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, "src/a.c")
        .unwrap_err();
    assert_eq!(err, RefPathQueryError::MutableStoreUnavailable);
    assert!(!s.is_read_only());
}

#[test]
fn exact_path_cursor_binding_and_input_validation_are_typed_errors() {
    let (_dir, db, _s, l1) = build_oracle_store();
    let ro = Store::open(&db).unwrap();
    let page = ro
        .refs_for_symbol_page_with_exact_path("gen-exact", l1, 1, 0, None, "src/a.c")
        .unwrap();
    let cursor = page.next_cursor.clone().expect("two+ occurrences");
    assert_eq!(cursor.snapshot_id, "gen-exact");
    assert_eq!(cursor.symbol_id, l1);
    assert_eq!(cursor.origin, None);
    assert_eq!(cursor.path, "src/a.c");

    assert!(matches!(
        ro.refs_for_symbol_page_with_exact_path("wrong-pin", l1, 10, 0, None, "src/a.c"),
        Err(RefPathQueryError::SnapshotMismatch { .. })
    ));
    for (label, bad) in [
        (
            "snapshot",
            RefPathCursor {
                snapshot_id: "other-gen".into(),
                ..cursor.clone()
            },
        ),
        (
            "symbol",
            RefPathCursor {
                symbol_id: l1 + 1,
                ..cursor.clone()
            },
        ),
        (
            "origin",
            RefPathCursor {
                origin: Some("ctx-a".into()),
                ..cursor.clone()
            },
        ),
        (
            "path",
            RefPathCursor {
                path: "src/a.c.bak".into(),
                ..cursor.clone()
            },
        ),
    ] {
        let err = ro
            .refs_for_symbol_page_after_with_exact_path("gen-exact", l1, 10, None, "src/a.c", &bad)
            .unwrap_err();
        match err {
            RefPathQueryError::CursorConditionMismatch { condition, .. } => {
                assert_eq!(condition, label);
            }
            other => panic!("expected cursor mismatch for {label}, got {other:?}"),
        }
    }
    let origin_cursor = RefPathCursor {
        origin: Some("ctx-a".into()),
        ..cursor.clone()
    };
    assert!(matches!(
        ro.refs_for_symbol_page_after_with_exact_path(
            "gen-exact",
            l1,
            10,
            Some("ctx-b"),
            "src/a.c",
            &origin_cursor
        ),
        Err(RefPathQueryError::CursorConditionMismatch {
            condition: "origin",
            ..
        })
    ));
    // Cursor from another path is rejected even when requesting another valid path.
    assert!(matches!(
        ro.refs_for_symbol_page_after_with_exact_path(
            "gen-exact",
            l1,
            10,
            None,
            "src/a.c.bak",
            &cursor
        ),
        Err(RefPathQueryError::CursorConditionMismatch {
            condition: "path",
            ..
        })
    ));

    for bad_path in [
        "",
        "/abs/path.c",
        "../escape.c",
        "a/../b.c",
        "a//b.c",
        "a\\b.c",
        "C:drive.c",
        "a\u{0001}.c",
    ] {
        assert!(
            matches!(
                ro.refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 0, None, bad_path),
                Err(RefPathQueryError::InvalidPath { .. })
            ),
            "path {bad_path:?} must be rejected"
        );
    }
    assert!(matches!(
        ro.refs_for_symbol_page_with_exact_path("gen-exact", l1, 0, 0, None, "src/a.c"),
        Err(RefPathQueryError::InvalidLimit { limit: 0, .. })
    ));
    assert!(matches!(
        ro.refs_for_symbol_page_with_exact_path("gen-exact", l1, 1001, 0, None, "src/a.c"),
        Err(RefPathQueryError::InvalidLimit { .. })
    ));
    assert!(matches!(
        ro.refs_for_symbol_page_with_exact_path("gen-exact", l1, 10, 10001, None, "src/a.c"),
        Err(RefPathQueryError::InvalidOffset { offset: 10001, .. })
    ));
}

#[test]
fn exact_path_legacy_missing_postings_typed_unavailable_without_write_or_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy.db");
    let mut s = Store::create(&db).unwrap();
    s.set_meta("generation", "gen-legacy").unwrap();
    let fid = add_file(&mut s, "src/a.c", 0);
    let a = add_symbol(&mut s, "l1::a", "a");
    add_occ(&mut s, fid, 10, 11, "l1", Some(a), "a");
    let ro = Store::open(&db).unwrap();
    let default_err = ro
        .refs_for_symbol_page_with_exact_path("gen-legacy", a, 10, 0, None, "src/a.c")
        .unwrap_err();
    assert!(matches!(
        default_err,
        RefPathQueryError::PostingsUnavailable {
            required: "ref_occurrence_keys",
            ..
        }
    ));
    assert!(default_err.to_string().contains("rebuild"));
    let origin_err = ro
        .refs_for_symbol_page_with_exact_path("gen-legacy", a, 10, 0, Some("ctx-a"), "src/a.c")
        .unwrap_err();
    assert!(matches!(
        origin_err,
        RefPathQueryError::PostingsUnavailable {
            required: "ref_origin_occurrence_keys",
            ..
        }
    ));
    assert!(ro.get_meta("ref_occurrence_keys").unwrap().is_none());
    assert!(ro.get_meta("ref_origin_occurrence_keys").unwrap().is_none());
    let table_count: i64 = ro
        .conn()
        .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(table_count, 0, "typed unavailable must not build postings");
    // Existing unfiltered path behavior is preserved (bounded fallback works).
    let legacy_page = ro.refs_for_symbol_page(a, 10, 0).unwrap();
    assert_eq!(legacy_page.len(), 1);
    drop(ro);

    // Missing generation metadata is a typed snapshot-unavailable error.
    let no_gen_dir = tempfile::tempdir().unwrap();
    let no_gen_db = no_gen_dir.path().join("nogenn.db");
    let _no_gen = Store::create(&no_gen_db).unwrap();
    let no_gen_ro = Store::open(&no_gen_db).unwrap();
    assert!(matches!(
        no_gen_ro.refs_for_symbol_page_with_exact_path("x", 1, 10, 0, None, "a.c"),
        Err(RefPathQueryError::SnapshotUnavailable)
    ));

    // Once postings exist, default works; dropping only the origin table makes
    // explicit-origin queries typed unavailable while default stays available.
    let mut s = Store::open_rw(&db).unwrap();
    s.rebuild_ref_occurrence_keys().unwrap();
    drop(s);
    let ro = Store::open(&db).unwrap();
    assert_eq!(
        ro.refs_for_symbol_page_with_exact_path("gen-legacy", a, 10, 0, None, "src/a.c")
            .unwrap()
            .len(),
        1
    );
    let rw = Store::open_rw(&db).unwrap();
    rw.conn()
        .execute(
            "DELETE FROM meta WHERE key='ref_origin_occurrence_keys'",
            [],
        )
        .unwrap();
    rw.conn()
        .execute("DROP TABLE ref_origin_occurrence_keys", [])
        .unwrap();
    drop(rw);
    let ro2 = Store::open(&db).unwrap();
    assert!(matches!(
        ro2.refs_for_symbol_page_with_exact_path("gen-legacy", a, 10, 0, Some("ctx-a"), "src/a.c"),
        Err(RefPathQueryError::PostingsUnavailable {
            required: "ref_origin_occurrence_keys",
            ..
        })
    ));
    assert_eq!(
        ro2.refs_for_symbol_page_with_exact_path("gen-legacy", a, 10, 0, None, "src/a.c")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn exact_path_pages_preserve_occurrence_partial_and_page_budget() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("dense.db");
    let mut s = Store::create(&db).unwrap();
    s.set_meta("generation", "gen-dense").unwrap();
    let target = add_file(&mut s, "src/dense.c", 0);
    let other = add_file(&mut s, "src/other.c", 1);
    let a = add_symbol(&mut s, "l1::a", "a");
    s.conn()
        .execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<6000)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic'
             FROM n",
            [],
        )
        .unwrap();
    s.conn()
        .execute(
            "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<9)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT ?1, x*10, x*10+1, x+1, 1, x+1, 2,
                    'a', 'function', 'resolved', 'ctx-a' FROM n",
            rusqlite::params![target],
        )
        .unwrap();
    s.conn()
        .execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT r.id, ?1, 0, 'l1', 'heuristic'
             FROM refs r WHERE r.file_id=?2",
            rusqlite::params![a, target],
        )
        .unwrap();
    s.conn()
        .execute(
            "WITH t AS (
               SELECT r.id AS rid, s.id AS sid,
                      ROW_NUMBER() OVER (PARTITION BY r.id ORDER BY s.id) AS rn
               FROM refs r
               JOIN symbols s ON s.scheme='scip' AND s.key LIKE 'ev-%'
               WHERE r.file_id=?1
             )
             INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT rid, sid, 1, 'l1', 'heuristic' FROM t WHERE rn<=511",
            rusqlite::params![target],
        )
        .unwrap();
    // Another path must not be fetched or expanded.
    let other_ref = add_occ(&mut s, other, 1, 2, "ctx-a", Some(a), "a");
    let _ = other_ref;
    s.rebuild_ref_occurrence_keys().unwrap();
    let ro = Store::open(&db).unwrap();

    // Unfiltered traversal is budget-cut and partial; exact path matches the
    // full unfiltered result filtered by exact path field by field.
    let mut expected = Vec::new();
    let mut unfiltered = ro.refs_for_symbol_page_with_origin(a, 10, 0, None).unwrap();
    assert!(unfiltered.budget_reached);
    assert_eq!(unfiltered.locations.len(), 8);
    assert!(unfiltered
        .locations
        .iter()
        .all(|loc| loc.evidence.len() == 512));
    loop {
        expected.extend(
            unfiltered
                .locations
                .iter()
                .filter(|loc| loc.path == "src/dense.c")
                .cloned(),
        );
        if !unfiltered.budget_reached {
            break;
        }
        let last = unfiltered.locations.last().unwrap();
        unfiltered = ro
            .refs_for_symbol_page_after(
                a,
                10,
                None,
                &RefOccurrenceCursor {
                    path: last.path.clone(),
                    start_byte: last.start_byte,
                    end_byte: last.end_byte,
                },
            )
            .unwrap();
    }
    assert_eq!(expected.len(), 10);
    let mut got = Vec::new();
    let page = ro
        .refs_for_symbol_page_with_exact_path("gen-dense", a, 10, 0, None, "src/dense.c")
        .unwrap();
    assert!(page.budget_reached);
    assert!(page.partial);
    assert!(!page.terminal);
    got.extend(page.locations.clone());
    let mut cursor = page.next_cursor.clone().unwrap();
    loop {
        let next = ro
            .refs_for_symbol_page_after_with_exact_path(
                "gen-dense",
                a,
                10,
                None,
                "src/dense.c",
                &cursor,
            )
            .unwrap();
        got.extend(next.locations.clone());
        if next.terminal {
            break;
        }
        cursor = next.next_cursor.clone().unwrap();
    }
    assert_same_locations(&got, &expected);

    // Single occurrence with >512 evidence targets is partial even when the
    // occurrence enumeration itself is terminal.
    let dir2 = tempfile::tempdir().unwrap();
    let db2 = dir2.path().join("one.db");
    let mut s2 = Store::create(&db2).unwrap();
    s2.set_meta("generation", "gen-one").unwrap();
    let fid = add_file(&mut s2, "src/one.c", 0);
    let sym = add_symbol(&mut s2, "l1::one", "one");
    s2.conn()
        .execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<600)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic'
             FROM n",
            [],
        )
        .unwrap();
    let rid = add_occ(&mut s2, fid, 4, 5, "ctx-a", Some(sym), "one");
    s2.conn()
        .execute(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT ?1, id, 1, 'ctx-a', 'heuristic'
             FROM symbols WHERE scheme='scip'",
            rusqlite::params![rid],
        )
        .unwrap();
    s2.rebuild_ref_occurrence_keys().unwrap();
    drop(s2);
    let ro2 = Store::open(&db2).unwrap();
    let page = ro2
        .refs_for_symbol_page_with_exact_path("gen-one", sym, 10, 0, None, "src/one.c")
        .unwrap();
    assert_eq!(page.locations.len(), 1);
    assert!(page.locations[0].evidence_partial);
    assert!(!page.locations[0].primary_is_final);
    assert!(page.partial);
    assert!(!page.budget_reached);
    assert!(page.terminal);
    assert!(page.next_cursor.is_none());
}

#[test]
fn exact_path_scale_10k_to_100k_non_target_postings_stay_flat_with_deep_target_pages() {
    fn measure(count: usize) -> (usize, usize, usize, usize, usize) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("scale.db");
        let mut s = Store::create(&db).unwrap();
        s.set_meta("generation", "gen-scale").unwrap();
        let fid = add_file(&mut s, "zzz/target.c", 0);
        let a = add_symbol(&mut s, "l1::scale", "scale");
        s.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
        {
            let mut ins_ref = s
                .conn()
                .prepare(
                    "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                       name,kind,resolution_status,origin)
                     VALUES(?1,?2,?3,?4,1,?5,2,'scale','function','resolved','l1')",
                )
                .unwrap();
            for index in 0..10_000u32 {
                ins_ref
                    .execute(rusqlite::params![
                        fid,
                        index * 2,
                        index * 2 + 1,
                        index + 1,
                        index + 1
                    ])
                    .unwrap();
            }
        }
        s.conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?1, 0, 'l1', 'heuristic' FROM refs WHERE file_id=?2",
                rusqlite::params![a, fid],
            )
            .unwrap();
        s.conn().execute_batch("COMMIT").unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        s.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
        for index in 0..count {
            let path = format!("aaa/non_target_{index:06}.c");
            s.conn()
                .execute(
                    "INSERT INTO ref_occurrence_keys(
                         symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
                     VALUES(?1,999,?2,1,2,1,1,1,2)",
                    rusqlite::params![a, path],
                )
                .unwrap();
            s.conn()
                .execute(
                    "INSERT INTO ref_origin_occurrence_keys(
                         origin,symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
                     VALUES('l1',?1,999,?2,1,2,1,1,1,2)",
                    rusqlite::params![a, path],
                )
                .unwrap();
        }
        s.conn().execute_batch("COMMIT").unwrap();
        drop(s);
        let ro = Store::open(&db).unwrap();
        let first = ro
            .refs_for_symbol_page_with_exact_path("gen-scale", a, 20, 0, None, "zzz/target.c")
            .unwrap();
        assert_eq!(first.locations.len(), 20);
        assert_eq!(first.locations[0].start_byte, 0);
        assert!(!first.terminal);
        assert_eq!(first.posting_rows_fetched, 21);
        assert!(first.sqlite_vm_steps > 0);
        let cursor = RefPathCursor {
            snapshot_id: "gen-scale".into(),
            symbol_id: a,
            origin: None,
            path: "zzz/target.c".into(),
            start_byte: 18_000,
            end_byte: 18_001,
        };
        let deep = ro
            .refs_for_symbol_page_after_with_exact_path(
                "gen-scale",
                a,
                20,
                None,
                "zzz/target.c",
                &cursor,
            )
            .unwrap();
        assert_eq!(deep.locations.len(), 20);
        assert_eq!(deep.locations[0].start_byte, 18_002);
        assert_eq!(deep.locations[19].start_byte, 18_040);
        assert_eq!(deep.posting_rows_fetched, 21);
        assert!(deep.sqlite_vm_steps > 0);
        let missing = ro
            .refs_for_symbol_page_with_exact_path("gen-scale", a, 20, 0, None, "zzz/missing.c")
            .unwrap();
        assert!(missing.is_empty());
        assert!(missing.terminal);
        assert_eq!(missing.posting_rows_fetched, 0);
        let origin_first = ro
            .refs_for_symbol_page_with_exact_path("gen-scale", a, 20, 0, Some("l1"), "zzz/target.c")
            .unwrap();
        assert_eq!(origin_first.locations.len(), 20);
        assert_eq!(origin_first.posting_rows_fetched, 21);
        assert!(origin_first.sqlite_vm_steps > 0);
        (
            first.sqlite_vm_steps,
            deep.sqlite_vm_steps,
            missing.sqlite_vm_steps,
            origin_first.sqlite_vm_steps,
            first.posting_rows_fetched,
        )
    }

    let small = measure(10_000);
    let large = measure(100_000);
    eprintln!(
        "[ref-exact-path] 10k={small:?} 100k={large:?} (first/deep/missing/origin_first/posting_rows)"
    );
    for (label, s, l) in [
        ("target first", small.0, large.0),
        ("deep target cursor", small.1, large.1),
        ("missing path", small.2, large.2),
        ("explicit origin first", small.3, large.3),
    ] {
        assert!(
            l <= s + 300,
            "{label}: 10k->100k non-target postings must not add linear VM steps: {s} -> {l}"
        );
        assert!(l < 5_000, "{label}: bounded VM steps expected, got {l}");
    }
    assert_eq!(small.4, large.4);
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

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

type ScipOcc = (u32, u32, u32, &'static str, u32);

fn scip_with_occurrences(root: &Path, docs: &[(&str, Vec<ScipOcc>)]) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};
    let documents = docs
        .iter()
        .map(|(relative, occurrences)| Document {
            relative_path: (*relative).into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: occurrences
                .iter()
                .map(|(line, start, end, symbol, roles)| Occurrence {
                    range: vec![*line as i32, *start as i32, *line as i32, *end as i32],
                    symbol: (*symbol).into(),
                    symbol_roles: *roles as i32,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })
        .collect();
    Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        ..Default::default()
    }
    .write_to_bytes()
    .unwrap()
}

#[test]
fn exact_path_real_git_two_origins_scip_oracle_and_rename_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    git(root.path(), &["config", "user.email", "exact@example.test"]);
    git(root.path(), &["config", "user.name", "Exact Test"]);
    git(root.path(), &["config", "core.autocrlf", "false"]);
    git(root.path(), &["config", "commit.gpgsign", "false"]);
    let source = "int foo(void) { return 0; }\nint bar(void) { foo(); foo(); return 1; }\n";
    write(root.path(), "src/a.c", source);
    write(root.path(), "src/a.c.bak", "int foo(void) { return 0; }\n");
    write(root.path(), "src/with space+100%.c", source);
    write(root.path(), "src/\u{4e2d}\u{6587}.c", source);
    write(root.path(), "src/caf\u{00e9}.c", source);
    write(root.path(), "src/cafe\u{0301}.c", source);
    write(root.path(), "dir1/same.c", source);
    write(root.path(), "dir2/same.c", source);
    write(root.path(), "src/l1_fallback.c", source);
    write(
        root.path(),
        "src/rename_old.c",
        "int old_fn(void) { return 0; }\n",
    );
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "commit A"]);
    let commit_a = git(root.path(), &["rev-parse", "HEAD"]);
    assert_eq!(commit_a.len(), 40);

    // Build generation A and publish it.
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();

    // Commit B renames one file and updates another.
    git(root.path(), &["mv", "src/rename_old.c", "src/rename_new.c"]);
    write(root.path(), "src/a.c", source);
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "commit B"]);
    let commit_b = git(root.path(), &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);

    // Rebuild a new fixed snapshot at commit B, then import two SCIP origins.
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    // Two SCIP origins: A owns a definition/reference occurrence in a.c;
    // B owns a second reference occurrence in a.c and definition in weird paths.
    let scip_a = root.path().join("origin-a.scip");
    fs::write(
        &scip_a,
        scip_with_occurrences(
            root.path(),
            &[
                (
                    "src/a.c",
                    vec![
                        (0, 4, 7, "cxx . src/a.c/ foo#", 1),
                        (1, 16, 19, "cxx . src/a.c/ foo#", 0),
                    ],
                ),
                (
                    "src/\u{4e2d}\u{6587}.c",
                    vec![(0, 4, 7, "cxx . src/a.c/ foo#", 0)],
                ),
            ],
        ),
    )
    .unwrap();
    let scip_b = root.path().join("origin-b.scip");
    fs::write(
        &scip_b,
        scip_with_occurrences(
            root.path(),
            &[
                ("src/a.c", vec![(1, 23, 26, "cxx . src/a.c/ foo#", 0)]),
                (
                    "src/with space+100%.c",
                    vec![(0, 4, 7, "cxx . src/a.c/ foo#", 0)],
                ),
            ],
        ),
    )
    .unwrap();
    let rep_a = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_a,
        origin: "ctx-a".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let rep_b = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_b,
        origin: "ctx-b".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    assert_ne!(rep_a.generation, rep_b.generation);
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let snapshot = searcher.snapshot_id().to_string();
    let store = searcher.store();
    let l1_symbol: i64 = store
        .conn()
        .query_row(
            "SELECT s.id FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE s.scheme='l1' AND s.name='foo' AND f.path='src/a.c'
             ORDER BY l.id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let l1_fallback_symbol: i64 = store
        .conn()
        .query_row(
            "SELECT s.id FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE s.scheme='l1' AND s.name='foo' AND f.path='src/l1_fallback.c'
             ORDER BY l.id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let scip_symbol: i64 = store
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND name LIKE '%foo#%' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Full row-by-row oracle: exact path matches unfiltered results filtered
    // by exact path for default and both explicit SCIP origins, for both the
    // L1 identity and overlapping SCIP identity.
    let paths = [
        "src/a.c",
        "src/a.c.bak",
        "src/with space+100%.c",
        "src/\u{4e2d}\u{6587}.c",
        "src/caf\u{00e9}.c",
        "src/cafe\u{0301}.c",
        "dir1/same.c",
        "dir2/same.c",
        "src/l1_fallback.c",
        "src/rename_old.c",
        "src/rename_new.c",
        "src/missing.c",
    ];
    for symbol in [l1_symbol, l1_fallback_symbol, scip_symbol] {
        for origin in [None, Some("ctx-a"), Some("ctx-b"), Some("l1")] {
            for path in paths {
                let expected: Vec<_> = {
                    let mut all = Vec::new();
                    let mut cursor: Option<RefOccurrenceCursor> = None;
                    loop {
                        let page = match &cursor {
                            None => store
                                .refs_for_symbol_page_with_origin(symbol, 500, 0, origin)
                                .unwrap(),
                            Some(cursor) => store
                                .refs_for_symbol_page_after(symbol, 500, origin, cursor)
                                .unwrap(),
                        };
                        all.extend(
                            page.locations
                                .iter()
                                .filter(|loc| loc.path == path)
                                .cloned(),
                        );
                        if page.locations.len() < 500 {
                            break;
                        }
                        let last = page.locations.last().unwrap();
                        cursor = Some(RefOccurrenceCursor {
                            path: last.path.clone(),
                            start_byte: last.start_byte,
                            end_byte: last.end_byte,
                        });
                    }
                    all
                };
                let actual = collect_path_pages(store, &snapshot, symbol, origin, path, 2);
                assert_same_locations(&actual, &expected);
            }
        }
    }
    // Rename: old path no hit in fixed generation B.
    assert!(store
        .refs_for_symbol_page_with_exact_path(
            &snapshot,
            scip_symbol,
            10,
            0,
            None,
            "src/rename_old.c",
        )
        .unwrap()
        .is_empty());
    // Literal CJK path returns its real SCIP occurrence.
    let cjk = store
        .refs_for_symbol_page_with_exact_path(
            &snapshot,
            scip_symbol,
            10,
            0,
            Some("ctx-a"),
            "src/\u{4e2d}\u{6587}.c",
        )
        .unwrap();
    assert_eq!(cjk.len(), 1);
    let a_default = store
        .refs_for_symbol_page_with_exact_path(&snapshot, scip_symbol, 10, 0, None, "src/a.c")
        .unwrap();
    assert!(
        !a_default.is_empty(),
        "real SCIP a.c occurrences must exist"
    );
    let l1_alias = store
        .refs_for_symbol_page_with_exact_path(&snapshot, l1_symbol, 10, 0, None, "src/a.c")
        .unwrap();
    assert!(
        !l1_alias.is_empty(),
        "L1 identity must alias the overlapping SCIP occurrences"
    );
    let l1_fallback = store
        .refs_for_symbol_page_with_exact_path(
            &snapshot,
            l1_fallback_symbol,
            10,
            0,
            Some("ctx-a"),
            "src/l1_fallback.c",
        )
        .unwrap();
    assert!(
        !l1_fallback.is_empty(),
        "explicit A must include uncovered L1 fallback occurrences"
    );
    // Wrong pin and cross-path cursor are typed rejected on the real snapshot.
    assert!(matches!(
        store.refs_for_symbol_page_with_exact_path(
            "wrong-pin",
            scip_symbol,
            10,
            0,
            None,
            "src/a.c"
        ),
        Err(RefPathQueryError::SnapshotMismatch { .. })
    ));
    let page = store
        .refs_for_symbol_page_with_exact_path(&snapshot, scip_symbol, 1, 0, None, "src/a.c")
        .unwrap();
    if let Some(cursor) = page.next_cursor {
        let err = store
            .refs_for_symbol_page_after_with_exact_path(
                &snapshot,
                scip_symbol,
                1,
                None,
                "src/a.c.bak",
                &cursor,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            RefPathQueryError::CursorConditionMismatch {
                condition: "path",
                ..
            }
        ));
    }
    // Fixed snapshot A still exists and is untouched by B's importer.
    assert!(idx
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite")
        .is_file());
}
