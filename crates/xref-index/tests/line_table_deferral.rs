//! Full-text search deferred line-table construction (#175) tests.
//!
//! Builds a real temporary Git repository with two committed generations
//! (A/B), then leaves dirty modifications and an untracked future-C file in
//! the worktree. Every search result is compared exactly (outcome, ordered
//! hits, byte/UTF-16 coordinates, snippets/highlights, counters and
//! `line_table_builds`) against an independent oracle built from raw Git blob
//! objects (`git ls-tree` + `git cat-file --batch`), never from the worktree.
//! All existing line semantics (ASCII/CJK/emoji, CRLF and lone CR, multiline
//! regex, implicit AND, short full scans, per-file cap, global limit K/K+1,
//! filters, deadline/checkpoint recovery and wrong pin) are preserved.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::{Regex, RegexBuilder};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{SearchDeadlineExceeded, SearchHit, SearchOutcome, Searcher};
use xref_search::parse_query;

const PER_FILE_MATCH_CAP: usize = 500;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00+0000")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00+0000")
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git(root: &Path) {
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "line-table@example.invalid"],
    );
    git(root, &["config", "user.name", "Line Table Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

/// Read raw blob bytes from one committed Git tree (never the worktree).
fn git_blobs(root: &Path, commit: &str) -> Vec<(String, Vec<u8>)> {
    let ls = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-tree", "-r", "-z", commit])
        .output()
        .unwrap();
    assert!(ls.status.success(), "git ls-tree failed");
    let mut entries: Vec<(String, String)> = Vec::new();
    for record in ls.stdout.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|b| *b == b'\t')
            .expect("ls-tree tab");
        let meta = std::str::from_utf8(&record[..tab]).unwrap();
        let mut fields = meta.split_whitespace();
        let _mode = fields.next().unwrap();
        let kind = fields.next().unwrap();
        let oid = fields.next().unwrap();
        if kind == "blob" {
            let path = String::from_utf8(record[tab + 1..].to_vec()).unwrap();
            entries.push((path, oid.to_string()));
        }
    }
    let mut request = String::new();
    for (_, oid) in &entries {
        request.push_str(oid);
        request.push('\n');
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git cat-file --batch failed");
    let data = output.stdout;
    let mut pos = 0usize;
    let mut blobs = Vec::with_capacity(entries.len());
    for (path, expected_oid) in entries {
        let newline = data[pos..]
            .iter()
            .position(|b| *b == b'\n')
            .map(|i| pos + i)
            .expect("cat-file header newline");
        let header = std::str::from_utf8(&data[pos..newline]).unwrap();
        pos = newline + 1;
        let fields: Vec<&str> = header.split_whitespace().collect();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0], expected_oid);
        assert_eq!(fields[1], "blob");
        let size: usize = fields[2].parse().unwrap();
        let payload = data[pos..pos + size].to_vec();
        pos += size;
        assert_eq!(data[pos], b'\n');
        pos += 1;
        blobs.push((path, payload));
    }
    blobs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    blobs
}

fn lang_for_path(path: &str) -> &'static str {
    if path.ends_with(".py") {
        "python"
    } else if path.ends_with(".c") {
        "c"
    } else {
        "other"
    }
}

fn lang_filter_matches(filter: &str, actual: &str) -> bool {
    let actual = actual.to_ascii_lowercase();
    match filter.to_ascii_lowercase().as_str() {
        "typescript" => actual == "typescript" || actual == "tsx",
        "plain-ts" => actual == "typescript",
        other => actual == other,
    }
}

fn ascii_grams(bytes: &[u8]) -> Vec<[u8; 3]> {
    let lowered: Vec<u8> = bytes.iter().map(|byte| byte.to_ascii_lowercase()).collect();
    let mut grams = Vec::new();
    for window in lowered.windows(3) {
        let gram = [window[0], window[1], window[2]];
        if !grams.contains(&gram) {
            grams.push(gram);
        }
    }
    grams
}

fn contains_gram(haystack: &[u8], gram: &[u8; 3]) -> bool {
    haystack.windows(3).any(|window| window == gram)
}

/// Extract required ASCII literal runs (length >= 3 bytes) from the simple
/// regex forms used by this fixture. Any construct that could make a literal
/// optional or alternate is treated as unprovable (`None` -> full scan).
fn regex_required_literals(source: &str) -> Option<Vec<String>> {
    if source.contains(['|', '?', '(', ')', '[', ']', '{', '}', '\\', '+']) {
        return None;
    }
    let mut runs = Vec::new();
    let mut current = String::new();
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            current.push(ch);
        } else {
            if current.len() >= 3 {
                runs.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            if !matches!(ch, '^' | '$' | '.' | '*') {
                return None;
            }
        }
    }
    if current.len() >= 3 {
        runs.push(current);
    }
    Some(runs)
}

fn expected_hit(path: &str, text: &str, start: usize, end: usize) -> SearchHit {
    let before = &text[..start];
    let line = before.bytes().filter(|b| *b == b'\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[start..]
        .find('\n')
        .map(|i| start + i)
        .unwrap_or(text.len());
    let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
    let line_text = line_text.trim_end();
    let col = (start - line_start) as u32 + 1;
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let highlight_start = text[line_start..start].encode_utf16().count() as u32;
    let highlight_end = line_text[..match_end_in_line.min(line_text.len())]
        .encode_utf16()
        .count() as u32;
    let (highlight_start, highlight_end) = if highlight_start < highlight_end {
        (Some(highlight_start), Some(highlight_end))
    } else {
        (None, None)
    };
    SearchHit {
        path: path.to_string(),
        line,
        col,
        start_byte: start as u32,
        end_byte: end as u32,
        text: line_text.to_string(),
        kind: "match".to_string(),
        highlight_start,
        highlight_end,
    }
}

#[derive(Clone)]
enum PatternSpec {
    Literal(&'static str),
    Regex(&'static str),
}

impl PatternSpec {
    fn query_token(&self) -> String {
        match self {
            PatternSpec::Literal(text) => {
                if text.chars().any(char::is_whitespace) {
                    format!("\"{text}\"")
                } else {
                    (*text).to_string()
                }
            }
            PatternSpec::Regex(source) => format!("/{source}/"),
        }
    }
}

#[derive(Clone)]
struct Spec {
    patterns: Vec<PatternSpec>,
    case_sensitive: bool,
    include: Option<&'static str>,
    exclude: Option<&'static str>,
    lang: Option<&'static str>,
    limit: usize,
}

impl Spec {
    fn query_string(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.case_sensitive {
            parts.push("case:yes".to_string());
        }
        if let Some(include) = self.include {
            parts.push(format!("file:{include}"));
        }
        if let Some(exclude) = self.exclude {
            parts.push(format!("-path:{exclude}"));
        }
        if let Some(lang) = self.lang {
            parts.push(format!("lang:{lang}"));
        }
        parts.extend(self.patterns.iter().map(PatternSpec::query_token));
        parts.join(" ")
    }

    fn offset_limit(&self, limit: usize) -> Spec {
        Spec {
            limit,
            ..self.clone()
        }
    }
}

#[derive(Debug)]
struct Expected {
    outcome: SearchOutcome,
    content_read_files: usize,
    content_read_bytes: usize,
    non_ascii_files: usize,
    non_ascii_superset_applied: bool,
    line_table_builds: usize,
    legacy_unconditional_line_table_builds: usize,
}

/// Independent raw Git blob oracle matching existing search semantics:
/// conservative ASCII-folded trigram candidate superset, non-ASCII superset,
/// filters, deterministic path scan order, per-file cap, global limit K/K+1
/// probe, exact hit ordering/snippets/UTF-16 highlights, and exact work
/// counters including deferred line-table builds (`files_matched`) versus the
/// old unconditional placement (`content_read_files`).
fn oracle_search(spec: &Spec, blobs: &[(String, Vec<u8>)]) -> Expected {
    let non_ascii_indices: Vec<usize> = blobs
        .iter()
        .enumerate()
        .filter(|(_, (_, raw))| raw.iter().any(|byte| *byte >= 0x80))
        .map(|(index, _)| index)
        .collect();
    let mut full_scan = false;
    let mut required_grams: Vec<[u8; 3]> = Vec::new();
    for pattern in &spec.patterns {
        match pattern {
            PatternSpec::Literal(text) => {
                let bytes = text.as_bytes();
                if bytes.len() < 3 || (!spec.case_sensitive && !text.is_ascii()) {
                    full_scan = true;
                } else {
                    required_grams.extend(ascii_grams(bytes));
                }
            }
            PatternSpec::Regex(source) => match regex_required_literals(source) {
                Some(literals) => {
                    if !spec.case_sensitive && !literals.iter().all(|run| run.is_ascii()) {
                        full_scan = true;
                    }
                    for literal in literals {
                        required_grams.extend(ascii_grams(literal.as_bytes()));
                    }
                }
                None => full_scan = true,
            },
        }
    }
    let mut candidate_indices: BTreeSet<usize> = BTreeSet::new();
    if full_scan {
        candidate_indices.extend(0..blobs.len());
    } else {
        for (index, (_, raw)) in blobs.iter().enumerate() {
            let lowered: Vec<u8> = raw.iter().map(|b| b.to_ascii_lowercase()).collect();
            if required_grams
                .iter()
                .all(|gram| contains_gram(&lowered, gram))
            {
                candidate_indices.insert(index);
            }
        }
        if !spec.case_sensitive {
            candidate_indices.extend(non_ascii_indices.iter().copied());
        }
    }
    let non_ascii_superset_applied =
        !spec.case_sensitive && !full_scan && !non_ascii_indices.is_empty();
    let candidate_files = candidate_indices.len();

    let include_re = spec.include.map(|pattern| {
        RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .unwrap()
    });
    let exclude_re = spec.exclude.map(|pattern| {
        RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .unwrap()
    });
    let compiled: Vec<Regex> = spec
        .patterns
        .iter()
        .map(|pattern| {
            let expr = match pattern {
                PatternSpec::Literal(text) => regex::escape(text),
                PatternSpec::Regex(source) => (*source).to_string(),
            };
            RegexBuilder::new(&expr)
                .case_insensitive(!spec.case_sensitive)
                .multi_line(true)
                .size_limit(10 * 1024 * 1024)
                .build()
                .unwrap()
        })
        .collect();

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen: HashSet<(String, u32, u32)> = HashSet::new();
    let mut files_matched = 0usize;
    let mut scanned_files = 0usize;
    let mut content_read_files = 0usize;
    let mut content_read_bytes = 0usize;
    let mut line_table_builds = 0usize;
    let mut truncated = false;

    'files: for index in candidate_indices {
        let (path, raw) = &blobs[index];
        if let Some(include_re) = &include_re {
            if !include_re.is_match(path) {
                continue;
            }
        }
        if let Some(lang) = spec.lang {
            if !lang_filter_matches(lang, lang_for_path(path)) {
                continue;
            }
        }
        if let Some(exclude_re) = &exclude_re {
            if exclude_re.is_match(path) {
                continue;
            }
        }
        scanned_files += 1;
        content_read_files += 1;
        content_read_bytes += raw.len();
        let text = String::from_utf8_lossy(raw);
        // Old unconditional placement builds for every content-read candidate
        // before the limit probe and full verification.
        // (Counted below as `content_read_files`.)
        if hits.len() >= spec.limit {
            if compiled.iter().all(|re| re.is_match(&text)) {
                truncated = true;
                break 'files;
            }
            continue;
        }
        if !compiled.iter().all(|re| re.is_match(&text)) {
            continue;
        }
        files_matched += 1;
        line_table_builds += 1;
        let mut file_hits: Vec<SearchHit> = Vec::new();
        let mut file_truncated = false;
        for re in &compiled {
            let mut count = 0usize;
            for m in re.find_iter(&text) {
                if count >= PER_FILE_MATCH_CAP {
                    file_truncated = true;
                    break;
                }
                let hit = expected_hit(path, &text, m.start(), m.end());
                if !seen.insert((hit.path.clone(), hit.line, hit.col)) {
                    count += 1;
                    continue;
                }
                file_hits.push(hit);
                count += 1;
            }
        }
        if file_truncated {
            truncated = true;
        }
        file_hits.sort_by(|a, b| a.line.cmp(&b.line).then(a.col.cmp(&b.col)));
        let mut hit_limit_hit = false;
        for hit in file_hits {
            if hits.len() >= spec.limit {
                truncated = true;
                hit_limit_hit = true;
                break;
            }
            hits.push(hit);
        }
        if hit_limit_hit {
            break 'files;
        }
    }
    hits.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.cmp(&b.line))
            .then(a.col.cmp(&b.col))
    });
    Expected {
        outcome: SearchOutcome {
            hits,
            files_matched,
            candidate_files,
            scanned_files,
            truncated,
            full_scan,
            degraded: false,
        },
        content_read_files,
        content_read_bytes,
        non_ascii_files: non_ascii_indices.len(),
        non_ascii_superset_applied,
        line_table_builds,
        // In the original unconditional code every content-read candidate
        // called line_starts immediately after content lookup.
        legacy_unconditional_line_table_builds: content_read_files,
    }
}

fn assert_query_against_oracle(
    searcher: &Searcher,
    spec: &Spec,
    blobs: &[(String, Vec<u8>)],
    label: &str,
) {
    let expected = oracle_search(spec, blobs);
    let query_text = spec.query_string();
    let query = parse_query(&query_text);
    let plain = searcher.search(&query, spec.limit).unwrap();
    assert_eq!(plain, expected.outcome, "{label}: outcome {query_text}");
    let deadline = searcher
        .search_with_deadline(&query, spec.limit, None)
        .unwrap();
    assert_eq!(deadline, expected.outcome, "{label}: deadline parity");
    let checkpoint = searcher
        .search_with_checkpoint(&query, spec.limit, &mut || false)
        .unwrap();
    assert_eq!(checkpoint, expected.outcome, "{label}: checkpoint parity");
    let (instrumented, metrics) = searcher
        .search_with_phase_metrics(&query, spec.limit)
        .unwrap();
    assert_eq!(instrumented, expected.outcome, "{label}: metrics parity");

    assert_eq!(metrics.candidate_files, expected.outcome.candidate_files);
    assert_eq!(metrics.scanned_files, expected.outcome.scanned_files);
    assert_eq!(metrics.content_read_files, expected.content_read_files);
    assert_eq!(metrics.content_read_bytes, expected.content_read_bytes);
    assert_eq!(metrics.files_matched, expected.outcome.files_matched);
    assert_eq!(metrics.hits_returned, expected.outcome.hits.len());
    assert_eq!(metrics.non_ascii_files, expected.non_ascii_files);
    assert_eq!(
        metrics.non_ascii_superset_applied,
        expected.non_ascii_superset_applied
    );
    assert_eq!(metrics.full_scan, expected.outcome.full_scan);
    assert_eq!(metrics.truncated, expected.outcome.truncated);
    assert_eq!(
        metrics.line_table_builds, expected.line_table_builds,
        "{label}: line_table_builds mismatch {query_text}"
    );
    assert_eq!(
        metrics.line_table_builds, metrics.files_matched,
        "{label}: deferred table builds must match collected files"
    );
    assert!(
        metrics.line_table_builds <= metrics.content_read_files,
        "{label}: deferred builds must not exceed content reads"
    );
    if expected.outcome.files_matched == 0 {
        assert_eq!(
            metrics.line_table_builds, 0,
            "{label}: no-hit query must build zero line tables"
        );
    }
    if expected.content_read_files > 0 && expected.outcome.files_matched == 0 {
        assert!(
            expected.legacy_unconditional_line_table_builds > 0,
            "{label}: legacy negative control must be non-zero"
        );
    }
    if expected.content_read_files > expected.outcome.files_matched {
        assert!(
            expected.legacy_unconditional_line_table_builds > metrics.line_table_builds,
            "{label}: deferred builds should be fewer than legacy unconditional builds"
        );
    }
}

fn dense_content() -> String {
    let mut lines = Vec::with_capacity(511);
    lines.push("/* dense fixture */".to_string());
    for line_no in 0..510 {
        lines.push(format!("const int dense_line_{line_no:03} = CAPDENSE175;"));
    }
    lines.join("\n") + "\n"
}

fn fixture_generation_a(root: &Path) {
    write(
        root,
        "lib/ascii.c",
        "int ascii = 1; // Q7 COMMON175 ORDER175\n",
    );
    write(root, "src/close/a-b.c", "// ORDER175 COMMON175\n");
    write(root, "src/close/a.b.c", "// ORDER175 COMMON175\n");
    write(
        root,
        "src/close/a.c",
        "int a(void) { return 1; } // Q7 ORDER175 COMMON175\n",
    );
    write(root, "src/close/a0.c", "// ORDER175 COMMON175\n");
    write(
        root,
        "src/crlf.c",
        "line one\r\nCRLF175TOKEN here\r\nline lone\rcr LONE175TOKEN\rend\r\n",
    );
    write(root, "src/dense.c", &dense_content());
    write(
        root,
        "src/emoji.c",
        "// 😀EMOJI175 token\nint emoji = 1; // COMMON175\n",
    );
    write(
        root,
        "src/and.c",
        "ANDONE175 line one\nANDTWO175 line two\n",
    );
    write(root, "src/and_partial.c", "ANDONE175 only\n");
    write(
        root,
        "src/multiline.c",
        "header\nMULTI175 alpha end\nMULTI175 beta tail\nother end\n",
    );
    write(
        root,
        "src/unicode_cjk.c",
        "// 中文前缀 ORDER175 中文后缀\nint cjk = 1; // COMMON175 中文前缀\n",
    );
    write(
        root,
        "src/mixed_case.c",
        "const char *m = \"MiXeD175Marker\"; // ORDER175 COMMON175\n",
    );
    write(
        root,
        "src/filter/keep.c",
        "// FILTER175TOKEN ORDER175 COMMON175\n",
    );
    write(
        root,
        "src/filter/skip.c",
        "// FILTER175TOKEN ORDER175 COMMON175\n",
    );
    write(
        root,
        "src/filter/test/excluded.c",
        "// FILTER175TOKEN ORDER175 COMMON175\n",
    );
    write(
        root,
        "scripts/keep.py",
        "# FILTER175TOKEN ORDER175 COMMON175\n",
    );
    write(
        root,
        "scripts/excluded/remove.py",
        "# FILTER175TOKEN COMMON175\n",
    );
    write(
        root,
        "src/unicode_kelvin.c",
        "const char *k = \"\u{212A}elvin175marker\"; // COMMON175\n",
    );
    // Limit-reached hit files; generation B adds one more before the tail.
    for i in 0..3 {
        write(
            root,
            &format!("limit_hits/hit_{i}.c"),
            "// LIMITMISS175 hit\n",
        );
    }
    // Candidate files (ASCII-folded grams match) that fail the case-sensitive
    // full verification as lookahead misses after the global limit is reached.
    for i in 0..50 {
        write(
            root,
            &format!("limit_miss/miss_{i:02}.c"),
            "// limitmiss175 lowercase only\n",
        );
    }
    // Same technique for ORDER175: lowercase candidates sort after uppercase
    // hits and fail case-sensitive verification.
    for i in 0..50 {
        write(
            root,
            &format!("zz_miss/miss_{i:02}.c"),
            "// order175 lowercase only\n",
        );
    }
}

fn fixture_generation_b(root: &Path) {
    write(
        root,
        "lib/ascii.c",
        "int ascii_b = 2; // Q7 COMMON175 ORDER175 BGEN175\nint extra_common(void) { return COMMON175; }\n",
    );
    write(root, "src/000_first.c", "// ORDER175 BGEN175 COMMON175\n");
    write(
        root,
        "src/close/a.c",
        "int a_b(void) { return 2; } // ORDER175 COMMON175 BGEN175\n",
    );
    fs::remove_file(root.join("src/close/a.b.c")).unwrap();
    write(root, "limit_hits/hit_3.c", "// LIMITMISS175 hit in B\n");
}

struct GitFixture {
    root: tempfile::TempDir,
    idx: tempfile::TempDir,
    gen_a: String,
    gen_b: String,
    commit_a: String,
    commit_b: String,
    blobs_a: Vec<(String, Vec<u8>)>,
    blobs_b: Vec<(String, Vec<u8>)>,
}

fn git_fixture() -> GitFixture {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    init_git(root.path());
    fixture_generation_a(root.path());
    let commit_a = commit_all(root.path(), "generation A");
    let blobs_a = git_blobs(root.path(), &commit_a);
    let report_a = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = report_a.generation;

    fixture_generation_b(root.path());
    let commit_b = commit_all(root.path(), "generation B");
    let blobs_b = git_blobs(root.path(), &commit_b);
    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = report_b.generation;
    assert_ne!(gen_a, gen_b);

    // Dirty modification + future C untracked file after generation B.
    write(
        root.path(),
        "src/close/a.c",
        "int dirty(void) { return 9; } // DIRTY175MARKER ORDER175 COMMON175\n",
    );
    write(
        root.path(),
        "src/future_c.c",
        "// FUTURE175MARKER ORDER175 COMMON175\n",
    );
    write(
        root.path(),
        "scripts/keep.py",
        "# FUTURE175MARKER COMMON175\n",
    );

    GitFixture {
        root,
        idx,
        gen_a,
        gen_b,
        commit_a,
        commit_b,
        blobs_a,
        blobs_b,
    }
}

fn lit(text: &'static str) -> PatternSpec {
    PatternSpec::Literal(text)
}

fn regex(source: &'static str) -> PatternSpec {
    PatternSpec::Regex(source)
}

fn base_spec(patterns: Vec<PatternSpec>, limit: usize) -> Spec {
    Spec {
        patterns,
        case_sensitive: true,
        include: None,
        exclude: None,
        lang: None,
        limit,
    }
}

fn all_specs() -> Vec<(&'static str, Spec)> {
    vec![
        (
            "short_full_scan_hits",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("q7")], 10)
            },
        ),
        (
            "short_full_scan_limited",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("q7")], 1)
            },
        ),
        ("short_full_scan_no_hit", base_spec(vec![lit("qq")], 10)),
        (
            "absent_case_insensitive_superset",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("ZQX175ABSENT")], 20)
            },
        ),
        (
            "absent_case_sensitive_zero_candidates",
            base_spec(vec![lit("ZQX175ABSENT")], 20),
        ),
        (
            "order_case_sensitive",
            base_spec(vec![lit("ORDER175")], 1000),
        ),
        ("dense_common", base_spec(vec![lit("COMMON175")], 1000)),
        (
            "limit_miss_exact_limit",
            base_spec(vec![lit("LIMITMISS175")], 3),
        ),
        (
            "limit_miss_below_limit",
            base_spec(vec![lit("LIMITMISS175")], 2),
        ),
        (
            "limit_miss_above_limit",
            base_spec(vec![lit("LIMITMISS175")], 4),
        ),
        ("crlf_literal", base_spec(vec![lit("CRLF175TOKEN")], 20)),
        ("lone_cr_literal", base_spec(vec![lit("LONE175TOKEN")], 20)),
        (
            "multiline_regex",
            base_spec(vec![regex("^MULTI175.*end$")], 20),
        ),
        (
            "implicit_and",
            base_spec(vec![lit("ANDONE175"), lit("ANDTWO175")], 20),
        ),
        (
            "implicit_and_no_match",
            base_spec(vec![lit("ANDONE175"), lit("ANDMISSING175")], 20),
        ),
        (
            "regex_crlf",
            base_spec(vec![regex("CRLF175TOKEN.*here")], 20),
        ),
        (
            "cjk_case_insensitive_full_scan",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("中文前缀")], 20)
            },
        ),
        ("cjk_case_sensitive", base_spec(vec![lit("中文前缀")], 20)),
        (
            "emoji_literal",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("😀EMOJI175")], 20)
            },
        ),
        (
            "mixed_case_insensitive",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("mixed175marker")], 20)
            },
        ),
        (
            "mixed_case_sensitive_no_hit",
            base_spec(vec![lit("mixed175marker")], 20),
        ),
        (
            "unicode_kelvin_positive",
            Spec {
                case_sensitive: false,
                ..base_spec(vec![lit("kelvin175marker")], 20)
            },
        ),
        (
            "unicode_kelvin_case_sensitive_no_hit",
            base_spec(vec![lit("kelvin175marker")], 20),
        ),
        (
            "include_filter",
            Spec {
                include: Some("^src/filter/"),
                ..base_spec(vec![lit("FILTER175TOKEN")], 20)
            },
        ),
        (
            "include_and_exclude_filter",
            Spec {
                include: Some("^src/filter/"),
                exclude: Some("test/"),
                ..base_spec(vec![lit("FILTER175TOKEN")], 20)
            },
        ),
        (
            "lang_filter",
            Spec {
                lang: Some("python"),
                ..base_spec(vec![lit("FILTER175TOKEN")], 20)
            },
        ),
        (
            "combined_filters",
            Spec {
                include: Some("^scripts/"),
                exclude: Some("excluded"),
                lang: Some("python"),
                ..base_spec(vec![lit("FILTER175TOKEN")], 20)
            },
        ),
        (
            "path_filter_limited",
            Spec {
                include: Some("^src/"),
                ..base_spec(vec![lit("COMMON175")], 3)
            },
        ),
        ("per_file_cap_600", base_spec(vec![lit("CAPDENSE175")], 600)),
        ("per_file_cap_200", base_spec(vec![lit("CAPDENSE175")], 200)),
    ]
}

#[test]
fn git_a_b_generations_match_raw_blob_oracle_and_hide_dirty_future_c() {
    let fx = git_fixture();
    let current_before = fs::read_to_string(fx.idx.path().join("CURRENT")).unwrap();
    let searcher_a = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_b).unwrap();
    let current = Searcher::open(fx.root.path(), fx.idx.path()).unwrap();
    assert_eq!(searcher_a.snapshot_id(), fx.gen_a);
    assert_eq!(searcher_b.snapshot_id(), fx.gen_b);
    assert_eq!(current.snapshot_id(), fx.gen_b);
    assert_eq!(searcher_a.file_count(), fx.blobs_a.len());
    assert_eq!(searcher_b.file_count(), fx.blobs_b.len());
    assert_eq!(fx.commit_a.len(), 40);
    assert_eq!(fx.commit_b.len(), 40);
    assert_ne!(fx.commit_a, fx.commit_b);

    // Explicit pinned immutable read-only path also works for the old
    // generation without touching CURRENT or creating sidecars.
    let immutable_a = Searcher::open_generation_immutable(fx.idx.path(), &fx.gen_a).unwrap();
    assert_eq!(immutable_a.snapshot_id(), fx.gen_a);
    assert_eq!(
        immutable_a
            .search_with_phase_metrics(&parse_query("case:yes ORDER175"), 1000)
            .unwrap()
            .0,
        oracle_search(&base_spec(vec![lit("ORDER175")], 1000), &fx.blobs_a).outcome
    );

    for (label, spec) in all_specs() {
        assert_query_against_oracle(&searcher_a, &spec, &fx.blobs_a, &format!("A/{label}"));
        assert_query_against_oracle(&searcher_b, &spec, &fx.blobs_b, &format!("B/{label}"));
        assert_query_against_oracle(&current, &spec, &fx.blobs_b, &format!("CURRENT/{label}"));
        assert_query_against_oracle(
            &immutable_a,
            &spec,
            &fx.blobs_a,
            &format!("IMMUTABLE_A/{label}"),
        );
    }

    // Explicit K/K+1 exact limit boundaries over multi-hit ORDER175 results.
    for (label, searcher, blobs) in [
        ("A", &searcher_a, &fx.blobs_a),
        ("B", &searcher_b, &fx.blobs_b),
    ] {
        let base = base_spec(vec![lit("ORDER175")], 1000);
        let full = oracle_search(&base, blobs);
        let total = full.outcome.hits.len();
        assert!(total > 2, "{label}: need multi-hit ORDER fixture");
        for limit in [total - 1, total, total + 1] {
            let spec = base.offset_limit(limit);
            assert_query_against_oracle(
                searcher,
                &spec,
                blobs,
                &format!("{label}/k_plus_one_limit_{limit}_of_{total}"),
            );
        }
        let exact = oracle_search(&base.offset_limit(total), blobs);
        assert!(!exact.outcome.truncated);
        assert!(
            exact.content_read_files > exact.outcome.files_matched,
            "{label}: exact K must probe later miss candidates"
        );
    }

    // Generation A/B divergence and dirty/future-C invisibility.
    let order_query = parse_query("case:yes ORDER175");
    let paths_a: Vec<String> = searcher_a
        .search(&order_query, 1000)
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    let paths_b: Vec<String> = searcher_b
        .search(&order_query, 1000)
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    assert!(paths_a.contains(&"src/close/a-b.c".to_string()));
    assert!(paths_a.contains(&"src/close/a.b.c".to_string()));
    assert!(!paths_a.contains(&"src/000_first.c".to_string()));
    assert!(paths_b.contains(&"src/000_first.c".to_string()));
    assert!(!paths_b.contains(&"src/close/a.b.c".to_string()));
    assert!(!paths_a.contains(&"src/future_c.c".to_string()));
    assert!(!paths_b.contains(&"src/future_c.c".to_string()));

    for marker in ["DIRTY175MARKER", "FUTURE175MARKER"] {
        let query = parse_query(marker);
        for (label, searcher) in [("A", &searcher_a), ("B", &searcher_b)] {
            let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 100).unwrap();
            assert!(
                outcome.hits.is_empty(),
                "{label}: dirty/future marker {marker} leaked: {:?}",
                outcome.hits
            );
            assert_eq!(metrics.line_table_builds, 0);
        }
    }
    let status = git(fx.root.path(), &["status", "--porcelain"]);
    assert!(status.contains("src/future_c.c"));
    assert!(status.contains("src/close/a.c"));

    // Old snapshot remains readable and CURRENT is unchanged after all opens
    // and searches.
    let current_after = fs::read_to_string(fx.idx.path().join("CURRENT")).unwrap();
    assert_eq!(current_before, current_after);
    let reopened_a = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_a).unwrap();
    assert_eq!(
        reopened_a.search(&order_query, 1000).unwrap(),
        oracle_search(&base_spec(vec![lit("ORDER175")], 1000), &fx.blobs_a).outcome
    );
}

#[test]
fn line_table_build_counter_edges_no_hit_limit_and_deadline_recovery() {
    let fx = git_fixture();
    let searcher = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_b).unwrap();

    // No-hit full scan: every candidate is content-read and verified as a
    // miss, zero line tables built; the old unconditional path would have
    // built one per content read.
    let q = parse_query("qq");
    let (outcome, metrics) = searcher.search_with_phase_metrics(&q, 10).unwrap();
    assert!(outcome.hits.is_empty());
    assert!(outcome.full_scan);
    assert_eq!(metrics.content_read_files, fx.blobs_b.len());
    assert!(metrics.content_read_files > 0);
    assert_eq!(metrics.files_matched, 0);
    assert_eq!(metrics.line_table_builds, 0);
    assert!(!metrics.truncated);

    // Limit reached, then many lookahead misses: only the collected hit files
    // build line tables, never the 50 tail misses.
    let query = parse_query("case:yes LIMITMISS175");
    let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 4).unwrap();
    assert_eq!(outcome.hits.len(), 4);
    assert!(!outcome.truncated);
    assert_eq!(metrics.scanned_files, 54);
    assert_eq!(metrics.content_read_files, 54);
    assert_eq!(metrics.files_matched, 4);
    assert_eq!(metrics.line_table_builds, 4);
    assert!(metrics.line_table_builds < metrics.content_read_files);

    // Limit reached and the next lookahead candidate matches: it marks
    // truncation before collection and builds no line table.
    let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 3).unwrap();
    assert_eq!(outcome.hits.len(), 3);
    assert!(outcome.truncated);
    assert_eq!(metrics.scanned_files, 4);
    assert_eq!(metrics.content_read_files, 4);
    assert_eq!(metrics.files_matched, 3);
    assert_eq!(metrics.line_table_builds, 3);

    // A single verified file contributing multiple hits builds at most one
    // line table.
    let and_query = parse_query("case:yes ANDONE175 ANDTWO175");
    let (outcome, metrics) = searcher.search_with_phase_metrics(&and_query, 20).unwrap();
    assert_eq!(outcome.hits.len(), 2);
    assert_eq!(metrics.files_matched, 1);
    assert_eq!(metrics.line_table_builds, 1);

    // Wrong pin fails closed and never falls back to CURRENT, while CURRENT
    // and old generation remain untouched.
    let current_before = fs::read_to_string(fx.idx.path().join("CURRENT")).unwrap();
    let err = Searcher::open_generation(fx.root.path(), fx.idx.path(), "missing-gen-175")
        .err()
        .expect("wrong pin must fail");
    assert!(err.to_string().contains("missing-gen-175"));
    let err = Searcher::open_generation_immutable(fx.idx.path(), "missing-gen-175")
        .err()
        .expect("wrong immutable pin must fail");
    assert!(err.to_string().contains("missing-gen-175"));
    assert!(
        Searcher::open_generation(fx.root.path(), fx.idx.path(), "../escape")
            .err()
            .is_some()
    );
    assert_eq!(
        fs::read_to_string(fx.idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    let old = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_a).unwrap();
    assert_eq!(old.snapshot_id(), fx.gen_a);
    assert_eq!(
        old.search(&query, 4).unwrap(),
        oracle_search(&base_spec(vec![lit("LIMITMISS175")], 4), &fx.blobs_a).outcome
    );

    // Deadline/checkpoint errors are typed and recoverable; the next normal
    // metrics search still matches the exact oracle and expected work count.
    let full_q = parse_query("q7");
    let expected = oracle_search(
        &Spec {
            case_sensitive: false,
            ..base_spec(vec![lit("q7")], 10)
        },
        &fx.blobs_b,
    );
    let mut checks = 0usize;
    let error = searcher
        .search_with_checkpoint(&full_q, 10, &mut || {
            checks += 1;
            checks == 3
        })
        .expect_err("checkpoint must stop the scan");
    let stopped = error.downcast_ref::<SearchDeadlineExceeded>().unwrap();
    assert_eq!(checks, 3);
    assert_eq!(stopped.scanned_files, 1);
    assert_eq!(stopped.candidate_files, expected.outcome.candidate_files);

    let expired = Instant::now() - Duration::from_millis(1);
    let error = searcher
        .search_with_deadline(&full_q, 10, Some(expired))
        .expect_err("expired deadline must fail");
    assert!(error.downcast_ref::<SearchDeadlineExceeded>().is_some());

    let (outcome, metrics) = searcher.search_with_phase_metrics(&full_q, 10).unwrap();
    assert_eq!(outcome, expected.outcome);
    assert_eq!(metrics.line_table_builds, expected.line_table_builds);

    let future = Instant::now() + Duration::from_secs(60);
    let outcome = searcher
        .search_with_deadline(&full_q, 10, Some(future))
        .unwrap();
    assert_eq!(outcome, expected.outcome);

    // Per-file cap still returns 500 retained hits from one collected file and
    // marks truncation, with exactly one line-table build.
    let cap_q = parse_query("case:yes CAPDENSE175");
    let (outcome, metrics) = searcher.search_with_phase_metrics(&cap_q, 600).unwrap();
    assert_eq!(outcome.hits.len(), PER_FILE_MATCH_CAP);
    assert!(outcome.truncated);
    assert_eq!(metrics.files_matched, 1);
    assert_eq!(metrics.line_table_builds, 1);
    assert_eq!(outcome.hits[0].line, 2);
    assert_eq!(outcome.hits[0].col, 28);
    assert_eq!(
        outcome.hits[0].text,
        "const int dense_line_000 = CAPDENSE175;"
    );
    let last = outcome.hits.last().unwrap();
    assert_eq!(last.line, 501);
    assert_eq!(last.text, "const int dense_line_499 = CAPDENSE175;");
}
