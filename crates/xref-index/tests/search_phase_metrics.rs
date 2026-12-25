//! Integration tests for opt-in full-text search phase metrics (#166).
//!
//! These tests use a small synthetic fixture built through the public index
//! pipeline and verify default/metrics parity, semantic counter invariants,
//! Unicode case-fold (Kelvin U+212A) correctness, full-scan detection,
//! cap/partial/truncation/order/coordinates, and wrong-query negative controls.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    byte_to_utf16_position, SearchHit, SearchOutcome, SearchPhaseMetrics, Searcher,
};
use xref_search::parse_query;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn fixture_files() -> Vec<(&'static str, String)> {
    vec![
        (
            "a.c",
            "alpha line\nneedle_common here\nneedle_common again\n".to_string(),
        ),
        (
            "b.c",
            "needle_common first\nsecond\nneedle_common third\n".to_string(),
        ),
        ("c_unicode.c", "中文 needle_common\n".to_string()),
        ("d_no_match.c", "unrelated content\n".to_string()),
        (
            "e_kelvin.c",
            "const char *k = \"\u{212A}elvin\";\n".to_string(),
        ),
        ("f_dense.c", "capdense\n".repeat(510)),
    ]
}

fn indexed_fixture() -> (tempfile::TempDir, tempfile::TempDir, Searcher) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in fixture_files() {
        write(root.path(), rel, &content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(searcher.non_ascii_file_count(), 2);
    (root, idx, searcher)
}

fn indexed_all_ascii_fixture(count: usize) -> (tempfile::TempDir, tempfile::TempDir, Searcher) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for i in 0..count {
        write(
            root.path(),
            &format!("src/file_{i:04}.c"),
            &format!("const int ascii_value_{i} = {i};\n"),
        );
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(searcher.non_ascii_file_count(), 0);
    (root, idx, searcher)
}

fn total_fixture_bytes() -> usize {
    fixture_files()
        .iter()
        .map(|(_, content)| content.len())
        .sum()
}

fn assert_counter_invariants(
    outcome: &SearchOutcome,
    metrics: &SearchPhaseMetrics,
    file_count: usize,
    total_bytes: usize,
) {
    assert_eq!(metrics.candidate_files, outcome.candidate_files);
    assert_eq!(metrics.scanned_files, outcome.scanned_files);
    assert_eq!(metrics.files_matched, outcome.files_matched);
    assert_eq!(metrics.hits_returned, outcome.hits.len());
    assert_eq!(metrics.truncated, outcome.truncated);
    assert_eq!(metrics.full_scan, outcome.full_scan);
    assert!(metrics.non_ascii_files <= file_count);

    assert!(metrics.candidate_files <= file_count);
    assert!(
        metrics.scanned_files <= metrics.candidate_files,
        "scanned {} > candidate {}",
        metrics.scanned_files,
        metrics.candidate_files
    );
    assert!(
        metrics.content_read_files <= metrics.scanned_files,
        "content_read_files {} > scanned {}",
        metrics.content_read_files,
        metrics.scanned_files
    );
    // The synthetic fixture is fully readable: every scanned file has content.
    assert_eq!(metrics.content_read_files, metrics.scanned_files);
    if metrics.content_read_files == 0 {
        assert_eq!(metrics.content_read_bytes, 0);
    } else {
        assert!(metrics.content_read_bytes > 0);
    }
    assert!(
        metrics.files_matched <= metrics.scanned_files,
        "files_matched {} > scanned {}",
        metrics.files_matched,
        metrics.scanned_files
    );
    assert!(metrics.content_read_bytes <= total_bytes);
    if metrics.full_scan {
        assert_eq!(metrics.candidate_files, file_count);
    }
    if metrics.scanned_files == 0 {
        assert_eq!(metrics.content_read_files, 0);
        assert_eq!(metrics.content_read_bytes, 0);
    }
}

fn expected_occurrences(path: &str, content: &str, needle: &str) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for (start, _) in content.match_indices(needle) {
        let end = start + needle.len();
        let before = &content[..start];
        let line = before.bytes().filter(|b| *b == b'\n').count() as u32 + 1;
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = content[start..]
            .find('\n')
            .map(|i| start + i)
            .unwrap_or(content.len());
        let col = (start - line_start) as u32 + 1;
        let line_text = content[line_start..line_end].trim_end_matches(['\n', '\r']);
        hits.push(SearchHit {
            path: path.to_string(),
            line,
            col,
            start_byte: start as u32,
            end_byte: end as u32,
            text: line_text.to_string(),
            kind: "match".to_string(),
            highlight_start: Some(content[line_start..start].encode_utf16().count() as u32),
            highlight_end: Some(
                content[line_start..end.min(line_end)]
                    .encode_utf16()
                    .count() as u32,
            ),
        });
    }
    hits
}

fn index_tree_files(index_dir: &Path) -> BTreeMap<String, u64> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, u64>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::metadata(&path).unwrap().len());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(index_dir, index_dir, &mut out);
    out
}

#[test]
fn immutable_generation_open_is_read_only_and_matches_default_metrics() {
    let (_root, idx, default) = indexed_fixture();
    let generation = default.snapshot_id().to_string();
    let before = index_tree_files(idx.path());
    let immutable = Searcher::open_generation_immutable(idx.path(), &generation).unwrap();
    assert_eq!(immutable.snapshot_id(), generation);
    let query = parse_query("case:yes needle_common");
    let (default_out, default_metrics) = default.search_with_phase_metrics(&query, 100).unwrap();
    let (immutable_out, immutable_metrics) =
        immutable.search_with_phase_metrics(&query, 100).unwrap();
    assert_eq!(default_out, immutable_out);
    assert_eq!(
        default_metrics.candidate_files,
        immutable_metrics.candidate_files
    );
    assert_eq!(
        default_metrics.scanned_files,
        immutable_metrics.scanned_files
    );
    assert_eq!(
        default_metrics.content_read_files,
        immutable_metrics.content_read_files
    );
    assert_eq!(
        default_metrics.content_read_bytes,
        immutable_metrics.content_read_bytes
    );
    assert_eq!(
        default_metrics.files_matched,
        immutable_metrics.files_matched
    );
    assert_eq!(
        default_metrics.hits_returned,
        immutable_metrics.hits_returned
    );
    assert_eq!(
        default_metrics.non_ascii_files,
        immutable_metrics.non_ascii_files
    );
    assert_eq!(default_metrics.truncated, immutable_metrics.truncated);
    assert_eq!(default_metrics.full_scan, immutable_metrics.full_scan);
    let after = index_tree_files(idx.path());
    assert_eq!(
        before, after,
        "immutable open/search must not write sidecars"
    );
}

#[test]
fn default_and_phase_metrics_search_paths_have_exact_parity() {
    let (_root, _idx, s) = indexed_fixture();
    let file_count = s.file_count();
    let total_bytes = total_fixture_bytes();
    assert_eq!(file_count, fixture_files().len());

    let queries = [
        ("needle_common", 100),
        ("case:yes needle_common", 100),
        ("file:^a needle_common", 100),
        ("zz", 100),
        ("capdense", 600),
        ("kelvin", 10),
        ("case:yes kelvin", 10),
        ("no_such_166_token", 10),
        ("needle_common", 3),
        ("needle_common", 2),
    ];

    for (query_text, limit) in queries {
        let query = parse_query(query_text);
        let plain = s.search(&query, limit).unwrap();
        let with_deadline = s.search_with_deadline(&query, limit, None).unwrap();
        let with_checkpoint = s
            .search_with_checkpoint(&query, limit, &mut || false)
            .unwrap();
        let (with_metrics, metrics) = s.search_with_phase_metrics(&query, limit).unwrap();

        assert_eq!(plain, with_deadline, "{query_text}");
        assert_eq!(plain, with_checkpoint, "{query_text}");
        assert_eq!(plain, with_metrics, "{query_text}");
        assert_counter_invariants(&with_metrics, &metrics, file_count, total_bytes);
    }
}

#[test]
fn unicode_case_fold_kelvin_positive_and_case_sensitive_negative_control() {
    let (_root, _idx, s) = indexed_fixture();
    let file_count = s.file_count();
    let total_bytes = total_fixture_bytes();

    // The Kelvin sign U+212A folds to 'k' under Unicode case-insensitive
    // matching, but the ASCII trigram index cannot prove it: the non-ASCII
    // superset must include the Kelvin-containing file.
    let query = parse_query("kelvin");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 10).unwrap();
    assert_eq!(
        outcome
            .hits
            .iter()
            .map(|h| h.path.as_str())
            .collect::<Vec<_>>(),
        vec!["e_kelvin.c"]
    );
    assert!(metrics.non_ascii_superset_applied);
    assert_eq!(metrics.non_ascii_files, 2);
    assert_eq!(metrics.candidate_files, 2);
    assert_eq!(metrics.scanned_files, 2);
    assert_eq!(metrics.content_read_files, 2);
    let kelvin_content = "const char *k = \"\u{212A}elvin\";\n";
    let kelvin_start = kelvin_content.find('\u{212A}').unwrap();
    let hit = &outcome.hits[0];
    assert_eq!(hit.start_byte as usize, kelvin_start);
    assert_eq!(hit.end_byte as usize, kelvin_start + "\u{212A}elvin".len());
    assert_eq!(
        byte_to_utf16_position(kelvin_content, hit.start_byte as usize),
        (0, 17)
    );
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    // Case-sensitive matching must not treat the Kelvin sign as ASCII 'k'.
    let query = parse_query("case:yes kelvin");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 10).unwrap();
    assert!(outcome.hits.is_empty());
    assert!(!metrics.non_ascii_superset_applied);
    assert!(!metrics.full_scan);
    assert_eq!(metrics.candidate_files, 0);
    assert_eq!(metrics.scanned_files, 0);
    assert_eq!(metrics.content_read_files, 0);
    assert_eq!(metrics.content_read_bytes, 0);
    assert!(outcome.hits.iter().all(|h| h.path != "e_kelvin.c"));

    // A non-ASCII query literal under case-insensitive matching conservatively
    // forces a full scan and still finds the exact source spelling.
    let query = parse_query("\u{212A}elvin");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 10).unwrap();
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(outcome.hits[0].path, "e_kelvin.c");
    assert!(outcome.full_scan);
    assert!(metrics.full_scan);
    assert!(!metrics.non_ascii_superset_applied);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);
}

#[test]
fn distinct_candidate_scanned_and_content_read_counters_with_negative_control() {
    let (_root, _idx, s) = indexed_fixture();
    let file_count = s.file_count();
    let total_bytes = total_fixture_bytes();

    let query = parse_query("case:yes file:^a needle_common");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert_eq!(outcome.hits.len(), 2);
    assert_eq!(metrics.candidate_files, 3);
    assert_eq!(metrics.scanned_files, 1);
    assert_eq!(metrics.content_read_files, 1);
    assert_eq!(metrics.content_read_bytes, fixture_files()[0].1.len());
    assert_eq!(metrics.files_matched, 1);
    assert_eq!(metrics.hits_returned, 2);
    assert!(metrics.candidate_files > metrics.scanned_files);
    assert!(metrics.scanned_files >= metrics.content_read_files);
    assert!(!metrics.non_ascii_superset_applied);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    // Wrong-query negative control: case-insensitive constrained matching
    // still applies the conservative non-ASCII superset (two files scanned,
    // zero hits); case-sensitive matching has no superset and does no work.
    let query = parse_query("no_such_166_token");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert!(outcome.hits.is_empty());
    assert_eq!(outcome.files_matched, 0);
    assert!(!outcome.truncated);
    assert!(!outcome.full_scan);
    assert!(metrics.non_ascii_superset_applied);
    assert_eq!(metrics.candidate_files, 2);
    assert_eq!(metrics.scanned_files, 2);
    assert_eq!(metrics.content_read_files, 2);
    assert_eq!(metrics.files_matched, 0);
    assert_eq!(metrics.hits_returned, 0);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    let query = parse_query("case:yes no_such_166_token");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert!(outcome.hits.is_empty());
    assert!(!metrics.non_ascii_superset_applied);
    assert_eq!(metrics.candidate_files, 0);
    assert_eq!(metrics.scanned_files, 0);
    assert_eq!(metrics.content_read_files, 0);
    assert_eq!(metrics.content_read_bytes, 0);
    assert_eq!(metrics.files_matched, 0);
    assert_eq!(metrics.hits_returned, 0);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    // Case-sensitive mismatch is also a negative control: the bytes exist in
    // lowercase, so the uppercase literal must return no hits.
    let query = parse_query("case:yes NEEDLE_COMMON");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert!(outcome.hits.is_empty());
    assert_eq!(metrics.hits_returned, 0);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);
}

#[test]
fn short_query_full_scan_and_order_coordinates_partial_and_cap() {
    let (_root, _idx, s) = indexed_fixture();
    let file_count = s.file_count();
    let total_bytes = total_fixture_bytes();

    // Below trigram length: all files are candidates and all are read.
    let query = parse_query("zz");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert!(outcome.hits.is_empty());
    assert!(outcome.full_scan);
    assert!(metrics.full_scan);
    assert_eq!(metrics.candidate_files, file_count);
    assert_eq!(metrics.scanned_files, file_count);
    assert_eq!(metrics.content_read_files, file_count);
    assert_eq!(metrics.content_read_bytes, total_bytes);
    assert!(!metrics.truncated);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    // Exact ordering and 1-based line/byte-column coordinates, including a
    // multibyte UTF-8 line (Chinese prefix -> 3 UTF-16 units, 7 bytes).
    let files = fixture_files();
    let mut expected = Vec::new();
    for (rel, content) in &files {
        if rel == &"c_unicode.c" {
            assert!(content.is_char_boundary(0));
        }
        expected.extend(expected_occurrences(rel, content, "needle_common"));
    }
    expected.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.cmp(&b.line))
            .then(a.col.cmp(&b.col))
    });
    assert_eq!(expected.len(), 5);

    let query = parse_query("case:yes needle_common");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert_eq!(outcome.hits, expected);
    assert!(!outcome.truncated);
    assert_eq!(metrics.hits_returned, expected.len());
    assert_eq!(metrics.files_matched, 3);
    assert_eq!(metrics.scanned_files, 3);
    assert_eq!(metrics.content_read_files, 3);
    assert_eq!(
        metrics.content_read_bytes,
        files
            .iter()
            .filter(|(rel, _)| *rel != "d_no_match.c"
                && *rel != "e_kelvin.c"
                && *rel != "f_dense.c")
            .map(|(_, c)| c.len())
            .sum::<usize>()
    );
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    let unicode_hit = outcome
        .hits
        .iter()
        .find(|h| h.path == "c_unicode.c")
        .unwrap();
    assert_eq!((unicode_hit.line, unicode_hit.col), (1, 8));
    assert_eq!((unicode_hit.start_byte, unicode_hit.end_byte), (7, 20));
    let unicode_content = &files[2].1;
    assert_eq!(
        byte_to_utf16_position(unicode_content, unicode_hit.start_byte as usize),
        (0, 3)
    );

    // Partial limit: exact prefix and truncation flag.
    for limit in [1usize, 2, 3, 5] {
        let (partial, metrics) = s.search_with_phase_metrics(&query, limit).unwrap();
        assert_eq!(partial.hits, expected[..limit.min(expected.len())].to_vec());
        assert_eq!(partial.truncated, expected.len() > limit);
        assert_eq!(metrics.truncated, partial.truncated);
        assert_eq!(metrics.hits_returned, partial.hits.len());
        assert_counter_invariants(&partial, &metrics, file_count, total_bytes);
    }

    // Per-file match cap: 510 matches in one file -> 500 returned and
    // truncated even when the global limit (600) is larger.
    let query = parse_query("capdense");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 600).unwrap();
    assert_eq!(outcome.hits.len(), 500);
    assert!(outcome.truncated);
    assert!(metrics.truncated);
    assert_eq!(metrics.files_matched, 1);
    assert_eq!(metrics.hits_returned, 500);
    assert!(outcome.hits.iter().all(|h| h.path == "f_dense.c"));
    for (i, hit) in outcome.hits.iter().enumerate() {
        assert_eq!(hit.line as usize, i + 1);
        assert_eq!(hit.col, 1);
        assert_eq!(hit.start_byte as usize, i * "capdense\n".len());
        assert_eq!(
            hit.end_byte as usize,
            i * "capdense\n".len() + "capdense".len()
        );
        assert_eq!(hit.text, "capdense");
    }
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    // A query with exactly `limit` retained matches must not be marked
    // truncated (probe one more candidate/seen match distinguishes it).
    let query = parse_query("case:yes needle_common");
    let (exact, metrics) = s.search_with_phase_metrics(&query, expected.len()).unwrap();
    assert_eq!(exact.hits, expected);
    assert!(!exact.truncated);
    assert!(!metrics.truncated);
    assert_counter_invariants(&exact, &metrics, file_count, total_bytes);
}

#[test]
fn all_ascii_absent_literal_has_no_superset_sweep_for_case_or_case_sensitive() {
    let (_root, _idx, s) = indexed_all_ascii_fixture(64);
    let total_bytes: usize = (0..64)
        .map(|i| format!("const int ascii_value_{i} = {i};\n").len())
        .sum();
    for query_text in ["no_such_ascii_token", "case:yes no_such_ascii_token", "zz"] {
        let query = parse_query(query_text);
        let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
        assert!(outcome.hits.is_empty());
        assert_eq!(metrics.non_ascii_files, 0);
        assert!(!metrics.non_ascii_superset_applied);
        assert_eq!(metrics.non_ascii_superset_ns, 0, "{query_text}");
        if query_text == "zz" {
            assert!(metrics.full_scan);
            assert_eq!(metrics.candidate_files, 64);
            assert_eq!(metrics.scanned_files, 64);
            assert_eq!(metrics.content_read_files, 64);
            assert_eq!(metrics.content_read_bytes, total_bytes);
        } else {
            assert!(!metrics.full_scan);
            assert_eq!(metrics.candidate_files, 0);
            assert_eq!(metrics.scanned_files, 0);
            assert_eq!(metrics.content_read_files, 0);
            assert_eq!(metrics.content_read_bytes, 0);
        }
        assert_counter_invariants(&outcome, &metrics, 64, total_bytes);
        // Regex compilation is still its own measured phase even when no
        // candidate work or non-ASCII superset sweep happens.
        assert!(metrics.regex_compile_ns > 0, "{query_text}");
    }
}

#[test]
fn mixed_ascii_non_ascii_case_and_filter_controls() {
    let (_root, _idx, s) = indexed_fixture();
    let files = fixture_files();
    let file_count = files.len();
    let total_bytes = total_fixture_bytes();
    let unicode_len = files[2].1.len();
    let kelvin_len = files[4].1.len();

    // Case-insensitive absent literal on a mixed snapshot runs the cached
    // non-ASCII superset extension; case-sensitive does not.
    let query = parse_query("no_such_166_token");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert!(outcome.hits.is_empty());
    assert_eq!(metrics.non_ascii_files, 2);
    assert!(metrics.non_ascii_superset_applied);
    assert_eq!(metrics.candidate_files, 2);
    assert_eq!(metrics.scanned_files, 2);
    assert_eq!(metrics.content_read_files, 2);
    assert_eq!(metrics.content_read_bytes, unicode_len + kelvin_len);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    let query = parse_query("case:yes no_such_166_token");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
    assert!(outcome.hits.is_empty());
    assert_eq!(metrics.non_ascii_files, 2);
    assert!(!metrics.non_ascii_superset_applied);
    assert_eq!(metrics.non_ascii_superset_ns, 0);
    assert_eq!(metrics.candidate_files, 0);
    assert_eq!(metrics.scanned_files, 0);
    assert_eq!(metrics.content_read_files, 0);
    assert_eq!(metrics.content_read_bytes, 0);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);

    // Path filter controls: case-insensitive includes non-ASCII candidates,
    // case-sensitive does not; both filter down to one scanned/read file.
    for (query_text, superset) in [
        ("file:^a needle_common", true),
        ("case:yes file:^a needle_common", false),
    ] {
        let query = parse_query(query_text);
        let (outcome, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
        assert_eq!(outcome.hits.len(), 2);
        assert_eq!(metrics.non_ascii_superset_applied, superset);
        assert_eq!(metrics.scanned_files, 1);
        assert_eq!(metrics.content_read_files, 1);
        assert_eq!(metrics.content_read_bytes, files[0].1.len());
        assert_eq!(metrics.candidate_files, if superset { 4 } else { 3 });
        assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);
    }

    // Kelvin positive control carries both non-ASCII files through the
    // superset and reports their exact logical content bytes.
    let query = parse_query("kelvin");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 10).unwrap();
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(outcome.hits[0].path, "e_kelvin.c");
    assert!(metrics.non_ascii_superset_applied);
    assert_eq!(metrics.candidate_files, 2);
    assert_eq!(metrics.scanned_files, 2);
    assert_eq!(metrics.content_read_files, 2);
    assert_eq!(metrics.content_read_bytes, unicode_len + kelvin_len);
    assert_counter_invariants(&outcome, &metrics, file_count, total_bytes);
}

#[test]
fn phase_split_and_normal_vs_instrumented_measurement_are_evidence_only() {
    let (_root, _idx, s) = indexed_fixture();
    let query = parse_query("capdense");
    let (outcome, metrics) = s.search_with_phase_metrics(&query, 600).unwrap();
    assert_eq!(outcome.hits.len(), 500);
    assert!(metrics.regex_compile_ns > 0);
    assert!(metrics.candidate_trigram_eval_ns > 0);
    assert!(metrics.non_ascii_superset_ns > 0);
    assert!(metrics.hit_collect_ns > 0);
    assert!(metrics.final_sort_ns > 0);
    let phase_total = metrics.regex_compile_ns
        + metrics.candidate_trigram_eval_ns
        + metrics.non_ascii_superset_ns
        + metrics.candidate_order_ns
        + metrics.candidate_filter_ns
        + metrics.content_read_ns
        + metrics.verify_match_ns
        + metrics.hit_collect_ns
        + metrics.final_sort_ns;
    assert!(phase_total > 0);

    // Paired same-library normal vs instrumented observations are recorded
    // for observer-overhead evidence only; never a timing pass threshold.
    let query = parse_query("needle_common");
    let baseline = s.search(&query, 100).unwrap();
    let mut normal_ns = 0u64;
    let mut instrumented_ns = 0u64;
    for _ in 0..12 {
        let started = Instant::now();
        let normal = s.search(&query, 100).unwrap();
        normal_ns =
            normal_ns.saturating_add(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        assert_eq!(normal, baseline);
        let started = Instant::now();
        let (instrumented, metrics) = s.search_with_phase_metrics(&query, 100).unwrap();
        instrumented_ns = instrumented_ns
            .saturating_add(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        assert_eq!(instrumented, baseline);
        assert_eq!(metrics.hits_returned, baseline.hits.len());
    }
    assert!(normal_ns > 0);
    assert!(instrumented_ns > 0);
}
