//! Fixed-snapshot selected-symbol identity location lookup (#104).
//!
//! This module is library-only. The public entry point is the pinned
//! [`crate::search::Searcher::symbol_location_by_id`] method; the low-level
//! SQLite helper stays `pub(crate)` so external callers cannot mix loaded
//! snapshot metadata or bypass the explicit snapshot pin check.
//!
//! The lookup is exact by `symbol_id` only (never by name, alias, another
//! snapshot or the worktree). It uses the existing `symbols` primary key and
//! `idx_symloc_symbol` index, inspects at most [`MAX_SYMBOL_LOCATION_ROWS`]
//! location rows for that identity (reporting the actual access count), and
//! verifies file/location ownership against the already-loaded snapshot before
//! returning a location. It never changes [`crate::pipeline::INDEX_FORMAT`].
//!
//! The low-level helper is crate-private; external callers must use the pinned
//! [`crate::search::Searcher::symbol_location_by_id`] entry:
//!
//! ```compile_fail
//! use xref_index::symbol_location::query_symbol_location_by_id;
//! ```

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

use crate::search::{SearchReadBudget, SearchReadBudgetError, Searcher};
use crate::store::FileMeta;

/// Hard upper bound on location rows inspected for one symbol identity.
///
/// A definition is returned as soon as the lowest valid definition row is
/// found in ascending `location_id` order. When no valid definition exists,
/// all candidate rows are inspected (up to this bound) to choose the
/// lowest-id valid declaration/other readable location. If a 4097th row
/// exists while no valid definition has been selected, the query fails closed
/// with [`SymbolLocationQueryError::LocationLimitExceeded`] instead of
/// silently skipping a possible higher-priority row.
pub const MAX_SYMBOL_LOCATION_ROWS: usize = 4096;

/// Identity fields of the selected symbol in the pinned snapshot.
///
/// These are the same identity fields used by #102's candidate contract; no
/// name/alias lookup or merging is performed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolIdentity {
    pub snapshot_id: String,
    pub symbol_id: i64,
    pub name: String,
    pub scheme: String,
    pub kind: String,
    pub lang: String,
    pub container: Option<String>,
}

/// One deterministically selected, ownership-validated stored location for a
/// symbol identity.
///
/// `start_byte`/`end_byte` are the stored 0-based UTF-8 byte offsets,
/// half-open `[start_byte, end_byte)`, into the pinned snapshot file content.
/// `line`/`col`/`end_line`/`end_col` are the raw stored display-cache values
/// from `symbol_locations`: **1-based line and 1-based byte column** (the same
/// convention as the indexer's `Pos`). They are returned verbatim, never
/// converted to 0-based values and never masqueraded as UTF-16 positions.
/// Before a row is accepted, these values are verified against the pinned
/// content bytes using a per-file line-start index (counting `\n`, byte
/// columns including CRLF and multi-byte UTF-8 bytes); contradictory cached
/// coordinates reject the row as invalid instead of being returned.
/// `role` is the raw stored role (`definition`, `declaration` or another
/// stored non-empty role); a non-definition location is never relabeled as a
/// definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolLocation {
    pub location_id: i64,
    pub path: String,
    pub role: String,
    pub start_byte: u32,
    pub end_byte: u32,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// Work counters for one bounded single-identity location lookup.
///
/// `symbol_rows_accessed` is the primary-key probe count (0 or 1). For a
/// known symbol it is 1; `location_rows_accessed` counts only candidate rows
/// whose `symbol_id` equals the requested identity (never other symbols),
/// and `invalid_location_rows_skipped` counts candidate rows rejected by
/// ownership/coordinate validation. `line_indexes_built` counts distinct file
/// line-start indexes built for coordinate verification during this lookup
/// (each file's index is reused across its candidate rows; no per-row full
/// file rescans), and `line_index_bytes_scanned` reports the total pinned
/// content bytes scanned to build those indexes. `sqlite_vm_steps` is the
/// measured SQLite VM-step total for the identity and location statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SymbolLocationWork {
    pub algorithm: &'static str,
    pub symbol_rows_accessed: usize,
    pub location_rows_accessed: usize,
    pub invalid_location_rows_skipped: usize,
    pub line_indexes_built: usize,
    pub line_index_bytes_scanned: usize,
    pub sqlite_vm_steps: usize,
}

/// Typed outcome for a known symbol identity.
///
/// Unknown `symbol_id` is a separate typed error
/// ([`SymbolLocationQueryError::UnknownSymbol`]); a known identity with no
/// readable local location (orphan/external/all candidate rows rejected) is
/// [`SymbolLocationResolution::NoReadableLocation`], distinct from both a
/// location and an unknown id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolLocationResolution {
    Located {
        identity: SymbolIdentity,
        location: SymbolLocation,
        work: SymbolLocationWork,
    },
    NoReadableLocation {
        identity: SymbolIdentity,
        work: SymbolLocationWork,
    },
}

/// Typed errors for the fixed-snapshot single-identity location lookup.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SymbolLocationQueryError {
    #[error(
        "symbol location snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("symbol {symbol_id} does not exist in snapshot {snapshot_id}")]
    UnknownSymbol { snapshot_id: String, symbol_id: i64 },
    #[error(
        "symbol {symbol_id} in snapshot {snapshot_id} exceeds the {limit}-row location inspection bound"
    )]
    LocationLimitExceeded {
        snapshot_id: String,
        symbol_id: i64,
        limit: usize,
    },
    #[error("symbol location query storage error: {message}")]
    Storage { message: String },
    /// Shared caller-supplied read-budget admission/deadline failure (#270).
    /// Only callers passing an explicit hook can observe this variant; the
    /// ordinary GET route passes `None` and keeps its existing behavior.
    #[error(transparent)]
    Budget(#[from] SearchReadBudgetError),
}

const SYMBOL_LOCATION_ALGORITHM: &str = "sqlite_symbol_locations_identity_index";

/// Exact identity probe by `symbols.id` primary key. Never probes by name,
/// alias or another generation.
pub(crate) const SYMBOL_IDENTITY_BY_ID_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE id = ?1";

/// Candidate locations for one exact identity, in stable location-id order.
/// `idx_symloc_symbol` bounds the scan to the requested symbol's rows; the
/// `files` probe is a primary-key lookup. No temp B-tree or other-symbol scan
/// is used. Bad/orphan file rows still surface through the LEFT JOIN so they
/// can be counted and skipped rather than treated as jumpable.
pub(crate) const SYMBOL_LOCATION_CANDIDATES_SQL: &str = "\
SELECT l.id, l.file_id, l.role, l.start_byte, l.end_byte,
       l.line, l.col, l.end_line, l.end_col,
       f.path, f.hash, f.size, f.content_pack
FROM symbol_locations l
LEFT JOIN files f ON f.id = l.file_id
WHERE l.symbol_id = ?1
ORDER BY l.id ASC
LIMIT ?2";

fn storage_error(error: rusqlite::Error) -> SymbolLocationQueryError {
    SymbolLocationQueryError::Storage {
        message: error.to_string(),
    }
}

/// Strict normalized repo-relative path check for a loaded file record.
/// Rejects absolute/drive/UNC/traversal/empty-component paths and control
/// bytes; Unicode, spaces and literal `%` stay ordinary characters.
pub(crate) fn is_safe_repo_relative_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return false;
    }
    if path.starts_with('/') || path.contains('\\') || path.contains(':') {
        return false;
    }
    path.split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// UTF-8 boundary check from bytes alone (O(1)); avoids converting or
/// scanning the whole file for a single location.
pub(crate) fn is_utf8_boundary(bytes: &[u8], position: usize) -> bool {
    position <= bytes.len() && (position == bytes.len() || (bytes[position] & 0xC0) != 0x80)
}

/// Build the per-file line-start byte index once (only `\n` starts a new
/// line; CRLF leaves the `\r` as the final byte of the preceding line).
fn build_line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

/// Convert a stored byte offset to the indexer's raw display cache:
/// 1-based line number and 1-based byte column (bytes, not UTF-16 units).
fn line_col_at(line_starts: &[usize], offset: usize) -> (u32, u32) {
    let line_index = match line_starts.binary_search(&offset) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    };
    let line = u32::try_from(line_index + 1).unwrap_or(u32::MAX);
    let col = offset
        .checked_sub(line_starts[line_index])
        .and_then(|delta| delta.checked_add(1))
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(u32::MAX);
    (line, col)
}

pub(crate) struct LocationCandidateRow {
    pub(crate) location_id: i64,
    pub(crate) file_id: i64,
    pub(crate) role: String,
    pub(crate) start_byte: i64,
    pub(crate) end_byte: i64,
    pub(crate) line: i64,
    pub(crate) col: i64,
    pub(crate) end_line: i64,
    pub(crate) end_col: i64,
    pub(crate) db_path: Option<String>,
    pub(crate) db_hash: Option<String>,
    pub(crate) db_size: Option<i64>,
    pub(crate) db_content_pack: Option<String>,
}

/// Shared #104/#284 ownership/coordinate validation output.
pub(crate) struct ValidatedLocation {
    pub(crate) location_id: i64,
    pub(crate) file_id: i64,
    pub(crate) path: String,
    pub(crate) role: String,
    pub(crate) start_byte: u32,
    pub(crate) end_byte: u32,
    pub(crate) line: u32,
    pub(crate) col: u32,
    pub(crate) end_line: u32,
    pub(crate) end_col: u32,
}

pub(crate) enum ValidatedLocationOutcome {
    Valid(ValidatedLocation),
    Invalid,
    /// New per-file line-index scan was denied by the internal pinned-source
    /// byte budget before touching content or calling the external hook.
    SourceByteBudgetExceeded,
}

fn read_candidate_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocationCandidateRow> {
    Ok(LocationCandidateRow {
        location_id: row.get(0)?,
        file_id: row.get(1)?,
        role: row.get(2)?,
        start_byte: row.get(3)?,
        end_byte: row.get(4)?,
        line: row.get(5)?,
        col: row.get(6)?,
        end_line: row.get(7)?,
        end_col: row.get(8)?,
        db_path: row.get(9)?,
        db_hash: row.get(10)?,
        db_size: row.get(11)?,
        db_content_pack: row.get(12)?,
    })
}

/// Shared frozen-content/file-ownership/coordinate verifier reused by #104's
/// preferred single location lookup and #284's bounded details list. When
/// `max_line_index_bytes` is `Some`, a new per-file line-start index whose
/// full pinned file length would exceed the remaining internal byte budget is
/// rejected before content scanning or external hook admission. Existing #104
/// callers pass `None` and keep their exact behavior.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_location_candidate(
    searcher: &Searcher,
    row: LocationCandidateRow,
    line_indexes: &mut HashMap<i64, Vec<usize>>,
    line_indexes_built: &mut usize,
    line_index_bytes_scanned: &mut usize,
    max_line_index_bytes: Option<u64>,
    budget: &mut Option<&mut dyn SearchReadBudget>,
) -> Result<ValidatedLocationOutcome, SearchReadBudgetError> {
    // Raw stored role: non-empty, no NUL/control bytes; never rewritten.
    if row.role.is_empty() || row.role.contains('\0') || row.role.chars().any(char::is_control) {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    let Some(start_byte) = u32::try_from(row.start_byte).ok() else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    let Some(end_byte) = u32::try_from(row.end_byte).ok() else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    let Some(line) = u32::try_from(row.line).ok() else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    let Some(col) = u32::try_from(row.col).ok() else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    let Some(end_line) = u32::try_from(row.end_line).ok() else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    let Some(end_col) = u32::try_from(row.end_col).ok() else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    if start_byte >= end_byte {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    // Cheap rejection before building a line index; the byte-derived
    // coordinates below are authoritative and must match exactly.
    if line == 0 || col == 0 || end_line == 0 || end_col == 0 || end_line < line {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    if end_line == line && end_col <= col {
        return Ok(ValidatedLocationOutcome::Invalid);
    }

    let (Some(db_path), Some(db_hash), Some(db_size_i64), Some(db_content_pack)) =
        (row.db_path, row.db_hash, row.db_size, row.db_content_pack)
    else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    if db_size_i64 < 0 {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    let db_size = db_size_i64 as u64;

    // Ownership against the already-loaded snapshot: the file id, path,
    // hash, size and pack must agree with the snapshot's loaded FileMeta.
    let Some(meta): Option<&FileMeta> = searcher.loaded_file_meta(row.file_id) else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    if meta.path != db_path
        || meta.hash != db_hash
        || meta.size != db_size
        || meta.content_pack != db_content_pack
    {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    if !is_safe_repo_relative_path(&meta.path) {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    // Lexical root containment when the immutable manifest records a root;
    // no worktree/filesystem access is performed.
    if let Some(root) = searcher.source_root() {
        let joined = root.join(&meta.path);
        if xref_core::path::normalize_path(root, &joined).as_deref() != Some(meta.path.as_str()) {
            return Ok(ValidatedLocationOutcome::Invalid);
        }
    }

    let Some(bytes) = searcher.loaded_file_bytes(meta) else {
        return Ok(ValidatedLocationOutcome::Invalid);
    };
    if bytes.len() as u64 != meta.size {
        return Ok(ValidatedLocationOutcome::Invalid);
    }
    let start = start_byte as usize;
    let end = end_byte as usize;
    if end > bytes.len() || !is_utf8_boundary(bytes, start) || !is_utf8_boundary(bytes, end) {
        return Ok(ValidatedLocationOutcome::Invalid);
    }

    // Byte offsets are the stored truth. Verify the raw 1-based line/byte-col
    // display cache against a per-file line-start index (built once per file
    // and reused across candidate rows); contradictory coordinates make this
    // row invalid instead of returning a misleading jump target. Building the
    // index scans the full pinned file content, so an explicit shared budget
    // is admitted before that scan and charged the actual bytes afterwards.
    if let std::collections::hash_map::Entry::Vacant(entry) = line_indexes.entry(row.file_id) {
        let content_len = bytes.len() as u64;
        if let Some(max_bytes) = max_line_index_bytes {
            let next_total = (*line_index_bytes_scanned as u64).saturating_add(content_len);
            if next_total > max_bytes {
                return Ok(ValidatedLocationOutcome::SourceByteBudgetExceeded);
            }
        }
        if let Some(active_budget) = budget.as_mut() {
            (*active_budget).before_content_read(content_len)?;
        }
        let starts = build_line_starts(bytes);
        entry.insert(starts);
        *line_indexes_built += 1;
        *line_index_bytes_scanned = line_index_bytes_scanned.saturating_add(bytes.len());
        if let Some(active_budget) = budget.as_mut() {
            (*active_budget).after_content_read(content_len)?;
        }
    }
    let line_starts = line_indexes
        .get(&row.file_id)
        .expect("line index just inserted");
    if line_col_at(line_starts, start) != (line, col)
        || line_col_at(line_starts, end) != (end_line, end_col)
    {
        return Ok(ValidatedLocationOutcome::Invalid);
    }

    Ok(ValidatedLocationOutcome::Valid(ValidatedLocation {
        location_id: row.location_id,
        file_id: row.file_id,
        path: meta.path.clone(),
        role: row.role,
        start_byte,
        end_byte,
        line,
        col,
        end_line,
        end_col,
    }))
}

fn validate_candidate(
    searcher: &Searcher,
    row: LocationCandidateRow,
    line_indexes: &mut HashMap<i64, Vec<usize>>,
    line_indexes_built: &mut usize,
    line_index_bytes_scanned: &mut usize,
    budget: &mut Option<&mut dyn SearchReadBudget>,
) -> Result<Option<SymbolLocation>, SearchReadBudgetError> {
    match validate_location_candidate(
        searcher,
        row,
        line_indexes,
        line_indexes_built,
        line_index_bytes_scanned,
        None,
        budget,
    )? {
        ValidatedLocationOutcome::Valid(validated) => Ok(Some(SymbolLocation {
            location_id: validated.location_id,
            path: validated.path,
            role: validated.role,
            start_byte: validated.start_byte,
            end_byte: validated.end_byte,
            line: validated.line,
            col: validated.col,
            end_line: validated.end_line,
            end_col: validated.end_col,
        })),
        ValidatedLocationOutcome::Invalid => Ok(None),
        ValidatedLocationOutcome::SourceByteBudgetExceeded => {
            unreachable!("#104 passes no internal line-index byte budget")
        }
    }
}

/// Crate-internal low-level lookup used by the pinned public `Searcher` entry
/// and module work-count tests. Unknown id is an error; a known identity with
/// no readable location returns `NoReadableLocation`. Every candidate row is
/// scoped to the requested identity and validated against the loaded snapshot.
pub(crate) fn query_symbol_location_by_id(
    searcher: &Searcher,
    symbol_id: i64,
    mut budget: Option<&mut dyn SearchReadBudget>,
) -> Result<SymbolLocationResolution, SymbolLocationQueryError> {
    let conn: &Connection = searcher.store().conn();
    let snapshot_id = searcher.snapshot_id().to_string();
    if let Some(active_budget) = budget.as_mut() {
        (*active_budget).check_budget_deadline()?;
    }

    // 1. Prove the identity exists in this snapshot by primary-key lookup.
    let mut identity_stmt = conn
        .prepare(SYMBOL_IDENTITY_BY_ID_SQL)
        .map_err(storage_error)?;
    let identity_row: Option<(i64, String, String, String, String, Option<String>)> = identity_stmt
        .query_row(params![symbol_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .optional()
        .map_err(storage_error)?;
    let symbol_steps = identity_stmt
        .get_status(rusqlite::StatementStatus::VmStep)
        .max(0) as usize;
    drop(identity_stmt);

    let Some((id, name, scheme, kind, lang, container)) = identity_row else {
        return Err(SymbolLocationQueryError::UnknownSymbol {
            snapshot_id,
            symbol_id,
        });
    };
    let identity = SymbolIdentity {
        snapshot_id: snapshot_id.clone(),
        symbol_id: id,
        name,
        scheme,
        kind,
        lang,
        container,
    };

    // 2. Inspect only this identity's location rows (bounded hard cap).
    let requested_limit = MAX_SYMBOL_LOCATION_ROWS.saturating_add(1) as i64;
    let mut location_stmt = conn
        .prepare(SYMBOL_LOCATION_CANDIDATES_SQL)
        .map_err(storage_error)?;
    let mut location_rows_accessed = 0usize;
    let mut invalid_location_rows_skipped = 0usize;
    let mut line_indexes_built = 0usize;
    let mut line_index_bytes_scanned = 0usize;
    let mut line_indexes: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut chosen: Option<SymbolLocation> = None;
    let mut location_limit_exceeded = false;
    {
        let mut rows = location_stmt
            .query(params![symbol_id, requested_limit])
            .map_err(storage_error)?;
        while let Some(row) = rows.next().map_err(storage_error)? {
            if let Some(active_budget) = budget.as_mut() {
                (*active_budget).check_budget_deadline()?;
            }
            if location_rows_accessed == MAX_SYMBOL_LOCATION_ROWS {
                location_limit_exceeded = true;
                break;
            }
            location_rows_accessed += 1;
            let candidate = read_candidate_row(row).map_err(storage_error)?;
            let Some(location) = validate_candidate(
                searcher,
                candidate,
                &mut line_indexes,
                &mut line_indexes_built,
                &mut line_index_bytes_scanned,
                &mut budget,
            )?
            else {
                invalid_location_rows_skipped += 1;
                continue;
            };
            if location.role == "definition" {
                // Rows arrive in ascending location-id order; the first valid
                // definition is the deterministic lowest-id definition.
                chosen = Some(location);
                break;
            }
            let replace = match &chosen {
                None => true,
                Some(current) => {
                    let new_priority = if location.role == "declaration" {
                        1u8
                    } else {
                        2u8
                    };
                    let current_priority = if current.role == "declaration" {
                        1u8
                    } else {
                        2u8
                    };
                    (new_priority, location.location_id) < (current_priority, current.location_id)
                }
            };
            if replace {
                chosen = Some(location);
            }
        }
    }
    let location_steps = location_stmt
        .get_status(rusqlite::StatementStatus::VmStep)
        .max(0) as usize;
    drop(location_stmt);
    if let Some(active_budget) = budget.as_mut() {
        (*active_budget).check_budget_deadline()?;
    }

    if location_limit_exceeded {
        return Err(SymbolLocationQueryError::LocationLimitExceeded {
            snapshot_id,
            symbol_id,
            limit: MAX_SYMBOL_LOCATION_ROWS,
        });
    }
    let work = SymbolLocationWork {
        algorithm: SYMBOL_LOCATION_ALGORITHM,
        symbol_rows_accessed: 1,
        location_rows_accessed,
        invalid_location_rows_skipped,
        line_indexes_built,
        line_index_bytes_scanned,
        sqlite_vm_steps: symbol_steps.saturating_add(location_steps),
    };
    Ok(match chosen {
        Some(location) => SymbolLocationResolution::Located {
            identity,
            location,
            work,
        },
        None => SymbolLocationResolution::NoReadableLocation { identity, work },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{build_index, IndexOptions};
    use crate::store::Store;
    use std::fs;
    use std::path::Path;

    fn plan_details(conn: &Connection, sql: &str, params: &[i64]) -> String {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&explain).unwrap();
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                row.get::<_, String>(3)
            })
            .unwrap();
        rows.map(|row| row.unwrap()).collect::<Vec<_>>().join("; ")
    }

    #[test]
    fn validation_helpers_reject_absolute_traversal_control_and_mid_utf8_offsets() {
        for good in ["a.c", "src/a b.c", "src/中文 空格%目录.c", "a/b/c.c"] {
            assert!(is_safe_repo_relative_path(good), "{good}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../outside.c",
            "src/../outside.c",
            "src//a.c",
            "src/./a.c",
            "src\\a.c",
            "C:/outside.c",
            "src/a\0.c",
            "src/a\n.c",
        ] {
            assert!(!is_safe_repo_relative_path(bad), "{bad:?}");
        }
        let bytes = "é".as_bytes(); // C3 A9
        assert!(is_utf8_boundary(bytes, 0));
        assert!(!is_utf8_boundary(bytes, 1));
        assert!(is_utf8_boundary(bytes, 2));
        assert!(!is_utf8_boundary(bytes, 3));

        // CRLF starts a new line only after '\n'; columns are 1-based byte
        // columns (é is two bytes, never split or converted to UTF-16).
        let text =
            "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";
        let starts = build_line_starts(text.as_bytes());
        let alpha = text.find("int alpha").unwrap();
        assert_eq!(line_col_at(&starts, alpha), (2, 10));
        assert_eq!(line_col_at(&starts, alpha + "int alpha".len()), (2, 19));
        let beta = text.find("int beta").unwrap();
        assert_eq!(line_col_at(&starts, beta), (3, 1));
        assert_eq!(line_col_at(&starts, text.len()), (4, 1));
    }

    #[test]
    fn query_plan_uses_identity_primary_key_and_symbol_location_index_without_scans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.keep().join("symbol-location-plan.sqlite");
        let store = Store::create(&path).unwrap();
        let identity_plan = plan_details(store.conn(), SYMBOL_IDENTITY_BY_ID_SQL, &[1]);
        eprintln!("[symbol-location] identity plan: {identity_plan}");
        assert!(
            identity_plan.contains("SEARCH symbols USING INTEGER PRIMARY KEY"),
            "{identity_plan}"
        );
        assert!(!identity_plan.contains("SCAN"), "{identity_plan}");

        let location_plan = plan_details(store.conn(), SYMBOL_LOCATION_CANDIDATES_SQL, &[1, 4097]);
        eprintln!("[symbol-location] location plan: {location_plan}");
        assert!(
            location_plan.contains("SEARCH l USING INDEX idx_symloc_symbol"),
            "{location_plan}"
        );
        assert!(
            location_plan.contains("SEARCH f USING INTEGER PRIMARY KEY"),
            "{location_plan}"
        );
        assert!(!location_plan.contains("SCAN"), "{location_plan}");
        assert!(
            !location_plan.to_ascii_uppercase().contains("TEMP B-TREE"),
            "{location_plan}"
        );
    }

    fn build_searcher_with_unrelated(
        unrelated: usize,
        target_locations: usize,
    ) -> (tempfile::TempDir, tempfile::TempDir, Searcher, i64) {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let content = "int seed_symbol(void) { return 0; }\n";
        fs::write(root.path().join("seed.c"), content).unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let gen = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        let target_id;
        {
            let mut store = Store::open_rw(&db).unwrap();
            let file_id: i64 = store
                .conn()
                .query_row("SELECT id FROM files WHERE path='seed.c'", [], |r| r.get(0))
                .unwrap();
            // Target identity with valid locations; insert locations first so
            // the target symbol id can be referenced from the location row.
            target_id = store
                .upsert_symbol(
                    "l1",
                    "mass_target",
                    None,
                    "c",
                    "mass_target",
                    "function",
                    None,
                    None,
                    None,
                    None,
                    false,
                    "l1",
                )
                .unwrap();
            for i in 0..target_locations {
                store
                    .insert_symbol_location(
                        target_id,
                        file_id,
                        0,
                        3,
                        1,
                        1,
                        1,
                        4,
                        if i == 0 { "definition" } else { "declaration" },
                    )
                    .unwrap();
            }
            let tx = store.conn();
            tx.execute_batch("BEGIN").unwrap();
            {
                let mut sym_stmt = tx
                    .prepare(
                        "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,origin,confidence)
                         VALUES('l1',?1,NULL,'c',?2,'function',NULL,'l1','heuristic')",
                    )
                    .unwrap();
                let mut loc_stmt = tx
                    .prepare(
                        "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                         VALUES(?1,?2,0,3,1,1,1,4,'definition','l1')",
                    )
                    .unwrap();
                for i in 0..unrelated {
                    let key = format!("unrelated_key_{i:06}");
                    let name = format!("unrelated_{i:06}");
                    sym_stmt.execute(params![key, name]).unwrap();
                    let id = tx.last_insert_rowid();
                    loc_stmt.execute(params![id, file_id]).unwrap();
                }
            }
            tx.execute_batch("COMMIT").unwrap();
        }
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        (root, idx, searcher, target_id)
    }

    #[test]
    fn ten_k_to_hundred_k_unrelated_symbols_and_locations_stay_bounded_with_index_plan() {
        let mut measurements = Vec::new();
        for count in [10_000usize, 100_000usize] {
            let (_root, _idx, searcher, target_id) = build_searcher_with_unrelated(count, 1);
            let pin = searcher.snapshot_id();
            let resolution = searcher.symbol_location_by_id(pin, target_id).unwrap();
            let SymbolLocationResolution::Located {
                identity,
                location,
                work,
            } = resolution
            else {
                panic!("target symbol must be located");
            };
            assert_eq!(identity.snapshot_id, pin);
            assert_eq!(identity.symbol_id, target_id);
            assert_eq!(identity.name, "mass_target");
            assert!(location.location_id > 0);
            assert_eq!(location.path, "seed.c");
            assert_eq!(location.role, "definition");
            assert_eq!(
                (location.start_byte, location.end_byte),
                (0, 3),
                "0-based half-open byte range"
            );
            assert_eq!(
                (
                    location.line,
                    location.col,
                    location.end_line,
                    location.end_col
                ),
                (1, 1, 1, 4),
                "stored 1-based line/byte-column display cache is preserved"
            );
            assert_eq!(work.algorithm, SYMBOL_LOCATION_ALGORITHM);
            assert_eq!(work.symbol_rows_accessed, 1);
            assert_eq!(work.location_rows_accessed, 1);
            assert_eq!(work.invalid_location_rows_skipped, 0);
            assert_eq!(work.line_indexes_built, 1);
            assert_eq!(
                work.line_index_bytes_scanned,
                "int seed_symbol(void) { return 0; }\n".len()
            );
            assert!(work.sqlite_vm_steps > 0);
            let plan = plan_details(
                searcher.store().conn(),
                SYMBOL_LOCATION_CANDIDATES_SQL,
                &[target_id, 4097],
            );
            assert!(plan.contains("idx_symloc_symbol"), "{plan}");
            assert!(!plan.contains("SCAN"), "{plan}");
            assert!(!plan.to_ascii_uppercase().contains("TEMP B-TREE"), "{plan}");
            eprintln!(
                "[symbol-location] rows={count} plan={plan} vm_steps={} accessed={}/{}",
                work.sqlite_vm_steps, work.location_rows_accessed, work.symbol_rows_accessed
            );
            measurements.push((count, work.sqlite_vm_steps));
        }
        let (small_count, small_steps) = measurements[0];
        let (large_count, large_steps) = measurements[1];
        assert_eq!((small_count, large_count), (10_000, 100_000));
        assert!(
            large_steps <= small_steps + 100,
            "10k->100k unrelated symbols/locations must not raise VM steps: {small_steps} -> {large_steps}"
        );
        assert!(large_steps < 2_000, "bounded VM steps: {large_steps}");
    }

    const TEST_CRLF_UTF8: &str =
        "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";

    fn build_minimal_index() -> (tempfile::TempDir, tempfile::TempDir, String, i64) {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("seed.c"),
            "int seed_symbol(void) { return 0; }\n",
        )
        .unwrap();
        fs::write(root.path().join("crlf.c"), TEST_CRLF_UTF8).unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let gen = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        let store = Store::open(&db).unwrap();
        let file_id: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='seed.c'", [], |r| r.get(0))
            .unwrap();
        (root, idx, gen, file_id)
    }

    #[test]
    fn declaration_only_target_is_measured_and_selects_lowest_location_id() {
        let (_root, idx, gen, file_id) = build_minimal_index();
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        let (symbol_id, first_location_id) = {
            let mut store = Store::open_rw(&db).unwrap();
            let symbol_id = store
                .upsert_symbol(
                    "l1",
                    "decl_many",
                    None,
                    "c",
                    "decl_many",
                    "function",
                    None,
                    None,
                    None,
                    None,
                    false,
                    "l1",
                )
                .unwrap();
            let mut first = None;
            for _ in 0..30 {
                store
                    .insert_symbol_location(symbol_id, file_id, 0, 3, 1, 1, 1, 4, "declaration")
                    .unwrap();
                if first.is_none() {
                    first = Some(store.conn().last_insert_rowid());
                }
            }
            (symbol_id, first.unwrap())
        };
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        let pin = searcher.snapshot_id();
        let SymbolLocationResolution::Located { location, work, .. } =
            searcher.symbol_location_by_id(pin, symbol_id).unwrap()
        else {
            panic!("expected declaration fallback");
        };
        assert_eq!(location.role, "declaration");
        assert_eq!(location.location_id, first_location_id);
        assert_eq!(work.algorithm, SYMBOL_LOCATION_ALGORITHM);
        assert_eq!(work.symbol_rows_accessed, 1);
        assert_eq!(work.location_rows_accessed, 30);
        assert_eq!(work.invalid_location_rows_skipped, 0);
        assert_eq!(
            work.line_indexes_built, 1,
            "30 same-file locations must reuse one line-start index"
        );
        assert_eq!(
            work.line_index_bytes_scanned,
            "int seed_symbol(void) { return 0; }\n".len()
        );
        assert!(work.sqlite_vm_steps > 0);
    }

    #[test]
    fn symbol_location_budget_admission_charge_cache_and_deadline_checks() {
        let (_root, idx, gen, file_id) = build_minimal_index();
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        let seed_len = "int seed_symbol(void) { return 0; }\n".len() as u64;
        let (multi_id, cheap_noread_id) = {
            let mut store = Store::open_rw(&db).unwrap();
            let add = |store: &mut Store, key: &str| {
                store
                    .upsert_symbol(
                        "l1", key, None, "c", key, "function", None, None, None, None, false, "l1",
                    )
                    .unwrap()
            };
            let multi_id = add(&mut store, "budget_multi");
            // First candidate passes all cheap checks, scans/built the line
            // index, then fails coordinate comparison; second candidate reuses
            // the same item's cached line index.
            store
                .insert_symbol_location(multi_id, file_id, 0, 3, 99, 1, 99, 4, "declaration")
                .unwrap();
            store
                .insert_symbol_location(multi_id, file_id, 0, 3, 1, 1, 1, 4, "declaration")
                .unwrap();
            let cheap_noread_id = add(&mut store, "budget_cheap_noread");
            // Empty role is rejected before any content bytes are touched.
            store
                .insert_symbol_location(cheap_noread_id, file_id, 0, 3, 1, 1, 1, 4, "")
                .unwrap();
            (multi_id, cheap_noread_id)
        };
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        let pin = searcher.snapshot_id();

        #[derive(Default)]
        struct SpyBudget {
            before: Vec<u64>,
            after: Vec<u64>,
            deadline_checks: usize,
            reject_before: Option<usize>,
            reject_after: Option<usize>,
            reject_deadline_at: Option<usize>,
        }
        impl SearchReadBudget for SpyBudget {
            fn before_content_read(
                &mut self,
                content_length: u64,
            ) -> Result<(), SearchReadBudgetError> {
                let index = self.before.len();
                self.before.push(content_length);
                if self.reject_before == Some(index) {
                    Err(SearchReadBudgetError::WorkLimit {
                        used: self.after.iter().sum(),
                    })
                } else {
                    Ok(())
                }
            }
            fn after_content_read(
                &mut self,
                actual_bytes: u64,
            ) -> Result<(), SearchReadBudgetError> {
                let index = self.after.len();
                self.after.push(actual_bytes);
                if self.reject_after == Some(index) {
                    Err(SearchReadBudgetError::DeadlineExceeded)
                } else {
                    Ok(())
                }
            }
            fn check_budget_deadline(&mut self) -> Result<(), SearchReadBudgetError> {
                self.deadline_checks += 1;
                if self.reject_deadline_at == Some(self.deadline_checks) {
                    Err(SearchReadBudgetError::DeadlineExceeded)
                } else {
                    Ok(())
                }
            }
        }

        // Successful lookup with two candidates on the same file: the shared
        // budget sees exactly one pre-read admission and one actual scan
        // charge (cache reuse inside the item does not double-charge).
        let mut spy = SpyBudget::default();
        let resolution = searcher
            .symbol_location_by_id_with_budget(pin, multi_id, Some(&mut spy))
            .unwrap();
        let SymbolLocationResolution::Located { location, work, .. } = resolution else {
            panic!("expected located resolution");
        };
        assert_eq!(location.role, "declaration");
        assert_eq!(work.location_rows_accessed, 2);
        assert_eq!(work.invalid_location_rows_skipped, 1);
        assert_eq!(work.line_indexes_built, 1);
        assert_eq!(work.line_index_bytes_scanned as u64, seed_len);
        assert_eq!(spy.before, vec![seed_len]);
        assert_eq!(spy.after, vec![seed_len]);
        assert!(spy.deadline_checks >= 3, "{}", spy.deadline_checks);
        // No-hook public path remains unchanged.
        assert_eq!(
            searcher.symbol_location_by_id(pin, multi_id).unwrap(),
            SymbolLocationResolution::Located {
                identity: match searcher.symbol_location_by_id(pin, multi_id).unwrap() {
                    SymbolLocationResolution::Located { identity, .. } => identity,
                    other => panic!("unexpected {other:?}"),
                },
                location,
                work,
            }
        );

        // Pre-read admission rejection: no scan starts and no bytes are
        // charged (after_content_read is never called).
        let mut spy = SpyBudget {
            reject_before: Some(0),
            ..Default::default()
        };
        let err = searcher
            .symbol_location_by_id_with_budget(pin, multi_id, Some(&mut spy))
            .unwrap_err();
        assert_eq!(
            err,
            SymbolLocationQueryError::Budget(SearchReadBudgetError::WorkLimit { used: 0 })
        );
        assert_eq!(spy.before, vec![seed_len]);
        assert!(spy.after.is_empty());

        // Post-read deadline rejection still records the real scan/charge.
        let mut spy = SpyBudget {
            reject_after: Some(0),
            ..Default::default()
        };
        let err = searcher
            .symbol_location_by_id_with_budget(pin, multi_id, Some(&mut spy))
            .unwrap_err();
        assert_eq!(
            err,
            SymbolLocationQueryError::Budget(SearchReadBudgetError::DeadlineExceeded)
        );
        assert_eq!(spy.before, vec![seed_len]);
        assert_eq!(spy.after, vec![seed_len]);

        // Deadline expires between candidate rows after the first scan: no
        // second candidate scan/admission occurs.
        let mut spy = SpyBudget {
            reject_deadline_at: Some(3),
            ..Default::default()
        };
        let err = searcher
            .symbol_location_by_id_with_budget(pin, multi_id, Some(&mut spy))
            .unwrap_err();
        assert_eq!(
            err,
            SymbolLocationQueryError::Budget(SearchReadBudgetError::DeadlineExceeded)
        );
        assert_eq!(spy.deadline_checks, 3);
        assert_eq!(spy.before, vec![seed_len]);
        assert_eq!(spy.after, vec![seed_len]);

        // Unknown identity and cheap pre-scan no-readable candidate perform no
        // content read/charge at all.
        let mut spy = SpyBudget::default();
        let err = searcher
            .symbol_location_by_id_with_budget(pin, i64::MAX, Some(&mut spy))
            .unwrap_err();
        assert!(matches!(
            err,
            SymbolLocationQueryError::UnknownSymbol { .. }
        ));
        assert!(spy.before.is_empty() && spy.after.is_empty());

        let mut spy = SpyBudget::default();
        let resolution = searcher
            .symbol_location_by_id_with_budget(pin, cheap_noread_id, Some(&mut spy))
            .unwrap();
        let SymbolLocationResolution::NoReadableLocation { work, .. } = resolution else {
            panic!("expected no_readable_location");
        };
        assert_eq!(work.line_indexes_built, 0);
        assert_eq!(work.line_index_bytes_scanned, 0);
        assert!(spy.before.is_empty() && spy.after.is_empty());
    }

    #[test]
    fn searcher_from_snapshot_requires_store_generation_binding() {
        use crate::search::{load_generation, SearcherBindingError};
        let (root, idx, gen_a, _original_file_id) = build_minimal_index();
        // Publish a second real generation B.
        fs::write(
            root.path().join("seed.c"),
            "int seed_symbol(void) { return 1; }\n",
        )
        .unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(gen_a, gen_b);
        // A snapshot + B store is typed rejected at construction.
        let snapshot_a = load_generation(idx.path(), &gen_a).unwrap();
        let store_b = Store::open(
            &idx.path()
                .join("generations")
                .join(&gen_b)
                .join("index.sqlite"),
        )
        .unwrap();
        match Searcher::from_snapshot(snapshot_a, store_b) {
            Err(SearcherBindingError::StorePathMismatch {
                snapshot_path,
                store_path,
            }) => {
                let expected_a = fs::canonicalize(
                    idx.path()
                        .join("generations")
                        .join(&gen_a)
                        .join("index.sqlite"),
                )
                .unwrap();
                let expected_b = fs::canonicalize(
                    idx.path()
                        .join("generations")
                        .join(&gen_b)
                        .join("index.sqlite"),
                )
                .unwrap();
                assert_eq!(snapshot_path, expected_a.display().to_string());
                assert_eq!(store_path, expected_b.display().to_string());
            }
            Ok(_) => panic!("A snapshot + B store must be typed rejected"),
            Err(other) => panic!("unexpected binding error: {other:?}"),
        }
        // Same database file opened through an independent read connection
        // (including a non-normalized path spelling) is accepted.
        let snapshot_a2 = load_generation(idx.path(), &gen_a).unwrap();
        let non_normalized = idx
            .path()
            .join("generations")
            .join(&gen_a)
            .join(".")
            .join("index.sqlite");
        let store_a2 = Store::open(&non_normalized).unwrap();
        let same_gen = Searcher::from_snapshot(snapshot_a2, store_a2).unwrap();
        assert_eq!(same_gen.snapshot_id(), gen_a);
        // Same database file without meta.generation is rejected typed.
        let db_a = idx
            .path()
            .join("generations")
            .join(&gen_a)
            .join("index.sqlite");
        {
            let rw = Store::open_rw(&db_a).unwrap();
            rw.conn()
                .execute("DELETE FROM meta WHERE key='generation'", [])
                .unwrap();
        }
        let snapshot_a3 = load_generation(idx.path(), &gen_a).unwrap();
        let unbound = Store::open(&db_a).unwrap();
        match Searcher::from_snapshot(snapshot_a3, unbound) {
            Err(SearcherBindingError::MissingStoreGeneration { snapshot_id }) => {
                assert_eq!(snapshot_id, gen_a);
            }
            Ok(_) => panic!("unbound store must be typed rejected"),
            Err(other) => panic!("unexpected unbound binding error: {other:?}"),
        }
    }

    #[test]
    fn crlf_multibyte_line_col_mismatch_is_skipped_and_line_index_reused() {
        let (_root, idx, gen, _seed_file_id) = build_minimal_index();
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        let file_id = {
            let store = Store::open(&db).unwrap();
            store
                .conn()
                .query_row("SELECT id FROM files WHERE path='crlf.c'", [], |r| r.get(0))
                .unwrap()
        };
        let alpha = TEST_CRLF_UTF8.find("int alpha").unwrap() as u32;
        let beta = TEST_CRLF_UTF8.find("int beta").unwrap() as u32;
        let (valid_def, fallback_decl, utf16_bad) = {
            let mut store = Store::open_rw(&db).unwrap();
            let add = |store: &mut Store, key: &str| {
                store
                    .upsert_symbol(
                        "l1", key, None, "c", key, "function", None, None, None, None, false, "l1",
                    )
                    .unwrap()
            };
            let valid_def = add(&mut store, "p2_valid_def");
            store
                .insert_symbol_location(
                    valid_def,
                    file_id,
                    alpha,
                    alpha + 3,
                    2,
                    10,
                    2,
                    13,
                    "definition",
                )
                .unwrap();
            let fallback_decl = add(&mut store, "p2_fallback_decl");
            store
                .insert_symbol_location(
                    fallback_decl,
                    file_id,
                    beta,
                    beta + 3,
                    100,
                    1,
                    100,
                    4,
                    "definition",
                )
                .unwrap();
            store
                .insert_symbol_location(
                    fallback_decl,
                    file_id,
                    alpha,
                    alpha + 3,
                    2,
                    10,
                    2,
                    13,
                    "declaration",
                )
                .unwrap();
            let utf16_bad = add(&mut store, "p2_utf16_bad");
            store
                .insert_symbol_location(
                    utf16_bad,
                    file_id,
                    alpha,
                    alpha + 3,
                    2,
                    9,
                    2,
                    12,
                    "definition",
                )
                .unwrap();
            store
                .insert_symbol_location(
                    utf16_bad,
                    file_id,
                    beta,
                    beta + 3,
                    3,
                    1,
                    3,
                    4,
                    "declaration",
                )
                .unwrap();
            (valid_def, fallback_decl, utf16_bad)
        };
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        let pin = searcher.snapshot_id();
        match searcher.symbol_location_by_id(pin, valid_def).unwrap() {
            SymbolLocationResolution::Located { location, work, .. } => {
                assert_eq!(location.role, "definition");
                assert_eq!((location.line, location.col), (2, 10));
                assert_eq!((location.start_byte, location.end_byte), (alpha, alpha + 3));
                assert_eq!(work.line_indexes_built, 1);
                assert_eq!(work.line_index_bytes_scanned, TEST_CRLF_UTF8.len());
            }
            other => panic!("expected valid CRLF definition: {other:?}"),
        }
        for (symbol_id, expected_line, expected_col) in
            [(fallback_decl, 2u32, 10u32), (utf16_bad, 3u32, 1u32)]
        {
            match searcher.symbol_location_by_id(pin, symbol_id).unwrap() {
                SymbolLocationResolution::Located { location, work, .. } => {
                    assert_eq!(location.role, "declaration");
                    assert_eq!((location.line, location.col), (expected_line, expected_col));
                    assert_eq!(work.location_rows_accessed, 2);
                    assert_eq!(work.invalid_location_rows_skipped, 1);
                    assert_eq!(work.line_indexes_built, 1);
                    assert_eq!(work.line_index_bytes_scanned, TEST_CRLF_UTF8.len());
                }
                other => panic!("expected declaration fallback for {symbol_id}: {other:?}"),
            }
        }
    }

    #[test]
    fn location_scan_fails_closed_above_hard_cap() {
        let (_root, idx, gen, file_id) = build_minimal_index();
        let db = idx
            .path()
            .join("generations")
            .join(&gen)
            .join("index.sqlite");
        let symbol_id = {
            let mut store = Store::open_rw(&db).unwrap();
            let symbol_id = store
                .upsert_symbol(
                    "l1",
                    "too_many_locations",
                    None,
                    "c",
                    "too_many_locations",
                    "function",
                    None,
                    None,
                    None,
                    None,
                    false,
                    "l1",
                )
                .unwrap();
            let conn = store.conn();
            conn.execute_batch("BEGIN").unwrap();
            {
                let mut stmt = conn
                    .prepare(
                        "INSERT INTO symbol_locations
                         (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                         VALUES(?1,?2,0,3,1,1,1,4,'declaration','l1')",
                    )
                    .unwrap();
                for _ in 0..=MAX_SYMBOL_LOCATION_ROWS {
                    stmt.execute(params![symbol_id, file_id]).unwrap();
                }
            }
            conn.execute_batch("COMMIT").unwrap();
            symbol_id
        };
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        let pin = searcher.snapshot_id();
        match searcher.symbol_location_by_id(pin, symbol_id) {
            Err(SymbolLocationQueryError::LocationLimitExceeded {
                snapshot_id,
                symbol_id: got,
                limit,
            }) => {
                assert_eq!(snapshot_id, pin);
                assert_eq!(got, symbol_id);
                assert_eq!(limit, MAX_SYMBOL_LOCATION_ROWS);
            }
            other => panic!("expected typed LocationLimitExceeded, got {other:?}"),
        }
    }
}
