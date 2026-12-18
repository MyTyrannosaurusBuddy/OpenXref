//! Real scip-clang generated-header provenance and change evidence (#61).
//!
//! The committed artifacts come from `tools/scip-fixture-generated/`: a single
//! small C++20 fixture whose header is produced by a deterministic Python
//! generator from two inputs (v1/v2), with a real `scip-clang 0.4.3` +
//! `clang++ 18.1.3` run for each variant. Tests consume the raw producer
//! artifacts, rewriting only SCIP metadata `project_root` so the same real
//! facts can be imported from a cross-platform temporary stage.

use std::fs;
use std::path::{Path, PathBuf};

use protobuf::Message;
use scip::types::Index;
use serde_json::Value;
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
use xref_index::store::XrefLocSpan;

const FIXTURE_ROOT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/scip-fixture-generated"
);
const ORIGIN: &str = "scip-clang@0.4.3+clang18.1.3+generated";
const REVISION: &str = "fixture-cpp-generated-20261218";
const GENERATOR_SHA256: &str = "4e897337ace8a05138e905c65c2e39ff146a3d9adf0d01e4ce92cd48e15658a3";
const INPUT_V1_SHA256: &str = "a6928f0151755d76d725f46c2876fcca36e0d8f728d4bfa0d5c5cc3201ab04ea";
const INPUT_V2_SHA256: &str = "097dcad50afed21cb04f7374766e2d9517acf3ec65a0e27d58f8811b5920c123";
const HEADER_V1_SHA256: &str = "5fa338f082c6422b3bd216fff9d2e05a96ad58d8530ca68b21bcfe6174c70562";
const HEADER_V2_SHA256: &str = "d12279b73984cd0121f9202480457e64015fb784728da57af9630cfec5242bb1";
const COMPDB_V1_SHA256: &str = "ee2acb04c91afbaed4482370f57cd4eba4b429e65a3bb98dcb1f236959436bcf";
const COMPDB_V2_SHA256: &str = "7da05535a80a8c22dce187a210ebeab060df17d6c7f67b67d1517ddc3d8ad9ac";

fn lf_bytes(path: &Path) -> Vec<u8> {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n");
    text.into_bytes()
}

fn variant_header(variant: &str) -> Vec<u8> {
    lf_bytes(
        &PathBuf::from(FIXTURE_ROOT)
            .join("generated")
            .join(variant)
            .join("include/generated_config.h"),
    )
}

fn main_source() -> Vec<u8> {
    lf_bytes(&PathBuf::from(FIXTURE_ROOT).join("src/main.cpp"))
}

fn line_col_of(bytes: &[u8], needle: &str) -> (u32, u32) {
    let text = std::str::from_utf8(bytes).expect("fixture source is UTF-8");
    for (line_idx, line) in text.lines().enumerate() {
        if let Some(byte_idx) = line.find(needle) {
            let col = line[..byte_idx].chars().count() as u32 + 1;
            return (line_idx as u32 + 1, col);
        }
    }
    panic!("{needle:?} not found");
}

fn write_stage_file(stage: &Path, rel: &str, bytes: &[u8]) {
    let dst = stage.join(rel);
    fs::create_dir_all(dst.parent().unwrap()).unwrap();
    fs::write(dst, bytes).unwrap();
}

fn stage_variant(stage: &Path, variant: &str) {
    write_stage_file(
        stage,
        "include/generated_config.h",
        &variant_header(variant),
    );
    write_stage_file(stage, "src/main.cpp", &main_source());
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

fn import_generated(
    index_dir: &Path,
    scip_path: &Path,
    manifest_name: &str,
    strict: bool,
) -> anyhow::Result<xref_index::pipeline::ScipImportReport> {
    import_scip(&ScipImportOptions {
        index_dir: index_dir.to_path_buf(),
        scip_path: scip_path.to_path_buf(),
        origin: ORIGIN.to_string(),
        strict,
        trusted: true,
        source_manifest: Some(PathBuf::from(FIXTURE_ROOT).join(manifest_name)),
    })
}

fn generation_manifest(index_dir: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            index_dir
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn generation_names(index_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(index_dir.join("generations"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn db_path(index_dir: &Path, generation: &str) -> PathBuf {
    index_dir
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn db_hash(index_dir: &Path, generation: &str) -> String {
    blake3::hash(&fs::read(db_path(index_dir, generation)).unwrap())
        .to_hex()
        .to_string()
}

fn loc_path_line(loc: Option<&XrefLocSpan>) -> Option<(&str, u32, u32)> {
    loc.map(|l| (l.path.as_str(), l.line, l.col))
}

fn assert_origin_evidence(searcher: &Searcher, def_line: u32, macro_line: u32) {
    let main_file = searcher
        .store()
        .file_by_path("src/main.cpp")
        .unwrap()
        .unwrap();

    // Real scip-clang resolves the call at src/main.cpp:4:10 to the inline
    // generated_value() definition in the generated header.
    let call = searcher
        .store()
        .xref_at_with_origin(main_file.id, 4, 10, Some(ORIGIN))
        .unwrap();
    assert_eq!(call.status, "resolved");
    assert_eq!(call.targets.len(), 1, "{:?}", call.targets);
    let target = &call.targets[0];
    assert_eq!(
        (
            target.name.as_str(),
            target.kind.as_str(),
            target.scheme.as_str(),
            target.confidence.as_str()
        ),
        ("generated_value", "method", "scip", "exact")
    );
    assert_eq!(target.origins, vec![ORIGIN.to_string()]);
    assert_eq!(
        loc_path_line(target.location.as_ref()),
        Some(("include/generated_config.h", def_line, 12)),
        "generated_value definition line follows the generated header"
    );
    let refs = searcher
        .store()
        .refs_for_symbol_page_with_origin(target.symbol_id, 100, 0, Some(ORIGIN))
        .unwrap();
    let ref_locs: Vec<(String, u32, u32)> = refs
        .iter()
        .map(|r| (r.path.clone(), r.line, r.col))
        .collect();
    assert_eq!(
        ref_locs,
        vec![("src/main.cpp".to_string(), 4, 10)],
        "generated_value reference points at the source call site"
    );

    // The macro reference at src/main.cpp:4:30 resolves to the generated
    // macro definition; scip-clang's macro symbol records its source line.
    let macro_use = searcher
        .store()
        .xref_at_with_origin(main_file.id, 4, 30, Some(ORIGIN))
        .unwrap();
    assert_eq!(macro_use.status, "resolved");
    assert_eq!(macro_use.targets.len(), 1, "{:?}", macro_use.targets);
    let macro_target = &macro_use.targets[0];
    assert_eq!(
        (
            macro_target.kind.as_str(),
            macro_target.scheme.as_str(),
            macro_target.confidence.as_str()
        ),
        ("macro", "scip", "exact")
    );
    assert_eq!(
        loc_path_line(macro_target.location.as_ref()),
        Some(("include/generated_config.h", macro_line, 9))
    );
    assert!(
        macro_target
            .raw_symbol
            .contains(&format!("include/generated_config.h:{macro_line}:9")),
        "unexpected macro raw symbol: {}",
        macro_target.raw_symbol
    );
    let macro_refs = searcher
        .store()
        .refs_for_symbol_page_with_origin(macro_target.symbol_id, 100, 0, Some(ORIGIN))
        .unwrap();
    let macro_ref_locs: Vec<(String, u32, u32)> = macro_refs
        .iter()
        .map(|r| (r.path.clone(), r.line, r.col))
        .collect();
    assert_eq!(macro_ref_locs, vec![("src/main.cpp".to_string(), 4, 30)]);
}

#[test]
fn generated_header_manifest_fixes_versions_commands_and_hashes() {
    let v1 = variant_header("v1");
    let v2 = variant_header("v2");
    let main = main_source();
    assert_ne!(v1, v2, "two generator inputs must produce different bytes");
    assert_eq!(
        line_col_of(&v1, "generated_value"),
        (5, 12),
        "v1 generated_value definition"
    );
    assert_eq!(
        line_col_of(&v2, "generated_value"),
        (6, 12),
        "v2 generated_value definition"
    );
    assert_eq!(line_col_of(&v1, "GENERATED_VERSION"), (4, 9));
    assert_eq!(line_col_of(&v2, "GENERATED_VERSION"), (5, 9));
    assert_eq!(line_col_of(&main, "generated_value"), (4, 10));
    assert_eq!(line_col_of(&main, "GENERATED_VERSION"), (4, 30));

    for (variant, header, input_sha, header_sha, compdb_sha) in [
        (
            "v1",
            &v1,
            INPUT_V1_SHA256,
            HEADER_V1_SHA256,
            COMPDB_V1_SHA256,
        ),
        (
            "v2",
            &v2,
            INPUT_V2_SHA256,
            HEADER_V2_SHA256,
            COMPDB_V2_SHA256,
        ),
    ] {
        let manifest_path =
            PathBuf::from(FIXTURE_ROOT).join(format!("index-{variant}.scip.source.json"));
        let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["format"], 1);
        assert_eq!(manifest["algorithm"], "blake3");
        assert_eq!(manifest["revision"], REVISION);
        let docs = manifest["documents"].as_object().unwrap();
        assert_eq!(docs.len(), 2);
        let expected_header = blake3::hash(header).to_hex().to_string();
        let expected_main = blake3::hash(&main).to_hex().to_string();
        assert_eq!(
            docs["include/generated_config.h"]
                .as_str()
                .unwrap()
                .to_ascii_lowercase(),
            expected_header
        );
        assert_eq!(
            docs["src/main.cpp"].as_str().unwrap().to_ascii_lowercase(),
            expected_main
        );

        let build_inputs = manifest["build_inputs"].as_str().unwrap();
        assert!(
            build_inputs.len() <= 512,
            "build_inputs must fit the manifest contract"
        );
        for expected in [
            "scip-clang 0.4.3",
            "clang 18.1.3 (1ubuntu1)",
            &format!("gen_header.py sha256 {GENERATOR_SHA256}"),
            &format!("inputs/{variant}.json sha256 {input_sha}"),
            &format!("header sha256 {header_sha}"),
            &format!("compdb.{variant} sha256 {compdb_sha}"),
            &format!(
                "cmd python3 gen_header.py --input inputs/{variant}.json \
                 --output include/generated_config.h"
            ),
            "flags -std=c++20 -Iinclude",
        ] {
            assert!(
                build_inputs.contains(expected),
                "build_inputs missing {expected:?}: {build_inputs}"
            );
        }
    }
}

#[test]
fn generated_header_artifacts_reject_stale_import_degrade_and_recover_keep_pinned() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let v1_header = variant_header("v1");
    let v2_header = variant_header("v2");
    stage_variant(&stage, "v1");

    // Base L1 snapshot over the generated v1 header.
    let build_v1 = build_index(&IndexOptions::new(&stage, idx.path())).unwrap();
    assert!(!build_v1.noop);

    let v1_scip = root.path().join("index-v1.scip");
    fs::write(&v1_scip, patched_artifact("index-v1.scip", &stage)).unwrap();
    let report_v1 =
        import_generated(idx.path(), &v1_scip, "index-v1.scip.source.json", true).unwrap();
    assert_eq!(
        (report_v1.documents, report_v1.covered, report_v1.skipped),
        (2, 2, 0)
    );
    assert_eq!(
        (
            report_v1.matched,
            report_v1.mismatched,
            report_v1.unverified
        ),
        (2, 0, 0)
    );
    assert_eq!(report_v1.manifest_source, "explicit");
    assert_eq!(report_v1.revision.as_deref(), Some(REVISION));
    assert_eq!(report_v1.external_symbols, 0);
    let v1_generation = report_v1.generation.clone();
    let v1_manifest = generation_manifest(idx.path(), &v1_generation);
    assert_eq!(v1_manifest["import"]["exact_documents"], 2);
    assert_eq!(v1_manifest["import"]["mismatched"], 0);
    assert!(v1_manifest["import"]["build_inputs"]
        .as_str()
        .unwrap()
        .contains(&format!("header sha256 {HEADER_V1_SHA256}")));
    let v1_db_hash = db_hash(idx.path(), &v1_generation);

    let searcher = Searcher::open(&stage, idx.path()).unwrap();
    assert_eq!(searcher.generation(), v1_generation);
    assert_eq!(
        searcher.read_file("include/generated_config.h").unwrap(),
        v1_header
    );
    assert_origin_evidence(&searcher, 5, 4);
    drop(searcher);

    // Regenerate the header to v2 and rebuild the L1 snapshot. The changed
    // header invalidates the previous origin coverage in the new generation.
    write_stage_file(&stage, "include/generated_config.h", &v2_header);
    let build_v2 = build_index(&IndexOptions::new(&stage, idx.path())).unwrap();
    assert!(!build_v2.noop);
    assert_ne!(build_v2.generation, v1_generation);

    // The old v1 artifact is stale against the v2 source bytes: strict import
    // must fail through the existing source-manifest contract and publish
    // nothing.
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generations_before = generation_names(idx.path());
    let err =
        import_generated(idx.path(), &v1_scip, "index-v1.scip.source.json", true).unwrap_err();
    assert!(
        err.to_string()
            .contains("fingerprint mismatch for include/generated_config.h"),
        "{err:#}"
    );
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before,
        "strict failure must not publish a generation"
    );
    assert_eq!(
        generation_names(idx.path()),
        generations_before,
        "strict failure must clean its staging generation"
    );
    assert_eq!(db_hash(idx.path(), &v1_generation), v1_db_hash);

    // Non-strict import is the explicit degraded path: unchanged main.cpp is
    // matched/imported while the changed generated header is counted as
    // mismatched and skipped (no stale header facts).
    let report_degraded =
        import_generated(idx.path(), &v1_scip, "index-v1.scip.source.json", false).unwrap();
    assert_eq!(
        (
            report_degraded.documents,
            report_degraded.covered,
            report_degraded.skipped
        ),
        (2, 1, 0)
    );
    assert_eq!(
        (
            report_degraded.matched,
            report_degraded.mismatched,
            report_degraded.unverified
        ),
        (1, 1, 0)
    );
    let degraded_manifest = generation_manifest(idx.path(), &report_degraded.generation);
    assert_eq!(degraded_manifest["import"]["matched"], 1);
    assert_eq!(degraded_manifest["import"]["mismatched"], 1);
    assert_eq!(degraded_manifest["import"]["covered"], 1);
    assert_eq!(degraded_manifest["import"]["exact_documents"], 1);
    let degraded = Searcher::open(&stage, idx.path()).unwrap();
    let degraded_conn = degraded.store().conn();
    let covered_header: i64 = degraded_conn
        .query_row(
            "SELECT COUNT(*) FROM document_coverage dc
             JOIN files f ON f.id=dc.file_id
             WHERE dc.origin=?1 AND f.path='include/generated_config.h'",
            [ORIGIN],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(covered_header, 0, "mismatched header must not be covered");
    let stale_header_locations: i64 = degraded_conn
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations l
             JOIN files f ON f.id=l.file_id
             WHERE l.origin=?1 AND f.path='include/generated_config.h'",
            [ORIGIN],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stale_header_locations, 0,
        "mismatched header must not retain or create SCIP header locations"
    );
    drop(degraded);

    // Rebuilding the producer artifact against the regenerated header and
    // strict-importing it restores exact generated-header evidence.
    let v2_scip = root.path().join("index-v2.scip");
    fs::write(&v2_scip, patched_artifact("index-v2.scip", &stage)).unwrap();
    let report_v2 =
        import_generated(idx.path(), &v2_scip, "index-v2.scip.source.json", true).unwrap();
    assert_eq!(
        (report_v2.documents, report_v2.covered, report_v2.skipped),
        (2, 2, 0)
    );
    assert_eq!(
        (
            report_v2.matched,
            report_v2.mismatched,
            report_v2.unverified
        ),
        (2, 0, 0)
    );
    let v2_manifest = generation_manifest(idx.path(), &report_v2.generation);
    assert_eq!(v2_manifest["import"]["exact_documents"], 2);
    assert_eq!(v2_manifest["import"]["mismatched"], 0);
    assert!(v2_manifest["import"]["build_inputs"]
        .as_str()
        .unwrap()
        .contains(&format!("header sha256 {HEADER_V2_SHA256}")));

    let current = Searcher::open(&stage, idx.path()).unwrap();
    assert_eq!(current.generation(), report_v2.generation);
    assert_eq!(
        current.read_file("include/generated_config.h").unwrap(),
        v2_header
    );
    assert_origin_evidence(&current, 6, 5);
    drop(current);

    // The old v1 imported generation is retained, byte-identical and still
    // reads the v1 header bytes and v1 generated_value/macro lines even
    // though the live stage now holds v2.
    assert_eq!(db_hash(idx.path(), &v1_generation), v1_db_hash);
    let pinned = Searcher::open_generation(&stage, idx.path(), &v1_generation).unwrap();
    assert_eq!(pinned.generation(), v1_generation);
    assert_eq!(
        pinned.read_file("include/generated_config.h").unwrap(),
        v1_header,
        "pinned generation keeps its immutable v1 header bytes"
    );
    assert_eq!(pinned.read_file("src/main.cpp").unwrap(), main_source());
    assert_origin_evidence(&pinned, 5, 4);
}
