//! Fixed-snapshot resumable single-literal full-text search (#314).
//!
//! Library-only opt-in continuation for one non-empty legacy
//! `Pattern::Substring` or `Pattern::Phrase` on an already-loaded immutable
//! snapshot. The legacy `Searcher::search*` path (including its per-file
//! `500` cap and HTTP `10000` offset cap) is untouched.
//!
//! The public entry points are the `Searcher::search_literal_fulltext_page*`
//! methods in [`crate::search`]. A page is bounded by `limit` (`1..=200`) and
//! an explicit [`LiteralSearchBudget`]. Continuation is a bounded,
//! self-contained opaque token [`LiteralSearchCursor`] bound to the snapshot
//! pin, literal query, pattern kind, case mode, cursor version and strict
//! forward position. There is no server session, cache or accumulation of
//! previous pages.

use thiserror::Error;
use xref_search::{Pattern, Query, QueryTerm};

/// Default page limit for one resumable literal page.
pub const DEFAULT_LITERAL_SEARCH_LIMIT: usize = 100;
/// Hard page limit for one resumable literal page.
pub const MAX_LITERAL_SEARCH_LIMIT: usize = 200;
/// Maximum accepted UTF-8 literal length in bytes.
pub const MAX_LITERAL_SEARCH_QUERY_BYTES: usize = 4096;
/// Maximum accepted ASCII cursor token length in bytes.
pub const MAX_LITERAL_SEARCH_CURSOR_BYTES: usize = 4096;
/// Cursor/mode version embedded in every continuation token.
pub const LITERAL_SEARCH_CURSOR_VERSION: u32 = 1;
/// Stable work-accounting algorithm identifier.
pub const LITERAL_SEARCH_ALGORITHM: &str = "fixed_snapshot_literal_fulltext_resumable_regex_v1";

const CURSOR_PREFIX: &str = "lsf1";
const CURSOR_PREFIX_STEM: &str = "lsf";

/// Pattern kind accepted by the opt-in resumable literal search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralPatternKind {
    Substring,
    Phrase,
}

impl LiteralPatternKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Substring => "substring",
            Self::Phrase => "phrase",
        }
    }

    fn token_code(self) -> &'static str {
        match self {
            Self::Substring => "s",
            Self::Phrase => "p",
        }
    }

    fn from_token_code(code: &str) -> Option<Self> {
        match code {
            "s" => Some(Self::Substring),
            "p" => Some(Self::Phrase),
            _ => None,
        }
    }
}

/// Honest terminal state of one bounded resumable literal page.
///
/// - [`Exhausted`](Self::Exhausted): the ordered candidate traversal reached
///   the snapshot end (`next_cursor == None`). Empty hits in this state are a
///   global proven no-match for this fixed snapshot/query **only on a first
///   page without an input cursor**; on a continuation page an empty
///   `Exhausted` tail only proves there are no remaining hits after the
///   cursor's recovery position (earlier pages may already have returned
///   hits).
/// - [`HasMore`](Self::HasMore): `limit` hits were returned and one lookahead
///   match proved more matches exist (`next_cursor == Some(..)`).
/// - [`BudgetExhausted`](Self::BudgetExhausted): a per-page work budget
///   stopped the page before exhaustion/has-more could be proven. It is never
///   a no-match result. With returned hits, `next_cursor` advances strictly
///   after the last returned hit; with zero hits, `next_cursor` is `None` and
///   the caller may retry the same cursor with a larger budget. Zero-hit
///   continuation cursors are never issued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralSearchOutcome {
    Exhausted,
    HasMore,
    BudgetExhausted,
}

impl LiteralSearchOutcome {
    pub fn is_exhausted(self) -> bool {
        matches!(self, Self::Exhausted)
    }

    pub fn is_has_more(self) -> bool {
        matches!(self, Self::HasMore)
    }

    pub fn is_budget_exhausted(self) -> bool {
        matches!(self, Self::BudgetExhausted)
    }
}

/// Which per-page work cap stopped a [`LiteralSearchOutcome::BudgetExhausted`]
/// page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralSearchBudgetKind {
    CandidateMetadataFiles,
    CandidateMetadataBytes,
    ContentReadBytes,
    RegexEvaluatedBytes,
    MatchesGenerated,
    PositionConversions,
    LineTableBytes,
}

impl LiteralSearchBudgetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CandidateMetadataFiles => "candidate_metadata_files",
            Self::CandidateMetadataBytes => "candidate_metadata_bytes",
            Self::ContentReadBytes => "content_read_bytes",
            Self::RegexEvaluatedBytes => "regex_evaluated_bytes",
            Self::MatchesGenerated => "matches_generated",
            Self::PositionConversions => "position_conversions",
            Self::LineTableBytes => "line_table_bytes",
        }
    }
}

impl std::fmt::Display for LiteralSearchBudgetKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Explicit per-page work budgets for the resumable literal search.
///
/// Every counter below is charged only after the corresponding work and is
/// never allowed to exceed its budget: the page stops with
/// [`LiteralSearchOutcome::BudgetExhausted`] before doing work that would
/// exceed a cap. A cap can therefore never manufacture a false
/// `Exhausted`/no-match result. These are per-page caps; nothing is cached or
/// carried in a server session between requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralSearchBudget {
    /// Maximum candidate file metadata rows visited on this page (from the
    /// resume position forward).
    pub max_candidate_metadata_files: usize,
    /// Maximum summed literal path bytes of visited candidate metadata rows.
    pub max_candidate_metadata_bytes: u64,
    /// Maximum captured content bytes read on this page.
    pub max_content_read_bytes: u64,
    /// Maximum UTF-8 suffix bytes charged to the regex evaluator on this page.
    pub max_regex_evaluated_bytes: u64,
    /// Maximum regex matches generated (including the one-lookahead match).
    pub max_matches_generated: usize,
    /// Maximum returned-hit position/snippet conversions.
    pub max_position_conversions: usize,
    /// Maximum summed line-table bytes built on this page.
    pub max_line_table_bytes: u64,
}

pub const DEFAULT_LITERAL_SEARCH_BUDGET: LiteralSearchBudget = LiteralSearchBudget {
    max_candidate_metadata_files: 100_000,
    max_candidate_metadata_bytes: 64 * 1024 * 1024,
    max_content_read_bytes: 512 * 1024 * 1024,
    max_regex_evaluated_bytes: 512 * 1024 * 1024,
    max_matches_generated: 1_000_000,
    max_position_conversions: MAX_LITERAL_SEARCH_LIMIT,
    max_line_table_bytes: 512 * 1024 * 1024,
};

impl Default for LiteralSearchBudget {
    fn default() -> Self {
        DEFAULT_LITERAL_SEARCH_BUDGET
    }
}

/// Request for one bounded resumable literal page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralSearchRequest {
    pub limit: usize,
    pub cursor: Option<String>,
    pub budget: LiteralSearchBudget,
}

impl Default for LiteralSearchRequest {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LITERAL_SEARCH_LIMIT,
            cursor: None,
            budget: LiteralSearchBudget::default(),
        }
    }
}

impl LiteralSearchRequest {
    pub fn first_page(limit: usize) -> Self {
        Self {
            limit,
            cursor: None,
            budget: LiteralSearchBudget::default(),
        }
    }

    pub fn with_cursor(limit: usize, cursor: impl Into<String>) -> Self {
        Self {
            limit,
            cursor: Some(cursor.into()),
            budget: LiteralSearchBudget::default(),
        }
    }
}

/// Deterministic per-page work accounting for resumable literal search.
///
/// Counters describe real per-page work, not time. In particular:
/// - `candidate_files` is the conservative candidate superset size recomputed
///   once for this page; `full_scan=true` means no trigram constraint was
///   available and all snapshot files are candidates (`constraint=All`).
/// - `candidate_order_rank_lookups` / `candidate_order_sorted_files` count
///   finite-candidate rank ordering work (0 for full scans).
/// - `candidate_metadata_files` / `candidate_metadata_bytes` count visited
///   metadata rows from the cursor forward and their summed path bytes.
/// - `scanned_files` counts files whose content read was attempted;
///   `content_read_files` succeed and charge `content_read_bytes` (captured
///   pack bytes) and `content_decoded_bytes` (UTF-8 lossy validation bytes).
/// - `regex_evaluated_bytes` is the conservative suffix length charged to the
///   regex evaluator for each scanned file (from the resume offset in that
///   file to its captured EOF). It is charged before evaluation so the budget
///   is a hard cap; matches are still found lazily and stop at limit+1.
/// - `matches_generated` counts every match yielded by the evaluator on this
///   page, including the limit+1 lookahead and a match observed before a
///   position/line-table budget stop. `position_conversions` counts returned
///   hits converted to legacy `SearchHit` fields/snippets; `entries_returned`
///   equals `hits.len()`.
/// - `line_table_builds` / `line_table_bytes` count actual per-file line-table
///   rebuilds and summed full-text bytes scanned to build them on this page.
///   These tables are not cached across pages; rebuilding is charged honestly.
/// - `recomputed_previous_page_hits` is always 0: scanning resumes at the
///   cursor's exclusive byte offset and never enumerates prior returned hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralSearchWork {
    pub algorithm: &'static str,
    pub cursor_version: u32,
    pub limit: usize,
    pub full_scan: bool,
    pub non_ascii_superset_applied: bool,
    pub candidate_planner_runs: usize,
    pub candidate_files: usize,
    pub candidate_order_rank_lookups: usize,
    pub candidate_order_sorted_files: usize,
    pub candidate_metadata_files: usize,
    pub candidate_metadata_bytes: u64,
    pub scanned_files: usize,
    pub content_read_files: usize,
    pub content_read_bytes: u64,
    pub content_decoded_bytes: u64,
    pub regex_evaluated_bytes: u64,
    pub matches_generated: usize,
    pub position_conversions: usize,
    pub line_table_builds: usize,
    pub line_table_bytes: u64,
    pub entries_returned: usize,
    pub recomputed_previous_page_hits: usize,
    pub budget_exhausted_kind: Option<LiteralSearchBudgetKind>,
}

impl Default for LiteralSearchWork {
    fn default() -> Self {
        Self {
            algorithm: LITERAL_SEARCH_ALGORITHM,
            cursor_version: LITERAL_SEARCH_CURSOR_VERSION,
            limit: 0,
            full_scan: false,
            non_ascii_superset_applied: false,
            candidate_planner_runs: 0,
            candidate_files: 0,
            candidate_order_rank_lookups: 0,
            candidate_order_sorted_files: 0,
            candidate_metadata_files: 0,
            candidate_metadata_bytes: 0,
            scanned_files: 0,
            content_read_files: 0,
            content_read_bytes: 0,
            content_decoded_bytes: 0,
            regex_evaluated_bytes: 0,
            matches_generated: 0,
            position_conversions: 0,
            line_table_builds: 0,
            line_table_bytes: 0,
            entries_returned: 0,
            recomputed_previous_page_hits: 0,
            budget_exhausted_kind: None,
        }
    }
}

/// One bounded resumable page for a single literal query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralSearchPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Exact literal text echoed from the accepted legacy query.
    pub literal: String,
    pub pattern_kind: LiteralPatternKind,
    pub case_sensitive: bool,
    pub limit: usize,
    /// Ordered hits: path UTF-8 byte order, then half-open start/end byte range.
    pub hits: Vec<SearchHit>,
    /// Honest terminal state. `Exhausted` with empty `hits` is a global
    /// no-match only when this page had no input cursor (first page); a
    /// continuation page's empty `Exhausted` tail only means no remaining hits
    /// after its recovery position and must not be reported as a global
    /// no-match.
    pub outcome: LiteralSearchOutcome,
    /// Bounded continuation token for `HasMore` or a budget-partial page with
    /// returned hits; `None` for `Exhausted` or a zero-hit budget stop.
    pub next_cursor: Option<String>,
    pub work: LiteralSearchWork,
}

/// Import `SearchHit` only for the public page type; the search module owns it.
pub use crate::search::SearchHit;

/// Typed fail-closed errors for the resumable literal search. No failure is
/// ever flattened into an empty `Exhausted` page.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LiteralSearchError {
    #[error("literal search snapshot pin {requested:?} does not match loaded snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("unsupported literal full-text query shape: {message}")]
    UnsupportedQueryShape { message: String },
    #[error("invalid literal full-text query: {message}")]
    InvalidQueryLiteral { message: String },
    #[error("literal search limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid literal search cursor: {reason}")]
    InvalidCursor { reason: String },
    #[error("unsupported literal search cursor version {version:?}")]
    UnsupportedCursorVersion { version: String },
    #[error(
        "literal search cursor snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    CursorSnapshotMismatch { requested: String, loaded: String },
    #[error("literal search cursor query does not match the requested literal query")]
    CursorQueryMismatch,
    #[error("literal search cursor case_sensitive flag does not match the requested query")]
    CursorCaseMismatch,
    #[error("literal search cursor does not advance its scan position")]
    NonAdvancingCursor,
    #[error("literal search cursor position is invalid: {reason}")]
    CursorPositionInvalid { reason: String },
    #[error("literal search cursor encoding exceeds {max} bytes (got {length})")]
    CursorTooLarge { length: usize, max: usize },
    #[error(
        "full-text search execution deadline exceeded after scanning {scanned_files} of {candidate_files} candidate files"
    )]
    DeadlineExceeded {
        scanned_files: usize,
        candidate_files: usize,
    },
    #[error("content is missing for pinned snapshot file {path:?}")]
    ContentMissing { path: String },
    #[error("literal full-text search failed: {message}")]
    Search { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodedLiteralCursor {
    pub from_file_rank: usize,
    pub from_byte_offset: usize,
    pub next_file_rank: usize,
    pub next_byte_offset: usize,
}

pub(crate) fn validate_literal_limit(limit: usize) -> Result<(), LiteralSearchError> {
    if !(1..=MAX_LITERAL_SEARCH_LIMIT).contains(&limit) {
        return Err(LiteralSearchError::InvalidLimit {
            limit,
            max: MAX_LITERAL_SEARCH_LIMIT,
        });
    }
    Ok(())
}

/// Accept exactly one non-empty legacy substring/phrase pattern and reject
/// regex, multi-pattern, file/lang/sym/neg-path filters and empty queries.
pub(crate) fn extract_single_literal(
    q: &Query,
) -> Result<(LiteralPatternKind, String, bool), LiteralSearchError> {
    if q.symbols().next().is_some() {
        return Err(LiteralSearchError::UnsupportedQueryShape {
            message: "sym: filters are not supported by literal resumable search".to_string(),
        });
    }
    if q.file_filters().next().is_some()
        || q.langs().next().is_some()
        || q.neg_paths().next().is_some()
    {
        return Err(LiteralSearchError::UnsupportedQueryShape {
            message: "file:/lang:/-path: filters are not supported by literal resumable search"
                .to_string(),
        });
    }
    if q.terms
        .iter()
        .any(|term| matches!(term, QueryTerm::Pattern(Pattern::Regex(_))))
    {
        return Err(LiteralSearchError::UnsupportedQueryShape {
            message: "regex patterns are not supported; use one literal substring or phrase"
                .to_string(),
        });
    }
    if q.terms.len() != 1 {
        return Err(LiteralSearchError::UnsupportedQueryShape {
            message: "literal resumable search requires exactly one substring or phrase pattern"
                .to_string(),
        });
    }
    let (kind, literal) = match &q.terms[0] {
        QueryTerm::Pattern(Pattern::Substring(value)) => {
            (LiteralPatternKind::Substring, value.as_str())
        }
        QueryTerm::Pattern(Pattern::Phrase(value)) => (LiteralPatternKind::Phrase, value.as_str()),
        _ => {
            return Err(LiteralSearchError::UnsupportedQueryShape {
                message:
                    "literal resumable search requires exactly one substring or phrase pattern"
                        .to_string(),
            });
        }
    };
    if literal.is_empty() {
        return Err(LiteralSearchError::InvalidQueryLiteral {
            message: "literal must not be empty".to_string(),
        });
    }
    if literal.len() > MAX_LITERAL_SEARCH_QUERY_BYTES {
        return Err(LiteralSearchError::InvalidQueryLiteral {
            message: format!("literal exceeds {MAX_LITERAL_SEARCH_QUERY_BYTES} UTF-8 bytes"),
        });
    }
    Ok((kind, literal.to_string(), q.case_sensitive))
}

pub(crate) fn literal_query_hash_hex(literal: &str) -> String {
    blake3::hash(literal.as_bytes()).to_hex().to_string()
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

fn decode_hex(text: &str, what: &str) -> Result<Vec<u8>, LiteralSearchError> {
    if text.is_empty() || !text.len().is_multiple_of(2) {
        return Err(LiteralSearchError::InvalidCursor {
            reason: format!("{what} hex length is invalid"),
        });
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0usize;
    while index < bytes.len() {
        let high = hex_nibble(bytes[index]).ok_or_else(|| LiteralSearchError::InvalidCursor {
            reason: format!("{what} is not lowercase hexadecimal"),
        })?;
        let low =
            hex_nibble(bytes[index + 1]).ok_or_else(|| LiteralSearchError::InvalidCursor {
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

fn parse_canonical_decimal(field: &str, what: &str) -> Result<u64, LiteralSearchError> {
    if field.is_empty() || !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(LiteralSearchError::InvalidCursor {
            reason: format!("{what} is not a non-negative decimal integer"),
        });
    }
    if field.len() > 1 && field.starts_with('0') {
        return Err(LiteralSearchError::InvalidCursor {
            reason: format!("{what} is not canonical decimal"),
        });
    }
    field
        .parse::<u64>()
        .map_err(|_| LiteralSearchError::InvalidCursor {
            reason: format!("{what} overflows u64"),
        })
}

pub(crate) fn encode_literal_cursor(
    snapshot_id: &str,
    literal: &str,
    kind: LiteralPatternKind,
    case_sensitive: bool,
    from: (usize, usize),
    next: (usize, usize),
) -> Result<String, LiteralSearchError> {
    let payload = format!(
        "{CURSOR_PREFIX}.{}.{}.{}.{}.{}.{}.{}.{}",
        encode_hex(snapshot_id.as_bytes()),
        literal_query_hash_hex(literal),
        kind.token_code(),
        if case_sensitive { "1" } else { "0" },
        from.0,
        from.1,
        next.0,
        next.1,
    );
    let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    let token = format!("{payload}.{checksum}");
    if token.len() > MAX_LITERAL_SEARCH_CURSOR_BYTES {
        return Err(LiteralSearchError::CursorTooLarge {
            length: token.len(),
            max: MAX_LITERAL_SEARCH_CURSOR_BYTES,
        });
    }
    Ok(token)
}

pub(crate) fn decode_literal_cursor(
    token: &str,
    loaded_snapshot_id: &str,
    literal: &str,
    kind: LiteralPatternKind,
    case_sensitive: bool,
    file_count: usize,
) -> Result<DecodedLiteralCursor, LiteralSearchError> {
    if token.is_empty() || !token.is_ascii() {
        return Err(LiteralSearchError::InvalidCursor {
            reason: "cursor is empty or not ASCII".to_string(),
        });
    }
    if token.len() > MAX_LITERAL_SEARCH_CURSOR_BYTES {
        return Err(LiteralSearchError::InvalidCursor {
            reason: format!("cursor exceeds {MAX_LITERAL_SEARCH_CURSOR_BYTES} bytes"),
        });
    }
    let version = token.split('.').next().unwrap_or("");
    if version != CURSOR_PREFIX {
        if let Some(version_suffix) = version.strip_prefix(CURSOR_PREFIX_STEM) {
            if !version_suffix.is_empty() {
                return Err(LiteralSearchError::UnsupportedCursorVersion {
                    version: version.to_string(),
                });
            }
        }
        return Err(LiteralSearchError::InvalidCursor {
            reason: "cursor version prefix is missing or invalid".to_string(),
        });
    }
    let fields: Vec<&str> = token.split('.').collect();
    if fields.len() != 10 {
        return Err(LiteralSearchError::InvalidCursor {
            reason: "cursor field count is invalid".to_string(),
        });
    }
    let checksum = fields[9];
    if checksum.len() != 64 {
        return Err(LiteralSearchError::InvalidCursor {
            reason: "cursor checksum length is invalid".to_string(),
        });
    }
    let payload = fields[..9].join(".");
    let expected_checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    if checksum != expected_checksum {
        return Err(LiteralSearchError::InvalidCursor {
            reason: "cursor checksum mismatch".to_string(),
        });
    }
    let pin_bytes = decode_hex(fields[1], "cursor snapshot pin")?;
    let requested_pin =
        String::from_utf8(pin_bytes).map_err(|_| LiteralSearchError::InvalidCursor {
            reason: "cursor snapshot pin is not UTF-8".to_string(),
        })?;
    let query_hash = fields[2];
    if query_hash.len() != 64
        || !query_hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(LiteralSearchError::InvalidCursor {
            reason: "cursor query hash is malformed".to_string(),
        });
    }
    let token_kind = LiteralPatternKind::from_token_code(fields[3]).ok_or_else(|| {
        LiteralSearchError::InvalidCursor {
            reason: "cursor pattern kind is invalid".to_string(),
        }
    })?;
    let token_case_sensitive = match fields[4] {
        "0" => false,
        "1" => true,
        _ => {
            return Err(LiteralSearchError::InvalidCursor {
                reason: "cursor case flag is invalid".to_string(),
            });
        }
    };
    let from_rank_u64 = parse_canonical_decimal(fields[5], "cursor from_file_rank")?;
    let from_offset_u64 = parse_canonical_decimal(fields[6], "cursor from_byte_offset")?;
    let next_rank_u64 = parse_canonical_decimal(fields[7], "cursor next_file_rank")?;
    let next_offset_u64 = parse_canonical_decimal(fields[8], "cursor next_byte_offset")?;
    let from_file_rank =
        usize::try_from(from_rank_u64).map_err(|_| LiteralSearchError::InvalidCursor {
            reason: "cursor from_file_rank overflows usize".to_string(),
        })?;
    let from_byte_offset =
        usize::try_from(from_offset_u64).map_err(|_| LiteralSearchError::InvalidCursor {
            reason: "cursor from_byte_offset overflows usize".to_string(),
        })?;
    let next_file_rank =
        usize::try_from(next_rank_u64).map_err(|_| LiteralSearchError::InvalidCursor {
            reason: "cursor next_file_rank overflows usize".to_string(),
        })?;
    let next_byte_offset =
        usize::try_from(next_offset_u64).map_err(|_| LiteralSearchError::InvalidCursor {
            reason: "cursor next_byte_offset overflows usize".to_string(),
        })?;

    if requested_pin != loaded_snapshot_id {
        return Err(LiteralSearchError::CursorSnapshotMismatch {
            requested: requested_pin,
            loaded: loaded_snapshot_id.to_string(),
        });
    }
    if token_kind != kind || query_hash != literal_query_hash_hex(literal) {
        return Err(LiteralSearchError::CursorQueryMismatch);
    }
    if token_case_sensitive != case_sensitive {
        return Err(LiteralSearchError::CursorCaseMismatch);
    }
    if file_count == 0 || from_file_rank >= file_count || next_file_rank >= file_count {
        return Err(LiteralSearchError::CursorPositionInvalid {
            reason: format!("cursor file rank is outside loaded snapshot range 0..{file_count}"),
        });
    }
    if next_file_rank < from_file_rank
        || (next_file_rank == from_file_rank && next_byte_offset <= from_byte_offset)
    {
        return Err(LiteralSearchError::NonAdvancingCursor);
    }
    Ok(DecodedLiteralCursor {
        from_file_rank,
        from_byte_offset,
        next_file_rank,
        next_byte_offset,
    })
}
