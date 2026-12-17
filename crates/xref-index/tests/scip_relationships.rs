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
