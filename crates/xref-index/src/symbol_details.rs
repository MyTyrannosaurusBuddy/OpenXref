//! Fixed-snapshot selected symbol details with bounded multi-location evidence
//! (#284).
//!
//! This module is library-only. The public entry points are the pinned
//! [`crate::search::Searcher::symbol_details`] and
//! [`crate::search::Searcher::symbol_details_with_budget`] methods; the
//! low-level evaluator stays crate-private so external callers cannot bypass
//! the explicit snapshot pin, options validation or bounded SQLite reads.
//!
//! The symbol metadata comes only from the exact `symbols.id` primary-key
//! row. Its `origin`, `confidence`, `is_local` and `internal_linkage` fields
//! are persisted row metadata and are not claimed to be every producer's
//! signature or any particular location's origin. Locations come only from
//! this symbol's `symbol_locations` rows in ascending `location_id` order,
//! bounded in SQL with `LIMIT location_limit + 1`; there is no origin filter,
//! no unbounded materialization, no cursor/session/auto-pagination and no
//! live-worktree or other-snapshot fallback. Every returned location row
//! reuses the #104 frozen-content/file-ownership/UTF-8-boundary/coordinate
//! validation and per-file line-index cache. Unread or invalid rows are
//! reported via `partial`, invalid/unread counts and status rather than being
//! silently claimed as a complete list with no definition.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::search::{SearchReadBudget, SearchReadBudgetError, Searcher};
use crate::symbol_location::{
    validate_location_candidate, LocationCandidateRow, ValidatedLocationOutcome,
};

/// Default bounded location row limit (#284).
pub const DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT: usize = 20;
/// Hard cap for the bounded location row limit.
pub const MAX_SYMBOL_DETAILS_LOCATION_LIMIT: usize = 100;
/// Default compact core JSON output byte budget (256 KiB).
pub const DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES: usize = MAX_SYMBOL_DETAILS_OUTPUT_BYTES;
/// Hard cap on the compact core JSON output byte budget (256 KiB).
pub const MAX_SYMBOL_DETAILS_OUTPUT_BYTES: usize = 256 * 1024;
/// Default pinned-content bytes scanned for per-file line-index construction.
pub const DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES: u64 = 8 * 1024 * 1024;
/// Hard cap on pinned-content bytes scanned for per-file line-index construction.
pub const MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES: u64 = 64 * 1024 * 1024;

/// Explicit budgets for one fixed-snapshot symbol details request.
///
/// `Default` uses 20 location rows, the 256 KiB compact-output cap and the
/// 8 MiB line-index/source scan cap. Values are validated, never clamped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolDetailsOptions {
    /// Maximum raw `symbol_locations` rows inspected (1..=100); the SQL
    /// query requests `location_limit + 1` rows to detect unread tails.
    pub location_limit: usize,
    /// Maximum compact core JSON UTF-8 byte length (1..=256 KiB).
    pub max_output_bytes: usize,
    /// Maximum cumulative pinned file bytes scanned to build per-file
    /// line-start indexes during this call (1..=64 MiB). Files are charged
    /// once per distinct file id; cached indexes are reused.
    pub max_source_read_bytes: u64,
}

impl Default for SymbolDetailsOptions {
    fn default() -> Self {
        Self {
            location_limit: DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT,
            max_output_bytes: DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES,
            max_source_read_bytes: DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
        }
    }
}

/// One validated raw location row for the selected symbol.
///
/// `start_byte`/`end_byte` are the stored 0-based UTF-8 byte offsets,
/// half-open `[start_byte, end_byte)`, into the pinned snapshot file content.
/// `line`/`col`/`end_line`/`end_col` are the stored raw display-cache values:
/// **1-based line and 1-based byte column** (never UTF-16 and never rewritten
/// to 0-based). `role`, `origin` and `confidence` are the exact stored raw
/// values (definition/declaration are preserved separately, other roles keep
/// their raw spelling). `file_id` is the validated snapshot file row id and
/// `path` is its normalized snapshot-relative path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDetailsLocation {
    pub location_id: i64,
    pub file_id: i64,
    pub path: String,
    pub role: String,
    pub origin: String,
    pub confidence: String,
    pub start_byte: u32,
    pub end_byte: u32,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// Explicit status of the bounded location list. This distinguishes a known
/// handle with zero stored location rows from one whose candidate rows existed
/// but none were returned (invalid/unreadable budgeted rows are detailed by
/// `partial` and `work`, and this status never claims a complete absence of
/// definitions outside the returned bounded list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolLocationsStatus {
    /// The SQL probe returned no rows for this symbol in this snapshot.
    NoStoredLocations,
    /// Candidate rows existed (or the query stopped on one), but no readable
    /// location was returned; see `partial` / `work` for invalid/budget rows.
    NoReadableLocation,
    /// At least one validated location is present in `locations` (the list
    /// may still be partial according to `partial`).
    Located,
}

impl SymbolLocationsStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoStoredLocations => "no_stored_locations",
            Self::NoReadableLocation => "no_readable_location",
            Self::Located => "located",
        }
    }
}

/// Why a bounded symbol details result is partial. Budget and invalid-row
/// reasons are never conflated with a complete empty location list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolDetailsPartialReason {
    /// `location_limit + 1` lookahead proved at least one more raw row exists
    /// beyond the inspected `location_limit` rows; the tail total is unknown.
    LocationLimit,
    /// A valid location could not fit the compact output byte budget; raw
    /// evidence is omitted whole rather than truncated.
    OutputByteBudget,
    /// A new per-file line-index scan would exceed the pinned source byte
    /// budget; the row is not counted as invalid and target bytes are untouched.
    SourceReadBudget,
    /// All raw rows within the inspected window were read, but at least one
    /// was invalid/unreadable (counted in `invalid_location_rows_skipped`).
    InvalidLocationRows,
}

impl SymbolDetailsPartialReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocationLimit => "location_limit",
            Self::OutputByteBudget => "output_byte_budget",
            Self::SourceReadBudget => "source_read_budget",
            Self::InvalidLocationRows => "invalid_location_rows",
        }
    }
}

/// Explicit partial status with the counts needed to distinguish unread rows,
/// invalid rows and budget-stopped rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolDetailsPartial {
    pub reason: SymbolDetailsPartialReason,
    pub location_rows_accessed: usize,
    pub invalid_location_rows_skipped: usize,
    pub locations_returned: usize,
    /// True only when the `location_limit + 1` lookahead row was observed;
    /// at least one more raw row exists but its total is intentionally unknown
    /// (no unbounded COUNT scan).
    pub has_more_location_rows: bool,
}

/// Honest measured work counts for one bounded symbol details request.
///
/// * `symbol_rows_accessed` - primary-key symbol row probes (1 on success).
/// * `location_rows_accessed` - candidate location rows whose columns were
///   inspected and validated/rejected (<= `location_limit`).
/// * `candidate_rows_read` - SQL rows fetched from the bounded
///   `LIMIT location_limit + 1` query, including the one K+1 lookahead row
///   when observed. It is `location_rows_accessed + has_more_location_rows`.
/// * `invalid_location_rows_skipped` - inspected rows rejected by
///   ownership/path/UTF-8/coordinate validation.
/// * `locations_returned` - validated rows included in the result.
/// * `has_more_location_rows` - K+1 lookahead observed (at least one unread
///   raw row exists; total unknown).
/// * `line_indexes_built` / `line_index_bytes_scanned` - per-file line-start
///   indexes actually built and pinned file bytes actually scanned; same-file
///   rows reuse one index and distinct files are charged separately.
/// * `sqlite_vm_steps` - measured SQLite VM steps for the symbol PK statement
///   and the bounded location statement (no other SQL is executed).
/// * `output_bytes` - exact compact core JSON UTF-8 bytes (same as result).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SymbolDetailsWork {
    pub algorithm: &'static str,
    pub symbol_rows_accessed: usize,
    pub location_rows_accessed: usize,
    pub candidate_rows_read: usize,
    pub invalid_location_rows_skipped: usize,
    pub locations_returned: usize,
    pub has_more_location_rows: bool,
    pub line_indexes_built: usize,
    pub line_index_bytes_scanned: usize,
    pub sqlite_vm_steps: usize,
    pub output_bytes: usize,
}

/// Bounded fixed-snapshot details for one selected symbol plus a bounded
/// deterministic list of its validated raw locations.
///
/// The metadata fields are the exact persisted values of this snapshot's
/// `symbols` row selected by primary key. They are row metadata: for example
/// `origin`/`confidence` are not a per-location attribution and `signature`
/// is null when the row did not persist one (never synthesized from a name or
/// source text). `locations` is ordered by ascending raw `location_id` and is
/// not filtered by origin. `partial`/`work` expose any truncation/invalidity;
/// there is no cursor, session or automatic pagination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDetails {
    pub snapshot_id: String,
    pub symbol_id: i64,
    pub scheme: String,
    pub key: String,
    pub raw_symbol: Option<String>,
    pub lang: String,
    pub name: String,
    pub kind: String,
    pub container: Option<String>,
    pub signature: Option<String>,
    pub params: Option<String>,
    pub scope: Option<String>,
    pub origin: String,
    pub confidence: String,
    pub is_local: bool,
    pub internal_linkage: bool,
    pub locations: Vec<SymbolDetailsLocation>,
    pub locations_status: SymbolLocationsStatus,
    pub partial: Option<SymbolDetailsPartial>,
    pub work: SymbolDetailsWork,
    /// Exact compact core JSON UTF-8 byte length for the fields
    /// `snapshot_id, symbol_id, scheme, key, raw_symbol, lang, name, kind,
    /// container, signature, params, scope, origin, confidence, is_local,
    /// internal_linkage, locations` (diagnostics/echo options excluded).
    pub output_bytes: usize,
    pub location_limit: usize,
    pub max_output_bytes: usize,
    pub max_source_read_bytes: u64,
}

/// Typed errors for the bounded fixed-snapshot symbol details lookup.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SymbolDetailsQueryError {
    #[error("symbol details snapshot pin {requested:?} does not match loaded snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("symbol {symbol_id} does not exist in snapshot {snapshot_id:?}")]
    UnknownSymbol { snapshot_id: String, symbol_id: i64 },
    #[error("symbol details location limit {value} must be between 1 and {max}")]
    InvalidLocationLimit { value: usize, max: usize },
    #[error("symbol details output byte budget {value} must be between 1 and {max}")]
    InvalidMaxOutputBytes { value: usize, max: usize },
    #[error("symbol details source read byte budget {value} must be between 1 and {max}")]
    InvalidMaxSourceReadBytes { value: u64, max: u64 },
    #[error(
        "symbol details output byte budget {limit} is smaller than the required metadata projection {required_bytes} bytes"
    )]
    OutputByteBudgetTooSmall { required_bytes: usize, limit: usize },
    #[error("symbol details storage error: {message}")]
    Storage { message: String },
    /// Shared caller-supplied read-budget admission/deadline failure.
    #[error(transparent)]
    Budget(#[from] SearchReadBudgetError),
}

const SYMBOL_DETAILS_ALGORITHM: &str = "sqlite_symbol_details_locations_index";

/// Exact symbol row read by primary key; all meaningful persisted schema
/// columns are selected, never name/alias/other-snapshot guesses.
pub(crate) const SYMBOL_DETAILS_BY_ID_SQL: &str = "\
SELECT id, scheme, key, raw_symbol, lang, name, kind, container,
       signature, params, scope, origin, confidence, is_local, internal_linkage
FROM symbols WHERE id = ?1";

/// Bounded same-pin location list for this exact symbol: `idx_symloc_symbol`
/// supplies ascending `location_id` order and `LIMIT` bounds the row scan;
/// `files` is a primary-key lookup. Origin/confidence are selected verbatim
/// and no origin/role filter is applied.
pub(crate) const SYMBOL_DETAILS_LOCATIONS_SQL: &str = "\
SELECT l.id, l.file_id, l.role, l.start_byte, l.end_byte,
       l.line, l.col, l.end_line, l.end_col, l.origin, l.confidence,
       f.path, f.hash, f.size, f.content_pack
FROM symbol_locations l
LEFT JOIN files f ON f.id = l.file_id
WHERE l.symbol_id = ?1
ORDER BY l.id ASC
LIMIT ?2";

#[derive(Serialize)]
struct ProjectedBase<'a> {
    snapshot_id: &'a str,
    symbol_id: i64,
    scheme: &'a str,
    key: &'a str,
    raw_symbol: Option<&'a str>,
    lang: &'a str,
    name: &'a str,
    kind: &'a str,
    container: Option<&'a str>,
    signature: Option<&'a str>,
    params: Option<&'a str>,
    scope: Option<&'a str>,
    origin: &'a str,
    confidence: &'a str,
    is_local: bool,
    internal_linkage: bool,
}

#[derive(Serialize)]
struct ProjectedLocation<'a> {
    location_id: i64,
    file_id: i64,
    path: &'a str,
    role: &'a str,
    origin: &'a str,
    confidence: &'a str,
    start_byte: u32,
    end_byte: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

fn storage_error(error: rusqlite::Error) -> SymbolDetailsQueryError {
    SymbolDetailsQueryError::Storage {
        message: error.to_string(),
    }
}

fn validate_options(options: SymbolDetailsOptions) -> Result<(), SymbolDetailsQueryError> {
    if options.location_limit == 0 || options.location_limit > MAX_SYMBOL_DETAILS_LOCATION_LIMIT {
        return Err(SymbolDetailsQueryError::InvalidLocationLimit {
            value: options.location_limit,
            max: MAX_SYMBOL_DETAILS_LOCATION_LIMIT,
        });
    }
    if options.max_output_bytes == 0 || options.max_output_bytes > MAX_SYMBOL_DETAILS_OUTPUT_BYTES {
        return Err(SymbolDetailsQueryError::InvalidMaxOutputBytes {
            value: options.max_output_bytes,
            max: MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
        });
    }
    if options.max_source_read_bytes == 0
        || options.max_source_read_bytes > MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES
    {
        return Err(SymbolDetailsQueryError::InvalidMaxSourceReadBytes {
            value: options.max_source_read_bytes,
            max: MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
        });
    }
    Ok(())
}

fn base_projection_bytes(details: &SymbolDetails) -> usize {
    serde_json::to_vec(&ProjectedBase {
        snapshot_id: &details.snapshot_id,
        symbol_id: details.symbol_id,
        scheme: &details.scheme,
        key: &details.key,
        raw_symbol: details.raw_symbol.as_deref(),
        lang: &details.lang,
        name: &details.name,
        kind: &details.kind,
        container: details.container.as_deref(),
        signature: details.signature.as_deref(),
        params: details.params.as_deref(),
        scope: details.scope.as_deref(),
        origin: &details.origin,
        confidence: &details.confidence,
        is_local: details.is_local,
        internal_linkage: details.internal_linkage,
    })
    .expect("serialize symbol details projection")
    .len()
}

fn location_projection_bytes(location: &SymbolDetailsLocation) -> usize {
    serde_json::to_vec(&ProjectedLocation {
        location_id: location.location_id,
        file_id: location.file_id,
        path: &location.path,
        role: &location.role,
        origin: &location.origin,
        confidence: &location.confidence,
        start_byte: location.start_byte,
        end_byte: location.end_byte,
        line: location.line,
        col: location.col,
        end_line: location.end_line,
        end_col: location.end_col,
    })
    .expect("serialize symbol details location projection")
    .len()
}

/// Exact compact JSON length of `{<base fields>,"locations":[<locations>]}`.
fn compact_projection_bytes(
    base_json_bytes: usize,
    location_json_sum: usize,
    location_count: usize,
) -> usize {
    // ProjectedBase serializes to `{...}`: replace its final `}` with
    // `,"locations":[...]}`.
    const LOCATIONS_PREFIX: &str = ",\"locations\":[";
    const LOCATIONS_SUFFIX: &str = "]}";
    base_json_bytes
        .saturating_sub(1)
        .saturating_add(LOCATIONS_PREFIX.len())
        .saturating_add(location_json_sum)
        .saturating_add(location_count.saturating_sub(1))
        .saturating_add(LOCATIONS_SUFFIX.len())
}

/// True only for row-local value decoding failures after SQLite has
/// successfully fetched a row. Statement/`rows.next()` failures stay global
/// typed `Storage`; symbol metadata decoding also stays `Storage`.
fn is_row_local_location_decode_error(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::InvalidColumnType(..)
            | rusqlite::Error::FromSqlConversionFailure(..)
            | rusqlite::Error::IntegralValueOutOfRange(..)
            | rusqlite::Error::Utf8Error(..)
    )
}

fn read_details_location_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<(LocationCandidateRow, String, String)> {
    Ok((
        LocationCandidateRow {
            location_id: row.get(0)?,
            file_id: row.get(1)?,
            role: row.get(2)?,
            start_byte: row.get(3)?,
            end_byte: row.get(4)?,
            line: row.get(5)?,
            col: row.get(6)?,
            end_line: row.get(7)?,
            end_col: row.get(8)?,
            db_path: row.get(11)?,
            db_hash: row.get(12)?,
            db_size: row.get(13)?,
            db_content_pack: row.get(14)?,
        },
        row.get(9)?,
        row.get(10)?,
    ))
}

struct SymbolRow {
    id: i64,
    scheme: String,
    key: String,
    raw_symbol: Option<String>,
    lang: String,
    name: String,
    kind: String,
    container: Option<String>,
    signature: Option<String>,
    params: Option<String>,
    scope: Option<String>,
    origin: String,
    confidence: String,
    is_local: bool,
    internal_linkage: bool,
}

fn read_symbol_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolRow> {
    Ok(SymbolRow {
        id: row.get(0)?,
        scheme: row.get(1)?,
        key: row.get(2)?,
        raw_symbol: row.get(3)?,
        lang: row.get(4)?,
        name: row.get(5)?,
        kind: row.get(6)?,
        container: row.get(7)?,
        signature: row.get(8)?,
        params: row.get(9)?,
        scope: row.get(10)?,
        origin: row.get(11)?,
        confidence: row.get(12)?,
        is_local: row.get::<_, i64>(13)? != 0,
        internal_linkage: row.get::<_, i64>(14)? != 0,
    })
}

/// Crate-private evaluator called only after the pinned `Searcher` method has
/// verified `snapshot_id == loaded snapshot`.
pub(crate) fn query_symbol_details(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
    options: SymbolDetailsOptions,
    mut budget: Option<&mut dyn SearchReadBudget>,
) -> Result<SymbolDetails, SymbolDetailsQueryError> {
    validate_options(options)?;
    if let Some(active_budget) = budget.as_mut() {
        active_budget
            .check_budget_deadline()
            .map_err(SymbolDetailsQueryError::Budget)?;
    }

    let conn: &Connection = searcher.store().conn();

    let mut symbol_stmt = conn
        .prepare(SYMBOL_DETAILS_BY_ID_SQL)
        .map_err(storage_error)?;
    let symbol_row: Option<SymbolRow> = symbol_stmt
        .query_row(params![symbol_id], read_symbol_row)
        .optional()
        .map_err(storage_error)?;
    let symbol_vm_steps = symbol_stmt
        .get_status(rusqlite::StatementStatus::VmStep)
        .max(0) as usize;
    drop(symbol_stmt);

    let Some(symbol) = symbol_row else {
        return Err(SymbolDetailsQueryError::UnknownSymbol {
            snapshot_id: snapshot_id.to_string(),
            symbol_id,
        });
    };
    debug_assert_eq!(symbol.id, symbol_id);

    let mut details = SymbolDetails {
        snapshot_id: snapshot_id.to_string(),
        symbol_id,
        scheme: symbol.scheme,
        key: symbol.key,
        raw_symbol: symbol.raw_symbol,
        lang: symbol.lang,
        name: symbol.name,
        kind: symbol.kind,
        container: symbol.container,
        signature: symbol.signature,
        params: symbol.params,
        scope: symbol.scope,
        origin: symbol.origin,
        confidence: symbol.confidence,
        is_local: symbol.is_local,
        internal_linkage: symbol.internal_linkage,
        locations: Vec::new(),
        locations_status: SymbolLocationsStatus::NoStoredLocations,
        partial: None,
        work: SymbolDetailsWork {
            algorithm: SYMBOL_DETAILS_ALGORITHM,
            symbol_rows_accessed: 1,
            ..Default::default()
        },
        output_bytes: 0,
        location_limit: options.location_limit,
        max_output_bytes: options.max_output_bytes,
        max_source_read_bytes: options.max_source_read_bytes,
    };
    let base_json_bytes = base_projection_bytes(&details);
    let metadata_bytes = compact_projection_bytes(base_json_bytes, 0, 0);
    if metadata_bytes > options.max_output_bytes {
        return Err(SymbolDetailsQueryError::OutputByteBudgetTooSmall {
            required_bytes: metadata_bytes,
            limit: options.max_output_bytes,
        });
    }

    let mut location_stmt = conn
        .prepare(SYMBOL_DETAILS_LOCATIONS_SQL)
        .map_err(storage_error)?;
    let fetch_limit = options
        .location_limit
        .saturating_add(1)
        .min(i64::MAX as usize) as i64;
    let mut location_rows_accessed = 0usize;
    let mut invalid_location_rows_skipped = 0usize;
    let mut has_more_location_rows = false;
    let mut line_indexes: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut line_indexes_built = 0usize;
    let mut line_index_bytes_scanned = 0usize;
    let mut location_json_sum = 0usize;
    let mut output_bytes = metadata_bytes;
    let mut partial_reason: Option<SymbolDetailsPartialReason> = None;

    {
        let mut rows = location_stmt
            .query(params![symbol_id, fetch_limit])
            .map_err(storage_error)?;
        while let Some(row) = rows.next().map_err(storage_error)? {
            if let Some(active_budget) = budget.as_mut() {
                active_budget
                    .check_budget_deadline()
                    .map_err(SymbolDetailsQueryError::Budget)?;
            }
            if location_rows_accessed == options.location_limit {
                has_more_location_rows = true;
                break;
            }
            location_rows_accessed += 1;
            let (candidate, origin, confidence) = match read_details_location_row(row) {
                Ok(decoded) => decoded,
                Err(error) if is_row_local_location_decode_error(&error) => {
                    // The row was fetched successfully but one of its columns
                    // has an unexpected SQLite type/conversion. Treat it as an
                    // unreadable location row inside the same raw-row K window
                    // instead of aborting valid neighboring evidence.
                    invalid_location_rows_skipped += 1;
                    continue;
                }
                Err(error) => return Err(storage_error(error)),
            };
            let outcome = validate_location_candidate(
                searcher,
                candidate,
                &mut line_indexes,
                &mut line_indexes_built,
                &mut line_index_bytes_scanned,
                Some(options.max_source_read_bytes),
                &mut budget,
            )
            .map_err(SymbolDetailsQueryError::Budget)?;
            match outcome {
                ValidatedLocationOutcome::Valid(validated) => {
                    let location = SymbolDetailsLocation {
                        location_id: validated.location_id,
                        file_id: validated.file_id,
                        path: validated.path,
                        role: validated.role,
                        origin,
                        confidence,
                        start_byte: validated.start_byte,
                        end_byte: validated.end_byte,
                        line: validated.line,
                        col: validated.col,
                        end_line: validated.end_line,
                        end_col: validated.end_col,
                    };
                    let location_json = location_projection_bytes(&location);
                    let candidate_sum = location_json_sum.saturating_add(location_json);
                    let candidate_count = details.locations.len() + 1;
                    let candidate_bytes =
                        compact_projection_bytes(base_json_bytes, candidate_sum, candidate_count);
                    if candidate_bytes > options.max_output_bytes {
                        partial_reason = Some(SymbolDetailsPartialReason::OutputByteBudget);
                        break;
                    }
                    details.locations.push(location);
                    location_json_sum = candidate_sum;
                    output_bytes = candidate_bytes;
                }
                ValidatedLocationOutcome::Invalid => {
                    invalid_location_rows_skipped += 1;
                }
                ValidatedLocationOutcome::SourceByteBudgetExceeded => {
                    partial_reason = Some(SymbolDetailsPartialReason::SourceReadBudget);
                    break;
                }
            }
        }
    }
    let location_vm_steps = location_stmt
        .get_status(rusqlite::StatementStatus::VmStep)
        .max(0) as usize;
    drop(location_stmt);
    if let Some(active_budget) = budget.as_mut() {
        active_budget
            .check_budget_deadline()
            .map_err(SymbolDetailsQueryError::Budget)?;
    }

    if partial_reason.is_none() && has_more_location_rows {
        partial_reason = Some(SymbolDetailsPartialReason::LocationLimit);
    } else if partial_reason.is_none() && invalid_location_rows_skipped > 0 {
        partial_reason = Some(SymbolDetailsPartialReason::InvalidLocationRows);
    }

    let locations_status = if !details.locations.is_empty() {
        SymbolLocationsStatus::Located
    } else if location_rows_accessed > 0 {
        SymbolLocationsStatus::NoReadableLocation
    } else {
        SymbolLocationsStatus::NoStoredLocations
    };
    let locations_returned = details.locations.len();
    let candidate_rows_read = location_rows_accessed + usize::from(has_more_location_rows);
    let partial = partial_reason.map(|reason| SymbolDetailsPartial {
        reason,
        location_rows_accessed,
        invalid_location_rows_skipped,
        locations_returned,
        has_more_location_rows,
    });
    let work = SymbolDetailsWork {
        algorithm: SYMBOL_DETAILS_ALGORITHM,
        symbol_rows_accessed: 1,
        location_rows_accessed,
        candidate_rows_read,
        invalid_location_rows_skipped,
        locations_returned,
        has_more_location_rows,
        line_indexes_built,
        line_index_bytes_scanned,
        sqlite_vm_steps: symbol_vm_steps.saturating_add(location_vm_steps),
        output_bytes,
    };
    details.locations_status = locations_status;
    details.partial = partial;
    details.output_bytes = output_bytes;
    details.work = work;
    Ok(details)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn plan_details(conn: &Connection, sql: &str, params: &[i64]) -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                row.get::<_, String>(3)
            })
            .unwrap();
        rows.map(|row| row.unwrap()).collect::<Vec<_>>().join("; ")
    }

    #[test]
    fn query_plans_use_symbol_pk_and_symbol_location_index_without_scans_or_sort() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.keep().join("symbol-details-plan.sqlite");
        let store = Store::create(&path).unwrap();
        let symbol_plan = plan_details(store.conn(), SYMBOL_DETAILS_BY_ID_SQL, &[1]);
        assert!(
            symbol_plan.contains("SEARCH symbols USING INTEGER PRIMARY KEY"),
            "{symbol_plan}"
        );
        assert!(!symbol_plan.contains("SCAN"), "{symbol_plan}");

        let location_plan = plan_details(store.conn(), SYMBOL_DETAILS_LOCATIONS_SQL, &[1, 101]);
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

    #[test]
    fn compact_projection_formula_matches_actual_serde_json_length() {
        let details = SymbolDetails {
            snapshot_id: "gen-é".into(),
            symbol_id: 7,
            scheme: "scip".into(),
            key: "cxx key \"quoted\"".into(),
            raw_symbol: Some("cxx raw".into()),
            lang: "c".into(),
            name: "naïve".into(),
            kind: "function".into(),
            container: None,
            signature: Some("int f(int x)".into()),
            params: Some("(int x)".into()),
            scope: None,
            origin: "producer".into(),
            confidence: "heuristic".into(),
            is_local: false,
            internal_linkage: true,
            locations: Vec::new(),
            locations_status: SymbolLocationsStatus::NoStoredLocations,
            partial: None,
            work: SymbolDetailsWork::default(),
            output_bytes: 0,
            location_limit: DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT,
            max_output_bytes: MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
            max_source_read_bytes: DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
        };
        #[derive(Serialize)]
        struct Full<'a> {
            #[serde(flatten)]
            base: ProjectedBase<'a>,
            locations: Vec<ProjectedLocation<'a>>,
        }
        let location = SymbolDetailsLocation {
            location_id: 3,
            file_id: 4,
            path: "src/中文 😀.c".into(),
            role: "definition".into(),
            origin: "o1".into(),
            confidence: "exact".into(),
            start_byte: 5,
            end_byte: 9,
            line: 1,
            col: 6,
            end_line: 1,
            end_col: 10,
        };
        let base_len = base_projection_bytes(&details);
        let empty = compact_projection_bytes(base_len, 0, 0);
        let actual_empty = serde_json::to_vec(&Full {
            base: ProjectedBase {
                snapshot_id: &details.snapshot_id,
                symbol_id: details.symbol_id,
                scheme: &details.scheme,
                key: &details.key,
                raw_symbol: details.raw_symbol.as_deref(),
                lang: &details.lang,
                name: &details.name,
                kind: &details.kind,
                container: details.container.as_deref(),
                signature: details.signature.as_deref(),
                params: details.params.as_deref(),
                scope: details.scope.as_deref(),
                origin: &details.origin,
                confidence: &details.confidence,
                is_local: details.is_local,
                internal_linkage: details.internal_linkage,
            },
            locations: Vec::<ProjectedLocation<'_>>::new(),
        })
        .unwrap()
        .len();
        assert_eq!(empty, actual_empty);

        let location_len = location_projection_bytes(&location);
        let one = compact_projection_bytes(base_len, location_len, 1);
        let actual_one = serde_json::to_vec(&Full {
            base: ProjectedBase {
                snapshot_id: &details.snapshot_id,
                symbol_id: details.symbol_id,
                scheme: &details.scheme,
                key: &details.key,
                raw_symbol: details.raw_symbol.as_deref(),
                lang: &details.lang,
                name: &details.name,
                kind: &details.kind,
                container: details.container.as_deref(),
                signature: details.signature.as_deref(),
                params: details.params.as_deref(),
                scope: details.scope.as_deref(),
                origin: &details.origin,
                confidence: &details.confidence,
                is_local: details.is_local,
                internal_linkage: details.internal_linkage,
            },
            locations: vec![ProjectedLocation {
                location_id: location.location_id,
                file_id: location.file_id,
                path: &location.path,
                role: &location.role,
                origin: &location.origin,
                confidence: &location.confidence,
                start_byte: location.start_byte,
                end_byte: location.end_byte,
                line: location.line,
                col: location.col,
                end_line: location.end_line,
                end_col: location.end_col,
            }],
        })
        .unwrap()
        .len();
        assert_eq!(one, actual_one);
    }
}
