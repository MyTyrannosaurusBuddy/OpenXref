//! Fixed-snapshot whole-file single-line literal search (#154).
//!
//! This module is library-only. The public entry point is the pinned
//! [`crate::search::Searcher::file_literal_find`] method; the low-level
//! [`find_file_literal`] helper stays `pub(crate)` so external callers cannot
//! mix loaded snapshot metadata or bypass the explicit snapshot pin check.
//!
//! The query searches exactly one pinned snapshot file from the already-loaded
//! immutable content pack range. It never reads the worktree, `HEAD`, `CURRENT`
//! or another file, never runs a repository-wide search and never builds a new
//! index, schema or regex/glob expression. `path` and `needle` are literal
//! case-sensitive inputs: no trim, case folding, Unicode normalization, percent
//! decoding or `::`/`.` splitting is performed.
//!
//! The scan walks the validated UTF-8 content once with a KMP byte matcher
//! while tracking 0-based `\n` line numbers and UTF-16 code-unit columns. It
//! reports every byte start whose bytes equal the needle exactly, ascending,
//! including overlapping matches on the same line (`aa` in `aaa` matches at
//! byte 0 and byte 1). The scan is bounded by
//! [`MAX_FILE_LITERAL_SCAN_BYTES`] source bytes (matching the default capture
//! `max_file_size`): at most `limit + 1` ordered matches are observed so
//! [`FileLiteralOutcome::Truncated`] is proven by a K+1th match, and reaching
//! the byte budget before EOF without a K+1th match yields the explicit
//! [`FileLiteralOutcome::BudgetExhausted`] partial state instead of a false
//! complete/no-match. No total count, cursor or pagination is returned.
//!
//! The low-level helper is crate-private; external callers must use the pinned
//! [`crate::search::Searcher::file_literal_find`] entry:
//!
//! ```compile_fail
//! use xref_index::file_literal::find_file_literal;
//! ```

use thiserror::Error;

use crate::pipeline::{BINARY_SNIFF_BYTES, DEFAULT_MAX_FILE_SIZE};
use crate::symbol_location::is_safe_repo_relative_path;

/// Default K for fixed-snapshot whole-file literal searches.
pub const DEFAULT_FILE_LITERAL_LIMIT: usize = 20;
/// Hard cap for fixed-snapshot whole-file literal searches.
pub const MAX_FILE_LITERAL_LIMIT: usize = 200;
/// Maximum accepted UTF-8 byte length for the literal needle.
pub const MAX_FILE_LITERAL_NEEDLE_BYTES: usize = 4096;
/// Fixed source-byte scan budget for one query. Matches the default capture
/// `IndexOptions::max_file_size` (8 MiB) so an ordinary captured file always
/// fits; a larger legacy/custom-captured file is scanned only up to this
/// budget and reported as [`FileLiteralOutcome::BudgetExhausted`] unless a
/// K+1th match already proves truncation.
pub const MAX_FILE_LITERAL_SCAN_BYTES: usize = DEFAULT_MAX_FILE_SIZE as usize;
/// Binary content sniff prefix: any NUL byte in the first 8 KiB is rejected as
/// binary, matching the existing capture-time skip contract.
pub const FILE_LITERAL_BINARY_SNIFF_BYTES: usize = BINARY_SNIFF_BYTES;

const FILE_LITERAL_ALGORITHM: &str = "content_pack_bytes_kmp_utf16_lines";

/// One exact literal match inside one pinned snapshot file.
///
/// `line`/`character`/`end_line`/`end_character` are 0-based half-open
/// UTF-16 coordinates using the existing EOL contract: only `\n` starts a new
/// line, a CRLF `\r` remains the final character of the preceding line, and a
/// bare `\r` is an ordinary character that does not start a new line. Because
/// the needle is a non-empty single-line literal without NUL/CR/LF,
/// `end_line` always equals `line` and `end_character` is exclusive.
/// `byte_start`/`byte_end` are 0-based half-open raw UTF-8 byte offsets into
/// the pinned file content (`byte_end - byte_start == needle.len()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLiteralMatch {
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub byte_start: u32,
    pub byte_end: u32,
}

/// Explicit terminal state of one bounded whole-file literal search.
///
/// - [`Complete`](Self::Complete): the file was scanned to EOF (within the
///   byte budget) and no K+1th match exists; `entries` contains every match
///   (at most K). Empty entries with `Complete` are a proven no-match.
/// - [`Truncated`](Self::Truncated): a K+1th match was observed; `entries`
///   contains the first K matches in ascending byte-start order and more
///   matches provably exist. No total count is implied.
/// - [`BudgetExhausted`](Self::BudgetExhausted): the fixed source-byte scan
///   budget was reached before EOF and before a K+1th match; whether more
///   matches exist is unknown. Empty entries in this state are NOT a no-match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileLiteralOutcome {
    Complete,
    Truncated,
    BudgetExhausted,
}

impl FileLiteralOutcome {
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    pub fn is_truncated(self) -> bool {
        matches!(self, Self::Truncated)
    }

    pub fn is_budget_exhausted(self) -> bool {
        matches!(self, Self::BudgetExhausted)
    }
}

/// Work counters for one bounded single-file literal query.
///
/// Only the one requested file is ever read or scanned; unrelated files are
/// never opened, metadatad or counted, so these counters do not grow with the
/// number of other files in the snapshot. `bytes_read` is the target file
/// content prefix actually validated as UTF-8 (at most the byte budget; for a
/// budget-cut multi-byte trailing character it stops at the last complete
/// character); `bytes_scanned` is the prefix walked by the literal matcher
/// (at most `bytes_read`, stopping right after the K+1th match when
/// truncated). `scan_budget_bytes` is always
/// [`MAX_FILE_LITERAL_SCAN_BYTES`]. `files_read` and `files_scanned` are 1
/// for every returned page (including an empty file). `matches_seen` counts
/// observed matches including the K+1th lookahead when truncated;
/// `entries_returned` is the number of entries placed in the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileLiteralWork {
    pub algorithm: &'static str,
    pub scan_budget_bytes: usize,
    pub bytes_read: usize,
    pub bytes_scanned: usize,
    pub files_read: usize,
    pub files_scanned: usize,
    pub matches_seen: usize,
    pub entries_returned: usize,
}

impl Default for FileLiteralWork {
    fn default() -> Self {
        Self {
            algorithm: FILE_LITERAL_ALGORITHM,
            scan_budget_bytes: MAX_FILE_LITERAL_SCAN_BYTES,
            bytes_read: 0,
            bytes_scanned: 0,
            files_read: 0,
            files_scanned: 0,
            matches_seen: 0,
            entries_returned: 0,
        }
    }
}

/// Result of one pinned whole-file single-line literal search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLiteralPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Echoed exact literal index-relative file path.
    pub path: String,
    /// Echoed exact literal single-line needle.
    pub needle: String,
    pub limit: usize,
    /// Matches in ascending raw byte-start order (overlaps preserved).
    pub entries: Vec<FileLiteralMatch>,
    /// Explicit Complete / Truncated / BudgetExhausted terminal state.
    pub outcome: FileLiteralOutcome,
    pub work: FileLiteralWork,
}

/// Typed errors for the fixed-snapshot whole-file literal search.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FileLiteralQueryError {
    #[error(
        "file literal find snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("file literal limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid file literal path: {message}")]
    InvalidPath { message: String },
    #[error("invalid file literal needle: {message}")]
    InvalidNeedle { message: String },
    #[error("file {path:?} is not present in the pinned snapshot")]
    FileNotFound { path: String },
    #[error("content is missing for pinned snapshot file {path:?}")]
    ContentMissing { path: String },
    #[error("pinned snapshot file {path:?} is not valid UTF-8; exact text coordinates cannot be produced")]
    UnsupportedEncoding { path: String },
    #[error(
        "pinned snapshot file {path:?} is binary (NUL in the first {} bytes); exact text coordinates cannot be produced",
        FILE_LITERAL_BINARY_SNIFF_BYTES
    )]
    BinaryContent { path: String },
    #[error("file literal find storage error: {message}")]
    Storage { message: String },
}

pub(crate) fn validate_file_literal_limit(limit: usize) -> Result<(), FileLiteralQueryError> {
    if !(1..=MAX_FILE_LITERAL_LIMIT).contains(&limit) {
        return Err(FileLiteralQueryError::InvalidLimit {
            limit,
            max: MAX_FILE_LITERAL_LIMIT,
        });
    }
    Ok(())
}

pub(crate) fn validate_file_literal_path(path: &str) -> Result<(), FileLiteralQueryError> {
    if !is_safe_repo_relative_path(path) {
        return Err(FileLiteralQueryError::InvalidPath {
            message: "expected a non-empty normalized index-relative path <=4096 UTF-8 bytes with '/' separators and no NUL/control/backslash/colon, absolute, traversal or empty components; literal Unicode, spaces, '+', '%' and NFC/NFD are ordinary characters".to_string(),
        });
    }
    Ok(())
}

pub(crate) fn validate_file_literal_needle(needle: &str) -> Result<(), FileLiteralQueryError> {
    if needle.is_empty() {
        return Err(FileLiteralQueryError::InvalidNeedle {
            message: "needle must not be empty".to_string(),
        });
    }
    if needle.len() > MAX_FILE_LITERAL_NEEDLE_BYTES {
        return Err(FileLiteralQueryError::InvalidNeedle {
            message: format!("needle exceeds {MAX_FILE_LITERAL_NEEDLE_BYTES} UTF-8 bytes"),
        });
    }
    if needle.contains('\0') || needle.contains('\r') || needle.contains('\n') {
        return Err(FileLiteralQueryError::InvalidNeedle {
            message: "needle must be a single-line literal without NUL, CR or LF".to_string(),
        });
    }
    Ok(())
}

/// Prefix-function table for overlapped literal matching.
fn kmp_prefix_table(pattern: &[u8]) -> Vec<usize> {
    let mut lps = vec![0usize; pattern.len()];
    let mut len = 0usize;
    let mut index = 1usize;
    while index < pattern.len() {
        if pattern[index] == pattern[len] {
            len += 1;
            lps[index] = len;
            index += 1;
        } else if len > 0 {
            len = lps[len - 1];
        } else {
            lps[index] = 0;
            index += 1;
        }
    }
    lps
}

struct LiteralScan {
    entries: Vec<FileLiteralMatch>,
    outcome: FileLiteralOutcome,
    matches_seen: usize,
    bytes_scanned: usize,
}

/// Single-pass literal matcher over validated UTF-8 text. Every byte start
/// whose bytes equal `needle` exactly is reported in ascending order
/// (overlapping matches are preserved). Stops immediately after the K+1th
/// match; otherwise reports the final line/UTF-16 state at the end of `text`.
fn scan_literal_text(
    text: &str,
    needle: &str,
    limit: usize,
    budget_covers_all: bool,
) -> LiteralScan {
    debug_assert!(!needle.is_empty());
    let needle_bytes = needle.as_bytes();
    let needle_len = needle_bytes.len();
    let needle_utf16_len = needle.encode_utf16().count() as u32;
    let lps = kmp_prefix_table(needle_bytes);
    let mut entries: Vec<FileLiteralMatch> = Vec::with_capacity(limit.min(MAX_FILE_LITERAL_LIMIT));
    let mut matches_seen = 0usize;
    let mut matched_prefix = 0usize;
    let mut line: u32 = 0;
    let mut character: u32 = 0;
    let mut bytes_scanned = 0usize;
    let mut truncated = false;
    let text_bytes = text.as_bytes();

    'scan: for (char_start, ch) in text.char_indices() {
        let char_end = char_start + ch.len_utf8();
        for (offset_in_char, &byte) in text_bytes[char_start..char_end].iter().enumerate() {
            while matched_prefix > 0 && needle_bytes[matched_prefix] != byte {
                matched_prefix = lps[matched_prefix - 1];
            }
            if needle_bytes[matched_prefix] == byte {
                matched_prefix += 1;
            }
            if matched_prefix == needle_len {
                // Both needle and text are valid UTF-8, so a complete literal
                // match always ends on a character boundary (the last byte of
                // the current character) and cannot include CR/LF.
                debug_assert_eq!(offset_in_char + 1, ch.len_utf8());
                debug_assert!(ch != '\n' && ch != '\r');
                let byte_start = (char_end - needle_len) as u32;
                let byte_end = char_end as u32;
                let end_character = character + ch.len_utf16() as u32;
                let start_character = end_character - needle_utf16_len;
                matches_seen += 1;
                if entries.len() < limit {
                    entries.push(FileLiteralMatch {
                        line,
                        character: start_character,
                        end_line: line,
                        end_character,
                        byte_start,
                        byte_end,
                    });
                }
                if matches_seen == limit + 1 {
                    truncated = true;
                    bytes_scanned = char_end;
                    break 'scan;
                }
                // Continue after the proper border to also report overlapping
                // matches whose start is later by less than needle_len.
                matched_prefix = lps[needle_len - 1];
            }
        }
        if ch == '\n' {
            line = line.saturating_add(1);
            character = 0;
        } else {
            character = character.saturating_add(ch.len_utf16() as u32);
        }
        bytes_scanned = char_end;
    }

    let outcome = if truncated {
        FileLiteralOutcome::Truncated
    } else if budget_covers_all {
        FileLiteralOutcome::Complete
    } else {
        FileLiteralOutcome::BudgetExhausted
    };
    LiteralScan {
        entries,
        outcome,
        matches_seen,
        bytes_scanned,
    }
}

/// Crate-private core: validate inputs, reject binary/invalid encoding, and
/// scan only the pinned content bytes (never copying the whole file and never
/// allocating line-start tables). Called by
/// [`crate::search::Searcher::file_literal_find`] after the exact pinned file
/// metadata/content range has been resolved.
pub(crate) fn find_file_literal(
    content: &[u8],
    snapshot_id: &str,
    path: &str,
    needle: &str,
    limit: usize,
) -> Result<FileLiteralPage, FileLiteralQueryError> {
    validate_file_literal_limit(limit)?;
    validate_file_literal_path(path)?;
    validate_file_literal_needle(needle)?;
    let sniff_len = content.len().min(FILE_LITERAL_BINARY_SNIFF_BYTES);
    if content[..sniff_len].contains(&0) {
        return Err(FileLiteralQueryError::BinaryContent {
            path: path.to_string(),
        });
    }
    let scan_limit = content.len().min(MAX_FILE_LITERAL_SCAN_BYTES);
    let budget_covers_all = scan_limit == content.len();
    let scan_slice = &content[..scan_limit];
    let text = match std::str::from_utf8(scan_slice) {
        Ok(text) => text,
        Err(error) => {
            if !budget_covers_all && error.error_len().is_none() {
                // The budget cut a valid multi-byte character at the very end
                // of the scanned prefix; scan only complete characters.
                let valid = error.valid_up_to();
                std::str::from_utf8(&scan_slice[..valid])
                    .expect("valid_up_to prefix of a UTF-8 validation error is valid UTF-8")
            } else {
                return Err(FileLiteralQueryError::UnsupportedEncoding {
                    path: path.to_string(),
                });
            }
        }
    };
    let scan = scan_literal_text(text, needle, limit, budget_covers_all);
    let work = FileLiteralWork {
        algorithm: FILE_LITERAL_ALGORITHM,
        scan_budget_bytes: MAX_FILE_LITERAL_SCAN_BYTES,
        bytes_read: text.len(),
        bytes_scanned: scan.bytes_scanned,
        files_read: 1,
        files_scanned: 1,
        matches_seen: scan.matches_seen,
        entries_returned: scan.entries.len(),
    };
    Ok(FileLiteralPage {
        snapshot_id: snapshot_id.to_string(),
        path: path.to_string(),
        needle: needle.to_string(),
        limit,
        entries: scan.entries,
        outcome: scan.outcome,
        work,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(content: &[u8], needle: &str, limit: usize) -> FileLiteralPage {
        find_file_literal(content, "gen-test", "src/file.txt", needle, limit).unwrap()
    }

    fn coords(page: &FileLiteralPage) -> Vec<(u32, u32, u32, u32, u32, u32)> {
        page.entries
            .iter()
            .map(|entry| {
                (
                    entry.line,
                    entry.character,
                    entry.end_line,
                    entry.end_character,
                    entry.byte_start,
                    entry.byte_end,
                )
            })
            .collect()
    }

    #[test]
    fn literal_matching_preserves_overlaps_and_utf16_columns() {
        let page = find(b"aaaa\nababa\n", "aa", 10);
        assert_eq!(page.outcome, FileLiteralOutcome::Complete);
        assert_eq!(
            coords(&page),
            vec![(0, 0, 0, 2, 0, 2), (0, 1, 0, 3, 1, 3), (0, 2, 0, 4, 2, 4),]
        );
        assert_eq!(page.work.matches_seen, 3);
        assert_eq!(page.work.entries_returned, 3);
        assert_eq!(page.work.files_read, 1);
        assert_eq!(page.work.files_scanned, 1);
        assert_eq!(page.work.bytes_read, 11);
        assert_eq!(page.work.bytes_scanned, 11);

        let page = find("😀中x😀\tend".as_bytes(), "中", 2);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            coords(&page),
            vec![(0, 2, 0, 3, 4, 7)],
            "emoji counts as two UTF-16 units before CJK"
        );
        let page = find("😀中x😀\tend".as_bytes(), "😀\t", 2);
        assert_eq!(coords(&page), vec![(0, 4, 0, 7, 8, 13)]);
    }

    #[test]
    fn eol_contract_handles_lf_crlf_and_bare_cr_literally() {
        // Only '\n' starts a new line. CRLF keeps '\r' on the preceding line;
        // a bare '\r' is an ordinary character in the same line.
        let page = find(b"one\r\ntwo\nthree\rfour\n", "four", 10);
        assert_eq!(page.outcome, FileLiteralOutcome::Complete);
        assert_eq!(
            coords(&page),
            vec![(2, 6, 2, 10, 15, 19)],
            "line 2 starts after the LF; bare CR counts as one UTF-16 unit in 'three\\r'"
        );
        let page = find(b"one\r\ntwo\nthree\rfour\n", "three", 10);
        assert_eq!(coords(&page), vec![(2, 0, 2, 5, 9, 14)]);
        let page = find(b"one\r\ntwo\n", "one", 10);
        assert_eq!(coords(&page), vec![(0, 0, 0, 3, 0, 3)]);
        assert!(matches!(
            find_file_literal(b"one\r\ntwo\n", "gen", "a.txt", "\r", 10),
            Err(FileLiteralQueryError::InvalidNeedle { .. })
        ));
    }

    #[test]
    fn k_plus_one_lookahead_and_limit_boundaries() {
        let content = "x ".repeat(60);
        let page = find(content.as_bytes(), "x", 3);
        assert_eq!(page.outcome, FileLiteralOutcome::Truncated);
        assert_eq!(page.entries.len(), 3);
        assert_eq!(page.work.matches_seen, 4);
        assert_eq!(page.work.entries_returned, 3);
        assert_eq!(
            page.work.bytes_scanned, 7,
            "stops right after the 4th match"
        );
        let page = find(content.as_bytes(), "x", 200);
        assert_eq!(page.outcome, FileLiteralOutcome::Complete);
        assert_eq!(page.entries.len(), 60);
        assert_eq!(page.work.matches_seen, 60);

        // Exactly K matches is proven complete by EOF.
        let exact = find(b"a-a-a", "a", 3);
        assert_eq!(exact.outcome, FileLiteralOutcome::Complete);
        assert_eq!(exact.entries.len(), 3);
        assert_eq!(exact.work.matches_seen, 3);
        let over = find(b"a-a-a-a", "a", 3);
        assert_eq!(over.outcome, FileLiteralOutcome::Truncated);
        assert_eq!(over.entries.len(), 3);
        assert_eq!(over.work.matches_seen, 4);
    }

    #[test]
    fn empty_file_and_no_match_are_proven_complete() {
        let empty = find(b"", "x", 20);
        assert_eq!(empty.outcome, FileLiteralOutcome::Complete);
        assert!(empty.entries.is_empty());
        assert_eq!(empty.work.matches_seen, 0);
        assert_eq!(empty.work.bytes_read, 0);
        assert_eq!(empty.work.bytes_scanned, 0);
        assert_eq!(empty.work.files_read, 1);
        assert_eq!(empty.work.files_scanned, 1);

        let miss = find("no needle here\n".as_bytes(), "NEEDLE", 20);
        assert_eq!(miss.outcome, FileLiteralOutcome::Complete);
        assert!(miss.entries.is_empty());
        assert_eq!(miss.work.matches_seen, 0);
    }

    #[test]
    fn literal_input_validation_and_4096_byte_needle_boundary() {
        for bad in ["", "a\0b", "a\rb", "a\nb"] {
            assert!(matches!(
                find_file_literal(b"abc", "gen", "a.txt", bad, 20),
                Err(FileLiteralQueryError::InvalidNeedle { .. })
            ));
        }
        let over = "a".repeat(MAX_FILE_LITERAL_NEEDLE_BYTES + 1);
        assert!(matches!(
            find_file_literal(b"abc", "gen", "a.txt", &over, 20),
            Err(FileLiteralQueryError::InvalidNeedle { .. })
        ));
        let boundary = "a".repeat(MAX_FILE_LITERAL_NEEDLE_BYTES);
        let page = find_file_literal(
            format!("{boundary}\n{boundary}").as_bytes(),
            "gen",
            "a.txt",
            &boundary,
            20,
        )
        .unwrap();
        assert_eq!(page.outcome, FileLiteralOutcome::Complete);
        assert_eq!(coords(&page).len(), 2);
        assert_eq!(coords(&page)[0], (0, 0, 0, 4096, 0, 4096));
        assert_eq!(
            coords(&page)[1],
            (
                1,
                0,
                1,
                4096,
                MAX_FILE_LITERAL_NEEDLE_BYTES as u32 + 1,
                (MAX_FILE_LITERAL_NEEDLE_BYTES * 2) as u32 + 1
            )
        );
    }

    #[test]
    fn invalid_utf8_and_binary_prefix_are_typed_rejected() {
        assert_eq!(
            find_file_literal(b"ok\xffbad", "gen", "a.txt", "ok", 20),
            Err(FileLiteralQueryError::UnsupportedEncoding {
                path: "a.txt".into()
            })
        );
        // Binary sniff follows the existing capture contract: NUL in first
        // 8 KiB is rejected as binary; a later NUL in already-captured content
        // is an ordinary UTF-8 character.
        assert_eq!(
            find_file_literal(b"ab\0cd", "gen", "a.txt", "ab", 20),
            Err(FileLiteralQueryError::BinaryContent {
                path: "a.txt".into()
            })
        );
        let mut sniff_edge = vec![b'a'; FILE_LITERAL_BINARY_SNIFF_BYTES];
        sniff_edge[FILE_LITERAL_BINARY_SNIFF_BYTES - 1] = 0;
        assert!(matches!(
            find_file_literal(&sniff_edge, "gen", "a.txt", "a", 20),
            Err(FileLiteralQueryError::BinaryContent { .. })
        ));
        let mut after_sniff = vec![b'a'; FILE_LITERAL_BINARY_SNIFF_BYTES];
        after_sniff.push(0);
        after_sniff.extend_from_slice(b"needle");
        let page = find_file_literal(&after_sniff, "gen", "a.txt", "needle", 20).unwrap();
        assert_eq!(page.outcome, FileLiteralOutcome::Complete);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            page.entries[0].byte_start as usize,
            FILE_LITERAL_BINARY_SNIFF_BYTES + 1
        );
    }

    #[test]
    fn limit_validation_is_typed_and_never_clamped() {
        assert_eq!(
            find_file_literal(b"abc", "gen", "a.txt", "a", 0),
            Err(FileLiteralQueryError::InvalidLimit {
                limit: 0,
                max: MAX_FILE_LITERAL_LIMIT
            })
        );
        assert!(matches!(
            find_file_literal(b"abc", "gen", "a.txt", "a", MAX_FILE_LITERAL_LIMIT + 1),
            Err(FileLiteralQueryError::InvalidLimit { .. })
        ));
        assert!(matches!(
            find_file_literal(b"abc", "gen", "", "a", 20),
            Err(FileLiteralQueryError::InvalidPath { .. })
        ));
    }

    #[test]
    fn pathological_self_overlapping_needle_is_linear_and_bounded() {
        // 8 MiB of 'a' with a needle whose only mismatch is the final byte.
        // A quadratic matcher would compare ~4096 bytes per position; KMP
        // stays O(content + needle) and ends proven Complete.
        let needle = format!("{}b", "a".repeat(4095));
        let content = "a".repeat(MAX_FILE_LITERAL_SCAN_BYTES);
        let started = std::time::Instant::now();
        let page = find(content.as_bytes(), &needle, 20);
        assert_eq!(page.outcome, FileLiteralOutcome::Complete);
        assert!(page.entries.is_empty());
        assert_eq!(page.work.bytes_read, MAX_FILE_LITERAL_SCAN_BYTES);
        assert_eq!(page.work.bytes_scanned, MAX_FILE_LITERAL_SCAN_BYTES);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "KMP scan should be linear, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn over_budget_content_reports_budget_exhausted_or_truncated() {
        let total = MAX_FILE_LITERAL_SCAN_BYTES + 1;
        let mut content = vec![b'x'; total];
        content[total - 1] = b'y';
        let page = find(&content, "needle", 20);
        assert_eq!(page.outcome, FileLiteralOutcome::BudgetExhausted);
        assert!(
            page.entries.is_empty(),
            "empty budget state is not no-match"
        );
        assert_eq!(page.work.bytes_read, MAX_FILE_LITERAL_SCAN_BYTES);
        assert_eq!(page.work.bytes_scanned, MAX_FILE_LITERAL_SCAN_BYTES);
        assert_eq!(page.work.scan_budget_bytes, MAX_FILE_LITERAL_SCAN_BYTES);

        // Match beyond the budget is not observed; BudgetExhausted says unknown.
        let mut tail_match = vec![b'x'; total];
        tail_match[MAX_FILE_LITERAL_SCAN_BYTES - 2] = b'n';
        tail_match[MAX_FILE_LITERAL_SCAN_BYTES - 1] = b'e';
        // "ne" spans the exact budget boundary; only bytes inside the budget
        // are read, so a needle ending beyond the budget cannot be observed.
        let page = find(&tail_match, "needle", 20);
        assert_eq!(page.outcome, FileLiteralOutcome::BudgetExhausted);
        assert!(page.entries.is_empty());

        // Matches fully inside the prefix with K+1 observed prove Truncated
        // even though the whole file exceeds the budget.
        let mut prefix_hits = vec![b'x'; total];
        for offset in [0usize, 10, 20] {
            prefix_hits[offset..offset + 2].copy_from_slice(b"hi");
        }
        let page = find(&prefix_hits, "hi", 2);
        assert_eq!(page.outcome, FileLiteralOutcome::Truncated);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.work.matches_seen, 3);
        assert_eq!(page.work.bytes_scanned, 22);
    }

    #[test]
    fn budget_prefix_cut_inside_multibyte_character_scans_complete_chars_only() {
        let mut content = vec![b'a'; MAX_FILE_LITERAL_SCAN_BYTES - 1];
        // 3-byte character starts at budget-1 and would be cut after 1 byte;
        // a legal 1-byte tail beyond the budget follows.
        content.push(0xE4);
        content.extend_from_slice(b"bc");
        let page = find(&content, "zz", 20);
        assert_eq!(page.outcome, FileLiteralOutcome::BudgetExhausted);
        assert!(page.entries.is_empty());
        assert_eq!(
            page.work.bytes_read,
            MAX_FILE_LITERAL_SCAN_BYTES - 1,
            "incomplete trailing UTF-8 sequence from the budget cut is not scanned"
        );
        assert_eq!(page.work.bytes_scanned, MAX_FILE_LITERAL_SCAN_BYTES - 1);
    }
}
