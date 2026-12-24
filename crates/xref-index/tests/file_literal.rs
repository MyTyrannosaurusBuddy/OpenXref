//! Library-only fixed-snapshot whole-file single-line literal search tests (#154).
//!
//! Real Git A/B generations are indexed through the existing pipeline. Expected
//! match positions are derived from independent `git show <commit>:<path>`
//! blob bytes plus test-local raw byte/UTF-16 code-unit arithmetic; the
//! implementation's own coordinate helpers are never used as the oracle.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    FileLiteralOutcome, FileLiteralPage, FileLiteralQueryError, Searcher,
    DEFAULT_FILE_LITERAL_LIMIT, MAX_FILE_LITERAL_LIMIT, MAX_FILE_LITERAL_NEEDLE_BYTES,
    MAX_FILE_LITERAL_SCAN_BYTES,
};

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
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

fn git_blob(root: &Path, commit: &str, path: &str) -> Vec<u8> {
    git_bytes(root, &["show", &format!("{commit}:{path}")])
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "file-literal@example.test"]);
    git(root, &["config", "user.name", "File Literal Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    build_index(&IndexOptions::new(root, index)).unwrap();
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn commit_and_build(root: &Path, index: &Path, message: &str) -> (String, String) {
    let commit = commit_all(root, message);
    let generation = build_generation(root, index);
    (commit, generation)
}

/// Independent expected match: line/UTF-16 columns derived from the raw Git
/// blob without calling any `xref_index` coordinate helper.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleHit {
    line: u32,
    character: u32,
    end_line: u32,
    end_character: u32,
    byte_start: u32,
    byte_end: u32,
}

/// Independent oracle over raw blob bytes: only `\n` starts a new line,
/// every byte offset whose bytes equal `needle` matches (overlaps included),
/// UTF-16 columns come from `std::str::encode_utf16` on the line prefix.
fn oracle_find(blob: &[u8], needle: &str, limit: usize) -> (Vec<OracleHit>, &'static str) {
    let needle_bytes = needle.as_bytes();
    let needle_len = needle_bytes.len();
    let needle_utf16 = needle.encode_utf16().count() as u32;
    let mut hits = Vec::new();
    let mut matches_seen = 0usize;
    let mut line: u32 = 0;
    let mut line_start = 0usize;
    loop {
        let line_end = match blob[line_start..].iter().position(|byte| *byte == b'\n') {
            Some(offset) => line_start + offset,
            None => blob.len(),
        };
        let line_bytes = &blob[line_start..line_end];
        if line_bytes.len() >= needle_len {
            for offset in 0..=line_bytes.len() - needle_len {
                if &line_bytes[offset..offset + needle_len] == needle_bytes {
                    let character = std::str::from_utf8(&line_bytes[..offset])
                        .unwrap()
                        .encode_utf16()
                        .count() as u32;
                    matches_seen += 1;
                    if hits.len() < limit {
                        hits.push(OracleHit {
                            line,
                            character,
                            end_line: line,
                            end_character: character + needle_utf16,
                            byte_start: (line_start + offset) as u32,
                            byte_end: (line_start + offset + needle_len) as u32,
                        });
                    }
                    if matches_seen == limit + 1 {
                        return (hits, "truncated");
                    }
                }
            }
        }
        if line_end == blob.len() {
            break;
        }
        line_start = line_end + 1;
        line += 1;
    }
    (hits, "complete")
}

fn assert_page_matches_oracle(
    page: &FileLiteralPage,
    blob: &[u8],
    needle: &str,
    limit: Option<usize>,
    label: &str,
) {
    let requested = limit.unwrap_or(DEFAULT_FILE_LITERAL_LIMIT);
    assert_eq!(page.needle, needle, "{label}");
    assert_eq!(page.limit, requested, "{label}");
    let (expected_hits, expected_outcome) = oracle_find(blob, needle, requested);
    let expected_entries: Vec<xref_index::search::FileLiteralMatch> = expected_hits
        .iter()
        .map(|hit| xref_index::search::FileLiteralMatch {
            line: hit.line,
            character: hit.character,
            end_line: hit.end_line,
            end_character: hit.end_character,
            byte_start: hit.byte_start,
            byte_end: hit.byte_end,
        })
        .collect();
    assert_eq!(page.entries, expected_entries, "{label}");
    let expected_state = match expected_outcome {
        "complete" => FileLiteralOutcome::Complete,
        "truncated" => FileLiteralOutcome::Truncated,
        other => panic!("unexpected oracle outcome {other}"),
    };
    assert_eq!(page.outcome, expected_state, "{label}");
    assert_eq!(page.work.entries_returned, page.entries.len(), "{label}");
    let expected_matches_seen = if expected_outcome == "truncated" {
        requested + 1
    } else {
        expected_hits.len()
    };
    assert_eq!(page.work.matches_seen, expected_matches_seen, "{label}");
    assert_eq!(page.work.files_read, 1, "{label}");
    assert_eq!(page.work.files_scanned, 1, "{label}");
    assert_eq!(
        page.work.scan_budget_bytes, MAX_FILE_LITERAL_SCAN_BYTES,
        "{label}"
    );
    assert_eq!(page.work.bytes_read, blob.len(), "{label}");
    assert!(page.work.bytes_scanned <= page.work.bytes_read, "{label}");
    if page.outcome == FileLiteralOutcome::Complete {
        assert_eq!(page.work.bytes_scanned, blob.len(), "{label}");
    }
    assert!(
        page.entries
            .windows(2)
            .all(|pair| pair[0].byte_start < pair[1].byte_start),
        "{label}: entries must be strictly ascending by byte_start"
    );
}

fn flip_cafe_normalization(path: &str) -> String {
    if path.contains("caf\u{00e9}") {
        path.replace("caf\u{00e9}", "cafe\u{0301}")
    } else if path.contains("cafe\u{0301}") {
        path.replace("cafe\u{0301}", "caf\u{00e9}")
    } else {
        panic!("path has no NFC/NFD cafe spelling: {path}")
    }
}

#[test]
fn real_git_ab_whole_file_literal_oracle_coordinates_and_isolation() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    init_repo(&repo);

    // >5000 lines with matches at both ends and in the middle.
    let mut long = String::new();
    for line in 0..5200 {
        match line {
            0 => long.push_str("begin long_needle start\n"),
            2500 => long.push_str("mid long_needle mid\n"),
            5000 => long.push_str("line5000 long_needle tail\n"),
            5199 => long.push_str("last long_needle end\n"),
            _ => long.push_str("padding line without the pattern\n"),
        }
    }
    write_bytes(&repo, "src/long.txt", long.as_bytes());
    write_bytes(&repo, "src/overlap.txt", b"aaaa\nababa\n");
    write_bytes(
        &repo,
        "src/eol_lf.txt",
        b"line0 target\nline1\ntarget line2\n",
    );
    write_bytes(
        &repo,
        "src/eol_crlf.txt",
        "first target\r\nsecond\r\n😀 target third\r\n".as_bytes(),
    );
    write_bytes(&repo, "src/eol_cr.txt", b"one\rtarget\rtwo target\n");
    let unicode_mixed = concat!(
        "emoji 😀 needle_x end\n",
        "CJK 中文字 needle_x 尾\n",
        "caf\u{00e9} target literal\n",
        "cafe\u{0301} target literal\n",
        "CaseSensitive abc%+ space  leading\n",
        "x + y % z\n",
        "foo\n",
        "Foo\n",
        "FOO\n",
    );
    write_bytes(&repo, "src/unicode_mixed.txt", unicode_mixed.as_bytes());
    write_bytes(&repo, "src/trim.txt", b" needle \nneedle\n");
    write_bytes(&repo, "dir_a/same.txt", b"same-name needle A\n");
    write_bytes(&repo, "dir_b/same.txt", b"same-name needle B\n");
    write_bytes(&repo, "src/nohit.txt", b"nothing here\n");
    write_bytes(&repo, "src/empty.txt", b"");
    // Keep NFC/NFD filenames in distinct parent directories (portable across
    // filesystems that normalize names); exact stored paths are read back
    // from the snapshot.
    write_bytes(
        &repo,
        "src/nfc/caf\u{00e9}+%_ name.txt",
        b"nfc path needle\n",
    );
    write_bytes(
        &repo,
        "src/nfd/cafe\u{0301}+%_ name.txt",
        b"nfd path needle\n",
    );
    let needle_4096 = format!("{}b", "a".repeat(4095));
    write_bytes(
        &repo,
        "src/needle_4096.txt",
        format!("{needle_4096}\n").as_bytes(),
    );
    write_bytes(&repo, "src/many.txt", "m ".repeat(250).as_bytes());
    write_bytes(
        &repo,
        "src/gen_change.txt",
        b"alpha generation_a_token beta\n",
    );
    // Capture-skipped source files: absent from the immutable snapshot.
    write_bytes(&repo, "src/skip_binary.bin", b"abc\0def\n");
    write_bytes(&repo, "src/skip_invalid_utf8.txt", b"ok\xffbad\n");

    let (commit_a, gen_a) = commit_and_build(&repo, &index, "generation A");
    let searcher_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    assert_eq!(searcher_a.snapshot_id(), gen_a);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_a
    );

    let nfc_path: String = searcher_a
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfc/%' ORDER BY path LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let nfd_path: String = searcher_a
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfd/%' ORDER BY path LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(nfc_path.starts_with("src/nfc/"), "{nfc_path:?}");
    assert!(nfd_path.starts_with("src/nfd/"), "{nfd_path:?}");
    assert_ne!(nfc_path, nfd_path);
    // Skipped sources were never captured into the snapshot files table.
    for skipped in ["src/skip_binary.bin", "src/skip_invalid_utf8.txt"] {
        let count: i64 = searcher_a
            .store()
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM files WHERE path = ?1",
                [skipped],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "{skipped} must not be captured");
    }

    let a_blob = |path: &str| git_blob(&repo, &commit_a, path);
    let check_a =
        |path: &str, needle: &str, limit: Option<usize>, label: &str| -> FileLiteralPage {
            let page = searcher_a
                .file_literal_find(&gen_a, path, needle, limit)
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(page.snapshot_id, gen_a, "{label}");
            assert_eq!(page.path, path, "{label}");
            assert_page_matches_oracle(&page, &a_blob(path), needle, limit, label);
            page
        };

    // >5000-line file, matches at both ends and middle; K / K+1 / default.
    let long_blob = a_blob("src/long.txt");
    assert!(long_blob.len() > 5200 * 30);
    let long_page = check_a("src/long.txt", "long_needle", None, "long default");
    assert_eq!(long_page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(
        long_page
            .entries
            .iter()
            .map(|entry| entry.line)
            .collect::<Vec<_>>(),
        vec![0, 2500, 5000, 5199]
    );
    assert_eq!(
        (
            long_page.entries[0].character,
            long_page.entries[0].byte_start,
            long_page.entries[0].byte_end
        ),
        (6, 6, 17)
    );
    let long_one = check_a("src/long.txt", "long_needle", Some(1), "long K=1");
    assert_eq!(long_one.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(long_one.entries.len(), 1);
    assert_eq!(long_one.work.matches_seen, 2);
    let long_ten = check_a("src/long.txt", "long_needle", Some(10), "long K=10");
    assert_eq!(long_ten.outcome, FileLiteralOutcome::Complete);
    assert_eq!(long_ten.entries.len(), 4);
    let long_miss = check_a("src/long.txt", "absent_needle", None, "long miss");
    assert_eq!(long_miss.outcome, FileLiteralOutcome::Complete);
    assert!(long_miss.entries.is_empty());
    assert_eq!(long_miss.work.bytes_scanned, long_blob.len());

    // Overlapping and same-line multiple matches.
    let overlap_aa = check_a("src/overlap.txt", "aa", None, "overlap aa");
    assert_eq!(overlap_aa.outcome, FileLiteralOutcome::Complete);
    assert_eq!(
        overlap_aa
            .entries
            .iter()
            .map(|entry| (
                entry.line,
                entry.character,
                entry.end_character,
                entry.byte_start,
                entry.byte_end
            ))
            .collect::<Vec<_>>(),
        vec![(0, 0, 2, 0, 2), (0, 1, 3, 1, 3), (0, 2, 4, 2, 4),]
    );
    let overlap_aba = check_a("src/overlap.txt", "aba", None, "overlap aba");
    assert_eq!(overlap_aba.outcome, FileLiteralOutcome::Complete);
    assert_eq!(overlap_aba.entries.len(), 2);
    assert_eq!(
        (
            overlap_aba.entries[0].line,
            overlap_aba.entries[0].character,
            overlap_aba.entries[0].byte_start
        ),
        (1, 0, 5)
    );
    assert_eq!(
        (
            overlap_aba.entries[1].line,
            overlap_aba.entries[1].character,
            overlap_aba.entries[1].byte_start
        ),
        (1, 2, 7)
    );
    let overlap_aba_one = check_a("src/overlap.txt", "aba", Some(1), "overlap aba K=1");
    assert_eq!(overlap_aba_one.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(overlap_aba_one.entries.len(), 1);
    assert_eq!(overlap_aba_one.work.matches_seen, 2);

    // EOL contract: LF, CRLF and bare CR.
    let eol_lf = check_a("src/eol_lf.txt", "target", None, "eol lf");
    assert_eq!(
        eol_lf
            .entries
            .iter()
            .map(|entry| entry.line)
            .collect::<Vec<_>>(),
        vec![0, 2]
    );
    let eol_crlf = check_a("src/eol_crlf.txt", "target", None, "eol crlf");
    assert_eq!(
        eol_crlf
            .entries
            .iter()
            .map(|entry| (entry.line, entry.character))
            .collect::<Vec<_>>(),
        vec![(0, 6), (2, 3)],
        "CRLF keeps \\r on the previous line; emoji counts as two UTF-16 units"
    );
    assert_eq!(
        (eol_crlf.entries[1].byte_start, eol_crlf.entries[1].byte_end),
        (27, 33)
    );
    let eol_cr = check_a("src/eol_cr.txt", "target", None, "eol bare cr");
    assert_eq!(
        eol_cr
            .entries
            .iter()
            .map(|entry| (entry.line, entry.character, entry.byte_start))
            .collect::<Vec<_>>(),
        vec![(0, 4, 4), (0, 15, 15)],
        "bare CR is an ordinary character and never starts a new line"
    );

    // Emoji/CJK UTF-16 columns, NFC/NFD literal preservation, case and
    // literal space/%/+ characters.
    let unicode_hits = check_a(
        "src/unicode_mixed.txt",
        "needle_x",
        None,
        "unicode needle_x",
    );
    assert_eq!(
        unicode_hits
            .entries
            .iter()
            .map(|entry| (entry.line, entry.character))
            .collect::<Vec<_>>(),
        vec![(0, 9), (1, 8)]
    );
    let nfc_literal = check_a(
        "src/unicode_mixed.txt",
        "caf\u{00e9} target literal",
        None,
        "nfc literal",
    );
    assert_eq!(nfc_literal.outcome, FileLiteralOutcome::Complete);
    assert_eq!(nfc_literal.entries.len(), 1);
    assert_eq!(nfc_literal.entries[0].line, 2);
    let nfd_literal = check_a(
        "src/unicode_mixed.txt",
        "cafe\u{0301} target literal",
        None,
        "nfd literal",
    );
    assert_eq!(nfd_literal.outcome, FileLiteralOutcome::Complete);
    assert_eq!(nfd_literal.entries.len(), 1);
    assert_eq!(nfd_literal.entries[0].line, 3);
    let both_targets = check_a(
        "src/unicode_mixed.txt",
        "target literal",
        None,
        "both targets",
    );
    assert_eq!(both_targets.entries.len(), 2);
    assert_eq!(
        both_targets
            .entries
            .iter()
            .map(|entry| entry.line)
            .collect::<Vec<_>>(),
        vec![2, 3],
        "NFC and NFD line columns differ by UTF-16 units and bytes"
    );
    assert_eq!(
        check_a(
            "src/unicode_mixed.txt",
            "CaseSensitive",
            None,
            "case literal"
        )
        .entries
        .len(),
        1
    );
    assert!(
        check_a("src/unicode_mixed.txt", "casesensitive", None, "case miss")
            .entries
            .is_empty()
    );
    assert_eq!(
        check_a("src/unicode_mixed.txt", "%", None, "percent literal")
            .entries
            .len(),
        2
    );
    assert_eq!(
        check_a("src/unicode_mixed.txt", "+", None, "plus literal")
            .entries
            .len(),
        2
    );
    assert_eq!(
        check_a(
            "src/unicode_mixed.txt",
            "abc%+",
            None,
            "percent plus literal"
        )
        .entries
        .len(),
        1
    );
    assert_eq!(
        check_a(
            "src/unicode_mixed.txt",
            "space  leading",
            None,
            "two spaces literal"
        )
        .entries
        .len(),
        1
    );
    assert!(check_a(
        "src/unicode_mixed.txt",
        "space leading",
        None,
        "collapsed spaces miss"
    )
    .entries
    .is_empty());
    assert_eq!(
        check_a("src/unicode_mixed.txt", "foo", None, "lower foo")
            .entries
            .len(),
        1
    );
    assert_eq!(
        check_a("src/unicode_mixed.txt", "Foo", None, "title Foo")
            .entries
            .len(),
        1
    );

    // No trim of path or needle.
    let pad_needle = check_a("src/trim.txt", " needle ", None, "padded needle");
    assert_eq!(pad_needle.entries.len(), 1);
    assert_eq!(
        (pad_needle.entries[0].line, pad_needle.entries[0].character),
        (0, 0)
    );
    let bare_needle = check_a("src/trim.txt", "needle", None, "bare needle");
    assert_eq!(
        bare_needle
            .entries
            .iter()
            .map(|entry| (entry.line, entry.character))
            .collect::<Vec<_>>(),
        vec![(0, 1), (1, 0)]
    );
    let leading = check_a("src/trim.txt", " needle", None, "leading space");
    assert_eq!(leading.entries.len(), 1);
    assert_eq!(leading.entries[0].line, 0);
    let trailing = check_a("src/trim.txt", "needle ", None, "trailing space");
    assert_eq!(trailing.entries.len(), 1);
    assert_eq!(
        (trailing.entries[0].line, trailing.entries[0].character),
        (0, 1)
    );

    // Same basename in different paths selects only the exact literal path.
    let same_a = check_a("dir_a/same.txt", "needle A", None, "same a");
    assert_eq!(same_a.entries.len(), 1);
    let same_b = check_a("dir_b/same.txt", "needle B", None, "same b");
    assert_eq!(same_b.entries.len(), 1);
    assert!(
        check_a("dir_a/same.txt", "needle B", None, "same a other needle")
            .entries
            .is_empty()
    );
    assert!(
        check_a("dir_b/same.txt", "needle A", None, "same b other needle")
            .entries
            .is_empty()
    );
    assert!(matches!(
        searcher_a.file_literal_find(&gen_a, "Dir_A/same.txt", "needle A", None),
        Err(FileLiteralQueryError::FileNotFound { .. })
    ));

    // Literal Unicode/space/%/+ file paths and NFC/NFD spelling isolation.
    let nfc_page = searcher_a
        .file_literal_find(&gen_a, &nfc_path, "path needle", None)
        .unwrap();
    assert_page_matches_oracle(
        &nfc_page,
        &a_blob(&nfc_path),
        "path needle",
        None,
        "nfc path",
    );
    assert_eq!(nfc_page.entries.len(), 1);
    let nfd_page = searcher_a
        .file_literal_find(&gen_a, &nfd_path, "path needle", None)
        .unwrap();
    assert_page_matches_oracle(
        &nfd_page,
        &a_blob(&nfd_path),
        "path needle",
        None,
        "nfd path",
    );
    assert_eq!(nfd_page.entries.len(), 1);
    let nfc_alias = flip_cafe_normalization(&nfc_path);
    let nfd_alias = flip_cafe_normalization(&nfd_path);
    assert_ne!(nfc_alias, nfc_path);
    assert_ne!(nfd_alias, nfd_path);
    for alias in [nfc_alias, nfd_alias] {
        assert!(
            matches!(
                searcher_a.file_literal_find(&gen_a, &alias, "path needle", None),
                Err(FileLiteralQueryError::FileNotFound { .. })
            ),
            "normalization alias path must not resolve: {alias:?}"
        );
    }
    for padded in [format!(" {nfc_path}"), format!("{nfc_path} ")] {
        assert!(
            matches!(
                searcher_a.file_literal_find(&gen_a, &padded, "path needle", None),
                Err(FileLiteralQueryError::FileNotFound { .. })
            ),
            "padded path must not be trimmed to an existing file: {padded:?}"
        );
    }

    // Proven no-match and empty file.
    let nohit = check_a("src/nohit.txt", "needle", None, "nohit");
    assert_eq!(nohit.outcome, FileLiteralOutcome::Complete);
    assert!(nohit.entries.is_empty());
    let empty = check_a("src/empty.txt", "x", None, "empty");
    assert_eq!(empty.outcome, FileLiteralOutcome::Complete);
    assert!(empty.entries.is_empty());
    assert_eq!(empty.work.bytes_read, 0);
    assert_eq!(empty.work.bytes_scanned, 0);

    // 4096-byte needle boundary (accepted) and 4097 bytes (typed rejection).
    let boundary_page = check_a("src/needle_4096.txt", &needle_4096, None, "4096 needle");
    assert_eq!(boundary_page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(boundary_page.entries.len(), 1);
    assert_eq!(
        (
            boundary_page.entries[0].line,
            boundary_page.entries[0].character,
            boundary_page.entries[0].byte_start,
            boundary_page.entries[0].byte_end
        ),
        (0, 0, 0, 4096)
    );
    let over_needle = format!("{}c", "a".repeat(MAX_FILE_LITERAL_NEEDLE_BYTES));
    assert!(matches!(
        searcher_a.file_literal_find(&gen_a, "src/needle_4096.txt", &over_needle, None),
        Err(FileLiteralQueryError::InvalidNeedle { .. })
    ));

    // K / K+1 at default and max limits over many same-line matches.
    let many_default = check_a("src/many.txt", "m", None, "many default");
    assert_eq!(many_default.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(many_default.entries.len(), DEFAULT_FILE_LITERAL_LIMIT);
    assert_eq!(
        many_default.work.matches_seen,
        DEFAULT_FILE_LITERAL_LIMIT + 1
    );
    let many_max = check_a(
        "src/many.txt",
        "m",
        Some(MAX_FILE_LITERAL_LIMIT),
        "many max",
    );
    assert_eq!(many_max.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(many_max.entries.len(), MAX_FILE_LITERAL_LIMIT);
    assert_eq!(many_max.work.matches_seen, MAX_FILE_LITERAL_LIMIT + 1);
    let many_one = check_a("src/many.txt", "m", Some(1), "many K=1");
    assert_eq!(many_one.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(many_one.entries.len(), 1);
    assert_eq!(many_one.entries[0].byte_start, 0);

    // Invalid path / needle / limit are typed errors, never clamped.
    for bad_path in [
        "",
        "/abs.txt",
        "src\\long.txt",
        "src//long.txt",
        "./src/long.txt",
        "src/../src/long.txt",
        "src/./long.txt",
        "src/",
        "src/\0x",
        "src/\tx",
        "C:/x",
        "src/a:b",
    ] {
        assert!(
            matches!(
                searcher_a.file_literal_find(&gen_a, bad_path, "x", None),
                Err(FileLiteralQueryError::InvalidPath { .. })
            ),
            "expected InvalidPath for {bad_path:?}"
        );
    }
    let over_path = "a".repeat(4097);
    assert!(matches!(
        searcher_a.file_literal_find(&gen_a, &over_path, "x", None),
        Err(FileLiteralQueryError::InvalidPath { .. })
    ));
    for bad_needle in ["", "a\0b", "a\rb", "a\nb", "two\nlines"] {
        assert!(
            matches!(
                searcher_a.file_literal_find(&gen_a, "src/long.txt", bad_needle, None),
                Err(FileLiteralQueryError::InvalidNeedle { .. })
            ),
            "expected InvalidNeedle for {bad_needle:?}"
        );
    }
    for bad_limit in [0usize, MAX_FILE_LITERAL_LIMIT + 1, usize::MAX] {
        assert!(matches!(
            searcher_a.file_literal_find(&gen_a, "src/long.txt", "long_needle", Some(bad_limit)),
            Err(FileLiteralQueryError::InvalidLimit { .. })
        ));
    }

    // Missing / capture-skipped files are typed FileNotFound (not empty/complete).
    for missing in [
        "src/missing.txt",
        "src/skip_binary.bin",
        "src/skip_invalid_utf8.txt",
    ] {
        match searcher_a.file_literal_find(&gen_a, missing, "needle", None) {
            Err(FileLiteralQueryError::FileNotFound { path }) => assert_eq!(path, missing),
            other => panic!("expected FileNotFound for {missing:?}, got {other:?}"),
        }
    }

    // Wrong pin wins over invalid path/needle/limit and never falls back to CURRENT.
    for requested in ["not-the-loaded-generation", "wrong"] {
        match searcher_a.file_literal_find(requested, "", "", Some(0)) {
            Err(FileLiteralQueryError::SnapshotMismatch {
                requested: got,
                loaded,
            }) => {
                assert_eq!(got, requested);
                assert_eq!(loaded, gen_a);
            }
            other => panic!("expected typed SnapshotMismatch, got {other:?}"),
        }
    }

    // Generation B: changes one file, deletes one and adds one. The oracle
    // uses the independent B commit blobs.
    fs::write(
        repo.join("src/gen_change.txt"),
        "alpha generation_b_token beta\n",
    )
    .unwrap();
    fs::remove_file(repo.join("src/overlap.txt")).unwrap();
    write_bytes(
        &repo,
        "src/gen_b_only.txt",
        b"fresh generation_b_only file\n",
    );
    let (commit_b, gen_b) = commit_and_build(&repo, &index, "generation B");
    assert_ne!(gen_a, gen_b);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );

    // Dirty live worktree after B was indexed: never visible to any snapshot.
    fs::write(
        repo.join("src/gen_change.txt"),
        "alpha generation_b_token beta dirty_live_only\n",
    )
    .unwrap();
    write_bytes(&repo, "src/dirty_untracked.txt", b"dirty_live_only\n");
    let searcher_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let current_b = Searcher::open(Path::new(""), &index).unwrap();
    assert_eq!(current_b.snapshot_id(), gen_b);
    assert_eq!(searcher_b.snapshot_id(), gen_b);
    assert_eq!(
        searcher_b
            .file_literal_find(&gen_b, "src/dirty_untracked.txt", "dirty_live_only", None)
            .unwrap_err(),
        FileLiteralQueryError::FileNotFound {
            path: "src/dirty_untracked.txt".to_string()
        }
    );

    // A searcher stays pinned to A bytes after B publish + dirty worktree.
    let a_change = searcher_a
        .file_literal_find(&gen_a, "src/gen_change.txt", "generation_a_token", None)
        .unwrap();
    assert_page_matches_oracle(
        &a_change,
        &git_blob(&repo, &commit_a, "src/gen_change.txt"),
        "generation_a_token",
        None,
        "A gen_change token",
    );
    assert_eq!(a_change.entries.len(), 1);
    for needle in ["generation_b_token", "dirty_live_only"] {
        let miss = searcher_a
            .file_literal_find(&gen_a, "src/gen_change.txt", needle, None)
            .unwrap();
        assert_eq!(miss.outcome, FileLiteralOutcome::Complete);
        assert!(miss.entries.is_empty(), "A must not see B/dirty {needle}");
    }
    let b_change = searcher_b
        .file_literal_find(&gen_b, "src/gen_change.txt", "generation_b_token", None)
        .unwrap();
    assert_page_matches_oracle(
        &b_change,
        &git_blob(&repo, &commit_b, "src/gen_change.txt"),
        "generation_b_token",
        None,
        "B gen_change token",
    );
    assert_eq!(b_change.entries.len(), 1);
    for needle in ["generation_a_token", "dirty_live_only"] {
        let miss = searcher_b
            .file_literal_find(&gen_b, "src/gen_change.txt", needle, None)
            .unwrap();
        assert_eq!(miss.outcome, FileLiteralOutcome::Complete);
        assert!(miss.entries.is_empty(), "B must not see A/dirty {needle}");
    }
    let b_only = searcher_b
        .file_literal_find(&gen_b, "src/gen_b_only.txt", "generation_b_only", None)
        .unwrap();
    assert_page_matches_oracle(
        &b_only,
        &git_blob(&repo, &commit_b, "src/gen_b_only.txt"),
        "generation_b_only",
        None,
        "B new file",
    );
    assert_eq!(b_only.entries.len(), 1);
    assert!(matches!(
        searcher_b.file_literal_find(&gen_b, "src/overlap.txt", "aa", None),
        Err(FileLiteralQueryError::FileNotFound { .. })
    ));
    match searcher_b.file_literal_find(&gen_a, "src/gen_change.txt", "generation_a_token", None) {
        Err(FileLiteralQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected B wrong-pin SnapshotMismatch, got {other:?}"),
    }
    match searcher_a.file_literal_find(&gen_b, "src/gen_change.txt", "generation_b_token", None) {
        Err(FileLiteralQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected A wrong-pin SnapshotMismatch, got {other:?}"),
    }

    // Retained A opens explicitly while CURRENT remains B; worktree remains
    // dirty but both pinned generations still answer from their own blobs.
    let reopened_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let reopened = reopened_a
        .file_literal_find(&gen_a, "src/gen_change.txt", "generation_a_token", None)
        .unwrap();
    assert_eq!(reopened.entries.len(), 1);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    assert!(fs::read_to_string(repo.join("src/gen_change.txt"))
        .unwrap()
        .contains("dirty_live_only"));
}

fn pack_path_for_file(
    index: &Path,
    generation: &str,
    searcher: &Searcher,
    path: &str,
) -> (PathBuf, u64) {
    let meta = searcher.store().file_by_path(path).unwrap().unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let pack = manifest["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pack| pack["id"].as_str() == Some(meta.content_pack.as_str()))
        .unwrap_or_else(|| panic!("content pack {} not in manifest", meta.content_pack));
    let pack_generation = pack["generation"].as_str().unwrap_or(generation);
    let pack_file = pack["file"].as_str().unwrap();
    (
        index
            .join("generations")
            .join(pack_generation)
            .join(pack_file),
        meta.content_offset,
    )
}

fn overwrite_content_range(pack_path: &Path, offset: u64, bytes: &[u8]) {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pack_path)
        .unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
}

fn read_content_range(pack_path: &Path, offset: u64, length: usize) -> Vec<u8> {
    let mut file = fs::File::open(pack_path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    let mut out = vec![0u8; length];
    file.read_exact(&mut out).unwrap();
    out
}

#[test]
fn injected_invalid_utf8_and_binary_content_are_typed_not_lossy() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    init_repo(&repo);
    let original = b"hello needle world\n";
    write_bytes(&repo, "src/data.txt", original);
    let (_commit, generation) = commit_and_build(&repo, &index, "single file");
    let searcher = Searcher::open_generation(Path::new(""), &index, &generation).unwrap();
    let meta = searcher
        .store()
        .file_by_path("src/data.txt")
        .unwrap()
        .unwrap();
    assert_eq!(meta.content_length as usize, original.len());
    let (pack_path, offset) = pack_path_for_file(&index, &generation, &searcher, "src/data.txt");
    drop(searcher);

    // Positive control before tampering.
    let searcher = Searcher::open_generation(Path::new(""), &index, &generation).unwrap();
    let page = searcher
        .file_literal_find(&generation, "src/data.txt", "needle", None)
        .unwrap();
    assert_eq!(page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(page.entries.len(), 1);
    drop(searcher);

    // Invalid UTF-8 inside the captured range: typed rejection, never lossy.
    let mut invalid = original.to_vec();
    invalid[0] = 0xFF;
    overwrite_content_range(&pack_path, offset, &invalid);
    let searcher = Searcher::open_generation(Path::new(""), &index, &generation).unwrap();
    assert_eq!(
        searcher.file_literal_find(&generation, "src/data.txt", "needle", None),
        Err(FileLiteralQueryError::UnsupportedEncoding {
            path: "src/data.txt".to_string()
        })
    );
    drop(searcher);

    // NUL in the first 8 KiB (existing capture binary sniff): typed rejection.
    let mut binary = original.to_vec();
    binary[0] = 0;
    overwrite_content_range(&pack_path, offset, &binary);
    let searcher = Searcher::open_generation(Path::new(""), &index, &generation).unwrap();
    assert_eq!(
        searcher.file_literal_find(&generation, "src/data.txt", "needle", None),
        Err(FileLiteralQueryError::BinaryContent {
            path: "src/data.txt".to_string()
        })
    );
    drop(searcher);

    // Restoring the captured bytes restores exact matches (no cached error).
    overwrite_content_range(&pack_path, offset, original);
    assert_eq!(
        read_content_range(&pack_path, offset, original.len()),
        original
    );
    let searcher = Searcher::open_generation(Path::new(""), &index, &generation).unwrap();
    let restored = searcher
        .file_literal_find(&generation, "src/data.txt", "needle", None)
        .unwrap();
    assert_eq!(restored.outcome, FileLiteralOutcome::Complete);
    assert_eq!(restored.entries.len(), 1);
    assert_eq!(restored.entries[0].byte_start, 6);
    assert_eq!(restored.entries[0].byte_end, 12);
}

#[test]
fn eight_mib_boundary_budget_states_and_capture_limit() {
    const BUDGET: usize = MAX_FILE_LITERAL_SCAN_BYTES;
    assert_eq!(BUDGET, 8 * 1024 * 1024);
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index_default = temp.path().join("index-default");
    let index_large = temp.path().join("index-large");
    init_repo(&repo);

    // Exactly 8 MiB: captured by default; tail marker sits at the final byte.
    let head = b"head_marker\n";
    let tail = b"\ntail_marker";
    let filler_len = BUDGET - head.len() - tail.len();
    let mut exact = Vec::with_capacity(BUDGET);
    exact.extend_from_slice(head);
    exact.extend(std::iter::repeat_n(b'a', filler_len));
    exact.extend_from_slice(tail);
    assert_eq!(exact.len(), BUDGET);
    write_bytes(&repo, "big/exact_8mib.txt", &exact);

    // 8 MiB + 1: skipped by default capture, present when max_file_size is
    // raised explicitly; the fixed 8 MiB scan budget still cuts it.
    let head2 = b"prefix_marker\n";
    let tail2 = b"tail_beyond";
    let filler_len2 = BUDGET + 1 - head2.len() - tail2.len();
    let mut over = Vec::with_capacity(BUDGET + 1);
    over.extend_from_slice(head2);
    over.extend(std::iter::repeat_n(b'a', filler_len2));
    over.extend_from_slice(tail2);
    assert_eq!(over.len(), BUDGET + 1);
    write_bytes(&repo, "big/over_8mib.txt", &over);
    write_bytes(&repo, "small.txt", b"small target\n");
    let commit = commit_all(&repo, "large boundary files");

    // Default capture: exactly 8 MiB is present, 8 MiB+1 is capture-skipped.
    build_index(&IndexOptions::new(&repo, &index_default)).unwrap();
    let gen_default = fs::read_to_string(index_default.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let searcher = Searcher::open_generation(Path::new(""), &index_default, &gen_default).unwrap();
    let exact_blob = git_blob(&repo, &commit, "big/exact_8mib.txt");
    assert_eq!(exact_blob.len(), BUDGET);
    let tail_page = searcher
        .file_literal_find(&gen_default, "big/exact_8mib.txt", "tail_marker", None)
        .unwrap();
    assert_page_matches_oracle(&tail_page, &exact_blob, "tail_marker", None, "8MiB tail");
    assert_eq!(tail_page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(tail_page.entries.len(), 1);
    assert_eq!(
        (
            tail_page.entries[0].line,
            tail_page.entries[0].character,
            tail_page.entries[0].byte_start,
            tail_page.entries[0].byte_end
        ),
        (2, 0, (BUDGET - b"tail_marker".len()) as u32, BUDGET as u32)
    );
    assert_eq!(tail_page.work.bytes_read, BUDGET);
    assert_eq!(tail_page.work.bytes_scanned, BUDGET);
    assert_eq!(tail_page.work.files_read, 1);
    assert_eq!(tail_page.work.files_scanned, 1);
    let head_page = searcher
        .file_literal_find(&gen_default, "big/exact_8mib.txt", "head_marker", None)
        .unwrap();
    assert_page_matches_oracle(&head_page, &exact_blob, "head_marker", None, "8MiB head");
    assert_eq!(head_page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(
        (head_page.entries[0].line, head_page.entries[0].character),
        (0, 0)
    );
    let miss_page = searcher
        .file_literal_find(&gen_default, "big/exact_8mib.txt", "zz_not_present", None)
        .unwrap();
    assert_eq!(miss_page.outcome, FileLiteralOutcome::Complete);
    assert!(miss_page.entries.is_empty());
    assert_eq!(miss_page.work.bytes_scanned, BUDGET);
    let a_page = searcher
        .file_literal_find(&gen_default, "big/exact_8mib.txt", "a", Some(200))
        .unwrap();
    assert_eq!(a_page.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(a_page.entries.len(), 200);
    assert_eq!(a_page.work.matches_seen, 201);
    assert!(a_page.work.bytes_scanned < BUDGET);
    assert_page_matches_oracle(&a_page, &exact_blob, "a", Some(200), "8MiB a limit200");
    match searcher.file_literal_find(&gen_default, "big/over_8mib.txt", "prefix_marker", None) {
        Err(FileLiteralQueryError::FileNotFound { path }) => {
            assert_eq!(path, "big/over_8mib.txt");
        }
        other => panic!("expected FileNotFound for capture-skipped oversize file, got {other:?}"),
    }
    drop(searcher);

    // Raised explicit capture cap: 8 MiB+1 is captured, fixed budget still
    // applies to the query itself.
    let large_options = IndexOptions {
        max_file_size: (BUDGET + 1024) as u64,
        ..IndexOptions::new(&repo, &index_large)
    };
    build_index(&large_options).unwrap();
    let gen_large = fs::read_to_string(index_large.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let searcher = Searcher::open_generation(Path::new(""), &index_large, &gen_large).unwrap();
    let over_blob = git_blob(&repo, &commit, "big/over_8mib.txt");
    assert_eq!(over_blob.len(), BUDGET + 1);

    let beyond = searcher
        .file_literal_find(&gen_large, "big/over_8mib.txt", "tail_beyond", None)
        .unwrap();
    assert_eq!(beyond.outcome, FileLiteralOutcome::BudgetExhausted);
    assert!(
        beyond.entries.is_empty(),
        "empty entries under budget_exhausted must not be presented as no-match"
    );
    assert_eq!(beyond.work.bytes_read, BUDGET);
    assert_eq!(beyond.work.bytes_scanned, BUDGET);
    assert_eq!(beyond.work.scan_budget_bytes, BUDGET);
    assert_eq!(beyond.work.files_read, 1);
    assert_eq!(beyond.work.files_scanned, 1);
    assert_eq!(beyond.work.matches_seen, 0);

    let prefix = searcher
        .file_literal_find(&gen_large, "big/over_8mib.txt", "prefix_marker", None)
        .unwrap();
    assert_eq!(prefix.outcome, FileLiteralOutcome::BudgetExhausted);
    assert_eq!(prefix.entries.len(), 1);
    assert_eq!(
        (
            prefix.entries[0].line,
            prefix.entries[0].character,
            prefix.entries[0].byte_start,
            prefix.entries[0].byte_end
        ),
        (0, 0, 0, 13)
    );
    assert_eq!(prefix.work.matches_seen, 1);
    assert_eq!(prefix.work.entries_returned, 1);

    let truncated = searcher
        .file_literal_find(&gen_large, "big/over_8mib.txt", "a", Some(1))
        .unwrap();
    assert_eq!(truncated.outcome, FileLiteralOutcome::Truncated);
    assert_eq!(truncated.entries.len(), 1);
    assert_eq!(truncated.work.matches_seen, 2);
    assert!(truncated.work.bytes_scanned <= BUDGET);
}

#[test]
fn work_counters_do_not_grow_with_1000_or_10000_unrelated_files() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let index = temp.path().join("index");
    init_repo(&repo);
    let target_content = "target line zero anchor_needle\ntarget line one\ntarget anchor_needle line two\nlast anchor_needle\n";
    write_bytes(&repo, "docs/literal.txt", target_content.as_bytes());
    commit_all(&repo, "base target");

    let base_build = Instant::now();
    let gen_base = build_generation(&repo, &index);
    let base_build_ms = base_build.elapsed().as_millis();
    let searcher_base = Searcher::open_generation(Path::new(""), &index, &gen_base).unwrap();
    let started = Instant::now();
    let base_page = searcher_base
        .file_literal_find(&gen_base, "docs/literal.txt", "anchor_needle", Some(20))
        .unwrap();
    let base_query_us = started.elapsed().as_micros();
    assert_page_matches_oracle(
        &base_page,
        target_content.as_bytes(),
        "anchor_needle",
        Some(20),
        "base target",
    );
    assert_eq!(base_page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(base_page.entries.len(), 3);
    assert_eq!(base_page.work.files_read, 1);
    assert_eq!(base_page.work.files_scanned, 1);
    assert_eq!(base_page.work.bytes_read, target_content.len());
    assert_eq!(base_page.work.bytes_scanned, target_content.len());
    assert_eq!(base_page.work.matches_seen, 3);
    drop(searcher_base);

    // Add 1,000 unrelated files; commit + index + query the same target path.
    for ordinal in 0..1000 {
        write_bytes(
            &repo,
            &format!("bulk/f{ordinal:05}.txt"),
            format!("unrelated filler {ordinal}\n").as_bytes(),
        );
    }
    let build_1k = Instant::now();
    let (_commit_1k, gen_1k) = commit_and_build(&repo, &index, "1000 unrelated files");
    let build_1k_ms = build_1k.elapsed().as_millis();
    let searcher_1k = Searcher::open_generation(Path::new(""), &index, &gen_1k).unwrap();
    let query_1k = Instant::now();
    let page_1k = searcher_1k
        .file_literal_find(&gen_1k, "docs/literal.txt", "anchor_needle", Some(20))
        .unwrap();
    let query_1k_us = query_1k.elapsed().as_micros();
    assert_eq!(page_1k.entries, base_page.entries);
    assert_eq!(page_1k.outcome, base_page.outcome);
    assert_eq!(
        page_1k.work, base_page.work,
        "1,000 unrelated files must not change target work counters"
    );
    let bulk_1k = searcher_1k
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM files WHERE path LIKE 'bulk/%'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(bulk_1k, 1000);
    drop(searcher_1k);

    // Add up to 10,000 unrelated files total.
    for ordinal in 1000..10_000 {
        write_bytes(
            &repo,
            &format!("bulk/f{ordinal:05}.txt"),
            format!("unrelated filler {ordinal}\n").as_bytes(),
        );
    }
    let build_10k = Instant::now();
    let (_commit_10k, gen_10k) = commit_and_build(&repo, &index, "10000 unrelated files");
    let build_10k_ms = build_10k.elapsed().as_millis();
    let searcher_10k = Searcher::open_generation(Path::new(""), &index, &gen_10k).unwrap();
    let query_10k = Instant::now();
    let page_10k = searcher_10k
        .file_literal_find(&gen_10k, "docs/literal.txt", "anchor_needle", Some(20))
        .unwrap();
    let query_10k_us = query_10k.elapsed().as_micros();
    assert_eq!(page_10k.entries, base_page.entries);
    assert_eq!(page_10k.outcome, base_page.outcome);
    assert_eq!(
        page_10k.work, base_page.work,
        "10,000 unrelated files must not change target work counters"
    );
    let bulk_10k = searcher_10k
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM files WHERE path LIKE 'bulk/%'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(bulk_10k, 10_000);
    // A query on a bulk file touches only that one file as well.
    let bulk_page = searcher_10k
        .file_literal_find(&gen_10k, "bulk/f09999.txt", "unrelated", None)
        .unwrap();
    assert_eq!(bulk_page.outcome, FileLiteralOutcome::Complete);
    assert_eq!(bulk_page.entries.len(), 1);
    assert_eq!(bulk_page.work.bytes_read, "unrelated filler 9999\n".len());
    assert_eq!(bulk_page.work.files_read, 1);

    eprintln!(
        "#154 work-counter evidence: target_content_bytes={} base_build_ms={} base_query_us={} \
         1k_build_ms={} 1k_query_us={} 10k_build_ms={} 10k_query_us={} work={:?}",
        target_content.len(),
        base_build_ms,
        base_query_us,
        build_1k_ms,
        query_1k_us,
        build_10k_ms,
        query_10k_us,
        base_page.work
    );
}
