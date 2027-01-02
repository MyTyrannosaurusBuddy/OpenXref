//! Fixed-snapshot resumable symbol-name prefix pages (#318).
//!
//! This module is library-only and deliberately separate from the #102
//! [`crate::symbol_prefix`] Top-K query and the legacy `/symbols`
//! offset/substring/qualified APIs. The public entry point is the pinned
//! [`crate::search::Searcher::symbol_name_prefix_page`] method; the low-level
//! SQLite helper is `pub(crate)` so external callers cannot bypass the explicit
//! snapshot pin check or mix metadata from another generation.
//!
//! Each page is an ordered keyset slice of the existing `idx_symbols_name`
//! index (`symbols(name)` on a rowid table, so its implicit order is
//! `(name, rowid=id)`):
//!
//! - First page: one bounded range seek
//!   `name >= prefix AND name < upper ORDER BY name, id LIMIT limit+1`
//!   (or `name >= prefix` for the `char::MAX`-only open-upper case).
//! - Continuation: first a bounded same-name seek
//!   `name = last_name AND id > last_id ORDER BY name, id LIMIT limit+1`
//!   (the SQLite plan seeks `idx_symbols_name (name=? AND rowid>?)`, so deep
//!   same-name positions do not scan already-visited identities), then, only
//!   if that segment did not fill the page, a bounded next-name range seek
//!   `name > last_name AND name < upper ORDER BY name, id LIMIT remaining`.
//!
//! Both segments share an independent hard cap of `limit + 1` candidate rows;
//! the second segment's SQL `LIMIT` is only the remaining budget. There is no
//! `OFFSET`, `LIKE`, temporary sort, full-table scan or materialization of
//! previously visited rows, and the existing index/schema/format is unchanged.
//! The query intentionally uses two small seeks instead of a single
//! `(name > ? OR (name = ? AND id > ?))` predicate, which SQLite plans as a
//! range scan that filters the already-visited same-name prefix.
//!
//! The low-level helper is crate-private; external callers must use the pinned
//! [`crate::search::Searcher::symbol_name_prefix_page`] entry:
//!
//! ```compile_fail
//! use xref_index::symbol_prefix_page::query_symbol_name_prefix_page;
//! ```
//!
//! A continuation token is a self-contained ASCII opaque string bound to the
//! cursor version, exact snapshot pin, exact literal prefix, fixed sort
//! descriptor and last key. There is no server session or global cache. The
//! token stores the key's `symbol_id` plus a BLAKE3 hash of its name; because
//! the token is only accepted against the same immutable pinned snapshot,
//! decoding resolves the exact `(name, symbol_id)` through the `symbols`
//! primary-key lookup and verifies both the name hash and prefix range. Thus
//! token size stays bounded independently of symbol-name/prefix length while
//! still binding and validating the full key.

use rusqlite::{params, Connection, StatementStatus};
use thiserror::Error;

use crate::symbol_prefix::{
    symbol_prefix_upper_bound, validate_symbol_prefix, validate_symbol_prefix_limit,
    SymbolPrefixEntry, SymbolPrefixQueryError, DEFAULT_SYMBOL_PREFIX_LIMIT,
};

/// Cursor/token format version embedded in every continuation token.
pub const SYMBOL_PREFIX_PAGE_CURSOR_VERSION: u32 = 1;
/// Hard maximum accepted ASCII token length in bytes.
pub const MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES: usize = 4096;
/// Stable work-accounting algorithm identifier for this query.
pub const SYMBOL_PREFIX_PAGE_ALGORITHM: &str = "sqlite_symbols_name_keyset_two_segment_seek_v1";

const CURSOR_PREFIX: &str = "spp1";
const CURSOR_PREFIX_STEM: &str = "spp";
const CURSOR_SORT_CODE: &str = "nid1";

/// Request for one bounded symbol-name prefix page.
///
/// `limit` defaults to [`DEFAULT_SYMBOL_PREFIX_LIMIT`] (20) and must be
/// `1..=MAX_SYMBOL_PREFIX_LIMIT` (1..=100); invalid values are typed errors
/// and are never clamped. `cursor` is `None` for the first page and `Some`
/// for a self-contained continuation token returned by a previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolPrefixPageRequest {
    pub limit: usize,
    pub cursor: Option<String>,
}

impl Default for SymbolPrefixPageRequest {
    fn default() -> Self {
        Self {
            limit: DEFAULT_SYMBOL_PREFIX_LIMIT,
            cursor: None,
        }
    }
}

impl SymbolPrefixPageRequest {
    /// Request the first page with an explicit page size.
    pub fn first_page(limit: usize) -> Self {
        Self {
            limit,
            cursor: None,
        }
    }

    /// Request a continuation page strictly after the cursor key with an
    /// explicit page size. The page size is not part of the token binding, so
    /// a caller may deliberately continue the same cursor with a different
    /// valid limit; no automatic skipping or re-pinning is performed.
    pub fn with_cursor(limit: usize, cursor: impl Into<String>) -> Self {
        Self {
            limit,
            cursor: Some(cursor.into()),
        }
    }
}

/// Honest terminal state of one bounded prefix page.
///
/// - [`Exhausted`](Self::Exhausted): the ordered traversal reached the end of
///   the requested prefix range; `next_cursor` is `None`. With no input cursor
///   and no entries this is a proven no-match for the fixed snapshot and
///   literal prefix. With an input continuation cursor, an empty `Exhausted`
///   tail only means there are no remaining identities after that key (earlier
///   pages may already have returned entries) and must not be reported as a
///   global no-match.
/// - [`Truncated`](Self::Truncated): `limit` entries were returned and one
///   extra lookahead identity proved that more matching identities exist;
///   `next_cursor` is `Some` and points strictly after the last returned entry.
///
/// There is no total/exact-count field; callers must not claim an exact total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolPrefixPageOutcome {
    Exhausted,
    Truncated,
}

impl SymbolPrefixPageOutcome {
    /// True when no matching identity remains after this page.
    pub fn is_exhausted(self) -> bool {
        matches!(self, Self::Exhausted)
    }

    /// True when at least one additional matching identity exists.
    pub fn is_truncated(self) -> bool {
        matches!(self, Self::Truncated)
    }
}

/// Deterministic per-page work accounting for symbol-name prefix pages.
///
/// All counters describe real per-page work, not wall-clock time. The page
/// executes at most three bounded SQL statements, each reported separately:
///
/// - `cursor_key_lookup_*`: on a continuation page, one primary-key lookup
///   (`SELECT name FROM symbols WHERE id = ?`) validates/binds the cursor key
///   against the pinned snapshot (1 probe, 1 row); zero on a first page.
/// - `same_name_seek_*`: on a continuation page, one bounded same-name seek
///   (`name = ? AND id > ?`) with its own SQL `LIMIT limit+1` hard cap; zero on
///   a first page.
/// - `range_seek_*`: one bounded prefix/next-name range seek. The first page
///   always executes it with SQL `LIMIT limit+1`; a continuation page executes
///   it only when the same-name segment did not already produce the page plus
///   lookahead, with SQL `LIMIT limit+1 - candidate_rows_accessed` (the
///   remaining budget, never more than `limit+1`).
/// - `candidate_rows_accessed` is `same_name_rows_accessed +
///   range_rows_accessed` and is independently capped at `limit + 1`
///   (returned entries plus at most one lookahead). The cursor key lookup row
///   is not a prefix candidate and is reported separately.
/// - `sqlite_vm_steps` is the sum of the measured SQLite
///   [`StatementStatus::VmStep`] counts of all statements executed on this
///   page (key lookup + executed seek segments), with the per-statement totals
///   also available above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolPrefixPageWork {
    pub algorithm: &'static str,
    pub cursor_version: u32,
    pub limit: usize,
    /// True iff this page was answered from an input continuation cursor.
    pub continuation: bool,
    pub cursor_key_lookup_probes: usize,
    pub cursor_key_lookup_rows_accessed: usize,
    pub cursor_key_lookup_sqlite_vm_steps: usize,
    pub same_name_seek_probes: usize,
    pub same_name_rows_accessed: usize,
    pub same_name_sqlite_vm_steps: usize,
    pub range_seek_probes: usize,
    pub range_rows_accessed: usize,
    pub range_sqlite_vm_steps: usize,
    pub candidate_rows_accessed: usize,
    pub entries_returned: usize,
    pub sqlite_vm_steps: usize,
}

/// One bounded resumable page for a literal symbol-name prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolPrefixPage {
    /// Actual loaded snapshot id that answered the page.
    pub snapshot_id: String,
    /// Echoed literal UTF-8 byte prefix.
    pub prefix: String,
    pub limit: usize,
    /// Identity candidates ordered by `name` UTF-8 bytes ascending, then
    /// stable `symbols.id` ascending; equal names with distinct ids are never
    /// merged, and no location is joined or used to filter candidates.
    pub entries: Vec<SymbolPrefixEntry>,
    /// Explicit `Exhausted` / `Truncated` terminal state.
    pub outcome: SymbolPrefixPageOutcome,
    /// Opaque bounded continuation token, `Some` iff `outcome` is
    /// `Truncated`; `None` for `Exhausted`.
    pub next_cursor: Option<String>,
    pub work: SymbolPrefixPageWork,
}

/// Typed fail-closed errors for the resumable symbol-name prefix page query.
///
/// Failures never degrade into an empty `Exhausted` page or silently restart
/// from the first page. Validation priority is explicit snapshot pin ->
/// limit -> prefix -> cursor syntax/integrity/bindings/key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SymbolPrefixPageError {
    #[error(
        "symbol prefix page snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("symbol prefix page limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid symbol name prefix: {message}")]
    InvalidPrefix { message: String },
    #[error("invalid symbol prefix page cursor: {reason}")]
    InvalidCursor { reason: String },
    #[error("unsupported symbol prefix page cursor version {version:?}")]
    UnsupportedCursorVersion { version: String },
    #[error(
        "symbol prefix page cursor snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    CursorSnapshotMismatch { requested: String, loaded: String },
    #[error("symbol prefix page cursor was issued for a different literal prefix")]
    CursorPrefixMismatch,
    #[error("symbol prefix page cursor key is invalid: {reason}")]
    InvalidCursorKey { reason: String },
    #[error("symbol prefix page cursor encoding exceeds {max} bytes (got {length})")]
    CursorTooLarge { length: usize, max: usize },
    #[error("symbol prefix page storage error: {message}")]
    Storage { message: String },
}

/// Bounded same-name seek used on continuation pages. The existing
/// `idx_symbols_name` index has implicit trailing `rowid` (which is
/// `symbols.id`), so this is an equality + rowid range seek in `(name, id)`
/// order with no temporary sort.
pub(crate) const SYMBOL_PREFIX_PAGE_SAME_NAME_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name = ?1 AND id > ?2
ORDER BY name ASC, id ASC
LIMIT ?3";

/// First-page finite-upper prefix range seek.
pub(crate) const SYMBOL_PREFIX_PAGE_FIRST_RANGE_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name >= ?1 AND name < ?2
ORDER BY name ASC, id ASC
LIMIT ?3";

/// First-page open-upper prefix seek for prefixes composed only of
/// `char::MAX` (U+10FFFF), where no finite valid-UTF-8 upper bound exists and
/// `name >= prefix` is already exact.
pub(crate) const SYMBOL_PREFIX_PAGE_FIRST_OPEN_UPPER_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name >= ?1
ORDER BY name ASC, id ASC
LIMIT ?2";

/// Continuation next-name range seek (finite-upper case). The validated
/// cursor key is known to satisfy `prefix <= last_name < upper`, so every
/// valid UTF-8 string in `(last_name, upper)` is within the requested prefix
/// range; this seeks directly past the already-consumed name bucket.
pub(crate) const SYMBOL_PREFIX_PAGE_AFTER_NAME_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name > ?1 AND name < ?2
ORDER BY name ASC, id ASC
LIMIT ?3";

/// Continuation next-name range seek (open-upper case, only when the prefix
/// consists solely of U+10FFFF scalar values).
pub(crate) const SYMBOL_PREFIX_PAGE_AFTER_NAME_OPEN_UPPER_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name > ?1
ORDER BY name ASC, id ASC
LIMIT ?2";

/// Continuation cursor-key binding lookup against the immutable snapshot's
/// `symbols.id` primary key (`INTEGER PRIMARY KEY` rowid alias).
pub(crate) const SYMBOL_PREFIX_PAGE_KEY_LOOKUP_SQL: &str = "SELECT name FROM symbols WHERE id = ?1";

#[derive(Debug, Clone, Copy)]
struct SeekSegmentWork {
    rows_accessed: usize,
    sqlite_vm_steps: usize,
}

#[derive(Debug, Clone, Copy)]
struct KeyLookupWork {
    rows_accessed: usize,
    sqlite_vm_steps: usize,
}

#[derive(Debug)]
struct DecodedCursor {
    last_name: String,
    last_id: i64,
    key_lookup: KeyLookupWork,
}

fn storage_error(error: rusqlite::Error) -> SymbolPrefixPageError {
    SymbolPrefixPageError::Storage {
        message: error.to_string(),
    }
}

/// Reuse the accepted #102 input validators and constants (non-empty,
/// <=4096 UTF-8 bytes, no NUL, no trim/fold/normalization; limit 1..=100,
/// default 20) instead of creating a divergent copy.
fn map_prefix_validation_error(error: SymbolPrefixQueryError) -> SymbolPrefixPageError {
    match error {
        SymbolPrefixQueryError::InvalidLimit { limit, max } => {
            SymbolPrefixPageError::InvalidLimit { limit, max }
        }
        SymbolPrefixQueryError::InvalidPrefix { message } => {
            SymbolPrefixPageError::InvalidPrefix { message }
        }
        other => unreachable!("symbol prefix validator returned unexpected error: {other:?}"),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(text: &str, what: &str) -> Result<Vec<u8>, SymbolPrefixPageError> {
    if text.is_empty() || !text.len().is_multiple_of(2) {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: format!("{what} hex length is invalid"),
        });
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0usize;
    while index < bytes.len() {
        let high =
            hex_nibble(bytes[index]).ok_or_else(|| SymbolPrefixPageError::InvalidCursor {
                reason: format!("{what} is not lowercase hexadecimal"),
            })?;
        let low =
            hex_nibble(bytes[index + 1]).ok_or_else(|| SymbolPrefixPageError::InvalidCursor {
                reason: format!("{what} is not lowercase hexadecimal"),
            })?;
        out.push((high << 4) | low);
        index += 2;
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn is_lowercase_hex_field(field: &str) -> bool {
    field.len() == 64
        && field
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_canonical_i64(field: &str, what: &str) -> Result<i64, SymbolPrefixPageError> {
    if field.is_empty() {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: format!("{what} is empty"),
        });
    }
    let (negative, digits) = match field.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, field),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: format!("{what} is not a canonical signed decimal integer"),
        });
    }
    if digits.len() > 1 && digits.starts_with('0') {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: format!("{what} is not canonical decimal"),
        });
    }
    if negative && digits == "0" {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: format!("{what} must not encode negative zero"),
        });
    }
    field
        .parse::<i64>()
        .map_err(|_| SymbolPrefixPageError::InvalidCursor {
            reason: format!("{what} overflows i64"),
        })
}

fn encode_symbol_prefix_page_cursor(
    snapshot_id: &str,
    prefix: &str,
    last_name: &str,
    last_id: i64,
) -> Result<String, SymbolPrefixPageError> {
    let payload = format!(
        "{CURSOR_PREFIX}.{}.{}.{}.{}.{}",
        encode_hex(snapshot_id.as_bytes()),
        blake3::hash(prefix.as_bytes()).to_hex(),
        CURSOR_SORT_CODE,
        last_id,
        blake3::hash(last_name.as_bytes()).to_hex(),
    );
    let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    let token = format!("{payload}.{checksum}");
    if token.len() > MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES {
        return Err(SymbolPrefixPageError::CursorTooLarge {
            length: token.len(),
            max: MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES,
        });
    }
    debug_assert!(token.is_ascii());
    Ok(token)
}

fn decode_symbol_prefix_page_cursor(
    conn: &Connection,
    token: &str,
    loaded_snapshot_id: &str,
    prefix: &str,
) -> Result<DecodedCursor, SymbolPrefixPageError> {
    if token.is_empty() || !token.is_ascii() {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor is empty or not ASCII".to_string(),
        });
    }
    if token.len() > MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: format!("cursor exceeds {MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES} bytes"),
        });
    }
    let version = token.split('.').next().unwrap_or("");
    if version != CURSOR_PREFIX {
        if let Some(version_suffix) = version.strip_prefix(CURSOR_PREFIX_STEM) {
            if !version_suffix.is_empty() {
                return Err(SymbolPrefixPageError::UnsupportedCursorVersion {
                    version: version.to_string(),
                });
            }
        }
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor version prefix is missing or invalid".to_string(),
        });
    }
    let fields: Vec<&str> = token.split('.').collect();
    if fields.len() != 7 {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor field count is invalid".to_string(),
        });
    }
    let checksum = fields[6];
    if !is_lowercase_hex_field(checksum) {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor checksum must be 64 lowercase hexadecimal characters".to_string(),
        });
    }
    let payload = fields[..6].join(".");
    let expected_checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    if checksum != expected_checksum {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor checksum mismatch".to_string(),
        });
    }

    let pin_bytes = decode_hex(fields[1], "cursor snapshot pin")?;
    let requested_pin =
        String::from_utf8(pin_bytes).map_err(|_| SymbolPrefixPageError::InvalidCursor {
            reason: "cursor snapshot pin is not UTF-8".to_string(),
        })?;
    let prefix_hash = fields[2];
    if !is_lowercase_hex_field(prefix_hash) {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor prefix hash must be 64 lowercase hexadecimal characters".to_string(),
        });
    }
    if fields[3] != CURSOR_SORT_CODE {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor sort descriptor is not supported".to_string(),
        });
    }
    let last_id = parse_canonical_i64(fields[4], "cursor symbol id")?;
    let name_hash = fields[5];
    if !is_lowercase_hex_field(name_hash) {
        return Err(SymbolPrefixPageError::InvalidCursor {
            reason: "cursor name hash must be 64 lowercase hexadecimal characters".to_string(),
        });
    }

    if requested_pin != loaded_snapshot_id {
        return Err(SymbolPrefixPageError::CursorSnapshotMismatch {
            requested: requested_pin,
            loaded: loaded_snapshot_id.to_string(),
        });
    }
    if prefix_hash != blake3::hash(prefix.as_bytes()).to_hex().as_str() {
        return Err(SymbolPrefixPageError::CursorPrefixMismatch);
    }

    let mut stmt = conn
        .prepare(SYMBOL_PREFIX_PAGE_KEY_LOOKUP_SQL)
        .map_err(storage_error)?;
    let maybe_name: Option<String> = {
        let mut rows = stmt.query(params![last_id]).map_err(storage_error)?;
        match rows.next().map_err(storage_error)? {
            Some(row) => Some(row.get(0).map_err(storage_error)?),
            None => None,
        }
    };
    let key_lookup_vm_steps = stmt.get_status(StatementStatus::VmStep).max(0) as usize;
    let Some(last_name) = maybe_name else {
        return Err(SymbolPrefixPageError::InvalidCursorKey {
            reason: format!("cursor symbol id {last_id} does not exist in the pinned snapshot"),
        });
    };
    if blake3::hash(last_name.as_bytes()).to_hex().as_str() != name_hash {
        return Err(SymbolPrefixPageError::InvalidCursorKey {
            reason: "cursor key name hash does not match the pinned snapshot symbol".to_string(),
        });
    }
    if !last_name.as_bytes().starts_with(prefix.as_bytes()) {
        return Err(SymbolPrefixPageError::InvalidCursorKey {
            reason: "cursor key name does not start with the requested literal prefix".to_string(),
        });
    }
    if let Some(upper) = symbol_prefix_upper_bound(prefix) {
        if last_name.as_bytes() >= upper.as_bytes() {
            return Err(SymbolPrefixPageError::InvalidCursorKey {
                reason: "cursor key name is outside the requested literal prefix range".to_string(),
            });
        }
    }
    Ok(DecodedCursor {
        last_name,
        last_id,
        key_lookup: KeyLookupWork {
            rows_accessed: 1,
            sqlite_vm_steps: key_lookup_vm_steps,
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn run_seek_segment<P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
    expected_prefix: &str,
    entries: &mut Vec<SymbolPrefixEntry>,
    limit: usize,
    candidate_rows_accessed: &mut usize,
    max_candidate_rows: usize,
    truncated: &mut bool,
) -> Result<SeekSegmentWork, SymbolPrefixPageError> {
    let mut stmt = conn.prepare(sql).map_err(storage_error)?;
    let mut rows_accessed = 0usize;
    {
        let mut rows = stmt.query(params).map_err(storage_error)?;
        loop {
            // Independent hard access cap across both seek segments; stop
            // before fetching/reading any row after `limit + 1`.
            if *candidate_rows_accessed >= max_candidate_rows {
                break;
            }
            let Some(row) = rows.next().map_err(storage_error)? else {
                break;
            };
            *candidate_rows_accessed += 1;
            rows_accessed += 1;
            if entries.len() == limit {
                // The (limit+1)th matching identity exists: lookahead only.
                *truncated = true;
                break;
            }
            let symbol_id: i64 = row.get(0).map_err(storage_error)?;
            let name: String = row.get(1).map_err(storage_error)?;
            let scheme: String = row.get(2).map_err(storage_error)?;
            let kind: String = row.get(3).map_err(storage_error)?;
            let lang: String = row.get(4).map_err(storage_error)?;
            let container: Option<String> = row.get(5).map_err(storage_error)?;
            debug_assert!(
                name.starts_with(expected_prefix),
                "seek predicate returned a nonmatching symbol name {name:?} for {expected_prefix:?}"
            );
            entries.push(SymbolPrefixEntry {
                symbol_id,
                name,
                scheme,
                kind,
                lang,
                container,
            });
        }
    }
    let sqlite_vm_steps = stmt.get_status(StatementStatus::VmStep).max(0) as usize;
    Ok(SeekSegmentWork {
        rows_accessed,
        sqlite_vm_steps,
    })
}

/// Crate-internal low-level query used by the pinned public `Searcher` entry
/// and module work-count tests. `snapshot_id` must already be the loaded
/// snapshot id (the public entry checks the requested pin first) and is used
/// both for token binding and to echo the answering snapshot.
pub(crate) fn query_symbol_name_prefix_page(
    conn: &Connection,
    snapshot_id: &str,
    prefix: &str,
    limit: usize,
    cursor: Option<&str>,
) -> Result<SymbolPrefixPage, SymbolPrefixPageError> {
    validate_symbol_prefix_limit(limit).map_err(map_prefix_validation_error)?;
    validate_symbol_prefix(prefix).map_err(map_prefix_validation_error)?;

    let max_candidate_rows = limit + 1;
    let upper = symbol_prefix_upper_bound(prefix);
    let mut entries = Vec::with_capacity(limit);
    let mut candidate_rows_accessed = 0usize;
    let mut truncated = false;
    let mut work = SymbolPrefixPageWork {
        algorithm: SYMBOL_PREFIX_PAGE_ALGORITHM,
        cursor_version: SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
        limit,
        continuation: cursor.is_some(),
        cursor_key_lookup_probes: 0,
        cursor_key_lookup_rows_accessed: 0,
        cursor_key_lookup_sqlite_vm_steps: 0,
        same_name_seek_probes: 0,
        same_name_rows_accessed: 0,
        same_name_sqlite_vm_steps: 0,
        range_seek_probes: 0,
        range_rows_accessed: 0,
        range_sqlite_vm_steps: 0,
        candidate_rows_accessed: 0,
        entries_returned: 0,
        sqlite_vm_steps: 0,
    };

    if let Some(token) = cursor {
        let decoded = decode_symbol_prefix_page_cursor(conn, token, snapshot_id, prefix)?;
        work.cursor_key_lookup_probes = 1;
        work.cursor_key_lookup_rows_accessed = decoded.key_lookup.rows_accessed;
        work.cursor_key_lookup_sqlite_vm_steps = decoded.key_lookup.sqlite_vm_steps;

        let same_name_limit = max_candidate_rows as i64;
        let same_name = run_seek_segment(
            conn,
            SYMBOL_PREFIX_PAGE_SAME_NAME_SQL,
            params![decoded.last_name.as_str(), decoded.last_id, same_name_limit],
            prefix,
            &mut entries,
            limit,
            &mut candidate_rows_accessed,
            max_candidate_rows,
            &mut truncated,
        )?;
        work.same_name_seek_probes = 1;
        work.same_name_rows_accessed = same_name.rows_accessed;
        work.same_name_sqlite_vm_steps = same_name.sqlite_vm_steps;

        if !truncated && candidate_rows_accessed < max_candidate_rows {
            let remaining = max_candidate_rows - candidate_rows_accessed;
            let range = if let Some(upper_bound) = upper.as_deref() {
                run_seek_segment(
                    conn,
                    SYMBOL_PREFIX_PAGE_AFTER_NAME_SQL,
                    params![decoded.last_name.as_str(), upper_bound, remaining as i64],
                    prefix,
                    &mut entries,
                    limit,
                    &mut candidate_rows_accessed,
                    max_candidate_rows,
                    &mut truncated,
                )?
            } else {
                run_seek_segment(
                    conn,
                    SYMBOL_PREFIX_PAGE_AFTER_NAME_OPEN_UPPER_SQL,
                    params![decoded.last_name.as_str(), remaining as i64],
                    prefix,
                    &mut entries,
                    limit,
                    &mut candidate_rows_accessed,
                    max_candidate_rows,
                    &mut truncated,
                )?
            };
            work.range_seek_probes = 1;
            work.range_rows_accessed = range.rows_accessed;
            work.range_sqlite_vm_steps = range.sqlite_vm_steps;
        }
    } else {
        let range_limit = max_candidate_rows as i64;
        let range = if let Some(upper_bound) = upper.as_deref() {
            run_seek_segment(
                conn,
                SYMBOL_PREFIX_PAGE_FIRST_RANGE_SQL,
                params![prefix, upper_bound, range_limit],
                prefix,
                &mut entries,
                limit,
                &mut candidate_rows_accessed,
                max_candidate_rows,
                &mut truncated,
            )?
        } else {
            run_seek_segment(
                conn,
                SYMBOL_PREFIX_PAGE_FIRST_OPEN_UPPER_SQL,
                params![prefix, range_limit],
                prefix,
                &mut entries,
                limit,
                &mut candidate_rows_accessed,
                max_candidate_rows,
                &mut truncated,
            )?
        };
        work.range_seek_probes = 1;
        work.range_rows_accessed = range.rows_accessed;
        work.range_sqlite_vm_steps = range.sqlite_vm_steps;
    }

    work.candidate_rows_accessed = candidate_rows_accessed;
    work.entries_returned = entries.len();
    work.sqlite_vm_steps = work.cursor_key_lookup_sqlite_vm_steps
        + work.same_name_sqlite_vm_steps
        + work.range_sqlite_vm_steps;

    let (outcome, next_cursor) = if truncated {
        debug_assert_eq!(entries.len(), limit);
        let last = entries
            .last()
            .expect("a truncated page with limit >= 1 has a last entry");
        let token =
            encode_symbol_prefix_page_cursor(snapshot_id, prefix, &last.name, last.symbol_id)?;
        (SymbolPrefixPageOutcome::Truncated, Some(token))
    } else {
        (SymbolPrefixPageOutcome::Exhausted, None)
    };

    Ok(SymbolPrefixPage {
        snapshot_id: snapshot_id.to_string(),
        prefix: prefix.to_string(),
        limit,
        entries,
        outcome,
        next_cursor,
        work,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn plan_details<P: rusqlite::Params>(conn: &Connection, sql: &str, params: P) -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let mut rows = stmt.query(params).unwrap();
        let mut details = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            details.push(row.get::<_, String>(3).unwrap());
        }
        details.join("; ")
    }

    fn assert_bounded_index_seek_plan(plan: &str, label: &str) {
        assert!(
            plan.contains("idx_symbols_name"),
            "{label} must use existing symbols(name) index: {plan}"
        );
        assert!(
            plan.contains("SEARCH"),
            "{label} must be an index search: {plan}"
        );
        assert!(
            !plan.contains("SCAN symbols"),
            "{label} must not full-scan symbols: {plan}"
        );
        assert!(
            !plan.to_ascii_uppercase().contains("TEMP B-TREE"),
            "{label} must not sort in a temporary B-tree: {plan}"
        );
    }

    #[test]
    fn query_plans_use_existing_symbols_name_index_and_primary_key_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("symbol-prefix-page-plan.sqlite");
        let store = Store::create(&path).unwrap();

        eprintln!(
            "[symbol-prefix-page] sqlite_version={}",
            rusqlite::version()
        );
        let same_name_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_PAGE_SAME_NAME_SQL,
            params!["dup", 50_000i64, 21i64],
        );
        eprintln!("[symbol-prefix-page] same-name plan: {same_name_plan}");
        assert_bounded_index_seek_plan(&same_name_plan, "same-name seek");
        assert!(
            same_name_plan.contains("name=?") && same_name_plan.contains("rowid>?"),
            "same-name continuation must seek the implicit (name, rowid) tail column: {same_name_plan}"
        );

        let first_range_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_PAGE_FIRST_RANGE_SQL,
            params!["dup", "duq", 21i64],
        );
        eprintln!("[symbol-prefix-page] first range plan: {first_range_plan}");
        assert_bounded_index_seek_plan(&first_range_plan, "first range seek");
        assert!(first_range_plan.contains("name>?") && first_range_plan.contains("name<?"));

        let after_range_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_PAGE_AFTER_NAME_SQL,
            params!["dup", "duq", 21i64],
        );
        eprintln!("[symbol-prefix-page] after-name range plan: {after_range_plan}");
        assert_bounded_index_seek_plan(&after_range_plan, "next-name range seek");
        assert!(after_range_plan.contains("name>?") && after_range_plan.contains("name<?"));

        let first_open_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_PAGE_FIRST_OPEN_UPPER_SQL,
            params!["\u{10ffff}", 21i64],
        );
        eprintln!("[symbol-prefix-page] first open-upper plan: {first_open_plan}");
        assert_bounded_index_seek_plan(&first_open_plan, "first open-upper seek");
        assert!(first_open_plan.contains("name>?"));

        let after_open_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_PAGE_AFTER_NAME_OPEN_UPPER_SQL,
            params!["\u{10ffff}", 21i64],
        );
        eprintln!("[symbol-prefix-page] after-name open-upper plan: {after_open_plan}");
        assert_bounded_index_seek_plan(&after_open_plan, "after-name open-upper seek");
        assert!(after_open_plan.contains("name>?"));

        let key_lookup_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_PAGE_KEY_LOOKUP_SQL,
            params![1i64],
        );
        eprintln!("[symbol-prefix-page] cursor key lookup plan: {key_lookup_plan}");
        assert!(
            key_lookup_plan.contains("INTEGER PRIMARY KEY"),
            "cursor key lookup must use symbols.id primary key: {key_lookup_plan}"
        );
        assert!(!key_lookup_plan.contains("SCAN symbols"));

        for sql in [
            SYMBOL_PREFIX_PAGE_SAME_NAME_SQL,
            SYMBOL_PREFIX_PAGE_FIRST_RANGE_SQL,
            SYMBOL_PREFIX_PAGE_FIRST_OPEN_UPPER_SQL,
            SYMBOL_PREFIX_PAGE_AFTER_NAME_SQL,
            SYMBOL_PREFIX_PAGE_AFTER_NAME_OPEN_UPPER_SQL,
        ] {
            let uppercase = sql.to_ascii_uppercase();
            assert!(!uppercase.contains("OFFSET"), "no OFFSET allowed: {sql}");
            assert!(!uppercase.contains("COUNT("), "no COUNT(*) allowed: {sql}");
            assert!(!uppercase.contains("LIKE"), "no LIKE allowed: {sql}");
        }
    }
}
