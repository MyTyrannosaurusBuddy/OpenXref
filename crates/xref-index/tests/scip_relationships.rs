//! Persistent SCIP relationship evidence tests (#41 store slice).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use protobuf::Message;
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
use xref_index::store::{ScipRelationshipRow, Store};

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
