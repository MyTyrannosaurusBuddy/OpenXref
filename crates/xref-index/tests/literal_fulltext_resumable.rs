//! #314 fixed-snapshot resumable single-literal full-text search.
//!
//! Anonymous temporary real Git fixture with a 1,250-hit dense file, more
//! than 10,000 global hits, sparse/empty/boundary files, Unicode simple
//! case-fold controls (Kelvin U+212A, long s U+017F, multibyte/emoji, CRLF),
//! phrase and overlap controls, and fixed A/B generations with a dirty live
//! worktree after indexing. Oracles are independent un-capped regex/byte
//! matchers over raw `git show` blobs; legacy `search` cap/field parity is
//! tested alongside the new opt-in traversal.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use regex::RegexBuilder;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    LiteralPatternKind, LiteralSearchBudget, LiteralSearchBudgetKind, LiteralSearchError,
    LiteralSearchOutcome, LiteralSearchPage, LiteralSearchRequest, LiteralSearchWork, SearchHit,
    Searcher, DEFAULT_LITERAL_SEARCH_BUDGET, LITERAL_SEARCH_ALGORITHM,
    MAX_LITERAL_SEARCH_CURSOR_BYTES, MAX_LITERAL_SEARCH_LIMIT, MAX_LITERAL_SEARCH_QUERY_BYTES,
};
use xref_search::{parse_query, Pattern, Query, QueryTerm};

const DENSE_LINES: usize = 1250;
const BULK_FILES: usize = 10;
const BULK_LINES: usize = 1000;
const BOUNDARY_LINES: usize = 10;
const FIXTURE_COMMIT_A: &str = "1d2170b92c17eed9e48708ff214f7e5dcdcce773";
const FIXTURE_COMMIT_B: &str = "9f91c7a36b1663ddd461a06527b8193c590e8d2e";

const DENSE_PATH: &str = "a_dense/dense.txt";
const SPARSE_EMPTY_PATH: &str = "c_sparse/empty.txt";
const SPARSE_ONE_PATH: &str = "c_sparse/one.txt";
const SPARSE_TWO_PATH: &str = "c_sparse/two.txt";
const BOUNDARY_FIRST_PATH: &str = "d_boundary/first.txt";
const BOUNDARY_SECOND_PATH: &str = "e_boundary/second.txt";
const UNICODE_PATH: &str = "f_unicode/unicode.txt";
const KELVIN_ONLY_PATH: &str = "f_unicode/kelvin_only.txt";
const SHARED_ONLY_PATH: &str = "f_unicode/shared_only.txt";
const OVERLAP_PATH: &str = "g_overlap/overlap.txt";
const PHRASE_PATH: &str = "h_phrase/phrase.txt";
const LONG_PATH: &str = "i_long/long.txt";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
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
    output.stdout
}

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    let output = Command::new("git")
        .current_dir(root)
        .args(["commit", "-q", "-m", message])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(root, &["rev-parse", "HEAD"])
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "resumable-search@example.test"],
    );
    git(root, &["config", "user.name", "Resumable Search Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn dense_content() -> String {
    let mut out = String::new();
    for index in 0..DENSE_LINES {
        out.push_str(&format!("line_{index:04} needle dense_needle\n"));
    }
    out
}

fn bulk_content(file: usize) -> String {
    let mut out = String::new();
    for index in 0..BULK_LINES {
        out.push_str(&format!(
            "bulk_{file:02}_line_{index:04} needle bulk_needle\n"
        ));
    }
    out
}

fn boundary_content(side: &str) -> String {
    let mut out = String::new();
    for index in 0..BOUNDARY_LINES {
        out.push_str(&format!(
            "boundary_{side}_line_{index:02} boundary_needle\n"
        ));
    }
    out
}

fn unicode_content() -> String {
    // Contains CRLF, Kelvin sign, long s, multibyte, emoji and case variants.
    // Deliberately free of the ASCII tokens used by the dense/global queries.
    [
        "const char *k1 = \"Kelvin\"; // unicode_case_marker",
        "const char *k2 = \"\u{212A}elvin\"; // unicode_case_marker",
        "const char *s1 = \"\u{017F}hared\"; // unicode_case_marker",
        "const char *s2 = \"Shared\"; // unicode_case_marker",
        "// 中文 😀 café unicode_phrase 标记",
        "// 中文 😀 CAFÉ unicode_phrase 标记",
        "const char *e = \"cafe\u{0301}\"; // combining",
    ]
    .join("\r\n")
        + "\r\n"
}

fn phrase_content() -> String {
    "alpha phrase_target one\nbeta phrase_target two\n".to_string()
}

fn full_a_files() -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = Vec::new();
    files.push((DENSE_PATH.to_string(), dense_content()));
    for file in 0..BULK_FILES {
        files.push((format!("b_bulk/bulk_{file:02}.txt"), bulk_content(file)));
    }
    files.push((
        SPARSE_EMPTY_PATH.to_string(),
        "nothing matching here\n".to_string(),
    ));
    files.push((
        SPARSE_ONE_PATH.to_string(),
        "sparse needle A_MARKER generation_marker_alpha\n".to_string(),
    ));
    files.push((BOUNDARY_FIRST_PATH.to_string(), boundary_content("first")));
    files.push((BOUNDARY_SECOND_PATH.to_string(), boundary_content("second")));
    files.push((UNICODE_PATH.to_string(), unicode_content()));
    files.push((
        KELVIN_ONLY_PATH.to_string(),
        "\u{212A}elvin only case marker\n".to_string(),
    ));
    files.push((
        SHARED_ONLY_PATH.to_string(),
        "\u{017F}hared only case marker\n".to_string(),
    ));
    files.push((OVERLAP_PATH.to_string(), "aaaaaaaa\n".to_string()));
    files.push((PHRASE_PATH.to_string(), phrase_content()));
    files.push((
        LONG_PATH.to_string(),
        format!("{}long_target{}\n", "x".repeat(260), "y".repeat(260)),
    ));
    files
}

struct Fixture {
    _base: tempfile::TempDir,
    root: PathBuf,
    idx: PathBuf,
    gen_a: String,
    gen_b: String,
    commit_a: String,
    commit_b: String,
}

impl Fixture {
    fn searcher_a(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.idx, &self.gen_a).unwrap()
    }

    fn searcher_b(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.idx, &self.gen_b).unwrap()
    }
}

fn build_fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("repo");
    let idx = base.path().join("index");
    init_repo(&root);
    for (rel, content) in full_a_files() {
        write(&root, &rel, &content);
    }
    let commit_a = commit_all(&root, "fixture A", 1710000000);
    assert_eq!(commit_a, FIXTURE_COMMIT_A);
    let report_a = build_index(&IndexOptions::new(&root, &idx)).unwrap();
    assert!(!report_a.noop);
    let gen_a = report_a.generation.clone();

    // Generation B changes one sparse file and adds one file.
    write(
        &root,
        SPARSE_ONE_PATH,
        "sparse needle B_MARKER generation_marker_beta\n",
    );
    write(
        &root,
        SPARSE_TWO_PATH,
        "second needle B_MARKER generation_marker_beta\n",
    );
    let commit_b = commit_all(&root, "fixture B", 1710000100);
    assert_eq!(commit_b, FIXTURE_COMMIT_B);
    let report_b = build_index(&IndexOptions::new(&root, &idx)).unwrap();
    assert!(!report_b.noop);
    assert_ne!(report_b.generation, gen_a);
    let gen_b = report_b.generation.clone();

    // Post-capture dirty live worktree: neither fixed generation A nor B may
    // leak this content into old or resumable searches.
    let mut dirty_dense = fs::read_to_string(root.join(DENSE_PATH)).unwrap();
    dirty_dense.push_str("dirty_live_needle dirty_live_marker\n");
    fs::write(root.join(DENSE_PATH), dirty_dense).unwrap();
    let mut dirty_one = fs::read_to_string(root.join(SPARSE_ONE_PATH)).unwrap();
    dirty_one.push_str("dirty_live_needle dirty_live_marker\n");
    fs::write(root.join(SPARSE_ONE_PATH), dirty_one).unwrap();

    Fixture {
        _base: base,
        root,
        idx,
        gen_a,
        gen_b,
        commit_a,
        commit_b,
    }
}

fn git_blob_bytes(root: &Path, commit: &str, path: &str) -> Vec<u8> {
    let spec = format!("{commit}:{path}");
    git_output(root, &["show", &spec])
}

fn git_tree_paths(root: &Path, commit: &str) -> Vec<String> {
    let output = git_output(root, &["ls-tree", "-r", "-z", "--name-only", commit]);
    let mut paths: Vec<String> = output
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8(part.to_vec()).unwrap())
        .collect();
    paths.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    paths
}

fn oracle_hit(
    path: &str,
    text: &str,
    line_starts: &[usize],
    start: usize,
    end: usize,
) -> SearchHit {
    let before = &text[..start];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let line_end = text[start..]
        .find('\n')
        .map(|index| start + index)
        .unwrap_or(text.len());
    let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
    let col = (start - line_start) as u32 + 1;
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let start_in_line = start - line_start;
    let text_value = line_text.to_string();
    let highlight_start = text_value[..start_in_line.min(text_value.len())]
        .encode_utf16()
        .count() as u32;
    let highlight_end = text_value[..match_end_in_line].encode_utf16().count() as u32;
    let _ = line_starts;
    SearchHit {
        path: path.to_string(),
        line,
        col,
        start_byte: start as u32,
        end_byte: end as u32,
        text: text_value,
        kind: "match".to_string(),
        highlight_start: Some(highlight_start),
        highlight_end: Some(highlight_end),
    }
}

fn oracle_regex_hits(
    root: &Path,
    commit: &str,
    literal: &str,
    case_sensitive: bool,
) -> Vec<SearchHit> {
    let regex = RegexBuilder::new(&regex::escape(literal))
        .case_insensitive(!case_sensitive)
        .multi_line(true)
        .size_limit(10 * 1024 * 1024)
        .build()
        .unwrap();
    let mut hits = Vec::new();
    for path in git_tree_paths(root, commit) {
        let bytes = git_blob_bytes(root, commit, &path);
        let text = String::from_utf8(bytes).unwrap();
        let line_starts = test_line_starts(text.as_bytes());
        for matched in regex.find_iter(&text) {
            hits.push(oracle_hit(
                &path,
                &text,
                &line_starts,
                matched.start(),
                matched.end(),
            ));
        }
    }
    hits
}

fn oracle_byte_hits(root: &Path, commit: &str, literal: &str) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for path in git_tree_paths(root, commit) {
        let bytes = git_blob_bytes(root, commit, &path);
        let text = String::from_utf8(bytes).unwrap();
        let line_starts = test_line_starts(text.as_bytes());
        for (start, matched) in text.match_indices(literal) {
            hits.push(oracle_hit(
                &path,
                &text,
                &line_starts,
                start,
                start + matched.len(),
            ));
        }
    }
    hits
}

fn test_line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn literal_query(literal: &str, case_sensitive: bool) -> Query {
    Query {
        terms: vec![QueryTerm::Pattern(Pattern::Substring(literal.to_string()))],
        case_sensitive,
    }
}

fn phrase_query(literal: &str, case_sensitive: bool) -> Query {
    Query {
        terms: vec![QueryTerm::Pattern(Pattern::Phrase(literal.to_string()))],
        case_sensitive,
    }
}

fn assert_work_and_page_invariants(page: &LiteralSearchPage, budget: LiteralSearchBudget) {
    let work: &LiteralSearchWork = &page.work;
    assert_eq!(work.algorithm, LITERAL_SEARCH_ALGORITHM);
    assert_eq!(work.cursor_version, 1);
    assert_eq!(work.limit, page.limit);
    assert_eq!(work.entries_returned, page.hits.len());
    assert!(page.hits.len() <= page.limit);
    assert_eq!(work.position_conversions, page.hits.len());
    assert_eq!(work.recomputed_previous_page_hits, 0);
    assert_eq!(work.candidate_planner_runs, 1);
    assert!(work.candidate_metadata_files <= work.candidate_files);
    assert!(work.scanned_files <= work.candidate_metadata_files);
    assert!(work.content_read_files <= work.scanned_files);
    assert!(work.line_table_builds <= work.content_read_files);
    assert!(work.position_conversions <= work.matches_generated);
    assert!(work.regex_evaluated_bytes <= work.content_decoded_bytes);
    assert!(work.content_read_bytes <= budget.max_content_read_bytes);
    assert!(work.content_decoded_bytes <= budget.max_content_read_bytes);
    assert!(work.regex_evaluated_bytes <= budget.max_regex_evaluated_bytes);
    assert!(work.candidate_metadata_files <= budget.max_candidate_metadata_files);
    assert!(work.candidate_metadata_bytes <= budget.max_candidate_metadata_bytes);
    assert!(work.matches_generated <= budget.max_matches_generated);
    assert!(work.position_conversions <= budget.max_position_conversions);
    assert!(work.line_table_bytes <= budget.max_line_table_bytes);
    match page.outcome {
        LiteralSearchOutcome::Exhausted => {
            assert!(page.next_cursor.is_none());
            assert!(work.budget_exhausted_kind.is_none());
        }
        LiteralSearchOutcome::HasMore => {
            assert_eq!(page.hits.len(), page.limit);
            assert!(page.next_cursor.is_some());
            assert!(work.budget_exhausted_kind.is_none());
        }
        LiteralSearchOutcome::BudgetExhausted => {
            assert!(work.budget_exhausted_kind.is_some());
            assert_eq!(page.next_cursor.is_some(), !page.hits.is_empty());
        }
    }
}

fn drain_pages(
    searcher: &Searcher,
    snapshot_id: &str,
    query: &Query,
    limit: usize,
    budget: LiteralSearchBudget,
) -> Vec<LiteralSearchPage> {
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = searcher
            .search_literal_fulltext_page(
                snapshot_id,
                query,
                LiteralSearchRequest {
                    limit,
                    cursor: cursor.take(),
                    budget,
                },
            )
            .unwrap();
        assert_work_and_page_invariants(&page, budget);
        if let Some(next) = page.next_cursor.clone() {
            match page.outcome {
                LiteralSearchOutcome::HasMore | LiteralSearchOutcome::BudgetExhausted => {
                    cursor = Some(next);
                }
                LiteralSearchOutcome::Exhausted => panic!("exhausted page returned a cursor"),
            }
        }
        pages.push(page);
        if pages.len() > 100_000 {
            panic!("pagination did not terminate");
        }
        if cursor.is_none() {
            break;
        }
    }
    pages
}

fn collect_hits(pages: &[LiteralSearchPage]) -> Vec<SearchHit> {
    pages
        .iter()
        .flat_map(|page| page.hits.iter().cloned())
        .collect()
}

fn hit_keys(hits: &[SearchHit]) -> BTreeSet<(String, u32, u32)> {
    hits.iter()
        .map(|hit| (hit.path.clone(), hit.start_byte, hit.end_byte))
        .collect()
}

fn forged_cursor(
    snapshot_id: &str,
    literal: &str,
    kind: LiteralPatternKind,
    case_sensitive: bool,
    from: (usize, usize),
    next: (usize, usize),
) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut pin_hex = String::new();
    for byte in snapshot_id.as_bytes() {
        pin_hex.push(HEX[(byte >> 4) as usize] as char);
        pin_hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    let kind_code = match kind {
        LiteralPatternKind::Substring => "s",
        LiteralPatternKind::Phrase => "p",
    };
    let payload = format!(
        "lsf1.{pin_hex}.{}.{kind_code}.{}.{}.{}.{}.{}",
        blake3::hash(literal.as_bytes()).to_hex(),
        if case_sensitive { "1" } else { "0" },
        from.0,
        from.1,
        next.0,
        next.1,
    );
    let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    format!("{payload}.{checksum}")
}

#[test]
fn dense_file_crosses_legacy_500_cap_for_page_sizes_1_7_200_with_exact_oracle_fields() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let query = parse_query("dense_needle");
    let oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "dense_needle", false);
    assert_eq!(oracle.len(), DENSE_LINES);

    // Legacy search* stays on its original per-file 500 cap and exact fields.
    let legacy = searcher.search(&query, 1000).unwrap();
    assert_eq!(legacy.hits.len(), 500);
    assert!(legacy.truncated);
    assert_eq!(legacy.hits, oracle[..500]);

    for limit in [1usize, 7, 200] {
        let started = Instant::now();
        let pages = drain_pages(
            &searcher,
            &fixture.gen_a,
            &query,
            limit,
            DEFAULT_LITERAL_SEARCH_BUDGET,
        );
        let elapsed = started.elapsed();
        assert!(
            pages.len() <= DENSE_LINES,
            "limit {limit} produced {} pages",
            pages.len()
        );
        let hits = collect_hits(&pages);
        assert_eq!(hits, oracle, "limit {limit} traversal diverged from oracle");
        assert_eq!(hit_keys(&hits).len(), oracle.len());
        assert_eq!(
            pages.last().unwrap().outcome,
            LiteralSearchOutcome::Exhausted
        );
        assert!(pages[..pages.len() - 1]
            .iter()
            .all(|page| page.outcome == LiteralSearchOutcome::HasMore));
        assert_eq!(
            pages.len(),
            DENSE_LINES.div_ceil(limit),
            "limit {limit} page count"
        );
        assert!(elapsed.as_secs_f64() >= 0.0);
    }

    // Explicit case-sensitive overlap control uses legacy escaped-regex
    // non-overlapping semantics, not overlapping occurrences.
    let overlap_query = parse_query("case:yes aaaa");
    let overlap_oracle = oracle_byte_hits(&fixture.root, &fixture.commit_a, "aaaa");
    assert_eq!(overlap_oracle.len(), 2);
    assert_eq!(overlap_oracle[0].start_byte, 0);
    assert_eq!(overlap_oracle[1].start_byte, 4);
    let overlap_pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &overlap_query,
        1,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(collect_hits(&overlap_pages), overlap_oracle);

    // Long line (>200 chars) snippet/highlight fields match legacy search
    // exactly, including the centered ellipsis snippet contract.
    let long_query = parse_query("long_target");
    let legacy_long = searcher.search(&long_query, 10).unwrap();
    assert_eq!(legacy_long.hits.len(), 1);
    assert!(!legacy_long.truncated);
    assert!(legacy_long.hits[0].text.contains('…'));
    let long_page = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &long_query,
            LiteralSearchRequest::first_page(10),
        )
        .unwrap();
    assert_work_and_page_invariants(&long_page, DEFAULT_LITERAL_SEARCH_BUDGET);
    assert_eq!(long_page.hits, legacy_long.hits);
    assert_eq!(long_page.outcome, LiteralSearchOutcome::Exhausted);
}

#[test]
fn global_over_10000_full_traversal_has_no_gaps_duplicates_and_crosses_file_boundary() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let query = parse_query("needle");
    let oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "needle", false);
    assert!(
        oracle.len() > 10_000,
        "fixture oracle must exceed old HTTP offset 10000, got {}",
        oracle.len()
    );
    let dense_count = oracle.iter().filter(|hit| hit.path == DENSE_PATH).count();
    assert!(dense_count >= 1200, "dense file must have >=1200 hits");

    // Legacy per-file cap still truncates each >500-hit file and the aggregate.
    let legacy = searcher.search(&query, 20_000).unwrap();
    assert!(legacy.truncated);
    let legacy_per_file: BTreeSet<&str> = legacy.hits.iter().map(|hit| hit.path.as_str()).collect();
    for path in legacy_per_file {
        assert!(
            legacy.hits.iter().filter(|hit| hit.path == path).count() <= 500,
            "legacy per-file cap must remain 500 for {path}"
        );
    }
    assert!(legacy.hits.len() < oracle.len());

    let pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &query,
        200,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    let hits = collect_hits(&pages);
    assert_eq!(hits.len(), oracle.len());
    assert_eq!(hits, oracle);
    assert_eq!(hit_keys(&hits).len(), oracle.len());
    assert_eq!(
        pages.last().unwrap().outcome,
        LiteralSearchOutcome::Exhausted
    );
    assert!(pages[..pages.len() - 1]
        .iter()
        .all(|page| page.outcome == LiteralSearchOutcome::HasMore));
    assert!(pages.len() > 1);

    // At least one page crosses a file boundary (dense tail + bulk prefix).
    assert!(pages.iter().any(|page| {
        let paths: BTreeSet<&str> = page.hits.iter().map(|hit| hit.path.as_str()).collect();
        paths.len() > 1
    }));

    // Exact file-boundary continuation: 10 hits in file 1 with a lookahead in
    // file 2; page 1 ends after file 1, page 2 resumes into file 2.
    let boundary_query = parse_query("boundary_needle");
    let boundary_oracle =
        oracle_regex_hits(&fixture.root, &fixture.commit_a, "boundary_needle", false);
    assert_eq!(boundary_oracle.len(), BOUNDARY_LINES * 2);
    let boundary_pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &boundary_query,
        BOUNDARY_LINES,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(boundary_pages.len(), 2);
    assert_eq!(boundary_pages[0].outcome, LiteralSearchOutcome::HasMore);
    assert!(boundary_pages[0]
        .hits
        .iter()
        .all(|hit| hit.path == BOUNDARY_FIRST_PATH));
    assert_eq!(boundary_pages[1].outcome, LiteralSearchOutcome::Exhausted);
    assert!(boundary_pages[1]
        .hits
        .iter()
        .all(|hit| hit.path == BOUNDARY_SECOND_PATH));
    assert_eq!(collect_hits(&boundary_pages), boundary_oracle);

    // Short case-sensitive literal uses a full scan, visits zero-hit files,
    // and proves an honest empty Exhausted result (not a budget partial).
    let zero_query = parse_query("case:yes zz");
    let zero = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &zero_query,
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_work_and_page_invariants(&zero, DEFAULT_LITERAL_SEARCH_BUDGET);
    assert_eq!(zero.outcome, LiteralSearchOutcome::Exhausted);
    assert!(zero.hits.is_empty());
    assert!(zero.next_cursor.is_none());
    assert!(zero.work.full_scan);
    let snapshot_files = git_tree_paths(&fixture.root, &fixture.commit_a).len();
    assert_eq!(zero.work.candidate_files, snapshot_files);
    assert_eq!(zero.work.candidate_metadata_files, snapshot_files);
    assert_eq!(zero.work.scanned_files, snapshot_files);
    assert_eq!(zero.work.content_read_files, snapshot_files);
    assert_eq!(zero.work.matches_generated, 0);
    assert_eq!(zero.work.line_table_builds, 0);

    // Replaying the same cursor/request is deterministic and stable.
    let first = &pages[0];
    let first_cursor = first.next_cursor.as_ref().unwrap();
    let second = &pages[1];
    let second_cursor = second.next_cursor.as_ref().unwrap();
    let replay = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest::with_cursor(200, first_cursor.clone()),
        )
        .unwrap();
    assert_eq!(&replay, second);
    let replay_two = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest::with_cursor(200, first_cursor.clone()),
        )
        .unwrap();
    assert_eq!(replay_two, replay);
    assert_ne!(first_cursor, second_cursor);
    let first_keys = hit_keys(&first.hits);
    assert!(
        second.hits.iter().all(|hit| !first_keys.contains(&(
            hit.path.clone(),
            hit.start_byte,
            hit.end_byte
        ))),
        "consecutive pages must not repeat hits"
    );
}

#[test]
fn page_1_10_100_work_counters_stay_bounded_and_do_not_recompute_prior_hits() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let query = parse_query("dense_needle");
    let pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &query,
        7,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(pages.len(), 179);
    assert_eq!(
        pages.last().unwrap().outcome,
        LiteralSearchOutcome::Exhausted
    );
    let dense_len = dense_content().len() as u64;
    let dense_path_len = DENSE_PATH.len() as u64;
    let expected_candidate_files = pages[0].work.candidate_files;
    assert!(expected_candidate_files >= 1);
    for index in [0usize, 9, 99] {
        let page = &pages[index];
        assert_eq!(page.outcome, LiteralSearchOutcome::HasMore);
        assert_eq!(page.hits.len(), 7);
        assert_eq!(page.work.candidate_files, expected_candidate_files);
        assert_eq!(page.work.candidate_metadata_files, 1);
        assert_eq!(page.work.candidate_metadata_bytes, dense_path_len);
        assert_eq!(page.work.content_read_files, 1);
        assert_eq!(page.work.content_read_bytes, dense_len);
        assert_eq!(page.work.content_decoded_bytes, dense_len);
        assert_eq!(page.work.line_table_builds, 1);
        assert_eq!(page.work.line_table_bytes, dense_len);
        assert_eq!(page.work.matches_generated, 8);
        assert_eq!(page.work.position_conversions, 7);
        assert_eq!(page.work.entries_returned, 7);
        assert_eq!(page.work.recomputed_previous_page_hits, 0);
        assert!(page.work.regex_evaluated_bytes > 0);
        assert!(page.work.regex_evaluated_bytes <= dense_len);
        assert_eq!(page.hits.first().unwrap().path, DENSE_PATH);
        assert_eq!(page.hits.last().unwrap().path, DENSE_PATH);
    }
    let first = &pages[0].work;
    let tenth = &pages[9].work;
    let hundredth = &pages[99].work;
    assert_eq!(first.candidate_files, tenth.candidate_files);
    assert_eq!(first.candidate_files, hundredth.candidate_files);
    assert_eq!(first.content_read_bytes, hundredth.content_read_bytes);
    assert_eq!(first.line_table_bytes, hundredth.line_table_bytes);
    assert!(hundredth.regex_evaluated_bytes <= first.regex_evaluated_bytes);
    assert!(hundredth.regex_evaluated_bytes > first.regex_evaluated_bytes / 4);
    assert!(hundredth.matches_generated == first.matches_generated);
    assert!(pages[99].hits[0].start_byte > pages[0].hits[0].start_byte);
    assert!(pages[99].hits[0].start_byte > pages[9].hits[0].start_byte);
}

#[test]
fn literal_resumable_work_evidence_reports_wall_and_rss_separately() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let query = parse_query("dense_needle");
    let rss_before = memory_stats::memory_stats().map(|stats| stats.physical_mem);
    let total_started = Instant::now();
    let mut cursor: Option<String> = None;
    let mut selected = Vec::new();
    for index in 0..100usize {
        let started = Instant::now();
        let page = searcher
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &query,
                LiteralSearchRequest {
                    limit: 7,
                    cursor: cursor.take(),
                    budget: DEFAULT_LITERAL_SEARCH_BUDGET,
                },
            )
            .unwrap();
        let wall_ns = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        assert_work_and_page_invariants(&page, DEFAULT_LITERAL_SEARCH_BUDGET);
        assert_eq!(page.outcome, LiteralSearchOutcome::HasMore);
        if matches!(index, 0 | 9 | 99) {
            selected.push((index + 1, page.work, wall_ns));
        }
        cursor = page.next_cursor;
        assert!(cursor.is_some());
    }
    let total_wall_ms = total_started.elapsed().as_millis() as u64;
    let rss_after = memory_stats::memory_stats().map(|stats| stats.physical_mem);

    let first = selected[0].1;
    let hundredth = selected[2].1;
    for (_, work, _) in &selected {
        assert_eq!(work.candidate_files, first.candidate_files);
        assert_eq!(work.content_read_bytes, first.content_read_bytes);
        assert_eq!(work.line_table_bytes, first.line_table_bytes);
        assert_eq!(work.matches_generated, 8);
        assert_eq!(work.position_conversions, 7);
        assert_eq!(work.entries_returned, 7);
        assert_eq!(work.recomputed_previous_page_hits, 0);
    }
    assert!(hundredth.regex_evaluated_bytes <= first.regex_evaluated_bytes);
    assert_eq!(selected.len(), 3);

    let page_json = |(page, work, wall_ns): (usize, LiteralSearchWork, u64)| {
        serde_json::json!({
            "page": page,
            "candidate_files": work.candidate_files,
            "candidate_metadata_files": work.candidate_metadata_files,
            "candidate_metadata_bytes": work.candidate_metadata_bytes,
            "content_read_files": work.content_read_files,
            "content_read_bytes": work.content_read_bytes,
            "content_decoded_bytes": work.content_decoded_bytes,
            "regex_evaluated_bytes": work.regex_evaluated_bytes,
            "matches_generated": work.matches_generated,
            "position_conversions": work.position_conversions,
            "entries_returned": work.entries_returned,
            "line_table_builds": work.line_table_builds,
            "line_table_bytes": work.line_table_bytes,
            "recomputed_previous_page_hits": work.recomputed_previous_page_hits,
            "wall_ns": wall_ns,
        })
    };
    let evidence = serde_json::json!({
        "probe": "literal_fulltext_resumable",
        "fixture_git_commit_a": fixture.commit_a,
        "fixture_git_commit_b": fixture.commit_b,
        "query": "dense_needle",
        "page_size": 7,
        "pages_probed": 100,
        "dense_file_hits": DENSE_LINES,
        "pages": selected.iter().map(|item| page_json(*item)).collect::<Vec<_>>(),
        "total_wall_ms": total_wall_ms,
        "rss_before_bytes": rss_before,
        "rss_after_bytes": rss_after,
        "rss_delta_bytes": match (rss_before, rss_after) {
            (Some(before), Some(after)) => Some(after as i64 - before as i64),
            _ => None,
        },
    });
    println!("{evidence}");
}

#[test]
fn unicode_case_fold_phrase_crlf_and_overlap_match_independent_oracles() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();

    // Kelvin sign source without ASCII 'k' bytes requires the non-ASCII
    // case-fold superset; oracle includes both ASCII Kelvin and U+212A.
    let kelvin = parse_query("kelvin");
    let kelvin_oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "kelvin", false);
    assert_eq!(kelvin_oracle.len(), 3);
    assert!(kelvin_oracle
        .iter()
        .any(|hit| hit.path == KELVIN_ONLY_PATH && hit.text.contains('\u{212A}')));
    let kelvin_pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &kelvin,
        1,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(collect_hits(&kelvin_pages), kelvin_oracle);
    assert!(kelvin_pages
        .iter()
        .any(|page| page.work.non_ascii_superset_applied));

    // Long s U+017F source without ASCII 's' trigram must be recalled.
    let shared = parse_query("shared");
    let shared_oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "shared", false);
    assert_eq!(shared_oracle.len(), 3);
    assert!(shared_oracle
        .iter()
        .any(|hit| hit.path == SHARED_ONLY_PATH && hit.text.contains('\u{017F}')));
    let shared_pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &shared,
        1,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(collect_hits(&shared_pages), shared_oracle);

    // Case-sensitive explicit mode matches only exact ASCII K / S spellings.
    let kelvin_cs = literal_query("Kelvin", true);
    let kelvin_cs_oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "Kelvin", true);
    assert_eq!(kelvin_cs_oracle.len(), 1);
    let kelvin_cs_page = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &kelvin_cs,
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_work_and_page_invariants(&kelvin_cs_page, DEFAULT_LITERAL_SEARCH_BUDGET);
    assert_eq!(kelvin_cs_page.hits, kelvin_cs_oracle);
    assert_eq!(kelvin_cs_page.outcome, LiteralSearchOutcome::Exhausted);

    // Phrase query with multibyte/emoji/CRLF; case-insensitive folds é/É.
    let phrase = parse_query("\"中文 😀 café\"");
    let phrase_oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "中文 😀 café", false);
    assert_eq!(phrase_oracle.len(), 2);
    assert!(phrase_oracle.iter().all(|hit| hit.path == UNICODE_PATH));
    let phrase_pages = drain_pages(
        &searcher,
        &fixture.gen_a,
        &phrase,
        1,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(collect_hits(&phrase_pages), phrase_oracle);
    assert!(phrase_pages
        .iter()
        .all(|page| page.literal == "中文 😀 café"
            && page.pattern_kind == LiteralPatternKind::Phrase));
    assert!(phrase_pages[0].work.full_scan);

    let phrase_cs = phrase_query("中文 😀 café", true);
    let phrase_cs_oracle =
        oracle_regex_hits(&fixture.root, &fixture.commit_a, "中文 😀 café", true);
    assert_eq!(phrase_cs_oracle.len(), 1);
    let phrase_cs_page = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &phrase_cs,
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_eq!(phrase_cs_page.hits, phrase_cs_oracle);

    // Combining mark spelling is not Unicode-normalized to NFC: literal
    // "cafe\u{0301}" matches only the combining source line.
    let combining = parse_query("case:yes \"cafe\u{0301}\"");
    let combining_oracle =
        oracle_regex_hits(&fixture.root, &fixture.commit_a, "cafe\u{0301}", true);
    assert_eq!(combining_oracle.len(), 1);
    let combining_page = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &combining,
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_eq!(combining_page.hits, combining_oracle);
}

#[test]
fn query_shape_limit_cursor_binding_invalid_tokens_and_deadline_are_typed() {
    let fixture = build_fixture();
    let searcher_a = fixture.searcher_a();
    let searcher_b = fixture.searcher_b();
    let good_query = parse_query("dense_needle");

    // Unsupported query shapes and local limit/literal validation.
    for (input, contains) in [
        ("/dense.*/", "regex"),
        ("dense_needle extra", "exactly one"),
        ("file:src dense_needle", "filters"),
        ("lang:c dense_needle", "filters"),
        ("sym:foo dense_needle", "sym:"),
        ("-path:test dense_needle", "filters"),
        ("", "exactly one"),
    ] {
        let error = searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &parse_query(input),
                LiteralSearchRequest::first_page(7),
            )
            .unwrap_err();
        match error {
            LiteralSearchError::UnsupportedQueryShape { message } => {
                assert!(
                    message.contains(contains),
                    "shape {input:?} error {message:?} missing {contains:?}"
                );
            }
            other => panic!("unexpected error for {input:?}: {other:?}"),
        }
    }
    for (query, label) in [
        (phrase_query("", false), "empty phrase"),
        (
            literal_query(&"x".repeat(MAX_LITERAL_SEARCH_QUERY_BYTES + 1), false),
            "oversized",
        ),
    ] {
        match searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &query,
                LiteralSearchRequest::first_page(7),
            )
            .unwrap_err()
        {
            LiteralSearchError::InvalidQueryLiteral { message } => {
                assert!(!message.is_empty(), "{label}");
            }
            other => panic!("unexpected error for {label}: {other:?}"),
        }
    }
    for limit in [0usize, MAX_LITERAL_SEARCH_LIMIT + 1] {
        assert!(matches!(
            searcher_a
                .search_literal_fulltext_page(
                    &fixture.gen_a,
                    &good_query,
                    LiteralSearchRequest::first_page(limit),
                )
                .unwrap_err(),
            LiteralSearchError::InvalidLimit { .. }
        ));
    }
    assert_eq!(
        searcher_a
            .search_literal_fulltext_page(
                "wrong-pin",
                &good_query,
                LiteralSearchRequest::first_page(7),
            )
            .unwrap_err(),
        LiteralSearchError::SnapshotMismatch {
            requested: "wrong-pin".to_string(),
            loaded: fixture.gen_a.clone(),
        }
    );

    let page1 = searcher_a
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &good_query,
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_eq!(page1.outcome, LiteralSearchOutcome::HasMore);
    let token_a = page1.next_cursor.clone().unwrap();
    assert!(token_a.len() <= MAX_LITERAL_SEARCH_CURSOR_BYTES);

    // Replaying the same continuation token yields the same stable page.
    let page2 = searcher_a
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &good_query,
            LiteralSearchRequest::with_cursor(7, token_a.clone()),
        )
        .unwrap();
    let page2_replay = searcher_a
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &good_query,
            LiteralSearchRequest::with_cursor(7, token_a.clone()),
        )
        .unwrap();
    assert_eq!(page2, page2_replay);
    assert_eq!(page2.outcome, LiteralSearchOutcome::HasMore);
    assert_ne!(page2.next_cursor.as_deref(), Some(token_a.as_str()));

    // Wrong pin / query / pattern kind / case / version bindings.
    assert_eq!(
        searcher_b
            .search_literal_fulltext_page(
                &fixture.gen_b,
                &good_query,
                LiteralSearchRequest::with_cursor(7, token_a.clone()),
            )
            .unwrap_err(),
        LiteralSearchError::CursorSnapshotMismatch {
            requested: fixture.gen_a.clone(),
            loaded: fixture.gen_b.clone(),
        }
    );
    assert_eq!(
        searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &parse_query("bulk_needle"),
                LiteralSearchRequest::with_cursor(7, token_a.clone()),
            )
            .unwrap_err(),
        LiteralSearchError::CursorQueryMismatch
    );
    assert_eq!(
        searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &phrase_query("dense_needle", false),
                LiteralSearchRequest::with_cursor(7, token_a.clone()),
            )
            .unwrap_err(),
        LiteralSearchError::CursorQueryMismatch
    );
    assert_eq!(
        searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &literal_query("dense_needle", true),
                LiteralSearchRequest::with_cursor(7, token_a.clone()),
            )
            .unwrap_err(),
        LiteralSearchError::CursorCaseMismatch
    );
    let wrong_version = format!("lsf2{}", &token_a[4..]);
    assert_eq!(
        searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &good_query,
                LiteralSearchRequest::with_cursor(7, wrong_version),
            )
            .unwrap_err(),
        LiteralSearchError::UnsupportedCursorVersion {
            version: "lsf2".to_string(),
        }
    );

    // Malformed/tampered/oversized cursors are InvalidCursor.
    let mut tampered = token_a.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == '0' { '1' } else { '0' });
    for bad in [
        String::new(),
        "not-a-cursor".to_string(),
        tampered,
        format!("lsf1.{}", "0".repeat(MAX_LITERAL_SEARCH_CURSOR_BYTES)),
    ] {
        match searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &good_query,
                LiteralSearchRequest::with_cursor(7, bad.clone()),
            )
            .unwrap_err()
        {
            LiteralSearchError::InvalidCursor { .. } => {}
            other => panic!("unexpected error for malformed token: {other:?}"),
        }
    }

    // Valid-checksum forged cursors: non-advancing and out-of-range positions
    // are typed rejected before any work.
    for (from, next, expected) in [
        ((0usize, 0usize), (0usize, 0usize), "non_advancing"),
        ((0, 10), (0, 10), "non_advancing"),
        ((0, 10), (0, 9), "non_advancing"),
        ((0, 0), (2, 0), "position"),
        ((0, 0), (0, u32::MAX as usize + 1), "position"),
    ] {
        let token = forged_cursor(
            &fixture.gen_a,
            "dense_needle",
            LiteralPatternKind::Substring,
            false,
            from,
            next,
        );
        let error = searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &good_query,
                LiteralSearchRequest::with_cursor(7, token),
            )
            .unwrap_err();
        match expected {
            "non_advancing" => {
                assert_eq!(
                    error,
                    LiteralSearchError::NonAdvancingCursor,
                    "from {from:?} next {next:?}"
                );
            }
            _ => assert!(
                matches!(error, LiteralSearchError::CursorPositionInvalid { .. }),
                "from {from:?} next {next:?} got {error:?}"
            ),
        }
    }

    // Invalid UTF-8 boundary inside a multibyte resume file is typed rejected.
    let unicode_rank = git_tree_paths(&fixture.root, &fixture.commit_a)
        .iter()
        .position(|path| path == UNICODE_PATH)
        .unwrap();
    let unicode_bytes = git_blob_bytes(&fixture.root, &fixture.commit_a, UNICODE_PATH);
    let first_non_ascii = unicode_bytes
        .iter()
        .position(|byte| *byte >= 0x80)
        .expect("fixture contains non-ASCII unicode text");
    let mid_char_offset = first_non_ascii + 1;
    assert!(!std::str::from_utf8(&unicode_bytes)
        .unwrap()
        .is_char_boundary(mid_char_offset));
    let boundary_token = forged_cursor(
        &fixture.gen_a,
        "中文 😀 café",
        LiteralPatternKind::Substring,
        false,
        (0, 0),
        (unicode_rank, mid_char_offset),
    );
    let boundary_query = literal_query("中文 😀 café", false);
    assert!(matches!(
        searcher_a
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &boundary_query,
                LiteralSearchRequest::with_cursor(7, boundary_token),
            )
            .unwrap_err(),
        LiteralSearchError::CursorPositionInvalid { .. }
    ));

    // Cooperative deadline/checkpoint preserves typed error semantics.
    let mut calls = 0usize;
    let mut stop_after_three = || {
        calls += 1;
        calls > 3
    };
    assert!(matches!(
        searcher_a
            .search_literal_fulltext_page_with_checkpoint(
                &fixture.gen_a,
                &good_query,
                LiteralSearchRequest::first_page(7),
                &mut stop_after_three,
            )
            .unwrap_err(),
        LiteralSearchError::DeadlineExceeded { .. }
    ));
    assert!(matches!(
        searcher_a
            .search_literal_fulltext_page_with_deadline(
                &fixture.gen_a,
                &good_query,
                LiteralSearchRequest::first_page(7),
                Some(Instant::now()),
            )
            .unwrap_err(),
        LiteralSearchError::DeadlineExceeded { .. }
    ));
}

#[test]
fn work_budgets_are_honest_not_no_match_and_partial_pages_resume_strictly() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let query = parse_query("dense_needle");
    let oracle = oracle_regex_hits(&fixture.root, &fixture.commit_a, "dense_needle", false);
    let base = LiteralSearchBudget::default();

    let budget_cases: Vec<(&str, LiteralSearchBudget, LiteralSearchBudgetKind)> = vec![
        (
            "candidate metadata files",
            LiteralSearchBudget {
                max_candidate_metadata_files: 0,
                ..base
            },
            LiteralSearchBudgetKind::CandidateMetadataFiles,
        ),
        (
            "candidate metadata bytes",
            LiteralSearchBudget {
                max_candidate_metadata_bytes: 0,
                ..base
            },
            LiteralSearchBudgetKind::CandidateMetadataBytes,
        ),
        (
            "content read bytes",
            LiteralSearchBudget {
                max_content_read_bytes: 1,
                ..base
            },
            LiteralSearchBudgetKind::ContentReadBytes,
        ),
        (
            "regex evaluated bytes",
            LiteralSearchBudget {
                max_regex_evaluated_bytes: 1,
                ..base
            },
            LiteralSearchBudgetKind::RegexEvaluatedBytes,
        ),
        (
            "matches generated zero",
            LiteralSearchBudget {
                max_matches_generated: 0,
                ..base
            },
            LiteralSearchBudgetKind::MatchesGenerated,
        ),
        (
            "position conversions",
            LiteralSearchBudget {
                max_position_conversions: 0,
                ..base
            },
            LiteralSearchBudgetKind::PositionConversions,
        ),
        (
            "line table bytes",
            LiteralSearchBudget {
                max_line_table_bytes: 1,
                ..base
            },
            LiteralSearchBudgetKind::LineTableBytes,
        ),
    ];
    for (label, budget, expected_kind) in budget_cases {
        let page = searcher
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &query,
                LiteralSearchRequest {
                    limit: 7,
                    cursor: None,
                    budget,
                },
            )
            .unwrap();
        assert_work_and_page_invariants(&page, budget);
        assert_eq!(
            page.outcome,
            LiteralSearchOutcome::BudgetExhausted,
            "{label}"
        );
        assert_eq!(
            page.work.budget_exhausted_kind,
            Some(expected_kind),
            "{label}"
        );
        assert!(page.hits.is_empty(), "{label}");
        assert!(page.next_cursor.is_none(), "{label}: no zero-hit cursor");
        assert!(
            !page.outcome.is_exhausted(),
            "{label}: work cap must not masquerade as no-match"
        );
        let recovered = searcher
            .search_literal_fulltext_page(
                &fixture.gen_a,
                &query,
                LiteralSearchRequest::first_page(7),
            )
            .unwrap();
        assert_eq!(recovered.outcome, LiteralSearchOutcome::HasMore);
        assert_eq!(recovered.hits, oracle[..7]);
    }

    // Partial page with returned hits resumes strictly after the last returned
    // hit with no duplicate/missing hits.
    let matches_budget = LiteralSearchBudget {
        max_matches_generated: 3,
        ..base
    };
    let partial = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest {
                limit: 7,
                cursor: None,
                budget: matches_budget,
            },
        )
        .unwrap();
    assert_work_and_page_invariants(&partial, matches_budget);
    assert_eq!(partial.outcome, LiteralSearchOutcome::BudgetExhausted);
    assert_eq!(
        partial.work.budget_exhausted_kind,
        Some(LiteralSearchBudgetKind::MatchesGenerated)
    );
    assert_eq!(partial.hits, oracle[..3]);
    assert_eq!(partial.work.matches_generated, 3);
    let cursor = partial.next_cursor.clone().unwrap();
    let resumed = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest::with_cursor(7, cursor),
        )
        .unwrap();
    assert_eq!(resumed.outcome, LiteralSearchOutcome::HasMore);
    assert_eq!(resumed.hits, oracle[3..10]);

    let position_budget = LiteralSearchBudget {
        max_position_conversions: 3,
        ..base
    };
    let position_partial = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest {
                limit: 7,
                cursor: None,
                budget: position_budget,
            },
        )
        .unwrap();
    assert_work_and_page_invariants(&position_partial, position_budget);
    assert_eq!(
        position_partial.outcome,
        LiteralSearchOutcome::BudgetExhausted
    );
    assert_eq!(
        position_partial.work.budget_exhausted_kind,
        Some(LiteralSearchBudgetKind::PositionConversions)
    );
    assert_eq!(position_partial.hits, oracle[..3]);
    assert_eq!(position_partial.work.position_conversions, 3);
    assert!(position_partial.work.matches_generated >= 4);
    let next = position_partial.next_cursor.unwrap();
    let resumed = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest::with_cursor(7, next),
        )
        .unwrap();
    assert_eq!(resumed.hits, oracle[3..10]);

    // A first-page (no input cursor) zero-hit Exhausted query is a proven
    // global no-match.
    let missing = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &parse_query("no_such_literal_anywhere_xyz"),
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_work_and_page_invariants(&missing, DEFAULT_LITERAL_SEARCH_BUDGET);
    assert_eq!(missing.outcome, LiteralSearchOutcome::Exhausted);
    assert!(missing.hits.is_empty());
    assert!(missing.next_cursor.is_none());
}

#[test]
fn cooperative_deadline_covers_zero_candidates_and_final_page_commit() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let absent_query = literal_query("generation_marker_absent_unique_xyz", true);
    let absent_request = LiteralSearchRequest::first_page(7);
    let absent = searcher
        .search_literal_fulltext_page(&fixture.gen_a, &absent_query, absent_request.clone())
        .unwrap();
    assert_work_and_page_invariants(&absent, DEFAULT_LITERAL_SEARCH_BUDGET);
    assert_eq!(absent.outcome, LiteralSearchOutcome::Exhausted);
    assert!(absent.hits.is_empty());
    assert_eq!(absent.work.candidate_files, 0);
    assert!(!absent.work.full_scan);

    // First cooperative check true: legal zero-candidate request must not
    // return Ok(Exhausted) and must call the predicate at least once.
    let mut calls = 0usize;
    let always_expired = searcher
        .search_literal_fulltext_page_with_checkpoint(
            &fixture.gen_a,
            &absent_query,
            absent_request.clone(),
            &mut || {
                calls += 1;
                true
            },
        )
        .unwrap_err();
    assert!(matches!(
        always_expired,
        LiteralSearchError::DeadlineExceeded {
            scanned_files: 0,
            candidate_files: 0
        }
    ));
    assert_eq!(calls, 1);
    assert!(matches!(
        searcher
            .search_literal_fulltext_page_with_deadline(
                &fixture.gen_a,
                &absent_query,
                absent_request.clone(),
                Some(Instant::now()),
            )
            .unwrap_err(),
        LiteralSearchError::DeadlineExceeded { .. }
    ));

    // Predicate false before planner, true after planner: still typed error
    // for the zero-candidate path.
    let mut calls = 0usize;
    let after_planner = searcher
        .search_literal_fulltext_page_with_checkpoint(
            &fixture.gen_a,
            &absent_query,
            absent_request.clone(),
            &mut || {
                calls += 1;
                calls >= 2
            },
        )
        .unwrap_err();
    assert!(matches!(
        after_planner,
        LiteralSearchError::DeadlineExceeded {
            scanned_files: 0,
            candidate_files: 0
        }
    ));
    assert_eq!(calls, 2);

    // Unexpired control: predicate always false still returns the legal
    // Exhausted empty page and was consulted before/after planning/commit.
    let mut calls = 0usize;
    let unexpired = searcher
        .search_literal_fulltext_page_with_checkpoint(
            &fixture.gen_a,
            &absent_query,
            absent_request.clone(),
            &mut || {
                calls += 1;
                false
            },
        )
        .unwrap();
    assert_eq!(unexpired.outcome, LiteralSearchOutcome::Exhausted);
    assert!(unexpired.hits.is_empty());
    assert!(calls >= 3);

    // Pin/query/cursor validation priority is preserved above the deadline
    // gate even when the predicate is already expired.
    let mut calls = 0usize;
    assert_eq!(
        searcher
            .search_literal_fulltext_page_with_checkpoint(
                "wrong-pin",
                &absent_query,
                absent_request.clone(),
                &mut || {
                    calls += 1;
                    true
                },
            )
            .unwrap_err(),
        LiteralSearchError::SnapshotMismatch {
            requested: "wrong-pin".to_string(),
            loaded: fixture.gen_a.clone(),
        }
    );
    assert_eq!(calls, 0);
    let mut calls = 0usize;
    assert!(matches!(
        searcher
            .search_literal_fulltext_page_with_checkpoint(
                &fixture.gen_a,
                &parse_query("/absent.*/"),
                absent_request.clone(),
                &mut || {
                    calls += 1;
                    true
                },
            )
            .unwrap_err(),
        LiteralSearchError::UnsupportedQueryShape { .. }
    ));
    assert_eq!(calls, 0);
    let mut calls = 0usize;
    assert!(matches!(
        searcher
            .search_literal_fulltext_page_with_checkpoint(
                &fixture.gen_a,
                &absent_query,
                LiteralSearchRequest {
                    limit: 0,
                    ..absent_request.clone()
                },
                &mut || {
                    calls += 1;
                    true
                },
            )
            .unwrap_err(),
        LiteralSearchError::InvalidLimit { .. }
    ));
    assert_eq!(calls, 0);
    let mut calls = 0usize;
    assert!(matches!(
        searcher
            .search_literal_fulltext_page_with_checkpoint(
                &fixture.gen_a,
                &absent_query,
                LiteralSearchRequest {
                    cursor: Some("invalid-cursor".to_string()),
                    ..absent_request.clone()
                },
                &mut || {
                    calls += 1;
                    true
                },
            )
            .unwrap_err(),
        LiteralSearchError::InvalidCursor { .. }
    ));
    assert_eq!(calls, 0);

    // Final success-page commit gate covers HasMore, BudgetExhausted (with
    // and without hits), and Exhausted (with hits and empty finite candidates).
    let dense_query = parse_query("dense_needle");
    let long_query = parse_query("long_target");
    let budget_with_hits = LiteralSearchBudget {
        max_matches_generated: 3,
        ..LiteralSearchBudget::default()
    };
    let budget_zero_hits = LiteralSearchBudget {
        max_candidate_metadata_files: 0,
        ..LiteralSearchBudget::default()
    };
    let cases: Vec<(
        &str,
        &Query,
        usize,
        LiteralSearchBudget,
        LiteralSearchOutcome,
    )> = vec![
        (
            "has_more",
            &dense_query,
            7,
            DEFAULT_LITERAL_SEARCH_BUDGET,
            LiteralSearchOutcome::HasMore,
        ),
        (
            "budget_exhausted_hits",
            &dense_query,
            7,
            budget_with_hits,
            LiteralSearchOutcome::BudgetExhausted,
        ),
        (
            "budget_exhausted_zero_hits",
            &dense_query,
            7,
            budget_zero_hits,
            LiteralSearchOutcome::BudgetExhausted,
        ),
        (
            "exhausted_hits",
            &long_query,
            10,
            DEFAULT_LITERAL_SEARCH_BUDGET,
            LiteralSearchOutcome::Exhausted,
        ),
        (
            "exhausted_empty_finite",
            &absent_query,
            7,
            DEFAULT_LITERAL_SEARCH_BUDGET,
            LiteralSearchOutcome::Exhausted,
        ),
    ];
    for (label, query, limit, budget, expected_outcome) in cases {
        let request = LiteralSearchRequest {
            limit,
            cursor: None,
            budget,
        };
        let mut total_calls = 0usize;
        let page = searcher
            .search_literal_fulltext_page_with_checkpoint(
                &fixture.gen_a,
                query,
                request.clone(),
                &mut || {
                    total_calls += 1;
                    false
                },
            )
            .unwrap();
        assert_eq!(page.outcome, expected_outcome, "{label}");
        assert!(total_calls >= 3, "{label}: total_calls={total_calls}");
        let mut calls = 0usize;
        let error = searcher
            .search_literal_fulltext_page_with_checkpoint(
                &fixture.gen_a,
                query,
                request,
                &mut || {
                    calls += 1;
                    calls == total_calls
                },
            )
            .unwrap_err();
        assert!(
            matches!(error, LiteralSearchError::DeadlineExceeded { .. }),
            "{label}: final true must cancel page, got {error:?}"
        );
        assert_eq!(calls, total_calls, "{label}");
    }
}

#[test]
fn continuation_exhausted_empty_tail_is_not_a_global_no_match() {
    let fixture = build_fixture();
    let searcher = fixture.searcher_a();
    let query = parse_query("generation_marker_alpha");
    let oracle = oracle_regex_hits(
        &fixture.root,
        &fixture.commit_a,
        "generation_marker_alpha",
        false,
    );
    assert_eq!(oracle.len(), 1);

    // A tight matches budget yields the single hit + a real continuation
    // cursor (BudgetExhausted); the resumed page legitimately returns an
    // empty Exhausted tail even though the full query has one match.
    let tight_budget = LiteralSearchBudget {
        max_matches_generated: 1,
        ..LiteralSearchBudget::default()
    };
    let first = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest {
                limit: 7,
                cursor: None,
                budget: tight_budget,
            },
        )
        .unwrap();
    assert_work_and_page_invariants(&first, tight_budget);
    assert_eq!(first.outcome, LiteralSearchOutcome::BudgetExhausted);
    assert_eq!(first.hits, oracle);
    let cursor = first.next_cursor.clone().unwrap();
    let tail = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &query,
            LiteralSearchRequest::with_cursor(7, cursor),
        )
        .unwrap();
    assert_work_and_page_invariants(&tail, DEFAULT_LITERAL_SEARCH_BUDGET);
    assert_eq!(tail.outcome, LiteralSearchOutcome::Exhausted);
    assert!(tail.hits.is_empty());
    assert!(tail.next_cursor.is_none());
    assert_eq!(tail.work.entries_returned, 0);

    // The same query without the budget already returns the hit and no empty
    // page; only a first-page no-cursor empty Exhausted is a global no-match.
    let single = searcher
        .search_literal_fulltext_page(&fixture.gen_a, &query, LiteralSearchRequest::first_page(7))
        .unwrap();
    assert_eq!(single.outcome, LiteralSearchOutcome::Exhausted);
    assert_eq!(single.hits, oracle);
    assert!(single.next_cursor.is_none());

    let absent = searcher
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &literal_query("generation_marker_absent_unique_xyz", true),
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_eq!(absent.outcome, LiteralSearchOutcome::Exhausted);
    assert!(absent.hits.is_empty());
    assert!(absent.next_cursor.is_none());
    assert_eq!(absent.work.candidate_files, 0);
}

#[test]
fn fixed_ab_generations_and_dirty_live_worktree_do_not_leak() {
    let fixture = build_fixture();
    let searcher_a = fixture.searcher_a();
    let searcher_b = fixture.searcher_b();
    assert_eq!(searcher_a.snapshot_id(), fixture.gen_a);
    assert_eq!(searcher_b.snapshot_id(), fixture.gen_b);

    // Generation A/B frozen content differs by the sparse file changes.
    let alpha_a = searcher_a
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &parse_query("generation_marker_alpha"),
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    let alpha_b = searcher_b
        .search_literal_fulltext_page(
            &fixture.gen_b,
            &parse_query("generation_marker_alpha"),
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    assert_eq!(alpha_a.hits.len(), 1);
    assert_eq!(alpha_b.outcome, LiteralSearchOutcome::Exhausted);
    assert!(alpha_b.hits.is_empty());

    let beta_a = searcher_a
        .search_literal_fulltext_page(
            &fixture.gen_a,
            &parse_query("generation_marker_beta"),
            LiteralSearchRequest::first_page(7),
        )
        .unwrap();
    let beta_b_oracle = oracle_regex_hits(
        &fixture.root,
        &fixture.commit_b,
        "generation_marker_beta",
        false,
    );
    assert_eq!(beta_b_oracle.len(), 2);
    let beta_b_pages = drain_pages(
        &searcher_b,
        &fixture.gen_b,
        &parse_query("generation_marker_beta"),
        1,
        DEFAULT_LITERAL_SEARCH_BUDGET,
    );
    assert_eq!(beta_a.outcome, LiteralSearchOutcome::Exhausted);
    assert!(beta_a.hits.is_empty());
    assert_eq!(collect_hits(&beta_b_pages), beta_b_oracle);

    // Full fixed-pin traversal matches the independent raw Git oracle on A/B.
    for (searcher, snapshot, commit) in [
        (&searcher_a, &fixture.gen_a, &fixture.commit_a),
        (&searcher_b, &fixture.gen_b, &fixture.commit_b),
    ] {
        let oracle = oracle_regex_hits(&fixture.root, commit, "needle", false);
        let pages = drain_pages(
            searcher,
            snapshot,
            &parse_query("needle"),
            200,
            DEFAULT_LITERAL_SEARCH_BUDGET,
        );
        assert_eq!(collect_hits(&pages), oracle);
        let legacy = searcher.search(&parse_query("needle"), 200).unwrap();
        assert!(legacy.truncated);
        assert_eq!(legacy.hits, oracle[..200]);
    }

    // Post-capture dirty live content never appears in fixed snapshots A/B,
    // and old legacy search also stays on the frozen snapshot.
    for (searcher, snapshot) in [(&searcher_a, &fixture.gen_a), (&searcher_b, &fixture.gen_b)] {
        let dirty_query = parse_query("dirty_live_needle");
        let page = searcher
            .search_literal_fulltext_page(
                snapshot,
                &dirty_query,
                LiteralSearchRequest::first_page(7),
            )
            .unwrap();
        assert_eq!(page.outcome, LiteralSearchOutcome::Exhausted);
        assert!(page.hits.is_empty());
        let legacy = searcher.search(&dirty_query, 100).unwrap();
        assert!(legacy.hits.is_empty());
    }
}
