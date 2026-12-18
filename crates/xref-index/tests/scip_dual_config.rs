//! Real scip-clang dual compile-configuration evidence (#39).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use protobuf::Message;
use scip::types::Index;
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
use xref_index::store::XrefLocSpan;

const FIXTURE_ROOT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/scip-fixture-cpp-dual"
);
const ORIGIN_ALPHA: &str = "scip-clang@0.4.3+clang18.1.3+USE_ALPHA";
const ORIGIN_BETA: &str = "scip-clang@0.4.3+clang18.1.3+USE_BETA";

fn stage_sources(stage: &Path) {
    for rel in ["include/dual.hpp", "src/impl.cpp", "src/entry.cpp"] {
        let src = PathBuf::from(FIXTURE_ROOT).join(rel);
        let text = fs::read_to_string(&src)
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
            .replace("\r\n", "\n");
        let dst = stage.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(dst, text).unwrap();
    }
}

fn patched_artifact(name: &str, stage: &Path) -> Vec<u8> {
    let bytes = fs::read(PathBuf::from(FIXTURE_ROOT).join(name))
        .unwrap_or_else(|e| panic!("read committed artifact {name}: {e}"));
    let mut index = Index::parse_from_bytes(&bytes).expect("committed SCIP artifact decodes");
    // Only the project root is rewritten so the same committed producer
    // documents can be strict-imported from a cross-platform temp stage.
    index
        .metadata
        .as_mut()
        .expect("fixture metadata")
        .project_root = format!("file://{}", stage.display());
    index.write_to_bytes().unwrap()
}

fn import_origin(
    index: &Path,
    scip_path: &Path,
    manifest_name: &str,
    origin: &str,
) -> xref_index::pipeline::ScipImportReport {
    let manifest = PathBuf::from(FIXTURE_ROOT).join(manifest_name);
    import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path: scip_path.to_path_buf(),
        origin: origin.to_string(),
        strict: true,
        trusted: true,
        source_manifest: Some(manifest),
    })
    .unwrap()
}

fn loc_path_line(loc: Option<&XrefLocSpan>) -> Option<(&str, u32, u32)> {
    loc.map(|l| (l.path.as_str(), l.line, l.col))
}

#[test]
fn committed_dual_config_artifacts_golden_point_refs_and_replace_isolate() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    stage_sources(&stage);
    build_index(&IndexOptions::new(&stage, idx.path())).unwrap();

    let alpha_scip = root.path().join("index-alpha.scip");
    let beta_scip = root.path().join("index-beta.scip");
    fs::write(&alpha_scip, patched_artifact("index-alpha.scip", &stage)).unwrap();
    fs::write(&beta_scip, patched_artifact("index-beta.scip", &stage)).unwrap();

    let report_a = import_origin(
        idx.path(),
        &alpha_scip,
        "index-alpha.scip.source.json",
        ORIGIN_ALPHA,
    );
    assert_eq!(
        (report_a.documents, report_a.covered, report_a.skipped),
        (3, 3, 0),
        "alpha strict import"
    );
    assert_eq!(
        (report_a.matched, report_a.mismatched, report_a.unverified),
        (3, 0, 0)
    );
    let report_b = import_origin(
        idx.path(),
        &beta_scip,
        "index-beta.scip.source.json",
        ORIGIN_BETA,
    );
    assert_eq!(
        (report_b.documents, report_b.covered, report_b.skipped),
        (3, 3, 0),
        "beta strict import"
    );
    assert_eq!(
        (report_b.matched, report_b.mismatched, report_b.unverified),
        (3, 0, 0)
    );
    let ab_generation = report_b.generation.clone();
    let ab_db = idx
        .path()
        .join("generations")
        .join(&ab_generation)
        .join("index.sqlite");
    let ab_hash = blake3::hash(&fs::read(&ab_db).unwrap())
        .to_hex()
        .to_string();

    let entry_source = fs::read_to_string(stage.join("src/entry.cpp")).unwrap();
    let entry_line = entry_source.lines().nth(2).expect("entry line 3");
    assert_eq!(entry_line, "int entry() { return choose(1); }");
    let choose_col = (entry_line.find("choose").unwrap() + 1) as u32;

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let entry = s.store().file_by_path("src/entry.cpp").unwrap().unwrap();
    let xa = s
        .store()
        .xref_at_with_origin(entry.id, 3, choose_col, Some(ORIGIN_ALPHA))
        .unwrap();
    let xb = s
        .store()
        .xref_at_with_origin(entry.id, 3, choose_col, Some(ORIGIN_BETA))
        .unwrap();
    eprintln!("alpha xref: {xa:?}");
    eprintln!("beta xref: {xb:?}");
    assert_eq!(xa.status, "resolved");
    assert_eq!(xb.status, "resolved");
    let ta = &xa.targets[0];
    let tb = &xb.targets[0];
    assert_eq!(ta.name, "choose");
    assert_eq!(tb.name, "choose");
    assert_eq!(ta.kind, "method", "scip-clang descriptor kind for choose");
    assert_eq!(tb.kind, "method");
    assert_ne!(
        ta.symbol_id, tb.symbol_id,
        "conditional configs are distinct overloads"
    );
    assert_eq!(
        loc_path_line(ta.location.as_ref()),
        Some(("src/impl.cpp", 4, 5)),
        "alpha target definition"
    );
    assert_eq!(
        loc_path_line(tb.location.as_ref()),
        Some(("src/impl.cpp", 6, 5)),
        "beta target definition"
    );
    assert_eq!(ta.confidence, "exact");
    assert_eq!(tb.confidence, "exact");
    let a_locs = s
        .store()
        .locations_for_symbol_in_origins(
            ta.symbol_id,
            Some(&HashSet::from([ORIGIN_ALPHA.to_string()])),
        )
        .unwrap();
    let b_locs = s
        .store()
        .locations_for_symbol_in_origins(
            tb.symbol_id,
            Some(&HashSet::from([ORIGIN_BETA.to_string()])),
        )
        .unwrap();
    // scip-clang emits the header declaration as a reference occurrence and
    // the implementation occurrence as the definition symbol location.
    assert_eq!(a_locs.len(), 1);
    assert_eq!(
        (a_locs[0].path.as_str(), a_locs[0].line, a_locs[0].col),
        ("src/impl.cpp", 4, 5)
    );
    assert_eq!(a_locs[0].origins, vec![ORIGIN_ALPHA.to_string()]);
    assert_eq!(b_locs.len(), 1);
    assert_eq!(
        (b_locs[0].path.as_str(), b_locs[0].line, b_locs[0].col),
        ("src/impl.cpp", 6, 5)
    );
    assert_eq!(b_locs[0].origins, vec![ORIGIN_BETA.to_string()]);

    let a_refs = s
        .store()
        .refs_for_symbol_page_with_origin(ta.symbol_id, 100, 0, Some(ORIGIN_ALPHA))
        .unwrap();
    let b_refs = s
        .store()
        .refs_for_symbol_page_with_origin(tb.symbol_id, 100, 0, Some(ORIGIN_BETA))
        .unwrap();
    let locs_of = |refs: &xref_index::store::RefsPage| -> Vec<(String, u32, u32)> {
        refs.iter()
            .map(|r| (r.path.clone(), r.line, r.col))
            .collect()
    };
    assert_eq!(
        locs_of(&a_refs),
        vec![
            ("include/dual.hpp".to_string(), 4, 5),
            ("src/entry.cpp".to_string(), 3, choose_col),
        ],
        "alpha refs: header declaration + shared call site"
    );
    assert_eq!(
        locs_of(&b_refs),
        vec![
            ("include/dual.hpp".to_string(), 6, 5),
            ("src/entry.cpp".to_string(), 3, choose_col),
        ],
        "beta refs: other overload declaration + same call site"
    );
    assert!(a_refs
        .iter()
        .all(|r| r.origins == vec![ORIGIN_ALPHA.to_string()]));
    assert!(b_refs
        .iter()
        .all(|r| r.origins == vec![ORIGIN_BETA.to_string()]));
    let beta_symbol_before = tb.symbol_id;
    let beta_ref_loc_before = locs_of(&b_refs);
    let old_alpha_symbol = ta.symbol_id;
    drop(s);

    // Replace origin A with the real beta artifact: A now resolves to the
    // beta definition, stale alpha facts disappear, B stays identical, and
    // the retained A+B generation is byte-identical and still resolves A
    // alpha/B beta.
    let report_replace = import_origin(
        idx.path(),
        &beta_scip,
        "index-beta.scip.source.json",
        ORIGIN_ALPHA,
    );
    assert_eq!((report_replace.covered, report_replace.matched), (3, 3));
    assert_ne!(report_replace.generation, ab_generation);
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let entry = s.store().file_by_path("src/entry.cpp").unwrap().unwrap();
    let xa_replaced = s
        .store()
        .xref_at_with_origin(entry.id, 3, choose_col, Some(ORIGIN_ALPHA))
        .unwrap();
    let xb_after = s
        .store()
        .xref_at_with_origin(entry.id, 3, choose_col, Some(ORIGIN_BETA))
        .unwrap();
    assert_eq!(xa_replaced.status, "resolved");
    assert_eq!(xb_after.status, "resolved");
    assert_eq!(
        loc_path_line(xa_replaced.targets[0].location.as_ref()),
        Some(("src/impl.cpp", 6, 5)),
        "replaced A must not retain stale alpha definition"
    );
    assert_eq!(
        loc_path_line(xb_after.targets[0].location.as_ref()),
        Some(("src/impl.cpp", 6, 5))
    );
    assert_eq!(
        xb_after.targets[0].symbol_id, beta_symbol_before,
        "replacing A must not change B identity"
    );
    let old_alpha_locs = s
        .store()
        .locations_for_symbol_in_origins(old_alpha_symbol, None)
        .unwrap();
    assert!(
        old_alpha_locs.is_empty(),
        "stale origin-A alpha symbol locations must be removed: {old_alpha_locs:?}"
    );
    let old_alpha_refs = s
        .store()
        .refs_for_symbol_page_with_origin(old_alpha_symbol, 100, 0, None)
        .unwrap();
    assert!(
        old_alpha_refs.is_empty(),
        "stale origin-A alpha refs must be removed: {old_alpha_refs:?}"
    );
    let b_refs_after = s
        .store()
        .refs_for_symbol_page_with_origin(beta_symbol_before, 100, 0, Some(ORIGIN_BETA))
        .unwrap();
    assert_eq!(locs_of(&b_refs_after), beta_ref_loc_before);
    let xa_refs_after = s
        .store()
        .refs_for_symbol_page_with_origin(
            xa_replaced.targets[0].symbol_id,
            100,
            0,
            Some(ORIGIN_ALPHA),
        )
        .unwrap();
    assert_eq!(
        locs_of(&xa_refs_after),
        vec![
            ("include/dual.hpp".to_string(), 6, 5),
            ("src/entry.cpp".to_string(), 3, choose_col),
        ],
        "replaced A uses beta artifact under its own origin"
    );
    drop(s);
    assert_eq!(
        blake3::hash(&fs::read(&ab_db).unwrap())
            .to_hex()
            .to_string(),
        ab_hash,
        "retained A+B generation must not change on origin A replace"
    );

    let old = Searcher::open_generation(root.path(), idx.path(), &ab_generation).unwrap();
    let entry = old.store().file_by_path("src/entry.cpp").unwrap().unwrap();
    let old_a = old
        .store()
        .xref_at_with_origin(entry.id, 3, choose_col, Some(ORIGIN_ALPHA))
        .unwrap();
    let old_b = old
        .store()
        .xref_at_with_origin(entry.id, 3, choose_col, Some(ORIGIN_BETA))
        .unwrap();
    assert_eq!(
        loc_path_line(old_a.targets[0].location.as_ref()),
        Some(("src/impl.cpp", 4, 5))
    );
    assert_eq!(
        loc_path_line(old_b.targets[0].location.as_ref()),
        Some(("src/impl.cpp", 6, 5))
    );
    assert_ne!(old_a.targets[0].symbol_id, old_b.targets[0].symbol_id);
}
