//! Production `Store::rebuild_ref_occurrence_keys` validation for #145:
//! FILE-backed temp storage result must match a MEMORY reference row-for-row
//! on real Git A/B + two SCIP origins + synthetic multi-origin/L1-fallback
//! coverage data, including legacy staged upgrade and query/PK plan checks.

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
use xref_index::store::{FileInsert, Store};

const SQL_STMT1: &str = "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE r.origin!='l1'
                OR NOT EXISTS (
                    SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)";

const SQL_STMT2: &str = "WITH origins(origin) AS (
                 SELECT DISTINCT origin FROM refs
                 UNION
                 SELECT DISTINCT origin FROM document_coverage
                 UNION
                 SELECT 'l1'
             )
             INSERT OR IGNORE INTO ref_origin_occurrence_keys(
                 origin,symbol_id,file_id,path,start_byte,end_byte,
                 line,col,end_line,end_col)
             SELECT o.origin, t.symbol_id, r.file_id, f.path,
                    r.start_byte, r.end_byte,
                    MIN(r.line), MIN(r.col), MIN(r.end_line), MIN(r.end_col)
             FROM origins o
             JOIN refs r ON r.origin=o.origin OR (
                 r.origin='l1' AND NOT EXISTS (
                     SELECT 1 FROM document_coverage dc
                     WHERE dc.file_id=r.file_id AND dc.origin=o.origin))
             JOIN ref_targets t ON t.ref_id=r.id
             JOIN files f ON f.id=r.file_id
             GROUP BY o.origin, t.symbol_id, r.file_id, f.path,
                      r.start_byte, r.end_byte";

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

fn generation_db(index_dir: &Path) -> std::path::PathBuf {
    let current = fs::read_to_string(index_dir.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    index_dir
        .join("generations")
        .join(current)
        .join("index.sqlite")
}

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
        content_pack: "gen-probe",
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
    targets: &[(i64, i64)],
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
            "prod_target",
            "function",
            None,
            if targets.is_empty() {
                "unresolved"
            } else {
                "resolved"
            },
        )
        .unwrap();
    s.conn()
        .execute(
            "UPDATE refs SET origin=?1 WHERE id=?2",
            rusqlite::params![origin, rid],
        )
        .unwrap();
    for (symbol_id, rank) in targets {
        s.conn()
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,?3,'l1','heuristic')",
                rusqlite::params![rid, symbol_id, rank],
            )
            .unwrap();
    }
    rid
}

fn seed_synthetic_rows(s: &mut Store) -> (i64, i64, i64) {
    let target = add_symbol(s, "temp::target", "temp_target");
    let other = add_symbol(s, "temp::other", "temp_other");
    let l1_only = add_symbol(s, "temp::l1_only", "temp_l1_only");
    let same = add_file(s, "zzz/same.c", 9001);
    let fallback = add_file(s, "zzz/fallback.c", 9002);
    s.set_coverage(same, "ctx-a", "covered").unwrap();
    s.set_coverage(same, "ctx-b", "covered").unwrap();
    s.set_coverage(fallback, "ctx-b", "covered").unwrap();
    // Same coordinate appears in two origins and has multiple target rows.
    add_occ(s, same, 2, 3, "ctx-a", &[(target, 0), (other, 1)]);
    add_occ(s, same, 2, 3, "ctx-b", &[(target, 0)]);
    add_occ(s, same, 4, 5, "ctx-a", &[(target, 0)]);
    add_occ(s, same, 6, 7, "l1", &[(l1_only, 0)]);
    // L1 fallback: visible to ctx-a (uncovered) but hidden for ctx-b/default.
    add_occ(s, fallback, 8, 9, "l1", &[(l1_only, 0)]);
    (target, other, l1_only)
}

fn rebuild_memory_reference(db: &Path) {
    let conn = Connection::open(db).unwrap();
    conn.execute_batch("PRAGMA temp_store=MEMORY").unwrap();
    conn.execute_batch("BEGIN").unwrap();
    conn.execute("DELETE FROM ref_occurrence_keys", []).unwrap();
    conn.execute(SQL_STMT1, []).unwrap();
    conn.execute("DELETE FROM ref_origin_occurrence_keys", [])
        .unwrap();
    conn.execute(SQL_STMT2, []).unwrap();
    conn.execute_batch(
        "INSERT INTO meta(key,value) VALUES('ref_occurrence_keys','1')
         ON CONFLICT(key) DO UPDATE SET value='1';
         INSERT INTO meta(key,value) VALUES('ref_origin_occurrence_keys','1')
         ON CONFLICT(key) DO UPDATE SET value='1';",
    )
    .unwrap();
    conn.execute_batch("COMMIT").unwrap();
    let actual: i32 = conn
        .query_row("PRAGMA temp_store", [], |r| r.get(0))
        .unwrap();
    assert_eq!(actual, 2);
}

fn posting_rows(store: &Store) -> (Vec<String>, Vec<String>, i64, i64) {
    let collect = |sql: &str| -> Vec<String> {
        let mut stmt = store.conn().prepare(sql).unwrap();
        stmt.query_map([], |row| {
            Ok((0..row.as_ref().column_count())
                .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                .collect::<Vec<_>>()
                .join("|"))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let default_rows = collect(
        "SELECT symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
         FROM ref_occurrence_keys ORDER BY symbol_id,path,start_byte,end_byte",
    );
    let origin_rows = collect(
        "SELECT origin,symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
         FROM ref_origin_occurrence_keys
         ORDER BY origin,symbol_id,path,start_byte,end_byte",
    );
    let markers: (i64, i64) = store
        .conn()
        .query_row(
            "SELECT
               (SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys' AND value='1'),
               (SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys' AND value='1')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    (default_rows, origin_rows, markers.0, markers.1)
}

fn collect_exact_pages(
    ro: &Store,
    snapshot: &str,
    symbol_id: i64,
    origin: Option<&str>,
    path: &str,
) -> Vec<xref_index::store::XrefLocation> {
    let mut all = Vec::new();
    let mut cursor: Option<xref_index::store::RefPathCursor> = None;
    loop {
        let page = match &cursor {
            None => ro
                .refs_for_symbol_page_with_exact_path(snapshot, symbol_id, 2, 0, origin, path)
                .unwrap(),
            Some(cursor) => ro
                .refs_for_symbol_page_after_with_exact_path(
                    snapshot, symbol_id, 2, origin, path, cursor,
                )
                .unwrap(),
        };
        assert!(page.posting_rows_fetched <= page.limit.saturating_add(1) * 2);
        all.extend(page.locations.clone());
        if page.terminal {
            break;
        }
        cursor = Some(page.next_cursor.unwrap());
    }
    all
}

fn explain_plan(conn: &Connection, sql: &str) -> String {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    stmt.query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n")
}

#[test]
fn production_file_rebuild_matches_memory_oracle_git_scip_legacy_and_plans() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let scip_dir = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    git(root.path(), &["config", "user.email", "temp@example.test"]);
    git(root.path(), &["config", "user.name", "Temp Test"]);
    git(root.path(), &["config", "core.autocrlf", "false"]);
    git(root.path(), &["config", "commit.gpgsign", "false"]);
    let source = "int foo(void) { return 0; }\nint bar(void) { foo(); foo(); return 1; }\n";
    write(root.path(), "src/a.c", source);
    write(
        root.path(),
        "src/fallback_l1.c",
        "int foo(void) { return 0; }\n",
    );
    write(
        root.path(),
        "src/rename_old.c",
        "int old_fn(void) { return 0; }\n",
    );
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "commit A"]);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let gen_a_db = idx
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite");
    assert!(gen_a_db.is_file());

    git(root.path(), &["mv", "src/rename_old.c", "src/rename_new.c"]);
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "commit B"]);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_a = scip_dir.path().join("origin-a.scip");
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
                    "src/fallback_l1.c",
                    vec![(0, 4, 7, "cxx . src/a.c/ foo#", 1)],
                ),
            ],
        ),
    )
    .unwrap();
    let scip_b = scip_dir.path().join("origin-b.scip");
    fs::write(
        &scip_b,
        scip_with_occurrences(
            root.path(),
            &[("src/a.c", vec![(1, 23, 26, "cxx . src/a.c/ foo#", 0)])],
        ),
    )
    .unwrap();
    for (scip_path, origin) in [(scip_a, "ctx-a"), (scip_b, "ctx-b")] {
        import_scip(&ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path,
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    }
    assert_ne!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        gen_a,
        "Git/SCIP B generation must be published"
    );

    // Take the real Git+SCIP generation DB, add synthetic multi-origin/L1
    // fallback rows through the real Store, then make independent copies.
    let base_db = generation_db(idx.path());
    let work = tempfile::tempdir().unwrap();
    let work_db = work.path().join("work.sqlite");
    fs::copy(&base_db, &work_db).unwrap();
    let (target, other, l1_only) = {
        let mut store = Store::open_rw(&work_db).unwrap();
        let ids = seed_synthetic_rows(&mut store);
        drop(store);
        ids
    };
    let memory_db = work.path().join("memory.sqlite");
    let file_db = work.path().join("file.sqlite");
    let legacy_old_db = work.path().join("legacy_old.sqlite");
    let legacy_staged_db = work.path().join("legacy_staged.sqlite");
    for dst in [&memory_db, &file_db, &legacy_old_db, &legacy_staged_db] {
        fs::copy(&work_db, dst).unwrap();
    }

    // Old snapshot: origin postings table/index and both markers absent. Both
    // copies represent the old format; only legacy_staged_db is upgraded.
    for legacy_db in [&legacy_old_db, &legacy_staged_db] {
        let conn = Connection::open(legacy_db).unwrap();
        conn.execute_batch(
            "DROP TABLE ref_origin_occurrence_keys;
             DROP INDEX idx_coverage_origin;
             DELETE FROM meta WHERE key IN
               ('ref_occurrence_keys','ref_origin_occurrence_keys');",
        )
        .unwrap();
    }
    let old_ro = Store::open(&legacy_old_db).unwrap();
    assert_eq!(old_ro.get_meta("ref_occurrence_keys").unwrap(), None);
    let old_has_origin_table: i64 = old_ro
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type='table' AND name='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_has_origin_table, 0);
    // Old read-only snapshot still serves its bounded legacy fallback query
    // and is not modified by upgrading a staged copy.
    let old_fallback = old_ro
        .refs_for_symbol_page_with_origin(l1_only, 50, 0, Some("ctx-a"))
        .unwrap();
    assert!(
        old_fallback
            .locations
            .iter()
            .any(|loc| loc.path == "zzz/fallback.c"),
        "legacy read-only fallback must still see the L1 fallback ref"
    );

    rebuild_memory_reference(&memory_db);

    // Production path (real Store::rebuild_ref_occurrence_keys, now FILE).
    {
        let mut store = Store::open_rw(&file_db).unwrap();
        let original: i32 = store
            .conn()
            .query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap();
        assert_eq!(original, 2);
        store.rebuild_ref_occurrence_keys().unwrap();
        let restored: i32 = store
            .conn()
            .query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap();
        assert_eq!(restored, original, "caller temp_store must be restored");
    }
    let file_ro = Store::open(&file_db).unwrap();
    let memory_ro = Store::open(&memory_db).unwrap();
    let file_rows = posting_rows(&file_ro);
    let memory_rows = posting_rows(&memory_ro);
    assert_eq!(
        file_rows, memory_rows,
        "FILE production postings must match MEMORY oracle"
    );
    assert_eq!((file_rows.2, file_rows.3), (1, 1));
    assert!(!file_rows.0.is_empty() && !file_rows.1.is_empty());

    // Production staged upgrade from old missing-marker/table snapshot.
    {
        let mut store = Store::open_rw(&legacy_staged_db).unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
        let pragma: i32 = store
            .conn()
            .query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pragma, 2);
        let origin_table: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type='table' AND name='ref_origin_occurrence_keys'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(origin_table, 1);
        let origin_index: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type='index' AND name='idx_coverage_origin'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(origin_index, 1);
    }
    let upgraded_ro = Store::open(&legacy_staged_db).unwrap();
    assert_eq!(posting_rows(&upgraded_ro), memory_rows);
    // The old unmodified copy stayed old/readable.
    let old_again = Store::open(&legacy_old_db).unwrap();
    let old_meta_after: (i64, i64) = old_again
        .conn()
        .query_row(
            "SELECT
               (SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys'),
               (SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(old_meta_after, (0, 0));

    // Full logical query oracle parity across default/ctx-a/ctx-b/l1 and L1
    // fallback paths, plus same-coordinate multi-target/duplicate evidence.
    let snapshot = file_ro.get_meta("generation").unwrap().unwrap();
    for (symbol, path) in [
        (target, "zzz/same.c"),
        (other, "zzz/same.c"),
        (l1_only, "zzz/same.c"),
        (l1_only, "zzz/fallback.c"),
    ] {
        for origin in [
            None,
            Some("ctx-a"),
            Some("ctx-b"),
            Some("l1"),
            Some("unknown"),
        ] {
            let file_page = collect_exact_pages(&file_ro, &snapshot, symbol, origin, path);
            let memory_page = collect_exact_pages(&memory_ro, &snapshot, symbol, origin, path);
            assert_eq!(
                format!("{file_page:?}"),
                format!("{memory_page:?}"),
                "exact page oracle mismatch symbol={symbol} origin={origin:?} path={path}"
            );
        }
    }
    // Multi-target same-coordinate evidence is merged and duplicate target rows
    // are preserved/consistent with MEMORY.
    let same_default = collect_exact_pages(&file_ro, &snapshot, target, None, "zzz/same.c");
    assert!(!same_default.is_empty());
    assert!(
        same_default
            .iter()
            .any(|loc| loc.evidence.len() >= 2 && loc.origins.iter().any(|o| o == "ctx-a")),
        "same-coordinate multi-origin/target evidence expected: {same_default:?}"
    );
    // L1 fallback visibility: hidden default/ctx-b, visible ctx-a fallback and l1.
    assert!(collect_exact_pages(&file_ro, &snapshot, l1_only, None, "zzz/fallback.c").is_empty());
    assert!(collect_exact_pages(
        &file_ro,
        &snapshot,
        l1_only,
        Some("ctx-b"),
        "zzz/fallback.c"
    )
    .is_empty());
    assert!(!collect_exact_pages(
        &file_ro,
        &snapshot,
        l1_only,
        Some("ctx-a"),
        "zzz/fallback.c"
    )
    .is_empty());
    assert!(
        !collect_exact_pages(&file_ro, &snapshot, l1_only, Some("l1"), "zzz/fallback.c").is_empty()
    );

    // Query plan / PK / columns unchanged.
    let table_sql: String = file_ro
        .conn()
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='ref_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(table_sql.contains("PRIMARY KEY(symbol_id, path, start_byte, end_byte)"));
    assert!(table_sql.contains("WITHOUT ROWID"));
    let origin_sql: String = file_ro
        .conn()
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(origin_sql.contains("PRIMARY KEY(origin, symbol_id, path, start_byte, end_byte)"));
    assert!(origin_sql.contains("WITHOUT ROWID"));
    let default_plan = explain_plan(
        file_ro.conn(),
        "SELECT symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
         FROM ref_occurrence_keys
         WHERE symbol_id=1 AND path='x'
         ORDER BY start_byte,end_byte LIMIT 20",
    );
    assert!(
        default_plan.contains("SEARCH ref_occurrence_keys USING PRIMARY KEY"),
        "{default_plan}"
    );
    assert!(default_plan.contains("path=?"), "{default_plan}");
    assert!(!default_plan.contains("SCAN"), "{default_plan}");
    let origin_plan = explain_plan(
        file_ro.conn(),
        "SELECT origin,symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
         FROM ref_origin_occurrence_keys
         WHERE origin='ctx-a' AND symbol_id=1 AND path='x'
         ORDER BY start_byte,end_byte LIMIT 20",
    );
    assert!(
        origin_plan.contains("SEARCH ref_origin_occurrence_keys USING PRIMARY KEY"),
        "{origin_plan}"
    );
    assert!(origin_plan.contains("path=?"), "{origin_plan}");
    assert!(!origin_plan.contains("SCAN"), "{origin_plan}");

    // Existing independent Searcher readback of the real published index still
    // works after all staged copies/upgrades (old generation remains readable).
    let published = Searcher::open(root.path(), idx.path()).unwrap();
    let published_snapshot = published.snapshot_id().to_string();
    let published_scip_symbol: i64 = published
        .store()
        .conn()
        .query_row(
            "SELECT t.symbol_id FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE f.path='src/a.c' AND r.origin='ctx-a' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let published_page = published
        .store()
        .refs_for_symbol_page_with_exact_path(
            &published_snapshot,
            published_scip_symbol,
            10,
            0,
            Some("ctx-a"),
            "src/a.c",
        )
        .unwrap();
    assert!(
        !published_page.locations.is_empty(),
        "published generation must remain readable"
    );
}
