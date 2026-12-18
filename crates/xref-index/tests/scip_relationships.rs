//! Persistent SCIP relationship evidence tests (#41 store slice).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use protobuf::Message;
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::retention::diagnostic_plan;
use xref_index::search::Searcher;
use xref_index::store::{
    FileInsert, RelationshipDirection, RelationshipQueryError, ScipRelationshipRow, Store,
    DEFAULT_RELATIONSHIP_LIMIT, MAX_RELATIONSHIP_LIMIT,
};

const FIXTURE_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/scip-fixture-java");
const JAVA_ORIGIN_A: &str = "scip-java@0.14.2+jdk21.0.13";
const JAVA_ORIGIN_B: &str = "scip-java@0.14.2+jdk21.0.13+alt";

type EdgeKey = (String, String, bool, bool, bool, bool);

fn stage_java_fixture(stage: &Path) -> PathBuf {
    let manifest_path = PathBuf::from(FIXTURE_ROOT).join("index.scip.source.json");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let documents = manifest["documents"].as_object().unwrap();
    for rel in documents.keys() {
        let src = PathBuf::from(FIXTURE_ROOT).join(rel);
        let text = fs::read_to_string(&src)
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
            .replace("\r\n", "\n");
        let dst = stage.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(&dst, text).unwrap();
    }
    manifest_path
}

fn patched_java_index(stage: &Path, clear_relationships: bool) -> Vec<u8> {
    let bytes = fs::read(PathBuf::from(FIXTURE_ROOT).join("index.scip")).unwrap();
    let mut index = Index::parse_from_bytes(&bytes).unwrap();
    index
        .metadata
        .as_mut()
        .expect("fixture metadata")
        .project_root = format!("file://{}", stage.display());
    if clear_relationships {
        for doc in &mut index.documents {
            for sym in &mut doc.symbols {
                sym.relationships.clear();
            }
        }
    }
    index.write_to_bytes().unwrap()
}

fn edge_key(row: &ScipRelationshipRow) -> EdgeKey {
    (
        row.source_symbol.clone(),
        row.target_symbol.clone(),
        row.is_reference,
        row.is_implementation,
        row.is_type_definition,
        row.is_definition,
    )
}

fn java_expected_edges() -> BTreeSet<EdgeKey> {
    let p = "scip-java maven . . demo/";
    let e = |source: &str, target: &str, is_reference: bool, is_implementation: bool| {
        (
            format!("{p}{source}"),
            format!("{p}{target}"),
            is_reference,
            is_implementation,
            false,
            false,
        )
    };
    [
        e("Cat#", "Speaker#", false, true),
        e("Cat#speak().", "Speaker#speak().", true, true),
        e("Speaker#speak().", "Cat#speak().", true, true),
        e("Dog#", "Animal#", false, true),
        e("Dog#sound().", "Animal#sound().", true, true),
        e("Animal#sound().", "Dog#sound().", true, true),
    ]
    .into_iter()
    .collect()
}

fn edges_of(rows: &[ScipRelationshipRow]) -> BTreeSet<EdgeKey> {
    rows.iter().map(edge_key).collect()
}

fn generation_path(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn import_java(
    index: &Path,
    scip_path: &Path,
    manifest: &Path,
    origin: &str,
    strict: bool,
) -> xref_index::pipeline::ScipImportReport {
    import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path: scip_path.to_path_buf(),
        origin: origin.to_string(),
        strict,
        trusted: true,
        source_manifest: Some(manifest.to_path_buf()),
    })
    .unwrap()
}

#[test]
fn real_java_fixture_relationships_persist_replace_and_keep_old_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let manifest = stage_java_fixture(&stage);
    build_index(&IndexOptions::new(&stage, idx.path())).unwrap();

    let fixture_scip = root.path().join("java-fixture.scip");
    fs::write(&fixture_scip, patched_java_index(&stage, false)).unwrap();
    let empty_scip = root.path().join("java-empty-relationships.scip");
    fs::write(&empty_scip, patched_java_index(&stage, true)).unwrap();

    // A: real committed scip-java artifact, strict import over 8 documents.
    let report_a = import_java(idx.path(), &fixture_scip, &manifest, JAVA_ORIGIN_A, true);
    assert_eq!(
        (report_a.documents, report_a.covered, report_a.skipped),
        (8, 8, 0)
    );
    assert_eq!(
        (
            report_a.matched,
            report_a.mismatched,
            report_a.unverified,
            report_a.external_symbols
        ),
        (8, 0, 0, 0)
    );
    let expected = java_expected_edges();
    assert_eq!(expected.len(), 6);

    // Fresh searcher/Store reopen from disk: the six raw edges and full flags
    // persist in the published snapshot.
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = searcher
        .store()
        .scip_relationships(Some(JAVA_ORIGIN_A))
        .unwrap();
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert_eq!(edges_of(&rows), expected);
    for row in &rows {
        assert_eq!(row.origin, JAVA_ORIGIN_A);
        assert!(row.source_symbol_id > 0 && row.target_symbol_id > 0);
        let source_file: String = searcher
            .store()
            .conn()
            .query_row(
                "SELECT path FROM files WHERE id=?1",
                [row.source_file_id.expect("source document file id")],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            source_file.starts_with("src/demo/"),
            "raw edge source provenance: {source_file}"
        );
    }
    let db_path = generation_path(idx.path(), &report_a.generation);
    drop(searcher);
    let reopened = Store::open(&db_path).unwrap();
    assert_eq!(
        edges_of(&reopened.scip_relationships(Some(JAVA_ORIGIN_A)).unwrap()),
        expected
    );
    drop(reopened);

    // B: the same raw edges coexist under another origin.
    let report_b = import_java(idx.path(), &fixture_scip, &manifest, JAVA_ORIGIN_B, true);
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let all = searcher.store().scip_relationships(None).unwrap();
    assert_eq!(all.len(), 12, "{all:?}");
    assert_eq!(
        edges_of(
            &searcher
                .store()
                .scip_relationships(Some(JAVA_ORIGIN_A))
                .unwrap()
        ),
        expected
    );
    assert_eq!(
        edges_of(
            &searcher
                .store()
                .scip_relationships(Some(JAVA_ORIGIN_B))
                .unwrap()
        ),
        expected
    );
    drop(searcher);

    // Re-importing A is idempotent: no duplicate edges.
    let report_a_same = import_java(idx.path(), &fixture_scip, &manifest, JAVA_ORIGIN_A, true);
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(searcher.store().scip_relationships(None).unwrap().len(), 12);
    drop(searcher);

    // Replace A with a valid strict import that has no relationships: only
    // A's old edges are removed; B's identical edges and the old snapshot stay.
    let old_generation = report_b.generation.clone();
    let report_replace = import_java(idx.path(), &empty_scip, &manifest, JAVA_ORIGIN_A, true);
    assert_eq!((report_replace.covered, report_replace.matched), (8, 8));
    assert_ne!(report_replace.generation, report_a_same.generation);
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(searcher
        .store()
        .scip_relationships(Some(JAVA_ORIGIN_A))
        .unwrap()
        .is_empty());
    let after_replace = searcher
        .store()
        .scip_relationships(Some(JAVA_ORIGIN_B))
        .unwrap();
    assert_eq!(edges_of(&after_replace), expected);
    assert_eq!(searcher.store().scip_relationships(None).unwrap().len(), 6);
    drop(searcher);

    let old = Searcher::open_generation(root.path(), idx.path(), &old_generation).unwrap();
    let old_all = old.store().scip_relationships(None).unwrap();
    assert_eq!(old_all.len(), 12, "old snapshot edges must not change");
    assert_eq!(
        edges_of(&old.store().scip_relationships(Some(JAVA_ORIGIN_A)).unwrap()),
        expected
    );
    assert_eq!(
        edges_of(&old.store().scip_relationships(Some(JAVA_ORIGIN_B)).unwrap()),
        expected
    );
    drop(old);

    // Strict fingerprint failure publishes nothing and keeps the current edges.
    let mut stale_manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    stale_manifest["documents"]["src/demo/Main.java"] = "0".repeat(64).into();
    let stale_manifest_path = root.path().join("stale.source.json");
    fs::write(
        &stale_manifest_path,
        serde_json::to_vec(&stale_manifest).unwrap(),
    )
    .unwrap();
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let err = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: fixture_scip.clone(),
        origin: JAVA_ORIGIN_A.to_string(),
        strict: true,
        trusted: true,
        source_manifest: Some(stale_manifest_path),
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("fingerprint mismatch for src/demo/Main.java"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(searcher.store().scip_relationships(None).unwrap().len(), 6);
    drop(searcher);
}

fn local_scopres_scip_index(root: &Path, clear_relationships: bool) -> Vec<u8> {
    let demo = "int g; int x; int y;\n";
    let other = "int h; int z;\n";
    let mut demo_symbols = vec![SymbolInformation {
        symbol: "cxx . demo.c/ g#".into(),
        relationships: vec![
            Relationship {
                symbol: "local 0".into(),
                is_type_definition: true,
                ..Default::default()
            },
            Relationship {
                symbol: "local 1".into(),
                is_type_definition: true,
                ..Default::default()
            },
            Relationship {
                symbol: "local 2".into(),
                is_type_definition: true,
                ..Default::default()
            },
            Relationship {
                symbol: "cxx . external/ Missing#".into(),
                is_reference: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    }];
    // Descriptor-only local (no occurrence) that a relationship also names.
    demo_symbols.push(SymbolInformation {
        symbol: "local 2".into(),
        ..Default::default()
    });
    let mut docs = vec![
        Document {
            relative_path: "demo.c".into(),
            position_encoding: protobuf::EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![
                Occurrence {
                    range: vec![0, 4, 0, 5],
                    symbol: "cxx . demo.c/ g#".into(),
                    symbol_roles: 1,
                    ..Default::default()
                },
                // local 0 has an occurrence (definition) and must join it.
                Occurrence {
                    range: vec![0, 11, 0, 12],
                    symbol: "local 0".into(),
                    symbol_roles: 1,
                    ..Default::default()
                },
            ],
            symbols: demo_symbols,
            ..Default::default()
        },
        Document {
            relative_path: "other.c".into(),
            position_encoding: protobuf::EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![Occurrence {
                range: vec![0, 4, 0, 5],
                symbol: "cxx . other.c/ h#".into(),
                symbol_roles: 1,
                ..Default::default()
            }],
            symbols: vec![SymbolInformation {
                symbol: "cxx . other.c/ h#".into(),
                relationships: vec![Relationship {
                    symbol: "local 0".into(),
                    is_type_definition: true,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        },
    ];
    if clear_relationships {
        for doc in &mut docs {
            for sym in &mut doc.symbols {
                sym.relationships.clear();
            }
        }
    }
    let _ = (demo, other);
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: docs,
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn relationship_source_key(s: &Searcher, id: i64) -> (String, String) {
    s.store()
        .conn()
        .query_row("SELECT key, kind FROM symbols WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap()
}

#[test]
fn relationship_local_endpoints_are_scoped_by_origin_and_document() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("demo.c"), "int g; int x; int y;\n").unwrap();
    fs::write(root.path().join("other.c"), "int h; int z;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let scip_path = root.path().join("locals.scip");
    fs::write(&scip_path, local_scopres_scip_index(root.path(), false)).unwrap();
    let import = |origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    let report_a = import("A");
    let report_b = import("B");
    let old_generation = report_b.generation.clone();

    let src_g = "cxx . demo.c/ g#";
    let src_h = "cxx . other.c/ h#";
    let external = "cxx . external/ Missing#";
    let find = |rows: &[ScipRelationshipRow], source: &str, target: &str| -> ScipRelationshipRow {
        rows.iter()
            .find(|r| r.source_symbol == source && r.target_symbol == target)
            .unwrap_or_else(|| panic!("missing edge {source} -> {target} in {rows:?}"))
            .clone()
    };

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows_a = s.store().scip_relationships(Some("A")).unwrap();
    let rows_b = s.store().scip_relationships(Some("B")).unwrap();
    assert_eq!(rows_a.len(), 5, "{rows_a:?}");
    assert_eq!(rows_b.len(), 5, "{rows_b:?}");

    // Global source and external endpoint identities are shared across origins.
    let a_local0 = find(&rows_a, src_g, "local 0");
    let b_local0 = find(&rows_b, src_g, "local 0");
    assert_eq!(a_local0.source_symbol_id, b_local0.source_symbol_id);
    assert_eq!(
        relationship_source_key(&s, a_local0.source_symbol_id).0,
        src_g
    );
    assert_ne!(a_local0.target_symbol_id, b_local0.target_symbol_id);

    // local 0 has an occurrence in demo.c: the edge and occurrence join one ID.
    let occ_a: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE s.scheme='scip' AND s.raw_symbol='local 0' AND l.origin='A'
               AND f.path='demo.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let occ_b: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE s.scheme='scip' AND s.raw_symbol='local 0' AND l.origin='B'
               AND f.path='demo.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a_local0.target_symbol_id, occ_a);
    assert_eq!(b_local0.target_symbol_id, occ_b);
    assert_ne!(occ_a, occ_b);
    assert_eq!(
        relationship_source_key(&s, occ_a).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "A")
    );
    assert_eq!(
        relationship_source_key(&s, occ_b).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "B")
    );

    // local 1 has no occurrence/descriptor: fallback key must still be scoped.
    let a_local1 = find(&rows_a, src_g, "local 1");
    let b_local1 = find(&rows_b, src_g, "local 1");
    assert_ne!(a_local1.target_symbol_id, b_local1.target_symbol_id);
    let (a_local1_key, a_local1_kind) = relationship_source_key(&s, a_local1.target_symbol_id);
    let (b_local1_key, b_local1_kind) = relationship_source_key(&s, b_local1.target_symbol_id);
    assert_eq!(
        a_local1_key,
        xref_scip::symbol_key_scoped("local 1", "demo.c", "A")
    );
    assert_eq!(
        b_local1_key,
        xref_scip::symbol_key_scoped("local 1", "demo.c", "B")
    );
    assert_ne!(a_local1_key, b_local1_key);
    assert_eq!(a_local1_kind, "external");
    assert_eq!(b_local1_kind, "external");
    let a_local1_locs: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
            [a_local1.target_symbol_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a_local1_locs, 0);

    // Descriptor-only local 2 joins its descriptor identity per origin.
    let a_local2 = find(&rows_a, src_g, "local 2");
    let b_local2 = find(&rows_b, src_g, "local 2");
    let desc_a: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND origin='A' AND key=?1",
            [xref_scip::symbol_key_scoped("local 2", "demo.c", "A")],
            |r| r.get(0),
        )
        .unwrap();
    let desc_b: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND origin='B' AND key=?1",
            [xref_scip::symbol_key_scoped("local 2", "demo.c", "B")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a_local2.target_symbol_id, desc_a);
    assert_eq!(b_local2.target_symbol_id, desc_b);
    assert_ne!(desc_a, desc_b);
    assert_eq!(relationship_source_key(&s, desc_a).1, "local");

    // External endpoint remains shared and location-less; raw flags exact.
    let a_ext = find(&rows_a, src_g, external);
    let b_ext = find(&rows_b, src_g, external);
    assert_eq!(a_ext.target_symbol_id, b_ext.target_symbol_id);
    assert_eq!(
        relationship_source_key(&s, a_ext.target_symbol_id).1,
        "external"
    );
    assert!(
        a_ext.is_reference
            && !a_ext.is_implementation
            && !a_ext.is_type_definition
            && !a_ext.is_definition
    );
    assert!(
        a_local0.is_type_definition
            && !a_local0.is_reference
            && !a_local0.is_implementation
            && !a_local0.is_definition
    );

    // Same origin, different document: other.c's fallback local 0 is distinct.
    let a_other = find(&rows_a, src_h, "local 0");
    assert_ne!(a_other.target_symbol_id, a_local0.target_symbol_id);
    assert_eq!(
        relationship_source_key(&s, a_other.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "other.c", "A")
    );
    drop(s);

    // Single-origin replace removes only A's edges; B and the old snapshot stay.
    let old_db = generation_path(idx.path(), &old_generation);
    let old_hash = blake3::hash(&fs::read(&old_db).unwrap())
        .to_hex()
        .to_string();
    fs::write(&scip_path, local_scopres_scip_index(root.path(), true)).unwrap();
    let replaced = import("A");
    assert_ne!(replaced.generation, old_generation);
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(s.store().scip_relationships(Some("A")).unwrap().is_empty());
    assert_eq!(s.store().scip_relationships(Some("B")).unwrap().len(), 5);
    assert_eq!(s.store().scip_relationships(None).unwrap().len(), 5);
    drop(s);
    assert_eq!(
        blake3::hash(&fs::read(&old_db).unwrap())
            .to_hex()
            .to_string(),
        old_hash,
        "old snapshot DB must not change on origin replace"
    );
    let old = Searcher::open_generation(root.path(), idx.path(), &old_generation).unwrap();
    assert_eq!(old.store().scip_relationships(Some("A")).unwrap().len(), 5);
    assert_eq!(old.store().scip_relationships(Some("B")).unwrap().len(), 5);
    let old_rows_a = old.store().scip_relationships(Some("A")).unwrap();
    let old_local0 = find(&old_rows_a, src_g, "local 0");
    assert_eq!(old_local0.target_symbol_id, a_local0.target_symbol_id);
    assert_ne!(
        relationship_source_key(&old, old_local0.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "B")
    );
    assert_eq!(
        relationship_source_key(&old, old_local0.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "A")
    );
    let _ = report_a;
}

fn legacy_local_scip_index(root: &Path) -> Vec<u8> {
    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 5],
            symbol: "cxx . demo.c/ g#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: "cxx . demo.c/ g#".into(),
            relationships: vec![
                Relationship {
                    symbol: "local 0".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . external/ Missing#".into(),
                    is_reference: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

/// Rewrite a freshly imported A/B snapshot into the exact old bd7edea shape:
/// relationship-only local endpoints used one path-only key/origin and both
/// origins pointed at the same symbol id. This is a stable deterministic old-
/// library fixture; it never rewrites old snapshots after publication.
fn rewrite_to_legacy_bd7edea_shape(index_dir: &Path, generation: &str, file_id: i64) {
    let db_path = generation_path(index_dir, generation);
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    let mut rows: Vec<(i64, i64)> = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT origin, target_symbol_id FROM symbol_relationships
                 WHERE source_file_id=?1 AND target_raw_symbol='local 0' ORDER BY origin",
            )
            .unwrap();
        let mapped = stmt
            .query_map([file_id], |r| {
                Ok((
                    if r.get::<_, String>(0)? == "A" { 0 } else { 1 },
                    r.get::<_, i64>(1)?,
                ))
            })
            .unwrap();
        for row in mapped {
            let (_which, id) = row.unwrap();
            rows.push((0, id));
        }
    }
    let ids: BTreeSet<i64> = rows.into_iter().map(|(_, id)| id).collect();
    assert_eq!(
        ids.len(),
        2,
        "fixture setup must have two scoped local endpoints: {ids:?}"
    );
    let shared = *ids.iter().next().unwrap();
    let other = *ids.iter().nth(1).unwrap();
    conn.execute(
        "UPDATE symbols SET key='scip|demo.c|local 0', origin='A' WHERE id=?1",
        [shared],
    )
    .unwrap();
    conn.execute(
        "UPDATE symbol_relationships SET target_symbol_id=?1
         WHERE source_file_id=?2 AND target_raw_symbol='local 0'",
        rusqlite::params![shared, file_id],
    )
    .unwrap();
    conn.execute("DELETE FROM symbols WHERE id=?1", [other])
        .unwrap();
    // Flush any WAL so the retained generation is a single stable DB file.
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(conn);
}

#[test]
fn legacy_shared_local_relationship_endpoints_are_rebuilt_on_incremental_publish() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("demo.c"), "int g; int x;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("legacy.scip");
    fs::write(&scip_path, legacy_local_scip_index(root.path())).unwrap();
    let import = |origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import("A");
    let report_b = import("B");
    let legacy_generation = report_b.generation.clone();
    let demo_file_id = Searcher::open(root.path(), idx.path())
        .unwrap()
        .store()
        .file_by_path("demo.c")
        .unwrap()
        .unwrap()
        .id;
    rewrite_to_legacy_bd7edea_shape(idx.path(), &legacy_generation, demo_file_id);

    let old_db = generation_path(idx.path(), &legacy_generation);
    let old_hash = blake3::hash(&fs::read(&old_db).unwrap())
        .to_hex()
        .to_string();
    let old = Searcher::open_generation(root.path(), idx.path(), &legacy_generation).unwrap();
    let old_a = old.store().scip_relationships(Some("A")).unwrap();
    let old_b = old.store().scip_relationships(Some("B")).unwrap();
    assert_eq!(old_a.len(), 2, "{old_a:?}");
    assert_eq!(old_b.len(), 2, "{old_b:?}");
    let old_a_local = find_edge(&old_a, "cxx . demo.c/ g#", "local 0");
    let old_b_local = find_edge(&old_b, "cxx . demo.c/ g#", "local 0");
    assert_eq!(old_a_local.target_symbol_id, old_b_local.target_symbol_id);
    assert_eq!(
        relationship_source_key(&old, old_a_local.target_symbol_id).0,
        "scip|demo.c|local 0",
        "legacy fixture must use the old path-only shared key"
    );
    drop(old);

    // New code incrementally publishes a generation from that legacy parent.
    fs::write(
        root.path().join("extra.c"),
        "int extra(void) { return 1; }\n",
    )
    .unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let new_gen = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(new_gen, legacy_generation);
    let inherited_manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&new_gen)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        inherited_manifest["import"]["relationship_endpoints_repaired"], 2,
        "both legacy shared local endpoint rows must be counted as repaired"
    );
    let new = Searcher::open(root.path(), idx.path()).unwrap();
    let new_a = new.store().scip_relationships(Some("A")).unwrap();
    let new_b = new.store().scip_relationships(Some("B")).unwrap();
    assert_eq!(new_a.len(), 2, "{new_a:?}");
    assert_eq!(new_b.len(), 2, "{new_b:?}");
    let a_local = find_edge(&new_a, "cxx . demo.c/ g#", "local 0");
    let b_local = find_edge(&new_b, "cxx . demo.c/ g#", "local 0");
    assert_ne!(
        a_local.target_symbol_id, b_local.target_symbol_id,
        "new generation must rebuild independent local endpoint ids"
    );
    assert_eq!(
        relationship_source_key(&new, a_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "A")
    );
    assert_eq!(
        relationship_source_key(&new, b_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "B")
    );
    let a_ext = find_edge(&new_a, "cxx . demo.c/ g#", "cxx . external/ Missing#");
    let b_ext = find_edge(&new_b, "cxx . demo.c/ g#", "cxx . external/ Missing#");
    assert_eq!(a_ext.target_symbol_id, b_ext.target_symbol_id);
    assert_eq!(a_local.source_symbol_id, b_local.source_symbol_id);
    assert!(a_local.is_type_definition && !a_local.is_reference);
    assert!(a_ext.is_reference && !a_ext.is_type_definition);
    let old_key_left: i64 = new
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip' AND key='scip|demo.c|local 0'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        old_key_left, 0,
        "legacy path-only key must not be inherited"
    );
    drop(new);
    assert_eq!(
        blake3::hash(&fs::read(&old_db).unwrap())
            .to_hex()
            .to_string(),
        old_hash,
        "legacy retained snapshot must not be rewritten"
    );

    // Single-origin replace re-imports A with the fixed code; B stays correct
    // and the legacy retained snapshot remains byte-identical.
    let report_replace = import("A");
    assert_ne!(report_replace.generation, new_gen);
    let replaced = Searcher::open(root.path(), idx.path()).unwrap();
    let rep_a = replaced.store().scip_relationships(Some("A")).unwrap();
    let rep_b = replaced.store().scip_relationships(Some("B")).unwrap();
    assert_eq!(rep_a.len(), 2);
    assert_eq!(rep_b.len(), 2);
    let rep_a_local = find_edge(&rep_a, "cxx . demo.c/ g#", "local 0");
    let rep_b_local = find_edge(&rep_b, "cxx . demo.c/ g#", "local 0");
    assert_ne!(rep_a_local.target_symbol_id, rep_b_local.target_symbol_id);
    assert_eq!(
        relationship_source_key(&replaced, rep_a_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "A")
    );
    assert_eq!(
        relationship_source_key(&replaced, rep_b_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "B")
    );
    assert_eq!(rep_a_local.source_symbol_id, rep_b_local.source_symbol_id);
    drop(replaced);
    assert_eq!(
        blake3::hash(&fs::read(&old_db).unwrap())
            .to_hex()
            .to_string(),
        old_hash,
        "origin replace must not rewrite the legacy retained snapshot"
    );
    let old_again = Searcher::open_generation(root.path(), idx.path(), &legacy_generation).unwrap();
    assert_eq!(
        find_edge(
            &old_again.store().scip_relationships(Some("A")).unwrap(),
            "cxx . demo.c/ g#",
            "local 0"
        )
        .target_symbol_id,
        old_a_local.target_symbol_id
    );
    assert_eq!(
        relationship_source_key(&old_again, old_a_local.target_symbol_id).0,
        "scip|demo.c|local 0"
    );
}

fn find_edge(rows: &[ScipRelationshipRow], source: &str, target: &str) -> ScipRelationshipRow {
    rows.iter()
        .find(|r| r.source_symbol == source && r.target_symbol == target)
        .unwrap_or_else(|| panic!("missing edge {source} -> {target} in {rows:?}"))
        .clone()
}

fn legacy_ab_fixture(root: &Path, idx: &Path) -> (PathBuf, String, String, i64) {
    fs::write(root.join("demo.c"), "int g; int x;\n").unwrap();
    build_index(&IndexOptions::new(root, idx)).unwrap();
    let scip_path = root.join("legacy-direct.scip");
    fs::write(&scip_path, legacy_local_scip_index(root)).unwrap();
    let import = |origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: idx.to_path_buf(),
            scip_path: scip_path.clone(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import("A");
    let report_b = import("B");
    let legacy_generation = report_b.generation;
    let demo_file_id = Searcher::open(root, idx)
        .unwrap()
        .store()
        .file_by_path("demo.c")
        .unwrap()
        .unwrap()
        .id;
    rewrite_to_legacy_bd7edea_shape(idx, &legacy_generation, demo_file_id);
    let old_hash = blake3::hash(&fs::read(generation_path(idx, &legacy_generation)).unwrap())
        .to_hex()
        .to_string();
    (scip_path, legacy_generation, old_hash, demo_file_id)
}

#[test]
fn direct_import_scip_from_legacy_ab_repairs_other_origin_and_strict_failure_is_safe() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let (scip_path, legacy_generation, old_hash, _demo_file_id) =
        legacy_ab_fixture(root.path(), idx.path());
    let old_db = generation_path(idx.path(), &legacy_generation);

    // Truly start from the unrepaired legacy A+B snapshot; no new index build
    // has run before this direct import path.
    let old = Searcher::open_generation(root.path(), idx.path(), &legacy_generation).unwrap();
    let old_key: String = old
        .store()
        .conn()
        .query_row(
            "SELECT key FROM symbols WHERE scheme='scip' AND id=(
               SELECT target_symbol_id FROM symbol_relationships
               WHERE origin='A' AND target_raw_symbol='local 0')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_key, "scip|demo.c|local 0");
    drop(old);

    let stale_manifest = root.path().join("stale.source.json");
    fs::write(
        &stale_manifest,
        serde_json::to_vec(&serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "legacy-direct",
            "documents": {"demo.c": "0".repeat(64)}
        }))
        .unwrap(),
    )
    .unwrap();
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let err = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "A".into(),
        strict: true,
        trusted: true,
        source_manifest: Some(stale_manifest),
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("fingerprint mismatch for demo.c"), "{err}");
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before,
        "strict failure must not publish"
    );
    assert_eq!(
        blake3::hash(&fs::read(&old_db).unwrap())
            .to_hex()
            .to_string(),
        old_hash
    );
    let still_legacy = Searcher::open(root.path(), idx.path()).unwrap();
    let legacy_local = find_edge(
        &still_legacy.store().scip_relationships(Some("B")).unwrap(),
        "cxx . demo.c/ g#",
        "local 0",
    );
    assert_eq!(
        relationship_source_key(&still_legacy, legacy_local.target_symbol_id).0,
        "scip|demo.c|local 0",
        "failed strict import leaves the legacy CURRENT untouched"
    );
    drop(still_legacy);

    // Correct strict manifest: direct import-scip of A from the legacy A+B
    // snapshot must repair B in staging before publication (no build_index).
    let good_manifest = root.path().join("good.source.json");
    fs::write(
        &good_manifest,
        serde_json::to_vec(&serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "legacy-direct",
            "build_inputs": "direct-import regression fixture",
            "documents": {"demo.c": blake3::hash(b"int g; int x;\n").to_hex().to_string()}
        }))
        .unwrap(),
    )
    .unwrap();
    let report_a = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "A".into(),
        strict: true,
        trusted: true,
        source_manifest: Some(good_manifest.clone()),
    })
    .unwrap();
    assert_eq!((report_a.covered, report_a.matched), (1, 1));
    assert_ne!(report_a.generation, legacy_generation);
    assert_eq!(
        report_a.relationship_endpoints_repaired, 1,
        "direct import must report repaired legacy B relationship endpoints"
    );
    let import_manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&report_a.generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        import_manifest["import"]["relationship_endpoints_repaired"],
        1
    );
    let after_a = Searcher::open(root.path(), idx.path()).unwrap();
    let a_rows = after_a.store().scip_relationships(Some("A")).unwrap();
    let b_rows = after_a.store().scip_relationships(Some("B")).unwrap();
    assert_eq!(a_rows.len(), 2, "{a_rows:?}");
    assert_eq!(b_rows.len(), 2, "{b_rows:?}");
    let a_local = find_edge(&a_rows, "cxx . demo.c/ g#", "local 0");
    let b_local = find_edge(&b_rows, "cxx . demo.c/ g#", "local 0");
    assert_ne!(a_local.target_symbol_id, b_local.target_symbol_id);
    assert_eq!(
        relationship_source_key(&after_a, a_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "A")
    );
    assert_eq!(
        relationship_source_key(&after_a, b_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "B"),
        "B must be canonical immediately after direct import of A"
    );
    let a_ext = find_edge(&a_rows, "cxx . demo.c/ g#", "cxx . external/ Missing#");
    let b_ext = find_edge(&b_rows, "cxx . demo.c/ g#", "cxx . external/ Missing#");
    assert_eq!(a_ext.target_symbol_id, b_ext.target_symbol_id);
    assert_eq!(a_local.source_symbol_id, b_local.source_symbol_id);
    assert!(a_local.is_type_definition && !a_local.is_reference);
    assert!(a_ext.is_reference && !a_ext.is_type_definition);
    let legacy_key_left: i64 = after_a
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip' AND key='scip|demo.c|local 0'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy_key_left, 0);
    drop(after_a);
    assert_eq!(
        blake3::hash(&fs::read(&old_db).unwrap())
            .to_hex()
            .to_string(),
        old_hash,
        "direct import publication must not rewrite the legacy snapshot"
    );

    // Restore/re-import B individually as well; both origins stay canonical,
    // global/external IDs and raw flags stay intact, old snapshot is untouched.
    let report_b = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "B".into(),
        strict: true,
        trusted: true,
        source_manifest: Some(good_manifest),
    })
    .unwrap();
    assert_eq!((report_b.covered, report_b.matched), (1, 1));
    assert_eq!(
        report_b.relationship_endpoints_repaired, 0,
        "already canonical A stays repaired-free on a later B import"
    );
    let after_b = Searcher::open(root.path(), idx.path()).unwrap();
    let a_rows = after_b.store().scip_relationships(Some("A")).unwrap();
    let b_rows = after_b.store().scip_relationships(Some("B")).unwrap();
    assert_eq!(a_rows.len(), 2);
    assert_eq!(b_rows.len(), 2);
    let a_local = find_edge(&a_rows, "cxx . demo.c/ g#", "local 0");
    let b_local = find_edge(&b_rows, "cxx . demo.c/ g#", "local 0");
    assert_ne!(a_local.target_symbol_id, b_local.target_symbol_id);
    assert_eq!(a_local.source_symbol_id, b_local.source_symbol_id);
    assert_eq!(
        find_edge(&a_rows, "cxx . demo.c/ g#", "cxx . external/ Missing#").target_symbol_id,
        find_edge(&b_rows, "cxx . demo.c/ g#", "cxx . external/ Missing#").target_symbol_id
    );
    assert_eq!(
        relationship_source_key(&after_b, a_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "A")
    );
    assert_eq!(
        relationship_source_key(&after_b, b_local.target_symbol_id).0,
        xref_scip::symbol_key_scoped("local 0", "demo.c", "B")
    );
    drop(after_b);
    assert_eq!(
        blake3::hash(&fs::read(&old_db).unwrap())
            .to_hex()
            .to_string(),
        old_hash,
        "per-origin recovery must not rewrite the legacy snapshot"
    );
    let old_again = Searcher::open_generation(root.path(), idx.path(), &legacy_generation).unwrap();
    let old_a = find_edge(
        &old_again.store().scip_relationships(Some("A")).unwrap(),
        "cxx . demo.c/ g#",
        "local 0",
    );
    assert_eq!(
        relationship_source_key(&old_again, old_a.target_symbol_id).0,
        "scip|demo.c|local 0"
    );
}

#[test]
fn relationships_follow_l1_rebuild_inheritance_and_invalidation() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let manifest = stage_java_fixture(&stage);
    build_index(&IndexOptions::new(&stage, idx.path())).unwrap();
    let scip_path = root.path().join("java.scip");
    fs::write(&scip_path, patched_java_index(&stage, false)).unwrap();
    let expected = java_expected_edges();
    import_java(idx.path(), &scip_path, &manifest, JAVA_ORIGIN_A, true);

    // Unchanged L1 rebuild carries all six raw edges and remaps file/symbol ids.
    build_index(&IndexOptions::new(&stage, idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().scip_relationships(Some(JAVA_ORIGIN_A)).unwrap();
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert_eq!(edges_of(&rows), expected);
    for row in &rows {
        let path: String = s
            .store()
            .conn()
            .query_row(
                "SELECT path FROM files WHERE id=?1",
                [row.source_file_id.unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(path.starts_with("src/demo/"), "{path}");
    }
    drop(s);

    // Changing Cat.java invalidates Cat and any source doc whose relationship
    // target lives in Cat.java (Speaker), leaving Dog/Animal edges intact.
    append_text(&stage.join("src/demo/Cat.java"), "// changed\n");
    build_index(&IndexOptions::new(&stage, idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().scip_relationships(Some(JAVA_ORIGIN_A)).unwrap();
    assert_eq!(
        rows.len(),
        3,
        "stale Cat/Speaker relationship edges: {rows:?}"
    );
    let paths: BTreeSet<String> = rows
        .iter()
        .map(|row| {
            s.store()
                .conn()
                .query_row(
                    "SELECT path FROM files WHERE id=?1",
                    [row.source_file_id.unwrap()],
                    |r| r.get::<_, String>(0),
                )
                .unwrap()
        })
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from([
            "src/demo/Animal.java".to_string(),
            "src/demo/Dog.java".to_string()
        ])
    );
}

fn append_text(path: &Path, extra: &str) {
    let mut text = fs::read_to_string(path).unwrap();
    text.push_str(extra);
    fs::write(path, text).unwrap();
}

#[test]
fn relationship_external_endpoint_and_full_flags_are_preserved() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int foo(void) { return 0; }\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let source_symbol = "cxx . a.c/ foo#";
    let external_target = "cxx . external/ Missing#";
    let gap_target = "cxx . external/ Gap#";
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 7],
            symbol: source_symbol.into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: source_symbol.into(),
            relationships: vec![
                Relationship {
                    symbol: external_target.into(),
                    is_reference: false,
                    is_implementation: true,
                    is_type_definition: false,
                    is_definition: false,
                    ..Default::default()
                },
                // Producer-gap shape: the raw entry exists but every flag is
                // false; store all four false values rather than dropping it.
                Relationship {
                    symbol: gap_target.into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("ext.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    let origin = "ext-origin";
    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    assert_eq!(report.covered, 1);

    let reopen = || -> (Store, Vec<ScipRelationshipRow>) {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        let rows = s.store().scip_relationships(Some(origin)).unwrap();
        // Return a fresh read-only Store after dropping s below is awkward;
        // use the generation DB path directly for an independent reopen.
        let db = generation_path(idx.path(), &report.generation);
        drop(s);
        let store = Store::open(&db).unwrap();
        (store, rows)
    };
    let (store, rows) = reopen();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let external = rows
        .iter()
        .find(|r| r.target_symbol == external_target)
        .expect("external endpoint edge");
    assert_eq!(external.source_symbol, source_symbol);
    assert!(!external.is_reference);
    assert!(external.is_implementation);
    assert!(!external.is_type_definition);
    assert!(!external.is_definition);
    assert_eq!(
        store
            .scip_relationships_for_symbol(external.target_symbol_id, Some(origin))
            .unwrap(),
        vec![external.clone()]
    );

    let gap = rows
        .iter()
        .find(|r| r.target_symbol == gap_target)
        .expect("all-false raw edge");
    assert_eq!(
        (
            gap.is_reference,
            gap.is_implementation,
            gap.is_type_definition,
            gap.is_definition
        ),
        (false, false, false, false)
    );

    // The external target exists as a stable placeholder but has no local
    // location; retaining the relationship keeps it through cleanup.
    let (kind, raw): (String, String) = store
        .conn()
        .query_row(
            "SELECT kind, raw_symbol FROM symbols WHERE id=?1",
            [external.target_symbol_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(kind, "external");
    assert_eq!(raw, external_target);
    let locations: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
            [external.target_symbol_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(locations, 0, "external endpoint has no local location");
    drop(store);

    // Re-importing the same origin/document is idempotent.
    import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(s.store().scip_relationships(Some(origin)).unwrap().len(), 2);
    drop(s);

    // Replacing this origin with no relationships removes its edges and the
    // now-orphan external placeholders.
    let mut cleared = Index::parse_from_bytes(&index.write_to_bytes().unwrap()).unwrap();
    for doc in &mut cleared.documents {
        for sym in &mut doc.symbols {
            sym.relationships.clear();
        }
    }
    fs::write(&scip_path, cleared.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(s
        .store()
        .scip_relationships(Some(origin))
        .unwrap()
        .is_empty());
    let external_left: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip' AND kind='external' AND raw_symbol=?1",
            [external_target],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(external_left, 0, "orphan external endpoint should clean up");
}

fn one_edge_scip_index_bytes(
    root: &Path,
    relative_path: &str,
    source_symbol: &str,
    target_symbol: &str,
    is_reference: bool,
) -> Vec<u8> {
    let doc = Document {
        relative_path: relative_path.into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        symbols: vec![SymbolInformation {
            symbol: source_symbol.into(),
            relationships: vec![Relationship {
                symbol: target_symbol.into(),
                is_reference,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn generation_names(index_dir: &Path) -> BTreeSet<String> {
    fs::read_dir(index_dir.join("generations"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn duplicate_relationship_edges_across_documents_store_one_row_with_min_source_file() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a;\n").unwrap();
    fs::write(root.path().join("b.c"), "int b;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let source = "cxx . shared/ Src#";
    let target = "cxx . external/ Tgt#";
    let doc = |path: &str| Document {
        relative_path: path.into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        symbols: vec![SymbolInformation {
            symbol: source.into(),
            relationships: vec![Relationship {
                symbol: target.into(),
                is_reference: true,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        // b.c first: the provenance strategy is minimum source_file_id, not
        // whichever document happens to be streamed first.
        documents: vec![doc("b.c"), doc("a.c")],
        ..Default::default()
    };
    let scip_path = root.path().join("dup.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();

    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "dup-origin".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().scip_relationships(Some("dup-origin")).unwrap();
    assert_eq!(rows.len(), 1, "same raw edge must be stored once: {rows:?}");
    let file_a = s.store().file_by_path("a.c").unwrap().unwrap().id;
    let file_b = s.store().file_by_path("b.c").unwrap().unwrap().id;
    let min_path = if file_a < file_b { "a.c" } else { "b.c" };
    assert_eq!(rows[0].source_file_id, Some(file_a.min(file_b)));
    let null_count: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_relationships WHERE source_file_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(null_count, 0);
    let mut stmt = s
        .store()
        .conn()
        .prepare("PRAGMA table_info(symbol_relationships)")
        .unwrap();
    let columns: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        columns
            .iter()
            .any(|(name, notnull)| name == "source_file_id" && *notnull == 1),
        "source_file_id must be NOT NULL in DDL: {columns:?}"
    );
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&report.generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["format"], 22);
    drop(stmt);
    drop(s);

    // Unchanged documents inherit the single non-NULL row across builds.
    fs::write(root.path().join("c.c"), "int c;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let inherited = s.store().scip_relationships(Some("dup-origin")).unwrap();
    assert_eq!(inherited.len(), 1, "{inherited:?}");
    let source_path: String = s
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE id=?1",
            [inherited[0].source_file_id.expect("non-NULL source file")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(source_path, min_path);
    let null_count: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_relationships WHERE source_file_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(null_count, 0);
    drop(s);

    // Replacing the origin with no edges deletes the row cleanly.
    let mut cleared = Index::parse_from_bytes(&index.write_to_bytes().unwrap()).unwrap();
    for d in &mut cleared.documents {
        for sym in &mut d.symbols {
            sym.relationships.clear();
        }
    }
    fs::write(&scip_path, cleared.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "dup-origin".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(s
        .store()
        .scip_relationships(Some("dup-origin"))
        .unwrap()
        .is_empty());
    let null_count: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_relationships WHERE source_file_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(null_count, 0);
}

#[test]
fn merge_symbols_batch_remaps_relationship_endpoints_without_losing_edges() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let s1 = "cxx . . . s1#";
    let d = "cxx . . . d#";
    let t1 = "cxx . . . T1#";
    let t2 = "cxx . . . T2#";
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 1],
            symbol: d.into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![
            SymbolInformation {
                symbol: s1.into(),
                relationships: vec![
                    Relationship {
                        symbol: t1.into(),
                        is_reference: true,
                        ..Default::default()
                    },
                    Relationship {
                        symbol: t2.into(),
                        is_implementation: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            SymbolInformation {
                symbol: d.into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("merge.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "merge-origin".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();

    let src_db = generation_path(idx.path(), &report.generation);
    let copy_dir = tempfile::tempdir().unwrap();
    let copy_db = copy_dir.path().join("merge.sqlite");
    fs::copy(&src_db, &copy_db).unwrap();
    let mut store = Store::open_rw(&copy_db).unwrap();
    let before = store.scip_relationships(Some("merge-origin")).unwrap();
    assert_eq!(before.len(), 2, "{before:?}");
    let id_of = |s: &Store, key: &str| -> i64 {
        s.conn()
            .query_row(
                "SELECT id FROM symbols WHERE scheme='scip' AND key=?1",
                [key],
                |r| r.get(0),
            )
            .unwrap()
    };
    let s1_id = id_of(&store, s1);
    let d_id = id_of(&store, d);
    let t1_id = before
        .iter()
        .find(|r| r.target_symbol == t1)
        .unwrap()
        .target_symbol_id;
    let t2_id = before
        .iter()
        .find(|r| r.target_symbol == t2)
        .unwrap()
        .target_symbol_id;
    assert_eq!(
        before
            .iter()
            .filter(|r| r.source_symbol_id == s1_id)
            .count(),
        2
    );

    store
        .merge_symbols_batch(&[(s1_id, d_id), (t1_id, d_id)])
        .unwrap();
    let after = store.scip_relationships(Some("merge-origin")).unwrap();
    assert_eq!(
        after.len(),
        2,
        "merging endpoints must not cascade-delete relationship edges: {after:?}"
    );
    for row in &after {
        assert_eq!(row.source_symbol_id, d_id, "{row:?}");
    }
    let edge_t1 = after.iter().find(|r| r.target_symbol == t1).unwrap();
    assert_eq!(edge_t1.target_symbol_id, d_id);
    let edge_t2 = after.iter().find(|r| r.target_symbol == t2).unwrap();
    assert_eq!(edge_t2.target_symbol_id, t2_id);
    assert!(!store.symbol_exists(s1_id).unwrap());
    assert!(!store.symbol_exists(t1_id).unwrap());
    assert!(store.symbol_exists(d_id).unwrap());
}

#[test]
fn relationship_endpoint_materialization_updates_origin_and_conflicts_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int foo;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let source = "cxx . . . src#";
    let target = "cxx . . . Missing#";
    let scip_a = root.path().join("a.scip");
    fs::write(
        &scip_a,
        one_edge_scip_index_bytes(root.path(), "a.c", source, target, true),
    )
    .unwrap();
    let import = |path: &Path, origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: path.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
    };
    import(&scip_a, "A").unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (target_id, target_origin, target_kind): (i64, String, String) = s
        .store()
        .conn()
        .query_row(
            "SELECT id, origin, kind FROM symbols WHERE scheme='scip' AND key=?1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(target_origin, "A");
    assert_eq!(target_kind, "external");
    drop(s);

    // Origin B materializes the placeholder; the shared symbol keeps its id
    // and takes the materializing descriptor's origin.
    let doc_b = Document {
        relative_path: "a.c".into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 1],
            symbol: target.into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index_b = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc_b],
        ..Default::default()
    };
    let scip_b = root.path().join("b.scip");
    fs::write(&scip_b, index_b.write_to_bytes().unwrap()).unwrap();
    import(&scip_b, "B").unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (id_b, origin_b, kind_b, name_b): (i64, String, String, String) = s
        .store()
        .conn()
        .query_row(
            "SELECT id, origin, kind, name FROM symbols WHERE scheme='scip' AND key=?1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(id_b, target_id);
    assert_eq!(kind_b, "class");
    assert_eq!(name_b, "Missing");
    assert_eq!(origin_b, "B", "materialized placeholder origin must update");
    let rows_a = s.store().scip_relationships(Some("A")).unwrap();
    assert_eq!(rows_a.len(), 1);
    assert_eq!(rows_a[0].target_symbol_id, id_b);
    let current_after_ab = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    drop(s);

    let current_gen = current_after_ab.trim();
    let db_path = generation_path(idx.path(), current_gen);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE symbols SET raw_symbol='conflicting-raw' WHERE scheme='scip' AND key=?1",
            [target],
        )
        .unwrap();
    }

    // Origin C's relationship-only endpoint now conflicts with existing
    // metadata on the relationship path (not the descriptor path).
    let scip_c = root.path().join("c.scip");
    fs::write(
        &scip_c,
        one_edge_scip_index_bytes(root.path(), "a.c", source, target, true),
    )
    .unwrap();
    let generations_before = generation_names(idx.path());
    let err = import(&scip_c, "C").unwrap_err().to_string();
    assert!(err.contains("metadata conflict"), "{err}");
    assert!(err.contains("(origin C)"), "{err}");
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_after_ab,
        "conflicting import must not publish"
    );
    assert_eq!(generation_names(idx.path()), generations_before);
    assert!(!idx.path().join("CURRENT.tmp").exists());
}

#[test]
fn symbol_file_roles_excludes_scip_forward_definitions_and_keeps_edges() {
    // Same lang/name/kind/scope: a SCIP ForwardDefinition declaration and an
    // L1 definition must stay separate once SCIP symbols are excluded from
    // symbol_file_roles. Old code would include both in merge_declarations
    // and then drop/remap the SCIP symbol + relationship edge.
    let scip_symbol = "cxx . . . foo.";
    let target = "cxx . . . Missing#";
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("index.sqlite");
    let mut store = Store::create(&db_path).unwrap();
    let file_id = store
        .insert_file(&FileInsert {
            doc_id: 0,
            path: "a.c",
            repo: None,
            lang: "c",
            size: 1,
            mtime: 1,
            hash: "h",
            is_ascii: true,
            content_pack: "gen-1",
            content_offset: 0,
            content_length: 1,
        })
        .unwrap();
    let l1_id = store
        .upsert_symbol(
            "l1",
            "l1|a.c|foo",
            None,
            "c",
            "foo",
            "variable",
            None,
            None,
            None,
            None,
            false,
            "l1",
        )
        .unwrap();
    store
        .insert_symbol_location(l1_id, file_id, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();
    let facts = xref_scip::ScipDocumentFacts {
        path: "a.c".into(),
        encoding: xref_scip::Encoding::Utf8,
        encoding_defaulted: false,
        occurrences: vec![xref_scip::ScipOccurrenceFacts {
            symbol_key: scip_symbol.into(),
            raw_symbol: scip_symbol.into(),
            start_byte: 4,
            end_byte: 7,
            line: 1,
            col: 5,
            end_line: 1,
            end_col: 8,
            // Apply maps Declaration to role='declaration'; ForwardDefinition
            // is normalized to Declaration by occurrence_role.
            role: xref_scip::OccurrenceRole::Declaration,
        }],
        symbols: vec![xref_scip::ScipSymbolFacts {
            key: scip_symbol.into(),
            raw_symbol: scip_symbol.into(),
            name: "foo".into(),
            kind: "variable".into(),
            container: None,
            document: None,
        }],
        relationships: vec![xref_scip::ScipRelationshipFacts {
            source_symbol: scip_symbol.into(),
            target_symbol: target.into(),
            is_reference: true,
            is_implementation: false,
            is_type_definition: false,
            is_definition: false,
            typed_relations: vec![],
        }],
    };
    store
        .apply_scip_document(file_id, "fwd-origin", "heuristic", &facts)
        .unwrap();
    let scip_id: i64 = store
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND key=?1",
            [scip_symbol],
            |r| r.get(0),
        )
        .unwrap();
    let (l1_lang, l1_name, l1_kind, l1_scope): (String, String, String, Option<String>) = store
        .conn()
        .query_row(
            "SELECT lang, name, kind, scope FROM symbols WHERE id=?1",
            [l1_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let (scip_lang, scip_name, scip_kind, scip_scope): (String, String, String, Option<String>) =
        store
            .conn()
            .query_row(
                "SELECT lang, name, kind, scope FROM symbols WHERE id=?1",
                [scip_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
    assert_ne!(l1_id, scip_id);
    assert_eq!(
        (l1_lang, l1_name, l1_kind, l1_scope),
        (scip_lang, scip_name, scip_kind, scip_scope),
        "fixture must share the L1 merge group to prove scheme filtering"
    );
    let roles = store.symbol_file_roles().unwrap();
    assert!(roles.iter().any(|r| r.symbol_id == l1_id));
    for role in &roles {
        let scheme: String = store
            .conn()
            .query_row(
                "SELECT scheme FROM symbols WHERE id=?1",
                [role.symbol_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            scheme, "l1",
            "SCIP symbols must not feed the L1 declaration/definition merge planner"
        );
    }
    let decl_rows: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations
             WHERE symbol_id=?1 AND origin='fwd-origin' AND role='declaration'",
            [scip_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        decl_rows, 1,
        "ForwardDefinition must persist as declaration"
    );

    // Running the resolver (the L1 merge planner) keeps the SCIP declaration
    // distinct from the L1 definition and preserves the relationship edge.
    xref_index::resolver::resolve_with_batch(&mut store, 100_000).unwrap();
    assert!(store.symbol_exists(l1_id).unwrap());
    assert!(store.symbol_exists(scip_id).unwrap());
    let rows = store.scip_relationships(Some("fwd-origin")).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].source_symbol_id, scip_id);
}

#[test]
fn format_22_constraints_and_old_format_is_rejected_by_loader_gc_import_and_rebuilt() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("one.scip");
    fs::write(
        &scip_path,
        one_edge_scip_index_bytes(
            root.path(),
            "a.c",
            "cxx . a.c/ src#",
            "cxx . external/ Missing#",
            true,
        ),
    )
    .unwrap();
    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "fmt-origin".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let manifest_path = idx
        .path()
        .join("generations")
        .join(&report.generation)
        .join("manifest.json");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["format"], 22);
    let gen_db = generation_path(idx.path(), &report.generation);
    let schema_dir = tempfile::tempdir().unwrap();
    let schema_copy = schema_dir.path().join("schema.sqlite");
    fs::copy(&gen_db, &schema_copy).unwrap();
    {
        let conn = rusqlite::Connection::open(&schema_copy).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let ddl: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='symbol_relationships'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ddl.to_ascii_uppercase().contains("UNIQUE"), "{ddl}");
        let (origin, src_id, tgt_id, src_raw, tgt_raw, file_id, a, b, c, d): (
            String,
            i64,
            i64,
            String,
            String,
            i64,
            i64,
            i64,
            i64,
            i64,
        ) = conn
            .query_row(
                "SELECT origin, source_symbol_id, target_symbol_id,
                        source_raw_symbol, target_raw_symbol, source_file_id,
                        is_reference, is_implementation, is_type_definition, is_definition
                 FROM symbol_relationships LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                },
            )
            .unwrap();
        let dup = conn.execute(
            "INSERT INTO symbol_relationships(
               origin, source_symbol_id, target_symbol_id, source_raw_symbol, target_raw_symbol,
               source_file_id, is_reference, is_implementation, is_type_definition, is_definition)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            rusqlite::params![origin, src_id, tgt_id, src_raw, tgt_raw, file_id, a, b, c, d],
        );
        let dup_err = dup.unwrap_err().to_string();
        assert!(
            dup_err.contains("UNIQUE constraint failed"),
            "same edge must violate UNIQUE: {dup_err}"
        );
        let null = conn.execute(
            "INSERT INTO symbol_relationships(
               origin, source_symbol_id, target_symbol_id, source_raw_symbol, target_raw_symbol,
               source_file_id, is_reference, is_implementation, is_type_definition, is_definition)
             VALUES(?1,?2,?3,?4,?5,NULL,0,0,0,1)",
            rusqlite::params![origin, src_id, tgt_id, "raw-a", "raw-b"],
        );
        let null_err = null.unwrap_err().to_string();
        assert!(
            null_err.contains("NOT NULL constraint failed"),
            "NULL source_file_id must violate NOT NULL: {null_err}"
        );
    }

    // Downgrade this generation to format 21 on disk: loader, GC and import
    // must all reject it explicitly, without patching the schema.
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["format"] = serde_json::json!(21);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    {
        let conn = rusqlite::Connection::open(&gen_db).unwrap();
        conn.execute("UPDATE meta SET value='21' WHERE key='format'", [])
            .unwrap();
    }
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_names(idx.path());
    let err = Searcher::open(root.path(), idx.path())
        .err()
        .expect("loader must reject format 21");
    let message = format!("{err:#}");
    assert!(
        message.contains("incompatible index format 21")
            && message.contains("expected 22")
            && message.contains("rebuild"),
        "{message}"
    );
    let err = match diagnostic_plan(idx.path(), &[]) {
        Ok(_) => panic!("GC must reject format 21"),
        Err(e) => e,
    };
    let message = format!("{err:#}");
    assert!(
        message.contains("unsupported index format 21")
            && message.contains("expected 22")
            && message.contains("rebuild"),
        "{message}"
    );
    let err = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "fmt-origin".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap_err();
    let message = format!("{err:#}");
    assert!(
        message.contains("unsupported index format 21")
            && message.contains("expected 22")
            && message.contains("rebuild"),
        "{message}"
    );
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_names(idx.path()), generations_before);
    assert!(!idx.path().join("CURRENT.tmp").exists());

    // A fresh build does not migrate or inherit the old format; it publishes
    // a new format-22 generation and leaves the old directory untouched.
    let old_manifest_bytes = fs::read(&manifest_path).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let new_gen = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(new_gen, report.generation);
    let new_manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&new_gen)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(new_manifest["format"], 22);
    assert_eq!(fs::read(&manifest_path).unwrap(), old_manifest_bytes);
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(s.store().scip_relationships(None).unwrap().is_empty());
}

#[test]
fn canonicalization_failure_reports_counts_bounded_samples_and_cleans_import_staging() {
    // Direct canonicalization summary: 12 dangling rows, at most 8 samples.
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("index.sqlite");
    {
        let mut store = Store::create(&db_path).unwrap();
        store
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        let sym: i64 = conn
            .query_row(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 VALUES('scip','cxx . a.c/ g#','cxx . a.c/ g#','c','g','function','X','heuristic')
                 RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        for i in 0..12 {
            conn.execute(
                "INSERT INTO symbol_relationships(
                   origin, source_symbol_id, target_symbol_id, source_raw_symbol, target_raw_symbol,
                   source_file_id, is_reference, is_implementation, is_type_definition, is_definition)
                 VALUES(?1,?2,?2,?3,?4,999999,0,0,0,1)",
                rusqlite::params![
                    format!("origin-{i}"),
                    sym,
                    format!("src-{i}"),
                    format!("tgt-{i}")
                ],
            )
            .unwrap();
        }
    }
    let mut store = Store::open_rw(&db_path).unwrap();
    let err = store
        .canonicalize_relationship_endpoints()
        .unwrap_err()
        .to_string();
    assert!(err.contains("12 affected edge(s)"), "{err}");
    assert!(
        err.contains("sample_limit=8") && err.contains("shown=8"),
        "{err}"
    );
    assert!(
        err.contains("relationship_id=1") && !err.contains("relationship_id=12"),
        "{err}"
    );
    assert!(err.contains("origin=\"origin-0\""), "{err}");

    // Import failure after partial stream application removes the staging
    // generation and leaves CURRENT/old generations untouched.
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a;\n").unwrap();
    fs::write(root.path().join("b.c"), "int b;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let simple_doc = |path: &str| Document {
        relative_path: path.into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 5],
            symbol: "local 0".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![simple_doc("a.c"), simple_doc("b.c")],
        ..Default::default()
    };
    let scip_path = root.path().join("two.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    let manifest_path = root.path().join("two.scip.source.json");
    fs::write(
        &manifest_path,
        serde_json::to_vec(&serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "partial",
            // Only a.c has a fingerprint; strict import applies a.c and then
            // fails on b.c, exercising cleanup after staged writes.
            "documents": {"a.c": blake3::hash(b"int a;\n").to_hex().to_string()}
        }))
        .unwrap(),
    )
    .unwrap();
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_names(idx.path());
    let err = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_path.clone(),
        origin: "partial-origin".into(),
        strict: true,
        trusted: false,
        source_manifest: Some(manifest_path),
    })
    .unwrap_err();
    assert!(err.to_string().contains("no fingerprint for b.c"), "{err}");
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(generation_names(idx.path()), generations_before);
    assert!(!idx.path().join("CURRENT.tmp").exists());

    // Canonicalization failure during import is fail-closed, names the
    // affected count/sample, removes staging, and keeps CURRENT/old rows.
    let good_scip = root.path().join("good.scip");
    fs::write(
        &good_scip,
        one_edge_scip_index_bytes(
            root.path(),
            "a.c",
            "cxx . a.c/ src#",
            "cxx . external/ Missing#",
            true,
        ),
    )
    .unwrap();
    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: good_scip.clone(),
        origin: "good".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let current_after_good = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let db_path = generation_path(idx.path(), &report.generation);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        let row_id: i64 = conn
            .query_row("SELECT id FROM symbol_relationships LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "UPDATE symbol_relationships SET origin='bad-origin', source_file_id=999999 WHERE id=?1",
            [row_id],
        )
        .unwrap();
    }
    let generations_before = generation_names(idx.path());
    let err = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: good_scip,
        origin: "good".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("1 affected edge(s)"), "{err}");
    assert!(err.contains("origin=\"bad-origin\""), "{err}");
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_after_good
    );
    assert_eq!(generation_names(idx.path()), generations_before);
    assert!(!idx.path().join("CURRENT.tmp").exists());
}

#[test]
fn build_inheritance_fails_closed_on_missing_relationship_source_document() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("one.scip");
    fs::write(
        &scip_path,
        one_edge_scip_index_bytes(
            root.path(),
            "a.c",
            "cxx . a.c/ src#",
            "cxx . external/ Missing#",
            true,
        ),
    )
    .unwrap();
    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "inherit-origin".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let db_path = generation_path(idx.path(), &report.generation);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        conn.execute("UPDATE symbol_relationships SET source_file_id=999999", [])
            .unwrap();
    }
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    fs::write(root.path().join("b.c"), "int b;\n").unwrap();
    let err = build_index(&IndexOptions::new(root.path(), idx.path()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("1 affected edge(s)"), "{err}");
    assert!(err.contains("origin=\"inherit-origin\""), "{err}");
    assert!(err.contains("relationship_id="), "{err}");
    assert!(err.contains("missing_source_document"), "{err}");
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before,
        "failed inheritance must not publish"
    );
}

#[test]
fn canonicalization_metadata_conflict_fails_closed_and_materializes_origin() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("index.sqlite");
    let (file_id, existing_id, old_target_id) = {
        let mut store = Store::create(&db_path).unwrap();
        let file_id = store
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        let existing_key = xref_scip::symbol_key_scoped("local 0", "a.c", "X");
        let existing_id = store
            .upsert_symbol(
                "scip",
                &existing_key,
                Some("local 0"),
                "c",
                "conflicting-name",
                "class",
                Some("C"),
                None,
                None,
                None,
                false,
                "Y",
            )
            .unwrap();
        let old_target_id = store
            .upsert_symbol(
                "scip",
                "legacy|a.c|local 0",
                Some("local 0"),
                "c",
                "expected-name",
                "class",
                Some("C"),
                None,
                None,
                None,
                false,
                "X",
            )
            .unwrap();
        let src_id = store
            .upsert_symbol(
                "scip",
                "cxx . a.c/ g#",
                Some("cxx . a.c/ g#"),
                "c",
                "g",
                "function",
                None,
                None,
                None,
                None,
                false,
                "X",
            )
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO symbol_relationships(
                   origin, source_symbol_id, target_symbol_id, source_raw_symbol, target_raw_symbol,
                   source_file_id, is_reference, is_implementation, is_type_definition, is_definition)
                 VALUES('X',?1,?2,'cxx . a.c/ g#','local 0',?3,0,0,0,1)",
                rusqlite::params![src_id, old_target_id, file_id],
            )
            .unwrap();
        (file_id, existing_id, old_target_id)
    };
    let _ = (file_id, existing_id, old_target_id);
    let mut store = Store::open_rw(&db_path).unwrap();
    let err = store
        .canonicalize_relationship_endpoints()
        .unwrap_err()
        .to_string();
    assert!(err.contains("1 affected edge(s)"), "{err}");
    assert!(err.contains("origin=\"X\""), "{err}");
    assert!(err.contains("endpoint_metadata_conflict"), "{err}");
}

#[test]
fn one_hop_relationship_query_is_pinned_bounded_and_tracks_origin_replace() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("demo.c"), "int g; int x; int y;\n").unwrap();
    fs::write(root.path().join("other.c"), "int h; int z;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("locals.scip");
    fs::write(&scip_path, local_scopres_scip_index(root.path(), false)).unwrap();
    let import = |origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    let _report_a = import("A");
    let report_b = import("B");
    let old_generation = report_b.generation.clone();
    let src_g = "cxx . demo.c/ g#";
    let external = "cxx . external/ Missing#";

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let gen = s.snapshot_id().to_string();
    assert_eq!(gen, old_generation);
    let rows_a = s.store().scip_relationships(Some("A")).unwrap();
    let rows_b = s.store().scip_relationships(Some("B")).unwrap();
    let row_a_local0 = rows_a
        .iter()
        .find(|r| r.source_symbol == src_g && r.target_symbol == "local 0")
        .unwrap();
    let row_b_local0 = rows_b
        .iter()
        .find(|r| r.source_symbol == src_g && r.target_symbol == "local 0")
        .unwrap();
    let source_g_id = row_a_local0.source_symbol_id;
    assert_eq!(source_g_id, row_b_local0.source_symbol_id);
    assert_ne!(row_a_local0.target_symbol_id, row_b_local0.target_symbol_id);
    let external_id = rows_a
        .iter()
        .find(|r| r.source_symbol == src_g && r.target_symbol == external)
        .unwrap()
        .target_symbol_id;

    let out_a = s
        .relationships_one_hop(
            &gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        )
        .unwrap();
    assert_eq!(out_a.snapshot_id, gen);
    assert_eq!(out_a.symbol_id, source_g_id);
    assert_eq!(out_a.direction, RelationshipDirection::Outgoing);
    assert_eq!(out_a.origin.as_deref(), Some("A"));
    assert_eq!(out_a.limit, DEFAULT_RELATIONSHIP_LIMIT);
    assert!(!out_a.truncated);
    assert_eq!(out_a.edges.len(), 4);
    assert!(out_a
        .edges
        .windows(2)
        .all(|pair| pair[0].relationship_id < pair[1].relationship_id));
    for edge in &out_a.edges {
        assert_eq!(edge.origin, "A");
        assert_eq!(edge.source_symbol, src_g);
        assert_eq!(edge.source_file.as_deref(), Some("demo.c"));
        assert_eq!(edge.source_symbol_id, source_g_id);
    }
    let out_a_again = s
        .relationships_one_hop(
            &gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        )
        .unwrap();
    assert_eq!(out_a, out_a_again, "stable order must be repeatable");

    let out_b = s
        .relationships_one_hop(
            &gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("B"),
            None,
        )
        .unwrap();
    assert_eq!(out_b.edges.len(), 4);
    assert!(out_b.edges.iter().all(|edge| edge.origin == "B"));
    assert_ne!(
        out_a
            .edges
            .iter()
            .find(|edge| edge.target_symbol == "local 0")
            .unwrap()
            .target_symbol_id,
        out_b
            .edges
            .iter()
            .find(|edge| edge.target_symbol == "local 0")
            .unwrap()
            .target_symbol_id
    );
    let out_all = s
        .relationships_one_hop(
            &gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            None,
            None,
        )
        .unwrap();
    assert_eq!(out_all.edges.len(), 8);
    assert!(out_all.edges.iter().any(|edge| edge.origin == "A"));
    assert!(out_all.edges.iter().any(|edge| edge.origin == "B"));
    assert_eq!(
        out_all
            .edges
            .iter()
            .filter(|edge| edge.origin == "A")
            .cloned()
            .collect::<Vec<_>>(),
        out_a.edges
    );
    assert_eq!(
        out_all
            .edges
            .iter()
            .filter(|edge| edge.origin == "B")
            .cloned()
            .collect::<Vec<_>>(),
        out_b.edges
    );

    let in_a = s
        .relationships_one_hop(
            &gen,
            row_a_local0.target_symbol_id,
            RelationshipDirection::Incoming,
            Some("A"),
            Some(1),
        )
        .unwrap();
    assert_eq!(in_a.edges.len(), 1);
    assert!(!in_a.truncated);
    assert_eq!(in_a.edges[0].source_symbol_id, source_g_id);
    assert_eq!(in_a.edges[0].origin, "A");
    assert_eq!(in_a.edges[0].source_file.as_deref(), Some("demo.c"));
    assert!(in_a.edges[0].is_type_definition);
    assert!(!in_a.edges[0].is_reference);
    assert!(!in_a.edges[0].is_implementation);
    assert!(!in_a.edges[0].is_definition);
    let in_b_wrong_origin = s
        .relationships_one_hop(
            &gen,
            row_b_local0.target_symbol_id,
            RelationshipDirection::Incoming,
            Some("A"),
            None,
        )
        .unwrap();
    assert!(in_b_wrong_origin.edges.is_empty());
    assert!(!in_b_wrong_origin.truncated);

    let in_external = s
        .relationships_one_hop(
            &gen,
            external_id,
            RelationshipDirection::Incoming,
            None,
            None,
        )
        .unwrap();
    assert_eq!(in_external.edges.len(), 2);
    assert!(in_external
        .edges
        .iter()
        .all(|edge| edge.source_file.as_deref() == Some("demo.c")));
    assert!(in_external.edges.iter().all(|edge| edge.is_reference));
    assert!(in_external.edges.iter().all(|edge| !edge.is_implementation));
    assert!(in_external
        .edges
        .iter()
        .all(|edge| !edge.is_type_definition));
    assert!(in_external.edges.iter().all(|edge| !edge.is_definition));

    let limited = s
        .relationships_one_hop(
            &gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            Some(2),
        )
        .unwrap();
    assert_eq!(limited.limit, 2);
    assert_eq!(limited.edges.len(), 2);
    assert!(limited.truncated);
    assert_eq!(limited.edges, out_a.edges[..2].to_vec());

    let wrong_pin = s
        .relationships_one_hop(
            "gen-not-loaded",
            source_g_id,
            RelationshipDirection::Outgoing,
            None,
            None,
        )
        .unwrap_err();
    match wrong_pin {
        RelationshipQueryError::SnapshotMismatch { requested, loaded } => {
            assert_eq!(requested, "gen-not-loaded");
            assert_eq!(loaded, gen);
        }
        other => panic!("expected SnapshotMismatch, got {other:?}"),
    }
    assert!(matches!(
        s.relationships_one_hop(
            &gen,
            i64::MAX / 2,
            RelationshipDirection::Outgoing,
            None,
            None,
        ),
        Err(RelationshipQueryError::UnknownSymbol { symbol_id, .. }) if symbol_id == i64::MAX / 2
    ));
    for invalid in [0usize, MAX_RELATIONSHIP_LIMIT + 1] {
        assert!(matches!(
            s.relationships_one_hop(
                &gen,
                source_g_id,
                RelationshipDirection::Outgoing,
                None,
                Some(invalid),
            ),
            Err(RelationshipQueryError::InvalidLimit { limit, max })
                if limit == invalid && max == MAX_RELATIONSHIP_LIMIT
        ));
    }
    drop(s);

    fs::write(&scip_path, local_scopres_scip_index(root.path(), true)).unwrap();
    let replaced = import("A");
    assert_ne!(replaced.generation, old_generation);
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let new_gen = s.snapshot_id().to_string();
    assert_eq!(new_gen, replaced.generation);
    assert!(s
        .relationships_one_hop(
            &new_gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        )
        .unwrap()
        .edges
        .is_empty());
    let out_b_after = s
        .relationships_one_hop(
            &new_gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("B"),
            None,
        )
        .unwrap();
    assert_eq!(out_b_after.edges.len(), 4);
    assert_eq!(out_b_after.edges, out_b.edges);
    assert_eq!(
        s.relationships_one_hop(
            &new_gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            None,
            None,
        )
        .unwrap()
        .edges,
        out_b.edges
    );
    drop(s);

    let old = Searcher::open_generation(root.path(), idx.path(), &old_generation).unwrap();
    let old_out_a = old
        .relationships_one_hop(
            &old_generation,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        )
        .unwrap();
    assert_eq!(old_out_a.edges, out_a.edges);
    assert_eq!(
        old.relationships_one_hop(
            &old_generation,
            source_g_id,
            RelationshipDirection::Outgoing,
            Some("B"),
            None,
        )
        .unwrap()
        .edges,
        out_b.edges
    );
    assert!(matches!(
        old.relationships_one_hop(
            &new_gen,
            source_g_id,
            RelationshipDirection::Outgoing,
            None,
            None,
        ),
        Err(RelationshipQueryError::SnapshotMismatch { requested, loaded })
            if requested == new_gen && loaded == old_generation
    ));
}

#[test]
fn old_format_22_snapshot_without_origin_indexes_fails_closed_for_explicit_origin() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("demo.c"), "int g; int x; int y;\n").unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("locals.scip");
    fs::write(&scip_path, local_scopres_scip_index(root.path(), false)).unwrap();
    let report = import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "A".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let gen = report.generation;

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().scip_relationships(Some("A")).unwrap();
    let row = rows
        .iter()
        .find(|row| row.source_symbol == "cxx . demo.c/ g#" && row.target_symbol == "local 0")
        .or_else(|| rows.first())
        .expect("imported relationship row");
    let source_id = row.source_symbol_id;
    let target_id = row.target_symbol_id;
    drop(s);

    // Simulate a pre-index format-22 snapshot: drop only the two new
    // explicit-origin composite indexes, leaving the old format-22 schema.
    let db_path = idx
        .path()
        .join("generations")
        .join(&gen)
        .join("index.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "DROP INDEX idx_relationships_source_origin;
         DROP INDEX idx_relationships_target_origin;",
    )
    .unwrap();
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN (
               'idx_relationships_source_origin', 'idx_relationships_target_origin')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);
    drop(conn);

    // The old snapshot still opens and unfiltered queries still work, but
    // explicit-origin queries fail closed instead of silently scanning.
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(s.snapshot_id(), gen);
    let outgoing = s
        .relationships_one_hop(
            &gen,
            source_id,
            RelationshipDirection::Outgoing,
            Some("A"),
            None,
        )
        .unwrap_err();
    assert!(
        matches!(
            outgoing,
            RelationshipQueryError::MissingOriginIndex {
                index: "idx_relationships_source_origin"
            }
        ),
        "{outgoing:?}"
    );
    assert!(outgoing.to_string().contains("fresh index"));
    assert!(outgoing.to_string().contains("re-import SCIP"));
    let incoming = s
        .relationships_one_hop(
            &gen,
            target_id,
            RelationshipDirection::Incoming,
            Some("A"),
            None,
        )
        .unwrap_err();
    assert!(
        matches!(
            incoming,
            RelationshipQueryError::MissingOriginIndex {
                index: "idx_relationships_target_origin"
            }
        ),
        "{incoming:?}"
    );
    let all = s
        .relationships_one_hop(&gen, source_id, RelationshipDirection::Outgoing, None, None)
        .unwrap();
    assert_eq!(all.edges.len(), rows.len());
}
