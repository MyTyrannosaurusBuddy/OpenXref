//! Full-text search fixed-snapshot candidate order reuse (#168) tests.
//!
//! These tests build real temporary Git repositories with two committed
//! generations (A/B), then leave dirty/untracked future-C files in the
//! worktree. Every search result is compared exactly (outcome, counters,
//! order, byte/UTF-16 coordinates, snippets) against an independent oracle
//! built from raw Git blob objects (`git ls-tree` + `git cat-file --batch`),
//! never from the working tree. A separate counting/observer fixture checks
//! that sparse/zero candidates do not scan all snapshot files and that full
//! scans iterate the fixed snapshot order directly.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::RegexBuilder;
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
        &["config", "user.email", "candidate-order@example.invalid"],
    );
    git(root, &["config", "user.name", "Candidate Order Test"]);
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

fn literal_grams(text: &str) -> Vec<[u8; 3]> {
    let lowered: Vec<u8> = text
        .as_bytes()
        .iter()
        .map(|byte| byte.to_ascii_lowercase())
        .collect();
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
struct Spec {
    text: &'static str,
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
        parts.push(self.text.to_string());
        parts.join(" ")
    }
}

#[derive(Debug)]
struct Expected {
    outcome: SearchOutcome,
    content_read_files: usize,
    content_read_bytes: usize,
    non_ascii_files: usize,
    non_ascii_superset_applied: bool,
    candidate_order_full_scan_direct: bool,
    candidate_order_rank_lookups: usize,
    candidate_order_sorted_files: usize,
}

/// Independent raw Git blob oracle matching existing search semantics:
/// candidate constraints + non-ASCII superset, filters, deterministic
/// (path, id) scan order (paths are unique in the fixture), per-file cap,
/// global limit K/K+1 probe, exact hit order/snippets/coordinates, and exact
/// content-read/candidate counters.
fn oracle_search(spec: &Spec, blobs: &[(String, Vec<u8>)]) -> Expected {
    let text = spec.text;
    let full_scan = text.len() < 3 || (!spec.case_sensitive && !text.is_ascii());
    let non_ascii_indices: Vec<usize> = blobs
        .iter()
        .enumerate()
        .filter(|(_, (_, raw))| raw.iter().any(|byte| *byte >= 0x80))
        .map(|(index, _)| index)
        .collect();
    let mut candidate_indices: BTreeSet<usize> = BTreeSet::new();
    if full_scan {
        candidate_indices.extend(0..blobs.len());
    } else {
        let grams = literal_grams(text);
        for (index, (_, raw)) in blobs.iter().enumerate() {
            let lowered: Vec<u8> = raw.iter().map(|b| b.to_ascii_lowercase()).collect();
            if grams.iter().all(|gram| contains_gram(&lowered, gram)) {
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
    let pattern = RegexBuilder::new(&regex::escape(text))
        .case_insensitive(!spec.case_sensitive)
        .multi_line(true)
        .size_limit(10 * 1024 * 1024)
        .build()
        .unwrap();

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen: HashSet<(String, u32, u32)> = HashSet::new();
    let mut files_matched = 0usize;
    let mut scanned_files = 0usize;
    let mut content_read_bytes = 0usize;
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
        content_read_bytes += raw.len();
        let text_str = String::from_utf8_lossy(raw);
        if hits.len() >= spec.limit {
            if pattern.is_match(&text_str) {
                truncated = true;
                break 'files;
            }
            continue;
        }
        if !pattern.is_match(&text_str) {
            continue;
        }
        files_matched += 1;
        let mut count = 0usize;
        let mut file_truncated = false;
        let mut file_hits: Vec<SearchHit> = Vec::new();
        for matched in pattern.find_iter(&text_str) {
            if count >= PER_FILE_MATCH_CAP {
                file_truncated = true;
                break;
            }
            let hit = expected_hit(path, &text_str, matched.start(), matched.end());
            if !seen.insert((hit.path.clone(), hit.line, hit.col)) {
                count += 1;
                continue;
            }
            file_hits.push(hit);
            count += 1;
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
        content_read_files: scanned_files,
        content_read_bytes,
        non_ascii_files: non_ascii_indices.len(),
        non_ascii_superset_applied,
        candidate_order_full_scan_direct: full_scan,
        candidate_order_rank_lookups: if full_scan { 0 } else { candidate_files },
        candidate_order_sorted_files: if full_scan { 0 } else { candidate_files },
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
        metrics.candidate_order_full_scan_direct, expected.candidate_order_full_scan_direct,
        "{label}: direct full scan counter {query_text}"
    );
    assert_eq!(
        metrics.candidate_order_rank_lookups, expected.candidate_order_rank_lookups,
        "{label}: rank lookup counter {query_text}"
    );
    assert_eq!(
        metrics.candidate_order_sorted_files, expected.candidate_order_sorted_files,
        "{label}: sorted files counter {query_text}"
    );
}

fn dense_content(prefix: &str) -> String {
    let mut lines = Vec::with_capacity(511);
    lines.push(format!(
        "/* {prefix} COMMON168 dense fixture */ const int header = 1;"
    ));
    for line_no in 0..510 {
        lines.push(format!("const int dense_line_{line_no:03} = CAPDENSE168;"));
    }
    lines.join("\n") + "\n"
}

fn fixture_generation_a(root: &Path) {
    write(
        root,
        "lib/x.c",
        "int x(void) { return 0; } // ORDER168TOKEN Q7 COMMON168\n",
    );
    write(
        root,
        "scripts/keep.py",
        "# FILTER168TOKEN ORDER168TOKEN COMMON168\n",
    );
    write(
        root,
        "scripts/excluded/remove.py",
        "# FILTER168TOKEN COMMON168\n",
    );
    write(root, "src/a-b.c", "// ORDER168TOKEN COMMON168\n");
    write(root, "src/a.b.c", "// ORDER168TOKEN COMMON168\n");
    write(
        root,
        "src/a.c",
        "int a(void) { return 1; } // ORDER168TOKEN COMMON168\n",
    );
    write(root, "src/a0.c", "// ORDER168TOKEN COMMON168\n");
    write(root, "src/aa.c", "// ORDER168TOKEN Q7 COMMON168\n");
    write(root, "src/ab.c", "// ORDER168TOKEN COMMON168\n");
    write(root, "src/b/c.c", "// ORDER168TOKEN COMMON168\n");
    write(
        root,
        "src/mixed_case.c",
        "const char *m = \"MiXeD168Marker\"; // ORDER168TOKEN COMMON168\n",
    );
    write(
        root,
        "src/tests/excluded.c",
        "// FILTER168TOKEN COMMON168\n",
    );
    write(
        root,
        "src/unicode_cjk.c",
        "// 中文前缀 ORDER168TOKEN 中文后缀\nint u = 1; // COMMON168 UNICODE168\n",
    );
    write(
        root,
        "src/unicode_kelvin.c",
        "const char *k = \"\u{212A}elvin168marker\"; // COMMON168\n",
    );
    write(root, "src/dense.c", &dense_content("A"));
    write(root, "src/中文.c", "// 中文 ORDER168TOKEN Q7 COMMON168\n");
    write(root, "src/common_only.c", "// COMMON168\n");
}

fn fixture_generation_b(root: &Path) {
    // Reuse generation A's worktree and apply committed B changes:
    // new lexically-first file, modified file, deleted old file, new file.
    write(
        root,
        "src/000_first.c",
        "// ORDER168TOKEN Q7 COMMON168 B_GENERATION168\n",
    );
    write(
        root,
        "src/a.c",
        "int a_b(void) { return 2; } // ORDER168TOKEN B_GENERATION168 COMMON168\nint extra(void) { return 3; } // COMMON168\n",
    );
    fs::remove_file(root.join("src/ab.c")).unwrap();
    write(
        root,
        "src/new_b.c",
        "// B_ONLY168 ORDER168TOKEN COMMON168\n",
    );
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
    // Neither snapshot may observe these bytes.
    write(
        root.path(),
        "src/a.c",
        "int dirty(void) { return 9; } // DIRTY168MARKER COMMON168\n",
    );
    write(
        root.path(),
        "src/future_c.c",
        "// FUTURE168MARKER ORDER168TOKEN COMMON168\n",
    );
    write(
        root.path(),
        "scripts/keep.py",
        "# FUTURE168MARKER COMMON168\n",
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

fn all_specs() -> Vec<(&'static str, Spec)> {
    vec![
        (
            "short_full_scan_hits",
            Spec {
                text: "Q7",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 10,
            },
        ),
        (
            "short_full_scan_limited",
            Spec {
                text: "Q7",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 1,
            },
        ),
        (
            "zero_candidate_case_sensitive",
            Spec {
                text: "ZQX168ABSENT",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "absent_case_insensitive_superset",
            Spec {
                text: "ZQX168ABSENT",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "sparse_case_sensitive_exact",
            Spec {
                text: "MiXeD168Marker",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "mixed_case_case_insensitive",
            Spec {
                text: "mixed168marker",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "mixed_case_case_sensitive_no_hit",
            Spec {
                text: "mixed168marker",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "unicode_kelvin_positive",
            Spec {
                text: "kelvin168marker",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "unicode_kelvin_case_sensitive_no_hit",
            Spec {
                text: "kelvin168marker",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "unicode_literal_full_scan",
            Spec {
                text: "\u{212A}elvin168marker",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 20,
            },
        ),
        (
            "close_paths_order",
            Spec {
                text: "ORDER168TOKEN",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: None,
                limit: 100,
            },
        ),
        (
            "include_filter",
            Spec {
                text: "ORDER168TOKEN",
                case_sensitive: true,
                include: Some("^src/a"),
                exclude: None,
                lang: None,
                limit: 100,
            },
        ),
        (
            "exclude_filter",
            Spec {
                text: "ORDER168TOKEN",
                case_sensitive: true,
                include: None,
                exclude: Some("excluded|b/c"),
                lang: None,
                limit: 100,
            },
        ),
        (
            "lang_filter",
            Spec {
                text: "FILTER168TOKEN",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: Some("python"),
                limit: 100,
            },
        ),
        (
            "combined_include_exclude_lang_filter",
            Spec {
                text: "FILTER168TOKEN",
                case_sensitive: true,
                include: Some("^scripts/"),
                exclude: Some("excluded"),
                lang: Some("python"),
                limit: 100,
            },
        ),
        (
            "path_filter_limited",
            Spec {
                text: "COMMON168",
                case_sensitive: false,
                include: Some("^src/"),
                exclude: None,
                lang: None,
                limit: 3,
            },
        ),
        (
            "dense_all_files",
            Spec {
                text: "COMMON168",
                case_sensitive: false,
                include: None,
                exclude: None,
                lang: None,
                limit: 1000,
            },
        ),
        (
            "per_file_cap",
            Spec {
                text: "CAPDENSE168",
                case_sensitive: true,
                include: None,
                exclude: None,
                lang: None,
                limit: 600,
            },
        ),
    ]
}

#[test]
fn git_a_b_generations_match_raw_blob_oracle_and_hide_dirty_future_c() {
    let fx = git_fixture();
    let searcher_a = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_b).unwrap();
    let current = Searcher::open(fx.root.path(), fx.idx.path()).unwrap();
    assert_eq!(searcher_a.snapshot_id(), fx.gen_a);
    assert_eq!(searcher_b.snapshot_id(), fx.gen_b);
    assert_eq!(current.snapshot_id(), fx.gen_b);
    assert_eq!(searcher_a.file_count(), fx.blobs_a.len());
    assert_eq!(searcher_b.file_count(), fx.blobs_b.len());

    // Commit identities are only used to select the raw blob oracle; no
    // private paths or messages are asserted here.
    assert_eq!(fx.commit_a.len(), 40);
    assert_eq!(fx.commit_b.len(), 40);
    assert_ne!(fx.commit_a, fx.commit_b);

    for (label, spec) in all_specs() {
        assert_query_against_oracle(&searcher_a, &spec, &fx.blobs_a, &format!("A/{label}"));
        assert_query_against_oracle(&searcher_b, &spec, &fx.blobs_b, &format!("B/{label}"));
        assert_query_against_oracle(&current, &spec, &fx.blobs_b, &format!("CURRENT/{label}"));
    }

    // Exact K/K+1 boundary over the same multi-file ordered result.
    let base = Spec {
        text: "ORDER168TOKEN",
        case_sensitive: true,
        include: None,
        exclude: None,
        lang: None,
        limit: 1000,
    };
    for (label, searcher, blobs) in [
        ("A", &searcher_a, &fx.blobs_a),
        ("B", &searcher_b, &fx.blobs_b),
    ] {
        let full = oracle_search(&base, blobs);
        let total = full.outcome.hits.len();
        assert!(total > 2, "{label}: need multi-hit ORDER fixture");
        for limit in [total - 1, total, total + 1] {
            let spec = Spec {
                limit,
                ..base.clone()
            };
            assert_query_against_oracle(
                searcher,
                &spec,
                blobs,
                &format!("{label}/k_plus_1_limit_{limit}_of_{total}"),
            );
        }
    }

    // Old generation keeps old path/content; new generation has B paths;
    // dirty modification and future C untracked file are invisible in both.
    let order_query = parse_query("case:yes ORDER168TOKEN");
    let paths_a: Vec<String> = searcher_a
        .search(&order_query, 100)
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    let paths_b: Vec<String> = searcher_b
        .search(&order_query, 100)
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    assert!(paths_a.contains(&"src/ab.c".to_string()));
    assert!(!paths_a.contains(&"src/new_b.c".to_string()));
    assert!(paths_b.contains(&"src/new_b.c".to_string()));
    assert!(!paths_b.contains(&"src/ab.c".to_string()));
    assert!(!paths_a.contains(&"src/future_c.c".to_string()));
    assert!(!paths_b.contains(&"src/future_c.c".to_string()));

    for marker in ["DIRTY168MARKER", "FUTURE168MARKER"] {
        let query = parse_query(marker);
        for (label, searcher) in [("A", &searcher_a), ("B", &searcher_b)] {
            let outcome = searcher.search(&query, 100).unwrap();
            assert!(
                outcome.hits.is_empty(),
                "{label}: dirty/future marker {marker} leaked: {:?}",
                outcome.hits
            );
        }
    }
    // Worktree really is dirty with future C present.
    let status = git(fx.root.path(), &["status", "--porcelain"]);
    assert!(status.contains("src/future_c.c"));
    assert!(status.contains("src/a.c"));
}

#[test]
fn checkpoint_and_deadline_semantics_are_exact_after_order_reuse() {
    let fx = git_fixture();
    let searcher = Searcher::open_generation(fx.root.path(), fx.idx.path(), &fx.gen_b).unwrap();

    // Full-scan query with no hits: check 1 is after candidate planning, then
    // every candidate file checkpoints before filtering/scanning.
    let full_query = parse_query("case:yes zq");
    let expected = oracle_search(
        &Spec {
            text: "zq",
            case_sensitive: true,
            include: None,
            exclude: None,
            lang: None,
            limit: 10,
        },
        &fx.blobs_b,
    );
    assert!(expected.outcome.full_scan);
    let candidate_files = expected.outcome.candidate_files;
    let mut checks = 0usize;
    let error = searcher
        .search_with_checkpoint(&full_query, 10, &mut || {
            checks += 1;
            checks == 3
        })
        .expect_err("checkpoint must stop full scan");
    let stopped = error.downcast_ref::<SearchDeadlineExceeded>().unwrap();
    assert_eq!(checks, 3);
    assert_eq!(stopped.scanned_files, 1);
    assert_eq!(stopped.candidate_files, candidate_files);

    // Finite sparse candidate set: same checkpoint placement.
    let sparse_query = parse_query("case:yes ZQX168ABSENT");
    let sparse_expected = oracle_search(
        &Spec {
            text: "ZQX168ABSENT",
            case_sensitive: true,
            include: None,
            exclude: None,
            lang: None,
            limit: 10,
        },
        &fx.blobs_b,
    );
    assert_eq!(sparse_expected.outcome.candidate_files, 0);
    let mut checks = 0usize;
    let error = searcher
        .search_with_checkpoint(&sparse_query, 10, &mut || {
            checks += 1;
            checks == 1
        })
        .expect_err("expired checkpoint must fail even for zero candidates");
    let stopped = error.downcast_ref::<SearchDeadlineExceeded>().unwrap();
    assert_eq!(checks, 1);
    assert_eq!(stopped.scanned_files, 0);
    assert_eq!(stopped.candidate_files, 0);

    // Expired wall deadline still returns typed error; normal path unchanged.
    let expired = Instant::now() - Duration::from_millis(1);
    let error = searcher
        .search_with_deadline(&full_query, 10, Some(expired))
        .expect_err("expired deadline");
    let stopped = error.downcast_ref::<SearchDeadlineExceeded>().unwrap();
    assert_eq!(stopped.scanned_files, 0);
    assert_eq!(stopped.candidate_files, candidate_files);
    assert_query_against_oracle(
        &searcher,
        &Spec {
            text: "ORDER168TOKEN",
            case_sensitive: true,
            include: None,
            exclude: None,
            lang: None,
            limit: 100,
        },
        &fx.blobs_b,
        "post_checkpoint_normal",
    );
}

#[test]
fn sparse_zero_and_full_scan_order_work_is_bounded_without_o_f_scan() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let file_count = 512usize;
    for i in 0..file_count {
        let rel = format!("src/file_{i:04}.c");
        let mut content = format!("const int f_{i} = {i}; // DENSE_ALL_168 zz\n");
        if i == 321 {
            content.push_str("const char *sparse = \"SPARSE_UNIQUE_168\";\n");
        }
        write(root.path(), &rel, &content);
    }
    let mut expected_paths: Vec<String> = (0..file_count)
        .map(|i| format!("src/file_{i:04}.c"))
        .collect();
    expected_paths.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open_generation(root.path(), idx.path(), &report.generation).unwrap();
    assert_eq!(searcher.file_count(), file_count);

    // The public snapshot accessor exposes precompute counts/estimated heap
    // and load costs without any per-query full scan.
    let stats = searcher.candidate_order_stats();
    assert_eq!(stats.files, file_count);
    assert_eq!(stats.file_scan_order_entries, file_count);
    assert_eq!(stats.doc_order_rank_entries, file_count);
    assert_eq!(
        stats.estimated_heap_bytes,
        stats.file_scan_order_estimated_heap_bytes + stats.doc_order_rank_estimated_heap_bytes
    );
    assert!(stats.estimated_heap_bytes > 0);
    assert_eq!(
        stats.precompute_ns,
        stats.order_sort_ns.saturating_add(stats.rank_map_build_ns)
    );

    // Fixed (path,id) order is exact and reuseable for full scans.
    let ordered_paths: Vec<String> = searcher
        .file_metas_in_order_page(0, file_count + 10)
        .into_iter()
        .map(|meta| meta.path)
        .collect();
    assert_eq!(ordered_paths, expected_paths);

    // Sparse finite candidate: one rank lookup and one sorted key, not F.
    let sparse = searcher
        .search_with_phase_metrics(&parse_query("case:yes SPARSE_UNIQUE_168"), 10)
        .unwrap();
    assert_eq!(sparse.0.hits.len(), 1);
    assert_eq!(sparse.0.hits[0].path, "src/file_0321.c");
    assert_eq!(sparse.0.candidate_files, 1);
    assert_eq!(sparse.0.scanned_files, 1);
    assert_eq!(sparse.1.candidate_files, 1);
    assert!(!sparse.1.candidate_order_full_scan_direct);
    assert_eq!(sparse.1.candidate_order_rank_lookups, 1);
    assert_eq!(sparse.1.candidate_order_sorted_files, 1);
    assert!(sparse.1.candidate_order_sorted_files < file_count);

    // Zero finite candidate: zero rank lookups, zero sorted keys, zero scan.
    let zero = searcher
        .search_with_phase_metrics(&parse_query("case:yes ZERO_ABSENT_168"), 10)
        .unwrap();
    assert!(zero.0.hits.is_empty());
    assert_eq!(zero.0.candidate_files, 0);
    assert_eq!(zero.0.scanned_files, 0);
    assert!(!zero.1.candidate_order_full_scan_direct);
    assert_eq!(zero.1.candidate_order_rank_lookups, 0);
    assert_eq!(zero.1.candidate_order_sorted_files, 0);
    assert_eq!(zero.1.content_read_files, 0);
    assert_eq!(zero.1.content_read_bytes, 0);

    // Short query full scan: direct fixed-order iteration, zero candidate
    // materialization/rank work, and early limit stops before scanning F.
    let short = searcher
        .search_with_phase_metrics(&parse_query("zz"), 3)
        .unwrap();
    assert!(short.0.full_scan);
    assert_eq!(short.0.candidate_files, file_count);
    assert!(short.0.truncated);
    assert_eq!(short.0.hits.len(), 3);
    assert_eq!(
        short
            .0
            .hits
            .iter()
            .map(|hit| hit.path.as_str())
            .collect::<Vec<_>>(),
        expected_paths[..3]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        short.0.scanned_files, 4,
        "3 hits + one K+1 truncation probe"
    );
    assert!(short.1.candidate_order_full_scan_direct);
    assert_eq!(short.1.candidate_order_rank_lookups, 0);
    assert_eq!(short.1.candidate_order_sorted_files, 0);

    // Dense finite candidate: all C candidates ranked/sorted with exact order.
    let dense = searcher
        .search_with_phase_metrics(&parse_query("case:yes DENSE_ALL_168"), 600)
        .unwrap();
    assert_eq!(dense.0.candidate_files, file_count);
    assert_eq!(dense.0.scanned_files, file_count);
    assert_eq!(dense.0.hits.len(), file_count);
    assert!(!dense.0.truncated);
    assert_eq!(
        dense
            .0
            .hits
            .iter()
            .map(|h| h.path.clone())
            .collect::<Vec<_>>(),
        expected_paths
    );
    assert!(!dense.1.candidate_order_full_scan_direct);
    assert_eq!(dense.1.candidate_order_rank_lookups, file_count);
    assert_eq!(dense.1.candidate_order_sorted_files, file_count);
}
