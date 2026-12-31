//! Real scip-java fixture relationship observation tests (#41).
//!
//! These tests inspect the committed real-producer artifact only: raw
//! `SymbolInformation.relationships` endpoints/flags, exact source positions,
//! and same-name unrelated negative coverage. They do not change store schema
//! or expose a graph API.

use xref_scip::{
    document_facts, parse_index, OccurrenceRole, ScipDocumentFacts, ScipRelationKind,
    DEFAULT_MAX_INDEX_BYTES,
};

const FIXTURE_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/scip-fixture-java");

fn fixture_bytes() -> Vec<u8> {
    std::fs::read(format!("{FIXTURE_ROOT}/index.scip")).expect("read committed Java SCIP fixture")
}

fn facts_for_docs() -> Vec<ScipDocumentFacts> {
    let idx = parse_index(&fixture_bytes(), DEFAULT_MAX_INDEX_BYTES).unwrap();
    assert_eq!(idx.documents.len(), 8, "8 Java documents in pinned fixture");
    assert!(idx.external_symbols.is_empty());
    idx.documents
        .iter()
        .map(|doc| {
            let source = std::fs::read_to_string(format!("{FIXTURE_ROOT}/{}", doc.relative_path))
                .unwrap_or_else(|e| panic!("read source {}: {e}", doc.relative_path))
                // Windows Git checkouts may convert LF to CRLF; the committed
                // SCIP byte offsets/source manifest use canonical LF bytes.
                .replace("\r\n", "\n");
            document_facts(doc, &source, &doc.relative_path).unwrap()
        })
        .collect()
}

fn doc<'a>(docs: &'a [ScipDocumentFacts], path: &str) -> &'a ScipDocumentFacts {
    docs.iter()
        .find(|d| d.path == path)
        .unwrap_or_else(|| panic!("missing document {path}"))
}

fn only_occurrence<'a>(
    facts: &'a ScipDocumentFacts,
    symbol: &str,
    role: OccurrenceRole,
) -> &'a xref_scip::ScipOccurrenceFacts {
    let matches: Vec<_> = facts
        .occurrences
        .iter()
        .filter(|o| o.raw_symbol == symbol && o.role == role)
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "{}: expected exactly one {role:?} occurrence of {symbol}, got {}",
        facts.path,
        matches.len()
    );
    matches[0]
}

fn assert_position(
    occ: &xref_scip::ScipOccurrenceFacts,
    start_byte: u32,
    end_byte: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
) {
    assert_eq!(
        (
            occ.start_byte,
            occ.end_byte,
            occ.line,
            occ.col,
            occ.end_line,
            occ.end_col
        ),
        (start_byte, end_byte, line, col, end_line, end_col)
    );
}

#[test]
fn committed_java_fixture_raw_relationships_flags_and_positions() {
    let docs = facts_for_docs();
    let mut relationships = Vec::new();
    for facts in &docs {
        for rel in &facts.relationships {
            relationships.push((facts.path.clone(), rel.clone()));
        }
    }
    assert_eq!(
        relationships.len(),
        6,
        "two classes + two methods, both directions for methods"
    );

    let find = |source: &str, target: &str| {
        relationships
            .iter()
            .find(|(_, r)| r.source_symbol == source && r.target_symbol == target)
            .unwrap_or_else(|| panic!("missing relationship {source} -> {target}"))
            .clone()
    };

    let speaker = "scip-java maven . . demo/Speaker#";
    let speaker_speak = "scip-java maven . . demo/Speaker#speak().";
    let cat = "scip-java maven . . demo/Cat#";
    let cat_speak = "scip-java maven . . demo/Cat#speak().";
    let animal = "scip-java maven . . demo/Animal#";
    let animal_sound = "scip-java maven . . demo/Animal#sound().";
    let dog = "scip-java maven . . demo/Dog#";
    let dog_sound = "scip-java maven . . demo/Dog#sound().";

    // Class implements/extends: subclass -> base/interface, implementation only.
    let (_, cat_to_speaker) = find(cat, speaker);
    assert!(cat_to_speaker.is_implementation);
    assert!(!cat_to_speaker.is_reference);
    assert!(!cat_to_speaker.is_type_definition);
    assert!(!cat_to_speaker.is_definition);
    assert_eq!(
        cat_to_speaker.typed_relations,
        vec![ScipRelationKind::Implementation]
    );

    let (_, cat_speak_to_speaker) = find(cat_speak, speaker_speak);
    assert!(cat_speak_to_speaker.is_implementation);
    assert!(cat_speak_to_speaker.is_reference);
    assert_eq!(
        cat_speak_to_speaker.typed_relations,
        vec![
            ScipRelationKind::Implementation,
            ScipRelationKind::Reference
        ]
    );
    // scip-java emits the reverse method edge too; preserve raw endpoints.
    let (_, speaker_to_cat_speak) = find(speaker_speak, cat_speak);
    assert!(speaker_to_cat_speak.is_implementation);
    assert!(speaker_to_cat_speak.is_reference);
    assert_eq!(
        speaker_to_cat_speak.typed_relations,
        cat_speak_to_speaker.typed_relations
    );

    // Existing abstract base -> override pair remains producer-flagged.
    let (_, dog_to_animal) = find(dog, animal);
    assert!(dog_to_animal.is_implementation);
    assert!(!dog_to_animal.is_reference);
    assert_eq!(
        dog_to_animal.typed_relations,
        vec![ScipRelationKind::Implementation]
    );
    let (_, dog_sound_to_animal) = find(dog_sound, animal_sound);
    assert!(dog_sound_to_animal.is_implementation);
    assert!(dog_sound_to_animal.is_reference);
    let (_, animal_to_dog_sound) = find(animal_sound, dog_sound);
    assert!(animal_to_dog_sound.is_implementation);
    assert!(animal_to_dog_sound.is_reference);
    assert_eq!(
        dog_sound_to_animal.typed_relations,
        animal_to_dog_sound.typed_relations
    );

    // Every recorded relation has at least one explicit SCIP flag and a
    // source document that owns the source symbol.
    for (path, rel) in &relationships {
        assert!(
            rel.has_flag_evidence(),
            "{path}: relationship without flags must not be recorded as typed evidence"
        );
        assert!(
            docs.iter()
                .find(|d| d.path == *path)
                .unwrap()
                .symbols
                .iter()
                .any(|s| s.raw_symbol == rel.source_symbol),
            "{path}: source symbol missing from symbols"
        );
    }

    // Exact source positions for all new interface/base/implementation files.
    let speaker_doc = doc(&docs, "src/demo/Speaker.java");
    assert_position(
        only_occurrence(speaker_doc, speaker, OccurrenceRole::Definition),
        32,
        39,
        3,
        18,
        3,
        25,
    );
    assert_position(
        only_occurrence(speaker_doc, speaker_speak, OccurrenceRole::Definition),
        53,
        58,
        4,
        12,
        4,
        17,
    );

    let cat_doc = doc(&docs, "src/demo/Cat.java");
    assert_position(
        only_occurrence(cat_doc, cat, OccurrenceRole::Definition),
        28,
        31,
        3,
        14,
        3,
        17,
    );
    assert_position(
        only_occurrence(cat_doc, cat_speak, OccurrenceRole::Definition),
        85,
        90,
        5,
        19,
        5,
        24,
    );
    assert_position(
        only_occurrence(cat_doc, speaker, OccurrenceRole::Reference),
        43,
        50,
        3,
        29,
        3,
        36,
    );

    let animal_doc = doc(&docs, "src/demo/Animal.java");
    assert_position(
        only_occurrence(animal_doc, animal, OccurrenceRole::Definition),
        37,
        43,
        3,
        23,
        3,
        29,
    );
    assert_position(
        only_occurrence(animal_doc, animal_sound, OccurrenceRole::Definition),
        73,
        78,
        4,
        28,
        4,
        33,
    );

    let dog_doc = doc(&docs, "src/demo/Dog.java");
    assert_position(
        only_occurrence(dog_doc, dog, OccurrenceRole::Definition),
        28,
        31,
        3,
        14,
        3,
        17,
    );
    assert_position(
        only_occurrence(dog_doc, dog_sound, OccurrenceRole::Definition),
        81,
        86,
        5,
        19,
        5,
        24,
    );
}

#[test]
fn same_name_unrelated_class_has_no_relationship_evidence() {
    let docs = facts_for_docs();

    // other/Animal is a real class with the same simple name/method name as
    // demo/Animal, but unrelated: no raw relationships at all.
    let other = doc(&docs, "src/other/Animal.java");
    assert!(
        other.relationships.is_empty(),
        "unrelated same-name class must have no relationships: {:?}",
        other.relationships
    );
    let other_animal = "scip-java maven . . other/Animal#";
    let other_sound = "scip-java maven . . other/Animal#sound().";
    assert_position(
        only_occurrence(other, other_animal, OccurrenceRole::Definition),
        29,
        35,
        3,
        14,
        3,
        20,
    );
    assert_position(
        only_occurrence(other, other_sound, OccurrenceRole::Definition),
        56,
        61,
        4,
        19,
        4,
        24,
    );

    let all: Vec<_> = docs.iter().flat_map(|d| d.relationships.iter()).collect();
    for rel in &all {
        for endpoint in [&rel.source_symbol, &rel.target_symbol] {
            assert!(
                !endpoint.starts_with("scip-java maven . . other/Animal#"),
                "same-name unrelated class must not enter relationships: {rel:?}"
            );
            assert!(
                !endpoint.contains("other/Animal#sound()"),
                "same-name method must not enter relationships: {rel:?}"
            );
        }
    }
    // No edge may connect the two classes via simple-name-only matching.
    assert!(all
        .iter()
        .all(|rel| !(rel.source_symbol.contains("other/Animal#")
            || rel.target_symbol.contains("other/Animal#"))));

    // Every committed relationship endpoint uses a package-qualified symbol,
    // never just `demo/Animal#sound()` vs `other/Animal#sound()` confusion.
    let demo_animal = doc(&docs, "src/demo/Animal.java");
    assert!(demo_animal.relationships.iter().any(|rel| rel.source_symbol
        == "scip-java maven . . demo/Animal#sound()."
        && rel.target_symbol == "scip-java maven . . demo/Dog#sound()."));
    assert!(demo_animal
        .relationships
        .iter()
        .all(|rel| rel.target_symbol.starts_with("scip-java maven . . demo/")));
}

#[test]
fn committed_source_manifest_matches_new_fixture_revision() {
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(format!("{FIXTURE_ROOT}/index.scip.source.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["revision"], "fixture-java-20261217");
    let documents = manifest["documents"].as_object().unwrap();
    assert_eq!(documents.len(), 8);
    for path in [
        "src/demo/Speaker.java",
        "src/demo/Cat.java",
        "src/other/Animal.java",
    ] {
        assert!(
            documents.contains_key(path),
            "source manifest missing {path}"
        );
    }
    let build = manifest["build_inputs"].as_str().unwrap();
    assert!(build.contains("scip-java 0.14.2"));
    assert!(build.contains("scip-javac 0.14.2"));
    assert!(build.contains("21.0.13.1"));
}
