//! SQLite storage for file metadata, symbol identities, locations and
//! reference targets.
//!
//! Model (frozen in review):
//! - `symbols` is a logical identity, with no location.
//! - `symbol_locations` maps a symbol to any number of declaration/definition
//!   sites (byte ranges are the stored truth).
//! - `refs` describes occurrence sites only.
//! - `ref_targets` holds 0..N candidate targets per reference with rank and
//!   confidence (`heuristic` / `exact`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

use xref_core::path::path_lookup_key;

use crate::symbol_location::is_safe_repo_relative_path;

/// Identity conflicts (ambiguous or kind-incompatible overlaps). Aggregated
/// process-wide; never logged per request.
static ALIAS_CONFLICTS: AtomicU64 = AtomicU64::new(0);

/// Number of L1/L2 identity overlaps rejected so far (diagnostics only).
pub fn alias_conflict_count() -> u64 {
    ALIAS_CONFLICTS.load(Ordering::Relaxed)
}

/// Hard page cap independent of the HTTP clamp. Store callers cannot ask for
/// an unbounded span window.
pub const SPANS_PAGE_CAP_MAX: usize = 20_000;
/// Hard row budget for span evidence in one page. This bounds the join before
/// response serialization; individual spans beyond the budget are marked
/// incomplete with a reason instead of silently dropping ranges.
pub const SPANS_PAGE_EVIDENCE_ROW_BUDGET: usize = 16_384;
/// Maximum elementary overlap segments evaluated for one span. A span that
/// would need more segments is conservatively marked ambiguous/partial.
pub const MAX_SPAN_EVIDENCE_SEGMENTS: usize = 64;
/// Aggregate segment-evaluation budget for one spans page. Once exhausted,
/// remaining spans are conservatively marked ambiguous/partial instead of
/// silently claiming a resolved primary.
pub const SPANS_PAGE_SEGMENT_BUDGET: usize = 131_072;
/// Hard aggregate ref/target evidence tuple budget for one refs page. The
/// per-occurrence caps alone (1024 ref rows x 512 targets) could otherwise
/// multiply by the page limit (1000).
pub const REFS_PAGE_EVIDENCE_BUDGET: usize = 4_096;
/// Hard aggregate ref-row budget for one refs page. Counted before rows are
/// materialized so 1024 untargeted rows per occurrence cannot hide behind the
/// tuple budget.
pub const REFS_PAGE_ROW_BUDGET: usize = 8_192;
/// Hard aggregate target-row lookup budget for one refs page.
pub const REFS_PAGE_TARGET_ROW_BUDGET: usize = 16_384;
/// Do not start another occurrence with less than this much work left; defer
/// it to the next page instead of returning a tiny partial slice.
const REFS_OCCURRENCE_MIN_ROWS: usize = 16;
const REFS_OCCURRENCE_MIN_TARGETS: usize = 16;
/// Hard bounds for one include page. The line window is already bounded, but
/// a single line can declare many imports and targets can be long.
pub const INCLUDES_PAGE_ROW_MAX: usize = 4_096;
pub const INCLUDES_PAGE_BYTES_MAX: usize = 2 * 1024 * 1024;
/// Store-level page bounds. The HTTP layer applies the same limits, but direct
/// library callers must not be able to overflow a cast or request an unbounded
/// scan.
pub const REFS_PAGE_LIMIT_MAX: usize = 1_000;
pub const REFS_PAGE_OFFSET_MAX: usize = 10_000;
/// Hard row cap for materializing one symbol's declaration/definition
/// locations in any origin view. Exceeding it fails closed instead of
/// returning a silently truncated location list.
pub const SYMBOL_LOCATIONS_ROW_LIMIT: usize = 4_096;

/// Must remain index-driven from `ref_targets(symbol_id)`: only after a rare
/// requested/alias target selects occurrence keys do we expand complete
/// evidence. `tests::refs_page_selection_uses_reverse_index` pins the plan.
/// Default-view keyset postings. PK `(symbol_id,path,start_byte,end_byte)`
/// gives a direct ordered seek; no GROUP BY/ORDER BY over target postings.
const REFS_POSTINGS_KEYS_SQL: &str = "SELECT path, file_id, start_byte, end_byte,
            line, col, end_line, end_col
     FROM ref_occurrence_keys
     WHERE symbol_id=?1
       AND (path, start_byte, end_byte) > (?2, ?3, ?4)
     ORDER BY path, start_byte, end_byte
     LIMIT ?5";

/// Explicit-origin keyset seek. The PK prefix `(origin, symbol_id)` and
/// ordered suffix `(path,start_byte,end_byte)` make both offset and cursor
/// pages bounded seeks without re-grouping all target postings.
const REFS_ORIGIN_POSTINGS_KEYS_SQL: &str = "SELECT path, file_id, start_byte, end_byte,
            line, col, end_line, end_col
     FROM ref_origin_occurrence_keys
     WHERE origin=?1
       AND symbol_id=?2
       AND (path, start_byte, end_byte) > (?3, ?4, ?5)
     ORDER BY path, start_byte, end_byte
     LIMIT ?6";

/// Exact-path posting seeks. `path=?` is an equality prefix immediately after
/// the identity prefix, so non-target paths are pruned by the ordered primary
/// key; no post-filtering or prefix-page re-walk is performed.
const REFS_EXACT_PATH_POSTINGS_KEYS_SQL: &str = "SELECT path, file_id, start_byte, end_byte,
            line, col, end_line, end_col
     FROM ref_occurrence_keys
     WHERE symbol_id=?1 AND path=?2
     ORDER BY start_byte, end_byte
     LIMIT ?3";

const REFS_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL: &str = "SELECT path, file_id, start_byte, end_byte,
            line, col, end_line, end_col
     FROM ref_occurrence_keys
     WHERE symbol_id=?1 AND path=?2
       AND (start_byte, end_byte) > (?3, ?4)
     ORDER BY start_byte, end_byte
     LIMIT ?5";

const REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_SQL: &str = "SELECT path, file_id, start_byte, end_byte,
            line, col, end_line, end_col
     FROM ref_origin_occurrence_keys
     WHERE origin=?1 AND symbol_id=?2 AND path=?3
     ORDER BY start_byte, end_byte
     LIMIT ?4";

const REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL: &str =
    "SELECT path, file_id, start_byte, end_byte,
            line, col, end_line, end_col
     FROM ref_origin_occurrence_keys
     WHERE origin=?1 AND symbol_id=?2 AND path=?3
       AND (start_byte, end_byte) > (?4, ?5)
     ORDER BY start_byte, end_byte
     LIMIT ?6";

const REF_PATH_ALGORITHM: &str = "sqlite_ref_occurrence_keys_exact_path_pk_seek";

/// Opaque keyset position for refs paging. The caller encodes ownership
/// (snapshot/symbol/origin) alongside this last occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefOccurrenceCursor {
    pub path: String,
    pub start_byte: u32,
    pub end_byte: u32,
}

/// One bounded page of reference occurrences. `budget_reached` is true when
/// the aggregate evidence budget stopped occurrence enumeration before the
/// page limit; callers must not report that page as complete.
#[derive(Debug)]
pub struct RefsPage {
    pub locations: Vec<XrefLocation>,
    pub budget_reached: bool,
    /// Human-readable reason for the first budget that stopped this page.
    pub budget_reason: Option<String>,
    /// Work counters: rows actually materialized/looked up during this page.
    pub ref_rows_scanned: usize,
    pub target_rows_scanned: usize,
    pub evidence_tuples_scanned: usize,
}

impl std::ops::Deref for RefsPage {
    type Target = Vec<XrefLocation>;

    fn deref(&self) -> &Self::Target {
        &self.locations
    }
}

/// Continuation cursor for exact-path reference paging. Every condition is
/// embedded in the cursor and checked by the store: reusing a cursor with a
/// different snapshot, symbol, origin or path is a typed error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefPathCursor {
    pub snapshot_id: String,
    pub symbol_id: i64,
    pub origin: Option<String>,
    pub path: String,
    pub start_byte: u32,
    pub end_byte: u32,
}

/// One bounded keyset page for references restricted to one exact index path.
/// `terminal` is true only when the bounded enumeration is complete and no
/// continuation exists; budget-cut pages keep `budget_reached=true` and a
/// `next_cursor` when a returned occurrence exists. `posting_rows_fetched` and
/// `sqlite_vm_steps` are real measured work counters for the underlying
/// posting/expansion SQLite statements.
#[derive(Debug)]
pub struct RefPathPage {
    pub algorithm: &'static str,
    pub snapshot_id: String,
    pub symbol_id: i64,
    pub origin: Option<String>,
    pub path: String,
    pub limit: usize,
    pub locations: Vec<XrefLocation>,
    pub terminal: bool,
    /// True when `budget_reached` or any returned occurrence's evidence was
    /// cut by the existing per-occurrence/aggregate evidence budget.
    pub partial: bool,
    pub next_cursor: Option<RefPathCursor>,
    pub budget_reached: bool,
    pub budget_reason: Option<String>,
    pub ref_rows_scanned: usize,
    pub target_rows_scanned: usize,
    pub evidence_tuples_scanned: usize,
    pub posting_rows_fetched: usize,
    pub sqlite_vm_steps: usize,
}

impl std::ops::Deref for RefPathPage {
    type Target = Vec<XrefLocation>;

    fn deref(&self) -> &Self::Target {
        &self.locations
    }
}

/// Typed errors for exact-path reference queries. The API deliberately fails
/// closed when a fixed snapshot lacks the materialized postings instead of
/// scanning all refs, rebuilding an index or opening a write transaction.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RefPathQueryError {
    #[error("reference path snapshot pin {requested:?} does not match loaded snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("reference path query requires a loaded snapshot generation id")]
    SnapshotUnavailable,
    #[error("invalid exact index path filter: {reason}")]
    InvalidPath { reason: &'static str },
    #[error("reference path page limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("reference path page offset {offset} must be at most {max}")]
    InvalidOffset { offset: usize, max: usize },
    #[error("reference path cursor continuation requires offset=0, got {offset}")]
    CursorWithOffset { offset: usize },
    #[error(
        "reference path cursor is bound to {condition} {cursor_value:?}, not requested {requested_value:?}"
    )]
    CursorConditionMismatch {
        condition: &'static str,
        cursor_value: String,
        requested_value: String,
    },
    #[error(
        "reference path query unavailable for snapshot {snapshot_id:?}: required materialized posting {required} is missing; rebuild a fresh fixed snapshot in a new output directory (no implicit rebuild, fallback scan or write is performed)"
    )]
    PostingsUnavailable {
        snapshot_id: String,
        required: &'static str,
    },
    #[error(
        "reference path query requires an immutable read-only fixed snapshot; writable/mutable stores are rejected"
    )]
    MutableStoreUnavailable,
    #[error("reference path query storage error: {message}")]
    Storage { message: String },
}

struct RefsQueryInternal {
    page: RefsPage,
    posting_rows_fetched: usize,
    sqlite_vm_steps: usize,
    has_more_keys: bool,
}

const REFS_PAGE_KEYS_SQL: &str = "SELECT r.file_id, r.start_byte, r.end_byte,
            MIN(r.line), MIN(r.col), MIN(r.end_line), MIN(r.end_col), f.path
     FROM ref_targets req
     JOIN refs r ON r.id=req.ref_id
     JOIN files f ON f.id=r.file_id
     WHERE req.symbol_id IN (?1, ?2)
       AND ((?3 IS NULL AND (r.origin!='l1' OR NOT EXISTS (
               SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)))
            OR (?3 IS NOT NULL AND (r.origin=?3 OR (r.origin='l1' AND NOT EXISTS (
               SELECT 1 FROM document_coverage dc
               WHERE dc.file_id=r.file_id AND dc.origin=?3)))))
     GROUP BY r.file_id, r.start_byte, r.end_byte, f.path
     HAVING (?6 IS NULL
             OR f.path > ?6
             OR (f.path = ?6
                 AND (r.start_byte > ?7
                      OR (r.start_byte = ?7 AND r.end_byte > ?8))))
     ORDER BY f.path, r.start_byte, r.end_byte, MIN(r.line), MIN(r.col)
     LIMIT ?4 OFFSET ?5";

/// Second stage: expand one selected byte range. The composite
/// `idx_refs_occurrence` makes this bounded by the range, not by all refs in
/// the file; the row LIMIT also bounds dense untargeted evidence.
const REFS_EXPANSION_SQL: &str = "SELECT r.id, r.kind, r.resolution_status,
            r.candidates_truncated, r.candidate_count, r.origin
     FROM refs r
     WHERE r.file_id=?1 AND r.start_byte=?2 AND r.end_byte=?3
       AND ((?4 IS NULL AND (r.origin!='l1' OR NOT EXISTS (
               SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)))
            OR (?4 IS NOT NULL AND (r.origin=?4 OR (r.origin='l1' AND NOT EXISTS (
               SELECT 1 FROM document_coverage dc
               WHERE dc.file_id=r.file_id AND dc.origin=?4)))))
     ORDER BY r.origin, r.id
     LIMIT ?5";

/// Kind groups that may describe the same entity. Unknown SCIP kinds
/// (`symbol`, `local`, empty) cannot prove incompatibility; exact location
/// overlap remains the identity evidence.
fn kinds_compatible(a: &str, b: &str) -> bool {
    fn group(k: &str) -> Option<u8> {
        Some(match k {
            "function" | "method" | "constructor" => 1,
            "variable" | "field" | "parameter" => 2,
            "class" | "struct" | "union" | "interface" | "enum" | "trait" | "type_alias" => 3,
            _ => return None,
        })
    }
    match (group(a), group(b)) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS files (
  id             INTEGER PRIMARY KEY,
  doc_id         INTEGER NOT NULL UNIQUE,
  path           TEXT NOT NULL,
  path_key       TEXT NOT NULL UNIQUE,
  repo           TEXT,
  lang           TEXT NOT NULL,
  size           INTEGER NOT NULL,
  mtime          INTEGER NOT NULL,
  hash           TEXT NOT NULL,
  is_ascii       INTEGER NOT NULL,
  content_pack   TEXT NOT NULL,
  content_offset INTEGER NOT NULL,
  content_length INTEGER NOT NULL,
  indexed_at     INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS symbols (
  id        INTEGER PRIMARY KEY,
  scheme    TEXT NOT NULL,
  key       TEXT NOT NULL,
  raw_symbol TEXT,               -- original SCIP symbol when key is internal
  lang      TEXT NOT NULL,
  name      TEXT NOT NULL,
  kind      TEXT NOT NULL,
  container TEXT,
  signature TEXT,
  params    TEXT,
  scope     TEXT,                 -- 无歧义编码的完整作用域路径
  origin    TEXT NOT NULL,
  confidence TEXT NOT NULL DEFAULT 'heuristic',
  is_local  INTEGER NOT NULL DEFAULT 0,
  internal_linkage INTEGER NOT NULL DEFAULT 0,  -- C/C++ static or anonymous namespace
  UNIQUE(scheme, key)
);
CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);

CREATE TABLE IF NOT EXISTS symbol_locations (
  id         INTEGER PRIMARY KEY,
  symbol_id  INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  start_byte INTEGER NOT NULL,
  end_byte   INTEGER NOT NULL,
  line       INTEGER NOT NULL,
  col        INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  end_col    INTEGER NOT NULL,
  role       TEXT NOT NULL,
  origin     TEXT NOT NULL DEFAULT 'l1',
  confidence TEXT NOT NULL DEFAULT 'heuristic'
);
CREATE INDEX IF NOT EXISTS idx_symloc_symbol ON symbol_locations(symbol_id);
CREATE INDEX IF NOT EXISTS idx_symloc_file ON symbol_locations(file_id);

CREATE TABLE IF NOT EXISTS refs (
  id         INTEGER PRIMARY KEY,
  file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  start_byte INTEGER NOT NULL,
  end_byte   INTEGER NOT NULL,
  line       INTEGER NOT NULL,
  col        INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  end_col    INTEGER NOT NULL,
  name       TEXT NOT NULL,
  kind       TEXT NOT NULL,
  enclosing_key       TEXT,
  enclosing_symbol_id INTEGER REFERENCES symbols(id) ON DELETE SET NULL,
  resolution_status TEXT NOT NULL DEFAULT 'unresolved',
    -- resolved | ambiguous | unresolved | unsupported
  candidate_count   INTEGER,
  candidates_truncated INTEGER NOT NULL DEFAULT 0,
  origin     TEXT NOT NULL DEFAULT 'l1'
);
CREATE INDEX IF NOT EXISTS idx_refs_file ON refs(file_id);
CREATE INDEX IF NOT EXISTS idx_refs_occurrence ON refs(file_id, start_byte, end_byte, origin);
CREATE INDEX IF NOT EXISTS idx_refs_origin ON refs(origin);
CREATE INDEX IF NOT EXISTS idx_refs_enclosing ON refs(enclosing_symbol_id);

CREATE TABLE IF NOT EXISTS ref_targets (
  ref_id     INTEGER NOT NULL REFERENCES refs(id) ON DELETE CASCADE,
  symbol_id  INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  rank       INTEGER NOT NULL,
  origin     TEXT NOT NULL,
  confidence TEXT NOT NULL,
  PRIMARY KEY (ref_id, symbol_id)
);
CREATE INDEX IF NOT EXISTS idx_reftargets_symbol ON ref_targets(symbol_id);

-- Ordered default-view occurrence keys. Populated after resolution/import from
-- refs visible under the default origin rule (L1 only for uncovered files,
-- non-L1 for covered files). PK order is the keyset seek order.
CREATE TABLE IF NOT EXISTS ref_occurrence_keys (
  symbol_id  INTEGER NOT NULL,
  file_id    INTEGER NOT NULL,
  path       TEXT NOT NULL,
  start_byte INTEGER NOT NULL,
  end_byte   INTEGER NOT NULL,
  line       INTEGER NOT NULL,
  col        INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  end_col    INTEGER NOT NULL,
  PRIMARY KEY(symbol_id, path, start_byte, end_byte)
) WITHOUT ROWID;

-- Explicit-origin ordered keysets. PK prefix (origin, symbol_id) plus the
-- ordered range suffix gives a direct keyset seek for deep origin-filtered
-- pages; origins absent from this table (old snapshots or unknown contexts)
-- use the exact bounded fallback query.
CREATE TABLE IF NOT EXISTS ref_origin_occurrence_keys (
  origin     TEXT NOT NULL,
  symbol_id  INTEGER NOT NULL,
  file_id    INTEGER NOT NULL,
  path       TEXT NOT NULL,
  start_byte INTEGER NOT NULL,
  end_byte   INTEGER NOT NULL,
  line       INTEGER NOT NULL,
  col        INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  end_col    INTEGER NOT NULL,
  PRIMARY KEY(origin, symbol_id, path, start_byte, end_byte)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS document_coverage (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  origin  TEXT NOT NULL,
  state   TEXT NOT NULL,
  PRIMARY KEY (file_id, origin)
);
CREATE INDEX IF NOT EXISTS idx_coverage_origin ON document_coverage(origin);

CREATE TABLE IF NOT EXISTS includes (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  target  TEXT NOT NULL,
  quoted  INTEGER NOT NULL,
  kind    TEXT NOT NULL,
  line    INTEGER NOT NULL,
  col     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_includes_file ON includes(file_id);

-- Snapshot-local SCIP SymbolInformation.relationships evidence. Every edge
-- belongs to an existing source document (NOT NULL, cascades with that file)
-- and is unique per origin/raw endpoints/four flags. The source_file_id
-- provenance strategy is deterministic minimum file id (see
-- apply_scip_document).
CREATE TABLE IF NOT EXISTS symbol_relationships (
  id                    INTEGER PRIMARY KEY,
  origin                TEXT NOT NULL,
  source_symbol_id      INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  target_symbol_id      INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  source_raw_symbol     TEXT NOT NULL,
  target_raw_symbol     TEXT NOT NULL,
  source_file_id        INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  is_reference          INTEGER NOT NULL,
  is_implementation     INTEGER NOT NULL,
  is_type_definition    INTEGER NOT NULL,
  is_definition         INTEGER NOT NULL,
  UNIQUE(origin, source_raw_symbol, target_raw_symbol,
         is_reference, is_implementation, is_type_definition, is_definition)
);
CREATE INDEX IF NOT EXISTS idx_relationships_origin ON symbol_relationships(origin);
CREATE INDEX IF NOT EXISTS idx_relationships_source ON symbol_relationships(source_symbol_id);
CREATE INDEX IF NOT EXISTS idx_relationships_target ON symbol_relationships(target_symbol_id);
-- Explicit-origin one-hop queries seek both endpoint and origin and preserve
-- row-id order directly in the index, so LIMIT bounds the scanned rows rather
-- than filtering an unbounded endpoint fan-out.
CREATE INDEX IF NOT EXISTS idx_relationships_source_origin
  ON symbol_relationships(source_symbol_id, origin, id);
CREATE INDEX IF NOT EXISTS idx_relationships_target_origin
  ON symbol_relationships(target_symbol_id, origin, id);
"#;

/// Bounded sample limit used in relationship canonicalization/inheritance
/// failures. Errors report the total number of affected edges plus at most
/// this many origin/id/reason samples; never an unbounded row dump.
pub(crate) const RELATIONSHIP_ISSUE_SAMPLE_LIMIT: usize = 8;

#[derive(Debug, Clone)]
pub(crate) struct RelationshipIssue {
    pub origin: String,
    pub relationship_id: i64,
    pub reason: &'static str,
}

#[derive(Debug, Default)]
pub(crate) struct RelationshipIssues {
    pub total: usize,
    pub samples: Vec<RelationshipIssue>,
}

impl RelationshipIssues {
    pub(crate) fn record(&mut self, origin: &str, relationship_id: i64, reason: &'static str) {
        self.total += 1;
        if self.samples.len() < RELATIONSHIP_ISSUE_SAMPLE_LIMIT {
            self.samples.push(RelationshipIssue {
                origin: origin.to_string(),
                relationship_id,
                reason,
            });
        }
    }

    pub(crate) fn fail_if_any(&self, action: &str) -> Result<()> {
        if self.total == 0 {
            return Ok(());
        }
        let samples = self
            .samples
            .iter()
            .map(|s| {
                format!(
                    "origin={:?} relationship_id={} reason={}",
                    s.origin, s.relationship_id, s.reason
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!(
            "{action}: {} affected edge(s) (sample_limit={}, shown={}): {samples}",
            self.total,
            RELATIONSHIP_ISSUE_SAMPLE_LIMIT,
            self.samples.len()
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScipMetadataView<'a> {
    pub(crate) raw_symbol: Option<&'a str>,
    pub(crate) name: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) container: Option<&'a str>,
}

/// Shared metadata conflict rule for descriptor, relationship endpoint and
/// canonicalization paths. Placeholders (`kind='external'`) may be
/// materialized by a real descriptor, but explicit raw-symbol disagreements
/// and conflicting real descriptors fail closed.
pub(crate) fn scip_metadata_conflict(
    existing: ScipMetadataView<'_>,
    incoming: ScipMetadataView<'_>,
) -> bool {
    let existing_placeholder = existing.kind == "external";
    let incoming_placeholder = incoming.kind == "external";
    if existing_placeholder || incoming_placeholder {
        return match (existing.raw_symbol, incoming.raw_symbol) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
    }
    existing.raw_symbol != incoming.raw_symbol
        || existing.name != incoming.name
        || existing.kind != incoming.kind
        || existing.container != incoming.container
}

#[derive(Debug, Clone)]
pub(crate) struct ScipSymbolMetaRow {
    pub(crate) id: i64,
    pub(crate) raw_symbol: Option<String>,
    pub(crate) lang: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) container: Option<String>,
    pub(crate) signature: Option<String>,
    pub(crate) params: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) confidence: String,
    pub(crate) is_local: i64,
    pub(crate) internal_linkage: i64,
}

impl ScipSymbolMetaRow {
    pub(crate) fn view(&self) -> ScipMetadataView<'_> {
        ScipMetadataView {
            raw_symbol: self.raw_symbol.as_deref(),
            name: &self.name,
            kind: &self.kind,
            container: self.container.as_deref(),
        }
    }
}

fn map_scip_symbol_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScipSymbolMetaRow> {
    Ok(ScipSymbolMetaRow {
        id: r.get(0)?,
        raw_symbol: r.get(1)?,
        lang: r.get(2)?,
        name: r.get(3)?,
        kind: r.get(4)?,
        container: r.get(5)?,
        signature: r.get(6)?,
        params: r.get(7)?,
        scope: r.get(8)?,
        confidence: r.get(9)?,
        is_local: r.get(10)?,
        internal_linkage: r.get(11)?,
    })
}

pub(crate) fn query_scip_symbol(conn: &Connection, key: &str) -> Result<Option<ScipSymbolMetaRow>> {
    Ok(conn
        .query_row(
            "SELECT id, raw_symbol, lang, name, kind, container, signature, params, scope,
                    confidence, is_local, internal_linkage
             FROM symbols WHERE scheme='scip' AND key=?1",
            params![key],
            map_scip_symbol_row,
        )
        .optional()?)
}

pub(crate) fn query_scip_symbol_by_id(
    conn: &Connection,
    id: i64,
) -> Result<Option<ScipSymbolMetaRow>> {
    Ok(conn
        .query_row(
            "SELECT id, raw_symbol, lang, name, kind, container, signature, params, scope,
                    confidence, is_local, internal_linkage
             FROM symbols WHERE scheme='scip' AND id=?1",
            params![id],
            map_scip_symbol_row,
        )
        .optional()?)
}

/// Format-22 invariant check: a loaded/imported DB must carry the built-in
/// relationship constraints, not a legacy table that silently lacks UNIQUE /
/// NOT NULL. Failure is fail-closed and tells the operator to rebuild.
pub(crate) fn verify_relationship_schema(conn: &Connection) -> Result<()> {
    let ddl: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='symbol_relationships'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(ddl) = ddl else {
        anyhow::bail!("symbol_relationships table is missing; rebuild with `xref index`");
    };
    anyhow::ensure!(
        ddl.to_ascii_uppercase().contains("UNIQUE"),
        "symbol_relationships table is missing the UNIQUE edge constraint; rebuild with `xref index`"
    );
    let mut stmt = conn.prepare("PRAGMA table_info(symbol_relationships)")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?)))?;
    let mut source_file_not_null = false;
    for row in rows {
        let (name, notnull) = row?;
        if name == "source_file_id" {
            source_file_not_null = notnull == 1;
        }
    }
    anyhow::ensure!(
        source_file_not_null,
        "symbol_relationships.source_file_id must be NOT NULL; rebuild with `xref index`"
    );
    Ok(())
}

fn ensure_relationship_endpoint(
    tx: &rusqlite::Transaction<'_>,
    ids: &HashMap<String, i64>,
    key: &str,
    raw: &str,
    origin: &str,
    confidence: &str,
) -> Result<i64> {
    if let Some(id) = ids.get(key) {
        return Ok(*id);
    }
    if let Some(existing) = query_scip_symbol(tx, key)? {
        let incoming = ScipMetadataView {
            raw_symbol: Some(raw),
            name: raw,
            kind: "external",
            container: None,
        };
        anyhow::ensure!(
            !scip_metadata_conflict(existing.view(), incoming),
            "SCIP symbol metadata conflict for {key} (origin {origin}); \
             relationship endpoint {raw} conflicts with existing symbol metadata"
        );
        return Ok(existing.id);
    }
    // Preserve exact external endpoints even when no local document/occurrence
    // defines them. A later real descriptor may materialize this placeholder.
    tx.execute(
        "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,origin,confidence)
         VALUES('scip',?1,?2,'',?3,'external',NULL,?4,?5)",
        params![key, raw, raw, origin, confidence],
    )?;
    Ok(tx.last_insert_rowid())
}

enum CanonicalEndpoint {
    Resolved(i64),
    Conflict,
}

/// Find or materialize a SCIP symbol under an exact canonical endpoint key.
/// Existing canonical rows win when metadata is compatible (global identities
/// stay shared); a placeholder is materialized by real old-row metadata and
/// takes the repairing relationship's origin. Conflicting metadata fails
/// closed through `CanonicalEndpoint::Conflict`.
fn canonical_endpoint_symbol_id(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    raw: &str,
    origin: &str,
    fallback_old_id: i64,
) -> Result<CanonicalEndpoint> {
    let existing = query_scip_symbol(tx, key)?;
    let fallback = query_scip_symbol_by_id(tx, fallback_old_id)?;
    let mut incoming = fallback.unwrap_or_else(|| ScipSymbolMetaRow {
        id: 0,
        raw_symbol: Some(raw.to_string()),
        lang: String::new(),
        name: raw.to_string(),
        kind: "external".to_string(),
        container: None,
        signature: None,
        params: None,
        scope: None,
        confidence: "heuristic".to_string(),
        is_local: 0,
        internal_linkage: 0,
    });
    if incoming.raw_symbol.is_none() {
        incoming.raw_symbol = Some(raw.to_string());
    }
    if let Some(existing) = existing {
        if scip_metadata_conflict(existing.view(), incoming.view()) {
            return Ok(CanonicalEndpoint::Conflict);
        }
        if existing.kind == "external" && incoming.kind != "external" {
            tx.execute(
                "UPDATE symbols SET raw_symbol=?1, lang=?2, name=?3, kind=?4, container=?5,
                        signature=?6, params=?7, scope=?8, origin=?9, confidence=?10,
                        is_local=?11, internal_linkage=?12
                 WHERE id=?13",
                params![
                    incoming.raw_symbol,
                    incoming.lang,
                    incoming.name,
                    incoming.kind,
                    incoming.container,
                    incoming.signature,
                    incoming.params,
                    incoming.scope,
                    origin,
                    incoming.confidence,
                    incoming.is_local,
                    incoming.internal_linkage,
                    existing.id
                ],
            )?;
        }
        return Ok(CanonicalEndpoint::Resolved(existing.id));
    }
    tx.execute(
        "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,
                             signature,params,scope,origin,confidence,is_local,internal_linkage)
         VALUES('scip',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            key,
            incoming.raw_symbol,
            incoming.lang,
            incoming.name,
            incoming.kind,
            incoming.container,
            incoming.signature,
            incoming.params,
            incoming.scope,
            origin,
            incoming.confidence,
            incoming.is_local,
            incoming.internal_linkage
        ],
    )?;
    Ok(CanonicalEndpoint::Resolved(tx.last_insert_rowid()))
}

fn map_relationship_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScipRelationshipRow> {
    Ok(ScipRelationshipRow {
        origin: r.get(0)?,
        source_symbol: r.get(1)?,
        target_symbol: r.get(2)?,
        source_symbol_id: r.get(3)?,
        target_symbol_id: r.get(4)?,
        source_file_id: r.get(5)?,
        is_reference: r.get::<_, i64>(6)? != 0,
        is_implementation: r.get::<_, i64>(7)? != 0,
        is_type_definition: r.get::<_, i64>(8)? != 0,
        is_definition: r.get::<_, i64>(9)? != 0,
    })
}

/// Default one-hop relationship page size.
pub const DEFAULT_RELATIONSHIP_LIMIT: usize = 20;
/// Hard cap for one-hop relationship queries; larger requests are rejected.
pub const MAX_RELATIONSHIP_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationshipDirection {
    Incoming,
    Outgoing,
}

impl RelationshipDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
        }
    }
}

/// One stored one-hop relationship edge. Only persisted evidence is exposed:
/// origin, raw endpoint identities, stored symbol ids, source document
/// provenance and the four stored SCIP flags. No span/location is fabricated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipEdge {
    pub relationship_id: i64,
    pub origin: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub source_symbol_id: i64,
    pub target_symbol_id: i64,
    pub source_file_id: Option<i64>,
    /// Existing source-document path from `files` (None if the row is legacy/corrupt).
    pub source_file: Option<String>,
    pub is_reference: bool,
    pub is_implementation: bool,
    pub is_type_definition: bool,
    pub is_definition: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipPage {
    pub snapshot_id: String,
    pub symbol_id: i64,
    pub direction: RelationshipDirection,
    pub origin: Option<String>,
    pub limit: usize,
    pub edges: Vec<RelationshipEdge>,
    pub truncated: bool,
}

#[derive(Debug, Error)]
pub enum RelationshipQueryError {
    #[error(
        "relationship query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("relationship limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("unknown symbol handle {symbol_id} in snapshot {snapshot_id:?}")]
    UnknownSymbol { snapshot_id: String, symbol_id: i64 },
    #[error(
        "snapshot lacks required relationship origin index {index}; build a fresh index in a new output directory and re-import SCIP with the original origin(s)"
    )]
    MissingOriginIndex { index: &'static str },
    #[error(transparent)]
    Store(#[from] anyhow::Error),
}

const RELATIONSHIP_ONE_HOP_OUTGOING_SQL: &str =
    "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
        r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
 FROM symbol_relationships r
 LEFT JOIN files f ON f.id = r.source_file_id
 WHERE r.source_symbol_id=?1
 ORDER BY r.id
 LIMIT ?2";

const RELATIONSHIP_ONE_HOP_OUTGOING_ORIGIN_SQL: &str =
    "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
        r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
 FROM symbol_relationships r
 LEFT JOIN files f ON f.id = r.source_file_id
 WHERE r.source_symbol_id=?1 AND r.origin=?2
 ORDER BY r.id
 LIMIT ?3";

const RELATIONSHIP_ONE_HOP_INCOMING_SQL: &str =
    "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
        r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
 FROM symbol_relationships r
 LEFT JOIN files f ON f.id = r.source_file_id
 WHERE r.target_symbol_id=?1
 ORDER BY r.id
 LIMIT ?2";

const RELATIONSHIP_ONE_HOP_INCOMING_ORIGIN_SQL: &str =
    "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
        r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
 FROM symbol_relationships r
 LEFT JOIN files f ON f.id = r.source_file_id
 WHERE r.target_symbol_id=?1 AND r.origin=?2
 ORDER BY r.id
 LIMIT ?3";

fn map_relationship_edge(r: &rusqlite::Row<'_>) -> rusqlite::Result<RelationshipEdge> {
    Ok(RelationshipEdge {
        relationship_id: r.get(0)?,
        origin: r.get(1)?,
        source_symbol: r.get(2)?,
        target_symbol: r.get(3)?,
        source_symbol_id: r.get(4)?,
        target_symbol_id: r.get(5)?,
        source_file_id: r.get(6)?,
        source_file: r.get(7)?,
        is_reference: r.get::<_, i64>(8)? != 0,
        is_implementation: r.get::<_, i64>(9)? != 0,
        is_type_definition: r.get::<_, i64>(10)? != 0,
        is_definition: r.get::<_, i64>(11)? != 0,
    })
}

/// Resolution status values stored in `refs.resolution_status`.
pub const STATUS_UNRESOLVED: &str = "unresolved";
pub const STATUS_RESOLVED: &str = "resolved";
pub const STATUS_AMBIGUOUS: &str = "ambiguous";
pub const STATUS_UNSUPPORTED: &str = "unsupported";

#[derive(Debug, Clone)]
pub struct SymbolRow {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub file_id: i64,
    pub line: u32,
    pub col: u32,
    pub container: Option<String>,
    pub scope: Option<String>,
    pub is_local: bool,
}

/// One persisted SCIP relationship row in the current snapshot. Raw endpoint
/// strings are the producer's exact SCIP symbol spellings; the symbol ids may
/// point to local symbols or to external placeholders without locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipRelationshipRow {
    pub origin: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub source_symbol_id: i64,
    pub target_symbol_id: i64,
    pub source_file_id: Option<i64>,
    pub is_reference: bool,
    pub is_implementation: bool,
    pub is_type_definition: bool,
    pub is_definition: bool,
}

#[derive(Debug, Clone)]
pub struct RefRow {
    pub id: i64,
    pub file_id: i64,
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub col: u32,
    pub enclosing_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FileMeta {
    pub id: i64,
    pub doc_id: u32,
    pub path: String,
    pub lang: String,
    pub size: u64,
    pub mtime: i64,
    /// BLAKE3 hex of the captured bytes, as recorded at capture time.
    pub hash: String,
    pub is_ascii: bool,
    pub content_pack: String,
    pub content_offset: u64,
    pub content_length: u64,
}

pub struct FileSearchRow {
    pub path: String,
    pub lang: Option<String>,
    pub size: i64,
    pub mtime: i64,
}

/// Input for `Store::insert_file`.
pub struct FileInsert<'a> {
    pub doc_id: u32,
    pub path: &'a str,
    pub repo: Option<&'a str>,
    pub lang: &'a str,
    pub size: u64,
    pub mtime: i64,
    pub hash: &'a str,
    pub is_ascii: bool,
    pub content_pack: &'a str,
    pub content_offset: u64,
    pub content_length: u64,
}

/// Immutable snapshot path lookup used by include resolution. Built once per
/// `Store`, not once per click. Keys preserve exact case.
pub struct IncludePathIndex {
    paths: HashMap<i64, String>,
    exact: HashMap<String, i64>,
    basename: HashMap<String, Vec<i64>>,
}

impl IncludePathIndex {
    fn build(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare("SELECT id, path FROM files")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let paths: HashMap<i64, String> = rows.collect::<rusqlite::Result<_>>()?;
        Ok(Self::from_paths(&paths))
    }

    pub(crate) fn from_paths(paths: &HashMap<i64, String>) -> Self {
        let mut exact = HashMap::new();
        let mut basename: HashMap<String, Vec<i64>> = HashMap::new();
        for (id, path) in paths {
            exact.insert(path.clone(), *id);
            let base = path.rsplit('/').next().unwrap_or(path).to_string();
            basename.entry(base).or_default().push(*id);
        }
        for ids in basename.values_mut() {
            ids.sort_unstable();
        }
        Self {
            paths: paths.clone(),
            exact,
            basename,
        }
    }

    pub fn path(&self, id: i64) -> Option<&str> {
        self.paths.get(&id).map(String::as_str)
    }

    pub fn exact(&self, path: &str) -> Option<i64> {
        self.exact.get(path).copied()
    }

    pub fn basename(&self, base: &str) -> &[i64] {
        self.basename.get(base).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn all(&self) -> impl Iterator<Item = (&i64, &String)> {
        self.paths.iter()
    }
}

pub struct Store {
    conn: Connection,
    db_path: std::path::PathBuf,
    /// True only for an immutable published snapshot opened through
    /// `Store::open`. Mutable build/staging stores must never serve the
    /// materialized postings table: public write paths can change refs,
    /// targets or coverage without rebuilding it.
    read_only: bool,
    /// Shared across SQLite workers of the same snapshot; built once per
    /// generation DB path.
    include_index: OnceLock<Arc<IncludePathIndex>>,
}

fn canonical_database_path(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("canonicalize database {}", path.display()))
}

const ENCLOSING_PLAN_TEMP_DDL: &str = "CREATE TEMP TABLE IF NOT EXISTS enclosing_plan(
               r INTEGER PRIMARY KEY, s INTEGER NOT NULL);";
const MERGE_PLAN_TEMP_DDL: &str = "CREATE TEMP TABLE IF NOT EXISTS merge_plan(
               decl INTEGER PRIMARY KEY, def INTEGER NOT NULL);";

fn query_temp_store(conn: &Connection) -> Result<i32> {
    let value: i32 = conn
        .query_row("PRAGMA temp_store", [], |row| row.get(0))
        .context("query PRAGMA temp_store")?;
    if !(0..=2).contains(&value) {
        anyhow::bail!("unsupported PRAGMA temp_store value {value}");
    }
    Ok(value)
}

fn temp_schema_objects(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn
        .prepare("SELECT type, name FROM temp.sqlite_master ORDER BY type, name")
        .context("inspect TEMP schema objects")?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .context("query TEMP schema objects")?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect TEMP schema objects")
}

type TempTableInfoRow = (i64, String, String, i64, Option<String>, i64);

#[derive(Clone, Copy)]
struct ExpectedTempColumn {
    cid: i64,
    name: &'static str,
    decl_type: &'static str,
    notnull: i64,
    default: Option<&'static str>,
    pk: i64,
}

fn normalize_temp_table_sql(sql: &str) -> String {
    let normalized = sql
        .trim()
        .trim_end_matches(';')
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    normalized
        .strip_prefix("create temp table if not exists ")
        .map(|rest| format!("create table {rest}"))
        .unwrap_or(normalized)
}

fn verify_internal_temp_table_shape(
    conn: &Connection,
    table: &str,
    expected_ddl: &str,
    expected_columns: &[ExpectedTempColumn],
) -> Result<()> {
    let pragma = format!("PRAGMA temp.table_info({table})");
    let mut stmt = conn
        .prepare(&pragma)
        .with_context(|| format!("inspect internal TEMP table {table}"))?;
    let actual = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .with_context(|| format!("query internal TEMP table {table} info"))?
        .collect::<rusqlite::Result<Vec<TempTableInfoRow>>>()
        .with_context(|| format!("collect internal TEMP table {table} info"))?;
    let matches_columns = actual.len() == expected_columns.len()
        && actual
            .iter()
            .zip(expected_columns)
            .all(|(actual, expected)| {
                actual.0 == expected.cid
                    && actual.1 == expected.name
                    && actual.2 == expected.decl_type
                    && actual.3 == expected.notnull
                    && actual.4.as_deref() == expected.default
                    && actual.5 == expected.pk
            });
    if !matches_columns {
        anyhow::bail!(
            "refusing to change PRAGMA temp_store because TEMP table {table} does not match the exact internal scratch schema (columns={actual:?})"
        );
    }
    let stored_sql: String = conn
        .query_row(
            "SELECT sql FROM temp.sqlite_master WHERE type='table' AND name=?1",
            [table],
            |row| row.get(0),
        )
        .with_context(|| format!("read internal TEMP table {table} SQL"))?;
    if normalize_temp_table_sql(&stored_sql) != normalize_temp_table_sql(expected_ddl) {
        anyhow::bail!(
            "refusing to change PRAGMA temp_store because TEMP table {table} definition/constraints do not exactly match internal scratch DDL"
        );
    }
    let mut index_stmt = conn
        .prepare(&format!("PRAGMA temp.index_list({table})"))
        .with_context(|| format!("inspect internal TEMP table {table} indexes"))?;
    let mut indexes = index_stmt
        .query([])
        .with_context(|| format!("query internal TEMP table {table} indexes"))?;
    if indexes
        .next()
        .with_context(|| format!("read internal TEMP table {table} index row"))?
        .is_some()
    {
        anyhow::bail!(
            "refusing to change PRAGMA temp_store because TEMP table {table} has unexpected indexes/constraints"
        );
    }
    Ok(())
}

fn ensure_internal_temp_table_matches(conn: &Connection, name: &str) -> Result<()> {
    match name {
        "enclosing_plan" => verify_internal_temp_table_shape(
            conn,
            name,
            ENCLOSING_PLAN_TEMP_DDL,
            &[
                ExpectedTempColumn {
                    cid: 0,
                    name: "r",
                    decl_type: "INTEGER",
                    notnull: 0,
                    default: None,
                    pk: 1,
                },
                ExpectedTempColumn {
                    cid: 1,
                    name: "s",
                    decl_type: "INTEGER",
                    notnull: 1,
                    default: None,
                    pk: 0,
                },
            ],
        ),
        "merge_plan" => verify_internal_temp_table_shape(
            conn,
            name,
            MERGE_PLAN_TEMP_DDL,
            &[
                ExpectedTempColumn {
                    cid: 0,
                    name: "decl",
                    decl_type: "INTEGER",
                    notnull: 0,
                    default: None,
                    pk: 1,
                },
                ExpectedTempColumn {
                    cid: 1,
                    name: "def",
                    decl_type: "INTEGER",
                    notnull: 1,
                    default: None,
                    pk: 0,
                },
            ],
        ),
        _ => anyhow::bail!("unexpected internal TEMP table {name}"),
    }
}

/// Changing `PRAGMA temp_store` clears SQLite's TEMP schema. Before switching
/// away from a caller's non-FILE setting, only the known empty internal
/// scratch tables (`enclosing_plan`, `merge_plan`) may be discarded; their
/// full SQLite metadata (columns/types/NOT NULL/PK/default), normalized DDL
/// and absence of extra indexes/constraints must match exactly. Any other
/// TEMP table/view/index/trigger or non-empty scratch state is caller state
/// and must fail closed without changing pragma/persistent state.
fn ensure_posting_temp_store_switch_safe(conn: &Connection) -> Result<()> {
    for (kind, name) in temp_schema_objects(conn)? {
        match (kind.as_str(), name.as_str()) {
            ("table", "enclosing_plan") | ("table", "merge_plan") => {
                ensure_internal_temp_table_matches(conn, &name)?;
            }
            _ => {
                anyhow::bail!(
                    "refusing to change PRAGMA temp_store because TEMP schema contains non-discardable {kind} {name}; SQLite clears TEMP schema when temp_store changes; drop caller TEMP objects or use temp_store=FILE (1) before posting rebuild"
                );
            }
        }
        let count: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM temp.\"{name}\""),
                [],
                |row| row.get(0),
            )
            .with_context(|| format!("count internal TEMP scratch table {name}"))?;
        if count != 0 {
            anyhow::bail!(
                "refusing to change PRAGMA temp_store because internal TEMP scratch table {name} is not empty ({count} rows); SQLite clears TEMP schema when temp_store changes"
            );
        }
    }
    Ok(())
}

fn set_temp_store_exact(conn: &Connection, expected: i32, phase: &str) -> Result<()> {
    let mode = match expected {
        0 => "DEFAULT",
        1 => "FILE",
        2 => "MEMORY",
        _ => anyhow::bail!("unsupported PRAGMA temp_store target {expected}"),
    };
    conn.execute_batch(&format!("PRAGMA temp_store={mode}"))
        .with_context(|| format!("{phase}: set PRAGMA temp_store={mode}"))?;
    let actual = query_temp_store(conn)
        .with_context(|| format!("{phase}: verify PRAGMA temp_store={mode}"))?;
    if actual != expected {
        anyhow::bail!(
            "{phase}: PRAGMA temp_store did not take effect (actual={actual}, expected={expected} {mode})"
        );
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static TEST_POSTING_REBUILD_FAILPOINT: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn arm_test_posting_rebuild_failpoint(stage: &'static str) {
    TEST_POSTING_REBUILD_FAILPOINT.with(|cell| cell.set(Some(stage)));
}

#[cfg(test)]
fn maybe_fail_test_posting_rebuild(stage: &str) -> Result<()> {
    TEST_POSTING_REBUILD_FAILPOINT.with(|cell| {
        if cell.get() == Some(stage) {
            cell.set(None);
            anyhow::bail!("injected posting rebuild failure at test stage {stage}");
        }
        Ok(())
    })
}

impl Store {
    pub fn create(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        let db_path = canonical_database_path(path)?;
        conn.execute_batch(
            "PRAGMA page_size=8192;
             PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA temp_store=MEMORY;",
        )?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn,
            db_path,
            read_only: false,
            include_index: OnceLock::new(),
        })
    }

    pub fn open(path: &Path) -> Result<Self> {
        // Lock the real database file path at open time; later CWD changes
        // must never re-resolve a relative path to a different file.
        let db_path = canonical_database_path(path)?;
        let conn = Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open {}", db_path.display()))?;
        Ok(Self {
            conn,
            db_path,
            read_only: true,
            include_index: OnceLock::new(),
        })
    }

    /// Opt-in truly non-writing immutable read-only connection
    /// (`mode=ro&immutable=1` + `PRAGMA query_only=ON`). Used only by the
    /// diagnostic probe path so opening a fixed published generation never
    /// creates `index.sqlite-wal`/`index.sqlite-shm` in the read-only index
    /// tree. Default production `Store::open` behavior is unchanged.
    pub fn open_immutable(path: &Path) -> Result<Self> {
        let db_path = canonical_database_path(path)?;
        let uri = crate::symbol_trigram_offline::immutable_sqlite_uri(&db_path)
            .map_err(|error| anyhow::anyhow!("build immutable SQLite URI: {error}"))?;
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&uri, flags)
            .with_context(|| format!("open immutable {}", db_path.display()))?;
        conn.execute_batch("PRAGMA query_only=ON;")
            .with_context(|| format!("set query_only on immutable {}", db_path.display()))?;
        Ok(Self {
            conn,
            db_path,
            read_only: true,
            include_index: OnceLock::new(),
        })
    }

    /// Open a copied/staged index database for writing.
    pub fn open_rw(path: &Path) -> Result<Self> {
        // Lock the real database file path at open time; later CWD changes
        // must never re-resolve a relative path to a different file.
        let db_path = canonical_database_path(path)?;
        let conn =
            Connection::open(&db_path).with_context(|| format!("open {}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA page_size=8192;
             PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;
             PRAGMA temp_store=MEMORY;",
        )?;
        // No schema patching here: format-22 databases already carry the
        // symbol_relationships constraints. Callers must reject older formats
        // explicitly instead of silently inheriting a table without UNIQUE.
        Ok(Self {
            conn,
            db_path,
            read_only: false,
            include_index: OnceLock::new(),
        })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Canonical absolute database path captured when this store opened its
    /// SQLite file. It remains the actual opened file identity even if the
    /// process later changes its current working directory.
    pub fn database_path(&self) -> &std::path::Path {
        &self.db_path
    }

    /// True when this store was opened as an immutable published snapshot.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn begin(&mut self) -> Result<()> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(())
    }

    pub fn commit(&mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn insert_file(&mut self, f: &FileInsert<'_>) -> Result<i64> {
        let path_key = path_lookup_key(f.path);
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO files(doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,
                               content_pack,content_offset,content_length,indexed_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(path_key) DO UPDATE SET
               doc_id=excluded.doc_id, path=excluded.path, repo=excluded.repo,
               lang=excluded.lang, size=excluded.size, mtime=excluded.mtime,
               hash=excluded.hash, is_ascii=excluded.is_ascii,
               content_pack=excluded.content_pack,
               content_offset=excluded.content_offset,
               content_length=excluded.content_length, indexed_at=excluded.indexed_at",
            params![
                f.doc_id,
                f.path,
                path_key,
                f.repo,
                f.lang,
                f.size as i64,
                f.mtime,
                f.hash,
                f.is_ascii as i32,
                f.content_pack,
                f.content_offset as i64,
                f.content_length as i64,
                now
            ],
        )?;
        let id = self.conn.query_row(
            "SELECT id FROM files WHERE path_key=?1",
            params![path_key],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    /// Upsert a logical symbol identity and return its id.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_symbol(
        &mut self,
        scheme: &str,
        key: &str,
        raw_symbol: Option<&str>,
        lang: &str,
        name: &str,
        kind: &str,
        container: Option<&str>,
        signature: Option<&str>,
        params: Option<&str>,
        scope: Option<&str>,
        is_local: bool,
        origin: &str,
    ) -> Result<i64> {
        self.upsert_symbol_with_linkage(
            scheme, key, raw_symbol, lang, name, kind, container, signature, params, scope,
            is_local, false, origin,
        )
    }

    /// Same as [`upsert_symbol`] with an explicit C/C++ linkage class.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_symbol_with_linkage(
        &mut self,
        scheme: &str,
        key: &str,
        raw_symbol: Option<&str>,
        lang: &str,
        name: &str,
        kind: &str,
        container: Option<&str>,
        signature: Option<&str>,
        params: Option<&str>,
        scope: Option<&str>,
        is_local: bool,
        internal_linkage: bool,
        origin: &str,
    ) -> Result<i64> {
        // is_local rides along with the upsert; the id lookup stays a plain
        // SELECT (RETURNING measured slower here).
        self.conn.execute(
            "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,
                                 signature,params,scope,is_local,internal_linkage,origin)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(scheme,key) DO UPDATE SET
               raw_symbol=COALESCE(symbols.raw_symbol, excluded.raw_symbol),
               container=COALESCE(symbols.container, excluded.container),
               signature=COALESCE(symbols.signature, excluded.signature),
               params=COALESCE(symbols.params, excluded.params),
               scope=COALESCE(symbols.scope, excluded.scope),
               is_local=excluded.is_local,
               internal_linkage=CASE WHEN symbols.scheme='l1'
                                     THEN excluded.internal_linkage
                                     ELSE symbols.internal_linkage END",
            params![
                scheme,
                key,
                raw_symbol,
                lang,
                name,
                kind,
                container,
                signature,
                params,
                scope,
                is_local as i32,
                internal_linkage as i32,
                origin
            ],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM symbols WHERE scheme=?1 AND key=?2",
            params![scheme, key],
            |r| r.get(0),
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_symbol_location(
        &mut self,
        symbol_id: i64,
        file_id: i64,
        start_byte: u32,
        end_byte: u32,
        line: u32,
        col: u32,
        end_line: u32,
        end_col: u32,
        role: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO symbol_locations
             (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![symbol_id, file_id, start_byte, end_byte, line, col, end_line, end_col, role],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_ref(
        &mut self,
        file_id: i64,
        start_byte: u32,
        end_byte: u32,
        line: u32,
        col: u32,
        end_line: u32,
        end_col: u32,
        name: &str,
        kind: &str,
        enclosing_key: Option<&str>,
        status: &str,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,name,kind,resolution_status,enclosing_key)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![file_id, start_byte, end_byte, line, col, end_line, end_col, name, kind, status, enclosing_key],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Attach the enclosing symbol to references where the scope is provable.
    pub fn apply_enclosing(&mut self, updates: &[(i64, i64)]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        tx.execute_batch(ENCLOSING_PLAN_TEMP_DDL)?;
        tx.execute_batch("DELETE FROM enclosing_plan")?;
        {
            let mut ins =
                tx.prepare("INSERT OR REPLACE INTO enclosing_plan(r, s) VALUES(?1, ?2)")?;
            for (r, s) in updates {
                ins.execute(params![r, s])?;
            }
        }
        // One set-based UPDATE instead of one statement per row.
        tx.execute(
            "UPDATE refs SET enclosing_symbol_id =
               (SELECT s FROM enclosing_plan WHERE r = refs.id)
             WHERE id IN (SELECT r FROM enclosing_plan)",
            [],
        )?;
        tx.execute_batch("DELETE FROM enclosing_plan")?;
        tx.commit()?;
        Ok(())
    }

    pub fn insert_include(
        &mut self,
        file_id: i64,
        target: &str,
        quoted: bool,
        kind: &str,
        line: u32,
        col: u32,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO includes(file_id,target,quoted,kind,line,col) VALUES(?1,?2,?3,?4,?5,?6)",
            params![file_id, target, quoted as i32, kind, line, col],
        )?;
        Ok(())
    }

    /// All symbol definition locations, indexed by name.
    pub fn symbols_by_name(&self) -> Result<HashMap<String, Vec<SymbolRow>>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.name, s.kind, l.file_id, l.line, l.col, s.container, s.scope, s.is_local
             FROM symbols s JOIN symbol_locations l ON l.symbol_id = s.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SymbolRow {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                file_id: r.get(3)?,
                line: r.get(4)?,
                col: r.get(5)?,
                container: r.get(6)?,
                scope: r.get(7)?,
                is_local: r.get::<_, i64>(8)? != 0,
            })
        })?;
        let mut map: HashMap<String, Vec<SymbolRow>> = HashMap::new();
        for row in rows {
            let row = row?;
            map.entry(row.name.clone()).or_default().push(row);
        }
        Ok(map)
    }

    /// True when the symbol id exists in this snapshot. Used to distinguish
    /// an unknown identity from a real symbol with zero references.
    pub fn symbol_exists(&self, symbol_id: i64) -> Result<bool> {
        let found: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM symbols WHERE id=?1)",
            params![symbol_id],
            |r| r.get(0),
        )?;
        Ok(found != 0)
    }

    /// Repository names recorded from the `.repo` manifest, with file counts.
    /// This is repository identity only; per-repository commits are not
    /// captured yet and must be reported as unknown by callers.
    pub fn repo_counts(&self) -> Result<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT repo, COUNT(*) FROM files
             WHERE repo IS NOT NULL AND repo <> ''
             GROUP BY repo ORDER BY repo",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// One page of unresolved references ordered by id (bounded reads).
    pub fn unresolved_refs_after(&self, after_id: i64, limit: usize) -> Result<Vec<RefRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, file_id, name, kind, line, col, enclosing_key
             FROM refs WHERE resolution_status=?1 AND id>?2 ORDER BY id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![STATUS_UNRESOLVED, after_id, limit as i64], |r| {
            Ok(RefRow {
                id: r.get(0)?,
                file_id: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                line: r.get(4)?,
                col: r.get(5)?,
                enclosing_key: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn unresolved_refs(&self) -> Result<Vec<RefRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, file_id, name, kind, line, col, enclosing_key
             FROM refs WHERE resolution_status=?1",
        )?;
        let rows = stmt.query_map(params![STATUS_UNRESOLVED], |r| {
            Ok(RefRow {
                id: r.get(0)?,
                file_id: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                line: r.get(4)?,
                col: r.get(5)?,
                enclosing_key: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// True when any file defines a symbol with this name. Used before
    /// classifying an unresolved compiler-looking name as unsupported: a
    /// project definition always wins over the heuristic.
    pub fn name_has_definition(&self, name: &str) -> Result<bool> {
        let found: i64 = self.conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM symbols s
                 JOIN symbol_locations l ON l.symbol_id = s.id
                 WHERE s.name = ?1 AND l.role = 'definition'
             )",
            params![name],
            |r| r.get(0),
        )?;
        Ok(found != 0)
    }

    /// Convert a bounded set of still-unresolved refs to `unsupported`.
    pub fn mark_refs_unsupported(&mut self, ids: &[i64]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE refs SET resolution_status=?1
                 WHERE id=?2 AND resolution_status=?3",
            )?;
            for id in ids {
                stmt.execute(params![STATUS_UNSUPPORTED, id, STATUS_UNRESOLVED])?;
            }
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// (file_id, target, quoted) for every include/import edge.
    pub fn all_includes(&self) -> Result<Vec<(i64, String, bool)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT file_id, target, quoted FROM includes")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i32>(2)? != 0)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn all_files(&self) -> Result<Vec<FileMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, doc_id, path, lang, size, hash, is_ascii, content_pack, content_offset, content_length, mtime
             FROM files",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(FileMeta {
                id: r.get(0)?,
                doc_id: r.get(1)?,
                path: r.get(2)?,
                lang: r.get(3)?,
                size: r.get::<_, i64>(4)? as u64,
                hash: r.get(5)?,
                is_ascii: r.get::<_, i32>(6)? != 0,
                content_pack: r.get(7)?,
                content_offset: r.get::<_, i64>(8)? as u64,
                content_length: r.get::<_, i64>(9)? as u64,
                mtime: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// One row per (symbol, file) with whether that file holds a declaration
    /// and/or a definition of the symbol.
    pub fn symbol_file_roles(&self) -> Result<Vec<SymbolFileRole>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.lang, s.name, s.kind, s.params, s.scope, s.internal_linkage,
                    l.file_id,
                    MAX(CASE WHEN l.role='declaration' THEN 1 ELSE 0 END),
                    MAX(CASE WHEN l.role='definition' THEN 1 ELSE 0 END)
             FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
             WHERE s.scheme='l1'
             GROUP BY s.id, l.file_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SymbolFileRole {
                symbol_id: r.get(0)?,
                lang: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                params: r.get(4)?,
                scope: r.get(5)?,
                internal_linkage: r.get::<_, i64>(6)? != 0,
                file_id: r.get(7)?,
                has_decl: r.get::<_, i64>(8)? != 0,
                has_def: r.get::<_, i64>(9)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Merge declaration symbols into their definitions in one transaction.
    /// Each tuple is (declaration, definition); definitions are never deleted.
    pub fn merge_symbols_batch(&mut self, merges: &[(i64, i64)]) -> Result<()> {
        if merges.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        tx.execute_batch(MERGE_PLAN_TEMP_DDL)?;
        tx.execute_batch("DELETE FROM merge_plan")?;
        {
            let mut ins =
                tx.prepare("INSERT OR REPLACE INTO merge_plan(decl, def) VALUES(?1, ?2)")?;
            for (decl, def) in merges {
                if decl != def {
                    ins.execute(params![decl, def])?;
                }
            }
        }
        // Remap relationship endpoints BEFORE deleting declaration symbols:
        // symbol_relationships cascades on symbol deletion, so leaving a
        // merged endpoint in place would silently drop raw edges. Rows are
        // reinserted with ON CONFLICT to keep the unique edge deterministic.
        {
            let mut plan: HashMap<i64, i64> = HashMap::new();
            {
                let mut stmt = tx.prepare("SELECT decl, def FROM merge_plan")?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
                for row in rows {
                    let (decl, def) = row?;
                    plan.insert(decl, def);
                }
            }
            struct RelationshipToRemap {
                id: i64,
                origin: String,
                source_symbol_id: i64,
                target_symbol_id: i64,
                source_raw_symbol: String,
                target_raw_symbol: String,
                source_file_id: i64,
                is_reference: i64,
                is_implementation: i64,
                is_type_definition: i64,
                is_definition: i64,
            }
            let mut rows = Vec::new();
            if !plan.is_empty() {
                let mut stmt = tx.prepare(
                    "SELECT id, origin, source_symbol_id, target_symbol_id,
                            source_raw_symbol, target_raw_symbol, source_file_id,
                            is_reference, is_implementation, is_type_definition, is_definition
                     FROM symbol_relationships
                     WHERE source_symbol_id IN (SELECT decl FROM merge_plan)
                        OR target_symbol_id IN (SELECT decl FROM merge_plan)
                     ORDER BY id",
                )?;
                let mapped = stmt.query_map([], |r| {
                    Ok(RelationshipToRemap {
                        id: r.get(0)?,
                        origin: r.get(1)?,
                        source_symbol_id: r.get(2)?,
                        target_symbol_id: r.get(3)?,
                        source_raw_symbol: r.get(4)?,
                        target_raw_symbol: r.get(5)?,
                        source_file_id: r.get(6)?,
                        is_reference: r.get(7)?,
                        is_implementation: r.get(8)?,
                        is_type_definition: r.get(9)?,
                        is_definition: r.get(10)?,
                    })
                })?;
                for row in mapped {
                    rows.push(row?);
                }
            }
            if !rows.is_empty() {
                {
                    let mut del = tx.prepare("DELETE FROM symbol_relationships WHERE id=?1")?;
                    for row in &rows {
                        del.execute(params![row.id])?;
                    }
                }
                let mut ins = tx.prepare(
                    "INSERT INTO symbol_relationships(
                       origin, source_symbol_id, target_symbol_id,
                       source_raw_symbol, target_raw_symbol, source_file_id,
                       is_reference, is_implementation, is_type_definition, is_definition)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                     ON CONFLICT(origin, source_raw_symbol, target_raw_symbol,
                                 is_reference, is_implementation, is_type_definition, is_definition)
                     DO UPDATE SET
                       source_symbol_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                               THEN excluded.source_symbol_id ELSE symbol_relationships.source_symbol_id END,
                       target_symbol_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                               THEN excluded.target_symbol_id ELSE symbol_relationships.target_symbol_id END,
                       source_file_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                             THEN excluded.source_file_id ELSE symbol_relationships.source_file_id END",
                )?;
                for row in rows {
                    let new_source = plan
                        .get(&row.source_symbol_id)
                        .copied()
                        .unwrap_or(row.source_symbol_id);
                    let new_target = plan
                        .get(&row.target_symbol_id)
                        .copied()
                        .unwrap_or(row.target_symbol_id);
                    ins.execute(params![
                        row.origin,
                        new_source,
                        new_target,
                        row.source_raw_symbol,
                        row.target_raw_symbol,
                        row.source_file_id,
                        row.is_reference,
                        row.is_implementation,
                        row.is_type_definition,
                        row.is_definition
                    ])?;
                }
            }
        }
        // Set-based instead of four statements per merge.
        let tt = std::time::Instant::now();
        tx.execute(
            "UPDATE symbol_locations SET symbol_id =
               (SELECT def FROM merge_plan WHERE decl = symbol_id)
             WHERE symbol_id IN (SELECT decl FROM merge_plan)",
            [],
        )?;
        if std::env::var_os("XREF_TIMING").is_some() {
            eprintln!("[timing]     merge.loc {:?}", tt.elapsed());
        }
        let tt = std::time::Instant::now();
        tx.execute(
            "INSERT OR IGNORE INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT ref_id,
                    (SELECT def FROM merge_plan WHERE decl = ref_targets.symbol_id),
                    rank, origin, confidence
             FROM ref_targets WHERE symbol_id IN (SELECT decl FROM merge_plan)",
            [],
        )?;
        tx.execute(
            "DELETE FROM ref_targets WHERE symbol_id IN (SELECT decl FROM merge_plan)",
            [],
        )?;
        if std::env::var_os("XREF_TIMING").is_some() {
            eprintln!("[timing]     merge.targets {:?}", tt.elapsed());
        }
        let tt = std::time::Instant::now();
        tx.execute(
            "DELETE FROM symbols WHERE id IN (SELECT decl FROM merge_plan)",
            [],
        )?;
        if std::env::var_os("XREF_TIMING").is_some() {
            eprintln!("[timing]     merge.symbols {:?}", tt.elapsed());
        }
        tx.execute_batch("DELETE FROM merge_plan")?;
        tx.commit()?;
        Ok(())
    }

    /// Replace one document's reference occurrences with L2 SCIP facts.
    ///
    /// L1 symbol locations are intentionally kept: references in uncovered
    /// files still need their definitions. Only this file's refs are replaced.
    pub fn apply_scip_document(
        &mut self,
        file_id: i64,
        origin: &str,
        confidence: &str,
        facts: &xref_scip::ScipDocumentFacts,
    ) -> Result<()> {
        use std::collections::{HashMap, HashSet};
        let tx = self.conn.transaction()?;
        let lang: String = tx.query_row(
            "SELECT lang FROM files WHERE id=?1",
            params![file_id],
            |r| r.get(0),
        )?;
        // Replace only this origin's reference occurrences. L1 facts are
        // independent evidence and must stay for uncovered-origin fallback;
        // visibility is selected by coverage at query time.
        tx.execute(
            "DELETE FROM refs WHERE file_id=?1 AND origin=?2",
            params![file_id, origin],
        )?;
        // Remove only this origin's previous L2 locations so re-importing is
        // idempotent; L1 and other origins' locations stay.
        tx.execute(
            "DELETE FROM symbol_locations WHERE file_id=?1 AND origin=?2 AND symbol_id IN
             (SELECT id FROM symbols WHERE scheme='scip')",
            params![file_id, origin],
        )?;
        // Re-applying one document replaces only its own origin's raw edges.
        tx.execute(
            "DELETE FROM symbol_relationships WHERE origin=?1 AND source_file_id=?2",
            params![origin, file_id],
        )?;

        let mut ids: HashMap<String, i64> = HashMap::new();
        let mut raw_keys: HashMap<String, String> = HashMap::new();
        {
            let mut ins = tx.prepare(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,origin,confidence)
                 VALUES('scip',?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(scheme,key) DO UPDATE SET
                   raw_symbol=CASE WHEN symbols.kind='external' AND excluded.kind!='external'
                                   THEN excluded.raw_symbol ELSE symbols.raw_symbol END,
                   lang=CASE WHEN symbols.kind='external' AND excluded.kind!='external'
                             THEN excluded.lang ELSE symbols.lang END,
                   name=CASE WHEN symbols.kind='external' AND excluded.kind!='external'
                             THEN excluded.name ELSE symbols.name END,
                   kind=CASE WHEN symbols.kind='external' AND excluded.kind!='external'
                             THEN excluded.kind ELSE symbols.kind END,
                   container=CASE WHEN symbols.kind='external' AND excluded.kind!='external'
                                  THEN excluded.container ELSE symbols.container END,
                   origin=CASE WHEN symbols.kind='external' AND excluded.kind!='external'
                               THEN excluded.origin ELSE symbols.origin END,
                   confidence=CASE WHEN symbols.confidence='exact' OR excluded.confidence='exact'
                                   THEN 'exact' ELSE 'heuristic' END",
            )?;
            let mut sel = tx.prepare("SELECT id FROM symbols WHERE scheme='scip' AND key=?1")?;
            let mut meta = tx.prepare(
                "SELECT raw_symbol, name, kind, container
                 FROM symbols WHERE scheme='scip' AND key=?1",
            )?;
            for s in &facts.symbols {
                // Shared symbol metadata must not silently last-wins across
                // origins: refuse a conflicting descriptor instead. A
                // metadata-only placeholder may materialize into a real
                // descriptor and takes that descriptor's origin.
                if let Some((raw, name, kind, container)) = meta
                    .query_row(params![s.key], |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    })
                    .optional()?
                {
                    let existing = ScipMetadataView {
                        raw_symbol: raw.as_deref(),
                        name: &name,
                        kind: &kind,
                        container: container.as_deref(),
                    };
                    let incoming = ScipMetadataView {
                        raw_symbol: Some(s.raw_symbol.as_str()),
                        name: &s.name,
                        kind: &s.kind,
                        container: s.container.as_deref(),
                    };
                    anyhow::ensure!(
                        !scip_metadata_conflict(existing, incoming),
                        "SCIP symbol metadata conflict for {} (origin {origin}); \
                         shared symbols cannot silently overwrite another origin",
                        s.key
                    );
                }
                ins.execute(params![
                    s.key,
                    s.raw_symbol,
                    lang,
                    s.name,
                    s.kind,
                    s.container,
                    origin,
                    confidence
                ])?;
                let id: i64 = sel.query_row(params![s.key], |r| r.get(0))?;
                ids.insert(s.key.clone(), id);
                raw_keys.insert(s.raw_symbol.clone(), s.key.clone());
            }
        }

        // Definition / declaration occurrences become symbol locations.
        // The dedup key includes the role: a declaration and a definition on
        // the same span are both meaningful.
        let mut locs: HashSet<(i64, u32, u32, &str)> = HashSet::new();
        for o in &facts.occurrences {
            if o.role == xref_scip::OccurrenceRole::Reference {
                continue;
            }
            let sid = ids[&o.symbol_key];
            let role = if o.role == xref_scip::OccurrenceRole::Definition {
                "definition"
            } else {
                "declaration"
            };
            if locs.insert((sid, o.start_byte, o.end_byte, role)) {
                tx.execute(
                    "INSERT INTO symbol_locations
                     (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,
                      origin,confidence)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![
                        sid,
                        file_id,
                        o.start_byte,
                        o.end_byte,
                        o.line,
                        o.col,
                        o.end_line,
                        o.end_col,
                        role,
                        origin,
                        confidence
                    ],
                )?;
            }
        }

        // Reference occurrences become refs + ref targets.
        let mut seen: HashSet<(String, u32, u32)> = HashSet::new();
        for o in &facts.occurrences {
            if o.role != xref_scip::OccurrenceRole::Reference {
                continue;
            }
            if !seen.insert((o.symbol_key.clone(), o.start_byte, o.end_byte)) {
                continue;
            }
            tx.execute(
                "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,candidate_count,candidates_truncated,origin)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'reference','resolved',1,0,?9)",
                params![
                    file_id,
                    o.start_byte,
                    o.end_byte,
                    o.line,
                    o.col,
                    o.end_line,
                    o.end_col,
                    o.raw_symbol,
                    origin
                ],
            )?;
            let ref_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT OR IGNORE INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,0,?3,?4)",
                params![ref_id, ids[&o.symbol_key], origin, confidence],
            )?;
        }

        // Raw SCIP relationship evidence: preserve exact producer endpoint
        // spellings and all four flags. Endpoints without a local location
        // still get a stable external symbol placeholder and keep the edge.
        if !facts.relationships.is_empty() {
            // Unique edge key: (origin, source_raw, target_raw, four flags).
            // Duplicate reports from two documents keep one row; provenance
            // is deterministic minimum source_file_id, with endpoints taken
            // from that same source document row.
            let mut ins = tx.prepare(
                "INSERT INTO symbol_relationships(
                   origin, source_symbol_id, target_symbol_id,
                   source_raw_symbol, target_raw_symbol, source_file_id,
                   is_reference, is_implementation, is_type_definition, is_definition)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                 ON CONFLICT(origin, source_raw_symbol, target_raw_symbol,
                             is_reference, is_implementation, is_type_definition, is_definition)
                 DO UPDATE SET
                   source_symbol_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                           THEN excluded.source_symbol_id ELSE symbol_relationships.source_symbol_id END,
                   target_symbol_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                           THEN excluded.target_symbol_id ELSE symbol_relationships.target_symbol_id END,
                   source_file_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                         THEN excluded.source_file_id ELSE symbol_relationships.source_file_id END",
            )?;
            for rel in &facts.relationships {
                // Endpoints without an occurrence/descriptor must use the
                // exact same origin+document+raw local key rule as qualified
                // descriptors/occurrences, never an unscoped path-only key.
                let source_key = raw_keys
                    .get(&rel.source_symbol)
                    .cloned()
                    .unwrap_or_else(|| {
                        xref_scip::symbol_key_scoped(&rel.source_symbol, &facts.path, origin)
                    });
                let target_key = raw_keys
                    .get(&rel.target_symbol)
                    .cloned()
                    .unwrap_or_else(|| {
                        xref_scip::symbol_key_scoped(&rel.target_symbol, &facts.path, origin)
                    });
                let source_id = ensure_relationship_endpoint(
                    &tx,
                    &ids,
                    &source_key,
                    &rel.source_symbol,
                    origin,
                    confidence,
                )?;
                let target_id = ensure_relationship_endpoint(
                    &tx,
                    &ids,
                    &target_key,
                    &rel.target_symbol,
                    origin,
                    confidence,
                )?;
                ins.execute(params![
                    origin,
                    source_id,
                    target_id,
                    rel.source_symbol,
                    rel.target_symbol,
                    file_id,
                    rel.is_reference as i32,
                    rel.is_implementation as i32,
                    rel.is_type_definition as i32,
                    rel.is_definition as i32,
                ])?;
            }
        }

        tx.execute(
            "INSERT INTO document_coverage(file_id,origin,state) VALUES(?1,?2,'covered')
             ON CONFLICT(file_id,origin) DO UPDATE SET state='covered'",
            params![file_id, origin],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record coverage without importing (skipped/failed documents).
    pub fn set_coverage(&mut self, file_id: i64, origin: &str, state: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO document_coverage(file_id,origin,state) VALUES(?1,?2,?3)
             ON CONFLICT(file_id,origin) DO UPDATE SET state=excluded.state",
            params![file_id, origin, state],
        )?;
        Ok(())
    }

    /// Repair legacy relationship endpoint identities in a staged snapshot:
    /// every row's source/target symbol id is rebuilt from its own
    /// `origin + source document path + raw symbol` canonical key. Rows whose
    /// source document cannot be resolved fail closed instead of silently
    /// carrying an unscoped legacy endpoint into a published generation.
    pub fn canonicalize_relationship_endpoints(&mut self) -> Result<usize> {
        if !self.has_table("symbol_relationships")? {
            return Ok(0);
        }
        struct RelationshipRow {
            id: i64,
            origin: String,
            source_old: i64,
            target_old: i64,
            source_raw: String,
            target_raw: String,
            path: Option<String>,
            is_reference: i64,
            is_implementation: i64,
            is_type_definition: i64,
            is_definition: i64,
        }
        let tx = self.conn.transaction()?;
        let mut rows: Vec<RelationshipRow> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT r.id, r.origin, r.source_symbol_id, r.target_symbol_id,
                        r.source_raw_symbol, r.target_raw_symbol, f.path,
                        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
                 FROM symbol_relationships r
                 LEFT JOIN files f ON f.id=r.source_file_id
                 ORDER BY r.id",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok(RelationshipRow {
                    id: r.get(0)?,
                    origin: r.get(1)?,
                    source_old: r.get(2)?,
                    target_old: r.get(3)?,
                    source_raw: r.get(4)?,
                    target_raw: r.get(5)?,
                    path: r.get(6)?,
                    is_reference: r.get(7)?,
                    is_implementation: r.get(8)?,
                    is_type_definition: r.get(9)?,
                    is_definition: r.get(10)?,
                })
            })?;
            for row in mapped {
                rows.push(row?);
            }
        }
        let mut repaired = 0usize;
        let mut issues = RelationshipIssues::default();
        for RelationshipRow {
            id,
            origin,
            source_old,
            target_old,
            source_raw,
            target_raw,
            path,
            is_reference,
            is_implementation,
            is_type_definition,
            is_definition,
        } in rows
        {
            let Some(path) = path else {
                issues.record(&origin, id, "missing_source_document");
                continue;
            };
            let source_key = xref_scip::symbol_key_scoped(&source_raw, &path, &origin);
            let target_key = xref_scip::symbol_key_scoped(&target_raw, &path, &origin);
            let source_id = match canonical_endpoint_symbol_id(
                &tx,
                &source_key,
                &source_raw,
                &origin,
                source_old,
            )? {
                CanonicalEndpoint::Resolved(id) => id,
                CanonicalEndpoint::Conflict => {
                    issues.record(&origin, id, "endpoint_metadata_conflict");
                    continue;
                }
            };
            let target_id = match canonical_endpoint_symbol_id(
                &tx,
                &target_key,
                &target_raw,
                &origin,
                target_old,
            )? {
                CanonicalEndpoint::Resolved(id) => id,
                CanonicalEndpoint::Conflict => {
                    issues.record(&origin, id, "endpoint_metadata_conflict");
                    continue;
                }
            };
            if source_id != source_old || target_id != target_old {
                let duplicate: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM symbol_relationships
                         WHERE origin=?1 AND source_raw_symbol=?2 AND target_raw_symbol=?3
                           AND is_reference=?4 AND is_implementation=?5
                           AND is_type_definition=?6 AND is_definition=?7 AND id<>?8
                         LIMIT 1",
                        params![
                            origin,
                            source_raw,
                            target_raw,
                            is_reference,
                            is_implementation,
                            is_type_definition,
                            is_definition,
                            id
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                if duplicate.is_some() {
                    tx.execute("DELETE FROM symbol_relationships WHERE id=?1", params![id])?;
                } else {
                    tx.execute(
                        "UPDATE symbol_relationships SET source_symbol_id=?1, target_symbol_id=?2
                         WHERE id=?3",
                        params![source_id, target_id, id],
                    )?;
                }
                repaired += 1;
            }
        }
        issues.fail_if_any(
            "cannot canonicalize SCIP relationships (rebuild the index or re-import each affected origin)",
        )?;
        tx.commit()?;
        Ok(repaired)
    }

    /// Insert (or keep) an external symbol placeholder: no local location.
    /// Validates raw-symbol metadata against an existing SCIP identity and
    /// never overwrites a real descriptor's origin or metadata.
    pub fn upsert_external_symbol(&mut self, origin: &str, raw_symbol: &str) -> Result<i64> {
        if let Some(existing) = query_scip_symbol(&self.conn, raw_symbol)? {
            let incoming = ScipMetadataView {
                raw_symbol: Some(raw_symbol),
                name: raw_symbol,
                kind: "external",
                container: None,
            };
            anyhow::ensure!(
                !scip_metadata_conflict(existing.view(), incoming),
                "SCIP symbol metadata conflict for {raw_symbol} (origin {origin}); \
                 external symbol conflicts with existing symbol metadata"
            );
            return Ok(existing.id);
        }
        self.upsert_symbol(
            "scip",
            raw_symbol,
            Some(raw_symbol),
            "",
            raw_symbol,
            "external",
            None,
            None,
            None,
            None,
            false,
            origin,
        )
    }

    fn has_table(&self, name: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            params![name],
            |r| r.get::<_, i64>(0),
        )? != 0)
    }

    pub(crate) fn has_index(&self, name: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
            params![name],
            |r| r.get::<_, i64>(0),
        )? != 0)
    }

    /// Read persisted SCIP relationship rows for the current snapshot,
    /// optionally restricted to one origin. Raw endpoint identities, every
    /// flag and origin are returned; ordering is deterministic. This is a
    /// single-table read, not graph traversal.
    pub fn scip_relationships(&self, origin: Option<&str>) -> Result<Vec<ScipRelationshipRow>> {
        if !self.has_table("symbol_relationships")? {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        match origin {
            Some(origin) => {
                let mut stmt = self.conn.prepare(
                    "SELECT origin, source_raw_symbol, target_raw_symbol,
                            source_symbol_id, target_symbol_id, source_file_id,
                            is_reference, is_implementation, is_type_definition, is_definition
                     FROM symbol_relationships WHERE origin=?1
                     ORDER BY origin, source_raw_symbol, target_raw_symbol,
                              source_file_id, is_reference, is_implementation,
                              is_type_definition, is_definition, id",
                )?;
                let rows = stmt.query_map(params![origin], map_relationship_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let mut stmt = self.conn.prepare(
                    "SELECT origin, source_raw_symbol, target_raw_symbol,
                            source_symbol_id, target_symbol_id, source_file_id,
                            is_reference, is_implementation, is_type_definition, is_definition
                     FROM symbol_relationships
                     ORDER BY origin, source_raw_symbol, target_raw_symbol,
                              source_file_id, is_reference, is_implementation,
                              is_type_definition, is_definition, id",
                )?;
                let rows = stmt.query_map([], map_relationship_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Read relationship rows where `symbol_id` is either the source or target
    /// endpoint, optionally restricted to one origin. No transitive traversal.
    pub fn scip_relationships_for_symbol(
        &self,
        symbol_id: i64,
        origin: Option<&str>,
    ) -> Result<Vec<ScipRelationshipRow>> {
        if !self.has_table("symbol_relationships")? {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut push_rows =
            |stmt: &mut rusqlite::Statement<'_>, params: &[&dyn rusqlite::ToSql]| -> Result<()> {
                let rows = stmt.query_map(params, map_relationship_row)?;
                for row in rows {
                    out.push(row?);
                }
                Ok(())
            };
        let select = "SELECT origin, source_raw_symbol, target_raw_symbol,
                             source_symbol_id, target_symbol_id, source_file_id,
                             is_reference, is_implementation, is_type_definition, is_definition
                      FROM symbol_relationships
                      WHERE (source_symbol_id=?1 OR target_symbol_id=?1)";
        let order = " ORDER BY origin, source_raw_symbol, target_raw_symbol,
                      source_file_id, is_reference, is_implementation,
                      is_type_definition, is_definition, id";
        match origin {
            Some(origin) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!("{select} AND origin=?2{order}"))?;
                push_rows(&mut stmt, &[&symbol_id, &origin])?;
            }
            None => {
                let mut stmt = self.conn.prepare(&format!("{select}{order}"))?;
                push_rows(&mut stmt, &[&symbol_id])?;
            }
        }
        Ok(out)
    }

    /// Bounded one-hop directional relationship lookup. The SQL `LIMIT` is
    /// applied at the query layer to `limit + 1` rows (used only to detect
    /// truncation); no unbounded edge list is materialized and then truncated.
    /// Deterministic order is the immutable snapshot's relationship rowid.
    pub(crate) fn relationships_one_hop_for_symbol(
        &self,
        symbol_id: i64,
        direction: RelationshipDirection,
        origin: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<RelationshipEdge>, bool)> {
        let (edges, truncated, _) = self
            .relationships_one_hop_for_symbol_with_metrics(symbol_id, direction, origin, limit)?;
        Ok((edges, truncated))
    }

    /// Shared bounded #63 origin+endpoint+row-id `LIMIT K+1` adjacency read.
    /// Returns the same ordered/projected edges and truncation flag as the
    /// one-hop helper plus the measured SQLite VM steps of the single
    /// adjacency statement. The fixed-snapshot neighborhood BFS (#282) reuses
    /// this helper rather than reimplementing row projection or issuing
    /// unbounded scans.
    pub(crate) fn relationships_one_hop_for_symbol_with_metrics(
        &self,
        symbol_id: i64,
        direction: RelationshipDirection,
        origin: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<RelationshipEdge>, bool, usize)> {
        if !self.has_table("symbol_relationships")? {
            return Ok((Vec::new(), false, 0));
        }
        if origin.is_some() {
            let index = match direction {
                RelationshipDirection::Outgoing => "idx_relationships_source_origin",
                RelationshipDirection::Incoming => "idx_relationships_target_origin",
            };
            if !self.has_index(index)? {
                anyhow::bail!(
                    "snapshot lacks required relationship origin index {index}; \
                     build a fresh index in a new output directory and re-import \
                     SCIP with the original origin(s)"
                );
            }
        }
        let fetch_limit = limit.saturating_add(1).min(i64::MAX as usize) as i64;
        let mut out = Vec::new();
        let vm_steps = match (direction, origin) {
            (RelationshipDirection::Outgoing, None) => {
                let mut stmt = self.conn.prepare(RELATIONSHIP_ONE_HOP_OUTGOING_SQL)?;
                {
                    let rows =
                        stmt.query_map(params![symbol_id, fetch_limit], map_relationship_edge)?;
                    for row in rows {
                        out.push(row?);
                    }
                }
                stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize
            }
            (RelationshipDirection::Outgoing, Some(origin)) => {
                let mut stmt = self
                    .conn
                    .prepare(RELATIONSHIP_ONE_HOP_OUTGOING_ORIGIN_SQL)?;
                {
                    let rows = stmt.query_map(
                        params![symbol_id, origin, fetch_limit],
                        map_relationship_edge,
                    )?;
                    for row in rows {
                        out.push(row?);
                    }
                }
                stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize
            }
            (RelationshipDirection::Incoming, None) => {
                let mut stmt = self.conn.prepare(RELATIONSHIP_ONE_HOP_INCOMING_SQL)?;
                {
                    let rows =
                        stmt.query_map(params![symbol_id, fetch_limit], map_relationship_edge)?;
                    for row in rows {
                        out.push(row?);
                    }
                }
                stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize
            }
            (RelationshipDirection::Incoming, Some(origin)) => {
                let mut stmt = self
                    .conn
                    .prepare(RELATIONSHIP_ONE_HOP_INCOMING_ORIGIN_SQL)?;
                {
                    let rows = stmt.query_map(
                        params![symbol_id, origin, fetch_limit],
                        map_relationship_edge,
                    )?;
                    for row in rows {
                        out.push(row?);
                    }
                }
                stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize
            }
        };
        let truncated = out.len() > limit;
        if truncated {
            out.truncate(limit);
        }
        Ok((out, truncated, vm_steps))
    }

    /// (origin, state, count) coverage summary.
    pub fn coverage_summary(&self) -> Result<Vec<(String, String, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT origin, state, COUNT(*) FROM document_coverage
             GROUP BY origin, state ORDER BY origin, state",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn file_paths(&self) -> Result<HashMap<i64, String>> {
        let mut stmt = self.conn.prepare("SELECT id, path FROM files")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
    }

    /// Build-once path index for include navigation. Paths keep their exact
    /// snapshot spelling: on Linux `Foo.h` and `foo.h` are different files.
    pub fn include_index(&self) -> Result<&IncludePathIndex> {
        if self.include_index.get().is_none() {
            // SearcherPool opens one Store per SQLite worker for the same
            // generation DB. Share one immutable index across them; Weak
            // entries let it drop when the last worker closes.
            static CACHE: OnceLock<Mutex<HashMap<std::path::PathBuf, Weak<IncludePathIndex>>>> =
                OnceLock::new();
            let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            let mut entries = cache.lock().expect("include index cache poisoned");
            let index = match entries.get(&self.db_path).and_then(Weak::upgrade) {
                Some(index) => index,
                None => {
                    let index = Arc::new(IncludePathIndex::build(&self.conn)?);
                    entries.insert(self.db_path.clone(), Arc::downgrade(&index));
                    index
                }
            };
            let _ = self.include_index.set(index);
        }
        Ok(self
            .include_index
            .get()
            .expect("include index was just set")
            .as_ref())
    }

    /// File id -> language for include/import resolution.
    pub fn file_languages(&self) -> Result<HashMap<i64, String>> {
        let mut stmt = self.conn.prepare("SELECT id, lang FROM files")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<HashMap<i64, String>>>()?)
    }

    /// Path search for the file-picker UI. Substring match, ordered by path.
    pub fn search_files(&self, pattern: &str, limit: usize) -> Result<Vec<FileSearchRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, lang, size, mtime FROM files
             WHERE path LIKE ?1 ESCAPE '\\'
             ORDER BY path LIMIT ?2",
        )?;
        let like = format!("%{}%", escape_like(pattern));
        let rows = stmt.query_map(params![like, limit as i64], |r| {
            Ok(FileSearchRow {
                path: r.get(0)?,
                lang: r.get(1)?,
                size: r.get(2)?,
                mtime: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn file_by_path(&self, path: &str) -> Result<Option<FileMeta>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, doc_id, path, lang, size, hash, is_ascii, content_pack, content_offset, content_length, mtime
                 FROM files WHERE path_key=?1",
                params![path_lookup_key(path)],
                |r| {
                    Ok(FileMeta {
                        id: r.get(0)?,
                        doc_id: r.get(1)?,
                        path: r.get(2)?,
                        lang: r.get(3)?,
                        size: r.get::<_, i64>(4)? as u64,
                        hash: r.get(5)?,
                        is_ascii: r.get::<_, i32>(6)? != 0,
                        content_pack: r.get(7)?,
                        content_offset: r.get::<_, i64>(8)? as u64,
                        content_length: r.get::<_, i64>(9)? as u64,
                        mtime: r.get(10)?,
                    })
                },
            )
            .optional()?)
    }

    /// Fetch metadata for an explicit bounded set of file paths using the
    /// unique `files.path_key` index. Returns only rows for paths that exist,
    /// preserving the input path order; never scans the full `files` table.
    /// Callers should pass bounded chunks (see `FILE_METAS_BY_PATHS_CHUNK`).
    pub fn file_metas_by_paths(&self, paths: &[String]) -> Result<Vec<FileMeta>> {
        const CHUNK: usize = 500;
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut found: HashMap<String, FileMeta> = HashMap::with_capacity(paths.len());
        for chunk in paths.chunks(CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, doc_id, path, lang, size, hash, is_ascii, content_pack, content_offset, content_length, mtime
                 FROM files WHERE path_key IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let keys: Vec<String> = chunk.iter().map(|path| path_lookup_key(path)).collect();
            let rows = stmt.query_map(rusqlite::params_from_iter(keys), |r| {
                Ok(FileMeta {
                    id: r.get(0)?,
                    doc_id: r.get(1)?,
                    path: r.get(2)?,
                    lang: r.get(3)?,
                    size: r.get::<_, i64>(4)? as u64,
                    hash: r.get(5)?,
                    is_ascii: r.get::<_, i32>(6)? != 0,
                    content_pack: r.get(7)?,
                    content_offset: r.get::<_, i64>(8)? as u64,
                    content_length: r.get::<_, i64>(9)? as u64,
                    mtime: r.get(10)?,
                })
            })?;
            for row in rows {
                let meta = row?;
                found.insert(meta.path.clone(), meta);
            }
        }
        Ok(paths
            .iter()
            .filter_map(|path| found.get(path).cloned())
            .collect())
    }

    /// Symbols defined in one file (for the code viewer).
    pub fn symbols_in_file(&self, file_id: i64, limit: usize) -> Result<Vec<SymbolAt>> {
        self.outline_symbols_in_file(file_id, limit, true, true)
    }

    /// File outline symbols. Variables and fields are excluded by default:
    /// local variables and struct fields dominate large files and bury the
    /// navigation targets (functions, types, macros); callers can opt in.
    pub fn outline_symbols_in_file(
        &self,
        file_id: i64,
        limit: usize,
        include_variables: bool,
        include_fields: bool,
    ) -> Result<Vec<SymbolAt>> {
        let mut filter = String::new();
        if !include_variables {
            filter.push_str(" AND s.kind != 'variable'");
        }
        if !include_fields {
            filter.push_str(" AND s.kind != 'field'");
        }
        let sql = format!(
            "SELECT s.id, s.name, s.kind, l.line, l.col, l.end_line, l.end_col,
                    l.start_byte, l.end_byte
             FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
             WHERE l.file_id=?1{filter} ORDER BY l.line, l.col, l.id LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![file_id, limit as i64], |r| {
            Ok(SymbolAt {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                line: r.get(3)?,
                col: r.get(4)?,
                end_line: r.get(5)?,
                end_col: r.get(6)?,
                start_byte: r.get(7)?,
                end_byte: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// One bounded page of symbol/reference spans for the code viewer.
    ///
    /// The range is 0-based, half-open (`start_line..end_line`). At most
    /// `cap` unique spans are returned; `truncated` says whether the SQL
    /// queries or the merged result hit the cap. Definition/declaration
    /// locations win over references at the same byte span, so a reference
    /// can never add a phantom second candidate to a definition.
    pub fn spans_in_file(
        &self,
        file_id: i64,
        start_line: u32,
        end_line: u32,
        origin: Option<&str>,
        cap: usize,
    ) -> Result<SpanPage> {
        self.spans_in_file_with_segment_budget(
            file_id,
            start_line,
            end_line,
            origin,
            cap,
            SPANS_PAGE_SEGMENT_BUDGET,
        )
    }

    /// Internal entry point with an explicit page segment budget so tests can
    /// force the conservative budget-exhaustion path with a small fixture.
    fn spans_in_file_with_segment_budget(
        &self,
        file_id: i64,
        start_line: u32,
        end_line: u32,
        origin: Option<&str>,
        cap: usize,
        segments_budget: usize,
    ) -> Result<SpanPage> {
        // Direct Store callers get the same hard window as HTTP: cap is not
        // allowed to overflow the SQL LIMIT cast or remove the row budget.
        let cap = cap.min(SPANS_PAGE_CAP_MAX);
        if end_line <= start_line || cap == 0 {
            return Ok(SpanPage {
                spans: Vec::new(),
                truncated: false,
                definition_rows_scanned: 0,
                reference_rows_scanned: 0,
            });
        }
        let filter = self.origin_filter(file_id, origin)?;
        let (mode, origin_arg): (i64, Option<&str>) = match &filter {
            OriginFilter::L1 => (0, None),
            OriginFilter::Only(o) => (1, Some(o.as_str())),
            OriginFilter::L2 => (2, None),
        };
        let start_db = start_line.saturating_add(1);
        let end_db = end_line;
        let raw_limit = cap.saturating_add(1) as i64;
        // Page selection is by distinct byte range, not by raw join row. Each
        // selected range then contributes its complete visible evidence; a
        // per-layer hard row budget prevents an unbounded join and is reported
        // as partial evidence instead of a silent cut. The old 64*(cap+1)
        // formula allowed ~1.28M rows for cap=20k. The definition and
        // reference joins each use this cap; sentinels add at most two rows.
        let evidence_limit = cap
            .saturating_add(1)
            .saturating_mul(64)
            .clamp(4_096, SPANS_PAGE_EVIDENCE_ROW_BUDGET) as i64;
        let evidence_query_limit = evidence_limit.saturating_add(1);

        let mut defs: BTreeMap<(u32, u32), DefAgg> = BTreeMap::new();
        let mut defs_raw = 0usize;
        let mut last_def_key: Option<(u32, u32)> = None;
        {
            let mut stmt = self.conn.prepare(
                "WITH keys AS (
                     SELECT start_byte, end_byte
                     FROM symbol_locations
                     WHERE file_id=?1
                       AND end_line >= ?2 AND line <= ?3
                       AND ((?4=0 AND origin='l1')
                            OR (?4=1 AND origin=?5)
                            OR (?4=2 AND origin!='l1'))
                     GROUP BY start_byte, end_byte
                     ORDER BY start_byte, end_byte
                     LIMIT ?6
                 )
                 SELECT s.id, s.name, s.kind, s.scheme, l.confidence,
                        l.start_byte, l.end_byte, l.role, l.origin
                 FROM symbol_locations l
                 JOIN keys k ON k.start_byte=l.start_byte AND k.end_byte=l.end_byte
                 JOIN symbols s ON s.id=l.symbol_id
                 WHERE l.file_id=?1
                   AND ((?4=0 AND l.origin='l1')
                        OR (?4=1 AND l.origin=?5)
                        OR (?4=2 AND l.origin!='l1'))
                 ORDER BY l.start_byte, l.end_byte, l.id
                 LIMIT ?7",
            )?;
            let rows = stmt.query_map(
                params![
                    file_id,
                    start_db,
                    end_db,
                    mode,
                    origin_arg,
                    raw_limit,
                    evidence_query_limit
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, u32>(5)?,
                        r.get::<_, u32>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                },
            )?;
            for row in rows {
                let (id, name, kind, scheme, confidence, start_byte, end_byte, role, origin) = row?;
                defs_raw += 1;
                last_def_key = Some((start_byte, end_byte));
                let exact = confidence == "exact";
                let is_definition = role == "definition";
                let e = defs
                    .entry((start_byte, end_byte))
                    .or_insert_with(|| DefAgg {
                        name: name.clone(),
                        kind: kind.clone(),
                        role: role.clone(),
                        origins: HashSet::new(),
                        symbol_ids: HashSet::new(),
                        evidence: HashMap::new(),
                        meta: HashMap::new(),
                    });
                e.symbol_ids.insert(id);
                e.origins.insert(origin);
                e.meta.insert(id, (name, kind, scheme));
                e.evidence
                    .entry(id)
                    .and_modify(|c| {
                        if exact {
                            *c = "exact".to_string();
                        }
                    })
                    .or_insert(confidence);
                // Prefer a definition role if the same span has both.
                if is_definition {
                    e.role = role;
                }
            }
        }

        let mut refs: BTreeMap<(u32, u32), RefAgg> = BTreeMap::new();
        let mut ref_rows_raw = 0usize;
        let mut last_ref_key: Option<(u32, u32)> = None;
        {
            let mut stmt = self.conn.prepare(
                "WITH keys AS (
                     SELECT start_byte, end_byte
                     FROM refs
                     WHERE file_id=?1
                       AND end_line >= ?2 AND line <= ?3
                       AND ((?4=0 AND origin='l1')
                            OR (?4=1 AND origin=?5)
                            OR (?4=2 AND origin!='l1'))
                     GROUP BY start_byte, end_byte
                     ORDER BY start_byte, end_byte
                     LIMIT ?6
                 )
                 SELECT r.id, r.name, r.kind, r.start_byte, r.end_byte,
                        r.resolution_status, r.candidate_count, r.candidates_truncated,
                        r.origin, t.symbol_id, t.rank, s.scheme, t.confidence
                 FROM refs r
                 JOIN keys k ON k.start_byte=r.start_byte AND k.end_byte=r.end_byte
                 LEFT JOIN ref_targets t ON t.ref_id=r.id
                 LEFT JOIN symbols s ON s.id=t.symbol_id
                 WHERE r.file_id=?1
                   AND ((?4=0 AND r.origin='l1')
                        OR (?4=1 AND r.origin=?5)
                        OR (?4=2 AND r.origin!='l1'))
                 ORDER BY r.start_byte, r.end_byte, r.id, t.rank
                 LIMIT ?7",
            )?;
            let rows = stmt.query_map(
                params![
                    file_id,
                    start_db,
                    end_db,
                    mode,
                    origin_arg,
                    raw_limit,
                    evidence_query_limit
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, u32>(3)?,
                        r.get::<_, u32>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, Option<i64>>(9)?,
                        r.get::<_, Option<i64>>(10)?,
                        r.get::<_, Option<String>>(11)?,
                        r.get::<_, Option<String>>(12)?,
                    ))
                },
            )?;
            for row in rows {
                let (
                    _ref_id,
                    name,
                    kind,
                    start_byte,
                    end_byte,
                    status,
                    candidate_count,
                    candidates_truncated,
                    origin,
                    target_id,
                    target_rank,
                    _target_scheme,
                    target_confidence,
                ) = row?;
                ref_rows_raw += 1;
                last_ref_key = Some((start_byte, end_byte));
                let e = refs
                    .entry((start_byte, end_byte))
                    .or_insert_with(|| RefAgg {
                        name,
                        kind,
                        origins: HashSet::new(),
                        any_ambiguous: false,
                        any_unsupported: false,
                        target_ids: HashSet::new(),
                        target_origins: HashMap::new(),
                        resolved_primaries: HashMap::new(),
                        candidate_count: None,
                        candidates_truncated: false,
                        evidence: HashMap::new(),
                    });
                e.origins.insert(origin.clone());
                e.candidates_truncated |= candidates_truncated != 0;
                match status.as_str() {
                    STATUS_AMBIGUOUS => e.any_ambiguous = true,
                    STATUS_UNSUPPORTED => e.any_unsupported = true,
                    _ => {}
                }
                if let Some(c) = candidate_count {
                    let c = c.max(0) as u32;
                    e.candidate_count = Some(e.candidate_count.map_or(c, |old| old.max(c)));
                }
                if let Some(id) = target_id {
                    e.target_ids.insert(id);
                    e.target_origins
                        .entry(id)
                        .or_default()
                        .insert(origin.clone());
                    if status == STATUS_RESOLVED && target_rank == Some(0) {
                        e.resolved_primaries
                            .entry(id)
                            .or_default()
                            .insert(origin.clone());
                    }
                    if let Some(c) = target_confidence {
                        let exact = c == "exact";
                        e.evidence
                            .entry((id, origin))
                            .and_modify(|old| {
                                if exact {
                                    *old = "exact".to_string();
                                }
                            })
                            .or_insert(c);
                    }
                }
            }
        }
        let defs_cut = defs_raw > evidence_limit as usize;
        let refs_cut = ref_rows_raw > evidence_limit as usize;
        let evidence_budget_hit = defs_cut || refs_cut;
        let mut cut_keys: HashSet<(u32, u32)> = HashSet::new();
        if defs_cut {
            cut_keys.extend(last_def_key);
        }
        if refs_cut {
            cut_keys.extend(last_ref_key);
        }
        let keys_truncated = defs.len() > cap || refs.len() > cap;

        // Identity normalization is shared with the point query: an exact
        // bidirectional L1→SCIP alias keeps the SCIP identity but the L1
        // evidence confidence. The navigable check is per evidence origin, and
        // the cache key includes that origin so one view cannot poison another.
        let mut canon = RefCanonCache::default();
        let mut meta_cache: HashMap<i64, (String, String, String)> = HashMap::new();
        let mut canonical = |id: i64,
                             confidence: Option<&String>,
                             evidence_origin: &str|
         -> Result<CanonicalTarget> {
            let (canonical_id, _) = self.canonical_ref_target(id, evidence_origin, &mut canon)?;
            let meta = match meta_cache.get(&canonical_id) {
                Some(m) => m.clone(),
                None => {
                    let m = self.symbol_identity(canonical_id)?;
                    meta_cache.insert(canonical_id, m.clone());
                    m
                }
            };
            Ok(CanonicalTarget {
                id: canonical_id,
                scheme: meta.0,
                name: meta.1,
                kind: meta.2,
                confidence: confidence.cloned(),
            })
        };

        #[derive(Clone)]
        struct SpanMeta {
            scheme: String,
            name: String,
            kind: String,
            confidence: Option<String>,
        }
        let mut meta_by_id: HashMap<i64, SpanMeta> = HashMap::new();
        for d in defs.values() {
            for (id, (name, kind, scheme)) in &d.meta {
                let confidence = d.evidence.get(id).cloned();
                meta_by_id
                    .entry(*id)
                    .and_modify(|m| {
                        if confidence.as_deref() == Some("exact") {
                            m.confidence = Some("exact".to_string());
                        }
                    })
                    .or_insert_with(|| SpanMeta {
                        scheme: scheme.clone(),
                        name: name.clone(),
                        kind: kind.clone(),
                        confidence,
                    });
            }
        }
        let mut ref_occurrences: HashMap<(u32, u32), EvidenceOccurrence> = HashMap::new();
        for (key, r) in &refs {
            let mut all: Vec<CanonicalTarget> = Vec::new();
            for id in &r.target_ids {
                let Some(origins) = r.target_origins.get(id) else {
                    continue;
                };
                for evidence_origin in origins {
                    let confidence = r.evidence.get(&(*id, evidence_origin.clone()));
                    let c = canonical(*id, confidence, evidence_origin)?;
                    if let Some(existing) = all.iter_mut().find(|seen| seen.id == c.id) {
                        if c.confidence.as_deref() == Some("exact") {
                            existing.confidence = Some("exact".to_string());
                        }
                    } else {
                        all.push(c);
                    }
                }
            }
            for t in &all {
                let confidence = t.confidence.clone();
                meta_by_id
                    .entry(t.id)
                    .and_modify(|m| {
                        if confidence.as_deref() == Some("exact") {
                            m.confidence = Some("exact".to_string());
                        }
                    })
                    .or_insert_with(|| SpanMeta {
                        scheme: t.scheme.clone(),
                        name: t.name.clone(),
                        kind: t.kind.clone(),
                        confidence,
                    });
            }
            let mut primary_ids: HashSet<i64> = HashSet::new();
            for (id, origins) in &r.resolved_primaries {
                for evidence_origin in origins {
                    let c = canonical(*id, None, evidence_origin)?;
                    primary_ids.insert(c.id);
                    meta_by_id.entry(c.id).or_insert_with(|| SpanMeta {
                        scheme: c.scheme.clone(),
                        name: c.name.clone(),
                        kind: c.kind.clone(),
                        confidence: c.confidence.clone(),
                    });
                }
            }
            let mut target_ids: Vec<i64> = all.iter().map(|t| t.id).collect();
            target_ids.sort_unstable();
            target_ids.dedup();
            let mut resolved_primary_ids: Vec<i64> = primary_ids.into_iter().collect();
            resolved_primary_ids.sort_unstable();
            ref_occurrences.insert(
                *key,
                EvidenceOccurrence {
                    is_definition: false,
                    target_ids,
                    resolved_primary_ids,
                    any_ambiguous: r.any_ambiguous,
                    any_unsupported: r.any_unsupported,
                    candidate_count_raw: r.candidate_count,
                    candidates_truncated: r.candidates_truncated,
                },
            );
        }

        struct SpanDraft {
            span: SpanAt,
            /// Own layer, used for per-layer coverage-frontier checks.
            def: bool,
        }
        let mut keys: Vec<(u32, u32)> = defs.keys().chain(refs.keys()).copied().collect();
        keys.sort_unstable();
        keys.dedup();
        let total_keys = keys.len();
        // Loaded occurrence ranges (including the cap+1 boundary range) are
        // the evidence universe for the conservative span segment evaluation.
        let mut occurrence_ranges: Vec<(u32, u32, EvidenceOccurrence)> = Vec::new();
        let mut drafts: Vec<SpanDraft> = Vec::with_capacity(keys.len());
        for &key in &keys {
            if let Some(d) = defs.get(&key) {
                let mut target_ids: Vec<i64> = d.symbol_ids.iter().copied().collect();
                target_ids.sort_unstable();
                occurrence_ranges.push((
                    key.0,
                    key.1,
                    EvidenceOccurrence {
                        is_definition: true,
                        target_ids,
                        ..Default::default()
                    },
                ));
                let single = d.symbol_ids.len() == 1;
                let id = single.then(|| *d.symbol_ids.iter().next().unwrap());
                let meta = id.and_then(|i| d.meta.get(&i));
                let mut origins: Vec<String> = d.origins.iter().cloned().collect();
                origins.sort();
                drafts.push(SpanDraft {
                    span: SpanAt {
                        symbol_id: id,
                        name: meta.map(|m| m.0.clone()).unwrap_or_else(|| d.name.clone()),
                        kind: meta.map(|m| m.1.clone()).unwrap_or_else(|| d.kind.clone()),
                        role: d.role.clone(),
                        status: STATUS_UNRESOLVED.to_string(),
                        candidate_count: Some(0),
                        candidate_count_raw: Some(0),
                        start_byte: key.0,
                        end_byte: key.1,
                        origins,
                        scheme: meta.map(|m| m.2.clone()),
                        confidence: id.and_then(|i| d.evidence.get(&i).cloned()),
                        incomplete: false,
                        partial_reason: None,
                        candidates_truncated: false,
                    },
                    def: true,
                });
            } else if let Some(r) = refs.get(&key) {
                let occurrence = ref_occurrences
                    .get(&key)
                    .cloned()
                    .expect("ref occurrence precomputed for every ref key");
                let own_eval = evaluate_overlap_evidence(std::slice::from_ref(&occurrence));
                let own_primary = own_eval.primary_symbol_id;
                let mut origins: Vec<String> = r.origins.iter().cloned().collect();
                origins.sort();
                let fallback = own_primary.and_then(|id| meta_by_id.get(&id));
                drafts.push(SpanDraft {
                    span: SpanAt {
                        symbol_id: own_primary,
                        name: fallback
                            .map(|m| m.name.clone())
                            .unwrap_or_else(|| r.name.clone()),
                        kind: fallback
                            .map(|m| m.kind.clone())
                            .unwrap_or_else(|| r.kind.clone()),
                        role: "reference".to_string(),
                        status: STATUS_UNRESOLVED.to_string(),
                        candidate_count: Some(0),
                        candidate_count_raw: Some(0),
                        start_byte: key.0,
                        end_byte: key.1,
                        origins,
                        scheme: fallback.map(|m| m.scheme.clone()),
                        confidence: fallback.and_then(|m| m.confidence.clone()),
                        incomplete: false,
                        partial_reason: None,
                        candidates_truncated: r.candidates_truncated,
                    },
                    def: false,
                });
            }
        }
        for &key in &keys {
            if let Some(occ) = ref_occurrences.get(&key) {
                // If a range has both a definition and a reference, the
                // segment evaluator gives the definition precedence exactly
                // like the point query.
                occurrence_ranges.push((key.0, key.1, occ.clone()));
            }
        }

        if evidence_budget_hit {
            // The row budget may have cut one selected range's evidence before
            // the semantic merge. Mark only the cut range here; spans that
            // overlap later unread ranges are handled by the per-layer
            // coverage frontier below. Incomplete evidence can never claim a
            // resolved primary.
            for draft in &mut drafts {
                if cut_keys.contains(&(draft.span.start_byte, draft.span.end_byte)) {
                    mark_span_incomplete(
                        &mut draft.span,
                        "span evidence row budget reached; status and candidate count are observed values",
                        false,
                    );
                }
            }
        }

        // Span-level status is the conservative lower bound of position-level
        // point results. Split each span at every overlapping occurrence
        // boundary, evaluate each elementary segment with the exact same pure
        // evaluator as point xref, and claim resolved(P) only when every segment
        // is resolved to the same P. Overlapping row evidence already read is
        // bounded by the store row budget; the two segment caps below bound
        // pathological overlap work and degrade conservatively on overflow.
        let mut segments_used = 0usize;
        let mut segment_partial_hit = false;
        for draft in &mut drafts {
            let span_start = draft.span.start_byte;
            let span_end = draft.span.end_byte;
            let overlapping: Vec<usize> = occurrence_ranges
                .iter()
                .enumerate()
                .filter(|(_, (start, end, _))| *start < span_end && *end > span_start)
                .map(|(idx, _)| idx)
                .collect();
            let mut observed_ids: HashSet<i64> = HashSet::new();
            let mut observed_raw: Option<u32> = None;
            for &idx in &overlapping {
                let (_, _, occurrence) = &occurrence_ranges[idx];
                observed_ids.extend(occurrence.target_ids.iter().copied());
                let raw = if occurrence.is_definition {
                    Some(occurrence.target_ids.len() as u32)
                } else {
                    occurrence.candidate_count_raw
                };
                if let Some(raw) = raw {
                    observed_raw = Some(observed_raw.map_or(raw, |old| old.max(raw)));
                }
            }
            let mut bounds: Vec<u32> = vec![span_start, span_end];
            for &idx in &overlapping {
                let (start, end, _) = &occurrence_ranges[idx];
                if *start > span_start && *start < span_end {
                    bounds.push(*start);
                }
                if *end > span_start && *end < span_end {
                    bounds.push(*end);
                }
            }
            bounds.sort_unstable();
            bounds.dedup();
            let segment_count = bounds.len().saturating_sub(1);
            if segment_count > MAX_SPAN_EVIDENCE_SEGMENTS {
                mark_span_incomplete(
                    &mut draft.span,
                    "span overlap segment cap reached; status conservatively ambiguous",
                    true,
                );
                draft.span.candidate_count = Some(observed_ids.len() as u32);
                draft.span.candidate_count_raw =
                    Some(observed_raw.unwrap_or(observed_ids.len() as u32));
                segment_partial_hit = true;
                continue;
            }
            if segments_used.saturating_add(segment_count) > segments_budget {
                mark_span_incomplete(
                    &mut draft.span,
                    "span overlap segment budget reached; status conservatively ambiguous",
                    true,
                );
                draft.span.candidate_count = Some(observed_ids.len() as u32);
                draft.span.candidate_count_raw =
                    Some(observed_raw.unwrap_or(observed_ids.len() as u32));
                segment_partial_hit = true;
                continue;
            }
            segments_used = segments_used.saturating_add(segment_count);

            let mut segment_ids: HashSet<i64> = HashSet::new();
            let mut segment_raw: Option<u32> = None;
            let mut segment_truncated = false;
            let mut all_resolved_same = segment_count > 0;
            let mut common_primary: Option<i64> = None;
            let mut saw_resolved_segment = false;
            let mut saw_ambiguous_segment = false;
            let mut saw_unsupported_segment = false;
            for window in bounds.windows(2) {
                let (a, b) = (window[0], window[1]);
                if a >= b {
                    continue;
                }
                let mut active: Vec<EvidenceOccurrence> = Vec::new();
                for &idx in &overlapping {
                    let (start, end, occurrence) = &occurrence_ranges[idx];
                    if *start <= a && *end >= b {
                        active.push(occurrence.clone());
                    }
                }
                let evidence = evaluate_overlap_evidence(&active);
                segment_truncated |= evidence.candidates_truncated;
                if let Some(raw) = evidence.candidate_count_raw {
                    segment_raw = Some(segment_raw.map_or(raw, |old| old.max(raw)));
                }
                segment_ids.extend(evidence.candidate_ids);
                match evidence.status {
                    STATUS_RESOLVED if evidence.primary_symbol_id.is_some() => {
                        saw_resolved_segment = true;
                        match common_primary {
                            None => common_primary = evidence.primary_symbol_id,
                            Some(primary) if Some(primary) != evidence.primary_symbol_id => {
                                all_resolved_same = false;
                                saw_ambiguous_segment = true;
                            }
                            _ => {}
                        }
                    }
                    STATUS_AMBIGUOUS => {
                        all_resolved_same = false;
                        saw_ambiguous_segment = true;
                    }
                    STATUS_UNSUPPORTED => {
                        all_resolved_same = false;
                        saw_unsupported_segment = true;
                    }
                    _ => {
                        all_resolved_same = false;
                    }
                }
            }
            if !all_resolved_same {
                common_primary = None;
            }
            let known_count = segment_ids.len() as u32;
            draft.span.candidate_count = Some(known_count);
            draft.span.candidate_count_raw = Some(segment_raw.unwrap_or(known_count));
            draft.span.candidates_truncated = segment_truncated;
            draft.span.symbol_id = None;
            draft.span.scheme = None;
            draft.span.confidence = None;
            if let (true, Some(primary)) = (all_resolved_same, common_primary) {
                draft.span.status = STATUS_RESOLVED.to_string();
                draft.span.symbol_id = Some(primary);
                if let Some(meta) = meta_by_id.get(&primary) {
                    draft.span.name = meta.name.clone();
                    draft.span.kind = meta.kind.clone();
                    draft.span.scheme = Some(meta.scheme.clone());
                    draft.span.confidence = meta.confidence.clone();
                }
            } else if saw_resolved_segment || saw_ambiguous_segment {
                // Mixed resolved/non-resolved or candidate ambiguity stays
                // clickable for point selection.
                draft.span.status = STATUS_AMBIGUOUS.to_string();
            } else if saw_unsupported_segment {
                // Unsupported is more specific than unresolved and both are
                // non-clickable; this matches point status where possible.
                draft.span.status = STATUS_UNSUPPORTED.to_string();
            } else if segment_count > 0 {
                draft.span.status = STATUS_UNRESOLVED.to_string();
            } else {
                draft.span.status = STATUS_AMBIGUOUS.to_string();
            }
        }

        // Per-layer coverage frontier. A cut layer has read rows only up to
        // the last cut key's start, so any retained span ending after that
        // point may overlap unread evidence. A non-cut layer probes only the
        // earliest omitted range start; keys are sorted by start, so later
        // omitted ranges cannot overlap. The two layers are independent.
        let def_cut_start = if defs_cut {
            last_def_key.map(|(start, _)| start)
        } else {
            None
        };
        let ref_cut_start = if refs_cut {
            last_ref_key.map(|(start, _)| start)
        } else {
            None
        };
        let next_def = if !defs_cut && defs.len() > cap {
            self.conn
                .query_row(
                    "SELECT start_byte FROM symbol_locations
                     WHERE file_id=?1 AND end_line >= ?2 AND line <= ?3
                       AND ((?4=0 AND origin='l1')
                            OR (?4=1 AND origin=?5)
                            OR (?4=2 AND origin!='l1'))
                     GROUP BY start_byte, end_byte
                     ORDER BY start_byte, end_byte
                     LIMIT 1 OFFSET ?6",
                    params![file_id, start_db, end_db, mode, origin_arg, raw_limit],
                    |r| r.get::<_, u32>(0),
                )
                .optional()?
        } else {
            None
        };
        let next_ref = if !refs_cut && refs.len() > cap {
            self.conn
                .query_row(
                    "SELECT start_byte FROM refs
                     WHERE file_id=?1 AND end_line >= ?2 AND line <= ?3
                       AND ((?4=0 AND origin='l1')
                            OR (?4=1 AND origin=?5)
                            OR (?4=2 AND origin!='l1'))
                     GROUP BY start_byte, end_byte
                     ORDER BY start_byte, end_byte
                     LIMIT 1 OFFSET ?6",
                    params![file_id, start_db, end_db, mode, origin_arg, raw_limit],
                    |r| r.get::<_, u32>(0),
                )
                .optional()?
        } else {
            None
        };
        for draft in &mut drafts {
            let end = draft.span.end_byte;
            if draft.def {
                if let Some(cut_start) = def_cut_start {
                    if end > cut_start {
                        mark_span_incomplete(
                            &mut draft.span,
                            "evidence budget ended before later ranges; overlap coverage is partial",
                            false,
                        );
                    }
                } else if let Some(next_start) = next_def {
                    if next_start < end {
                        mark_span_incomplete(
                            &mut draft.span,
                            "omitted overlapping range beyond page cap; overlap coverage is partial",
                            false,
                        );
                    }
                }
            } else {
                // A reference span's point result can be overridden wherever an
                // unread definition overlaps it, so both layers matter here.
                if let Some(cut_start) = ref_cut_start {
                    if end > cut_start {
                        mark_span_incomplete(
                            &mut draft.span,
                            "evidence budget ended before later ranges; overlap coverage is partial",
                            false,
                        );
                    }
                } else if let Some(next_start) = next_ref {
                    if next_start < end {
                        mark_span_incomplete(
                            &mut draft.span,
                            "omitted overlapping range beyond page cap; overlap coverage is partial",
                            false,
                        );
                    }
                }
                if let Some(cut_start) = def_cut_start {
                    if end > cut_start {
                        mark_span_incomplete(
                            &mut draft.span,
                            "evidence budget ended before later ranges; overlap coverage is partial",
                            false,
                        );
                    }
                } else if let Some(next_start) = next_def {
                    if next_start < end {
                        mark_span_incomplete(
                            &mut draft.span,
                            "omitted overlapping range beyond page cap; overlap coverage is partial",
                            false,
                        );
                    }
                }
            }
        }

        let spans: Vec<SpanAt> = drafts.into_iter().take(cap).map(|d| d.span).collect();
        let spans_len = spans.len();
        Ok(SpanPage {
            spans,
            truncated: keys_truncated
                || evidence_budget_hit
                || segment_partial_hit
                || spans_len < total_keys,
            definition_rows_scanned: defs_raw,
            reference_rows_scanned: ref_rows_raw,
        })
    }

    /// Same origin visibility rules as `xref_at_with_origin`.
    fn origin_filter(&self, file_id: i64, origin: Option<&str>) -> Result<OriginFilter> {
        if let Some(o) = origin {
            let covered: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM document_coverage WHERE file_id=?1 AND origin=?2)",
                params![file_id, o],
                |r| r.get::<_, i64>(0).map(|v| v != 0),
            )?;
            Ok(if covered {
                OriginFilter::Only(o.to_string())
            } else {
                OriginFilter::L1
            })
        } else {
            let covered: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM document_coverage WHERE file_id=?1)",
                params![file_id],
                |r| r.get::<_, i64>(0).map(|v| v != 0),
            )?;
            Ok(if covered {
                OriginFilter::L2
            } else {
                OriginFilter::L1
            })
        }
    }

    /// One indexed include occurrence at a 1-based target line.
    /// True when this exact target/quoted pair was indexed on the line. A line
    /// may contain several imports (e.g. Python `import a, b`), so this must
    /// not stop at the first row.
    pub fn include_occurrence_exists(
        &self,
        file_id: i64,
        line: u32,
        target: &str,
        quoted: bool,
    ) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM includes
                WHERE file_id=?1 AND line=?2 AND target=?3 AND quoted=?4)",
            params![file_id, line, target, quoted as i32],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Include/import edges in a bounded line window.
    pub fn includes_in_file(
        &self,
        file_id: i64,
        start_line: u32,
        end_line: u32,
    ) -> Result<IncludesPage> {
        if end_line <= start_line {
            return Ok(IncludesPage {
                includes: Vec::new(),
                truncated: false,
                rows_scanned: 0,
                target_bytes_scanned: 0,
            });
        }
        let mut stmt = self.conn.prepare(
            "SELECT target, quoted, line, col FROM includes
             WHERE file_id=?1 AND line>=?2 AND line<=?3
             ORDER BY line, col
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                file_id,
                start_line.saturating_add(1),
                end_line,
                (INCLUDES_PAGE_ROW_MAX + 1) as i64
            ],
            |r| {
                Ok(IncludeAt {
                    target: r.get(0)?,
                    quoted: r.get::<_, i32>(1)? != 0,
                    line: r.get(2)?,
                    col: r.get(3)?,
                })
            },
        )?;
        let mut includes = Vec::new();
        let mut rows_scanned = 0usize;
        let mut target_bytes_scanned = 0usize;
        let mut truncated = false;
        for row in rows {
            let include = row?;
            rows_scanned += 1;
            target_bytes_scanned = target_bytes_scanned.saturating_add(include.target.len());
            if includes.len() >= INCLUDES_PAGE_ROW_MAX
                || target_bytes_scanned > INCLUDES_PAGE_BYTES_MAX
            {
                truncated = true;
                break;
            }
            includes.push(include);
        }
        Ok(IncludesPage {
            includes,
            truncated,
            rows_scanned,
            target_bytes_scanned,
        })
    }

    /// References in one file with their resolution status.
    pub fn refs_in_file(&self, file_id: i64) -> Result<Vec<RefAt>> {
        let mut stmt = self.conn.prepare(
            "SELECT r.id, r.name, r.kind, r.line, r.col, r.end_line, r.end_col,
                    r.resolution_status, t.symbol_id, r.enclosing_symbol_id
             FROM refs r LEFT JOIN ref_targets t ON t.ref_id=r.id AND t.rank=0
             WHERE r.file_id=?1 ORDER BY r.line, r.col",
        )?;
        let rows = stmt.query_map(params![file_id], |r| {
            Ok(RefAt {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                line: r.get(3)?,
                col: r.get(4)?,
                end_line: r.get(5)?,
                end_col: r.get(6)?,
                status: r.get(7)?,
                target: r.get(8)?,
                enclosing: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Record candidate targets for references and update their status.
    /// Only the rank-0 update writes the ref's resolution metadata.
    pub fn apply_resolutions(&mut self, updates: &[Resolution]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut ins = tx.prepare(
                "INSERT OR IGNORE INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,?3,'l1','heuristic')",
            )?;
            let mut upd = tx.prepare(
                "UPDATE refs SET resolution_status=?2, candidate_count=?3, candidates_truncated=?4
                 WHERE id=?1",
            )?;
            for u in updates {
                ins.execute(params![u.ref_id, u.symbol_id, u.rank])?;
                if u.rank == 0 {
                    upd.execute(params![
                        u.ref_id,
                        u.status,
                        u.candidate_count,
                        u.truncated as i32
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn counts(&self) -> Result<(u64, u64, u64)> {
        let files: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
        let symbols: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get(0))?;
        let refs: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM refs", [], |r| r.get(0))?;
        Ok((files as u64, symbols as u64, refs as u64))
    }

    /// All real definition locations for one logical identity. The API must
    /// not silently choose the first location when multiple origins disagree.
    /// All real definition locations for one logical identity, optionally
    /// restricted to an effective evidence-origin set. Origin filtering is
    /// applied BEFORE location dedup so an origin-specific query cannot lose
    /// a valid definition to another origin's earlier row.
    /// All real definition locations for one logical identity. The API must
    /// not silently choose the first location when multiple origins disagree.
    /// Origin filtering is applied BEFORE location dedup so an
    /// origin-specific query cannot lose a valid definition to another
    /// origin's earlier row.
    pub fn definitions_for_symbol_in_origins(
        &self,
        symbol_id: i64,
        origins: Option<&HashSet<String>>,
    ) -> Result<Vec<DefinitionLoc>> {
        self.symbol_locations_in_origins(symbol_id, origins, Some("definition"))
    }

    /// Every declaration/definition location for one logical identity under
    /// the effective evidence origins. A C header prototype and its `.c`
    /// definition share one symbol id, so callers must be able to show both.
    pub fn locations_for_symbol_in_origins(
        &self,
        symbol_id: i64,
        origins: Option<&HashSet<String>>,
    ) -> Result<Vec<DefinitionLoc>> {
        self.symbol_locations_in_origins(symbol_id, origins, None)
    }

    fn symbol_locations_in_origins(
        &self,
        symbol_id: i64,
        origins: Option<&HashSet<String>>,
        role: Option<&str>,
    ) -> Result<Vec<DefinitionLoc>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.path, l.line, l.col, l.end_line, l.end_col,
                    l.start_byte, l.end_byte, l.origin, l.confidence, l.role
             FROM symbol_locations l JOIN files f ON f.id=l.file_id
             WHERE l.symbol_id=?1 AND (?2 IS NULL OR l.role=?2)
             ORDER BY CASE l.role WHEN 'definition' THEN 0 ELSE 1 END,
                      f.path, l.start_byte, l.end_byte, l.id
             LIMIT ?3",
        )?;
        let row_limit = SYMBOL_LOCATIONS_ROW_LIMIT.saturating_add(1) as i64;
        let rows = stmt.query_map(params![symbol_id, role, row_limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, u32>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, u32>(5)?,
                r.get::<_, u32>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        })?;
        let mut out: Vec<DefinitionLoc> = Vec::new();
        let mut by_key: HashMap<(String, String, u32, u32), usize> = HashMap::new();
        let mut scanned = 0usize;
        for row in rows {
            scanned += 1;
            if scanned > SYMBOL_LOCATIONS_ROW_LIMIT {
                anyhow::bail!(
                    "symbol {symbol_id} has more than {SYMBOL_LOCATIONS_ROW_LIMIT} locations; refusing to return a truncated list"
                );
            }
            let (
                path,
                line,
                col,
                end_line,
                end_col,
                start_byte,
                end_byte,
                origin,
                confidence,
                role,
            ) = row?;
            if let Some(allowed) = origins {
                if !allowed.contains(&origin) {
                    continue;
                }
            }
            let key = (path.clone(), role.clone(), start_byte, end_byte);
            if let Some(&i) = by_key.get(&key) {
                if !out[i].origins.contains(&origin) {
                    out[i].origins.push(origin);
                }
                if confidence == "exact" {
                    out[i].confidence = "exact".to_string();
                }
                continue;
            }
            by_key.insert(key, out.len());
            out.push(DefinitionLoc {
                path,
                line,
                col,
                end_line,
                end_col,
                start_byte,
                end_byte,
                origins: vec![origin],
                confidence,
                role,
            });
        }
        for loc in &mut out {
            loc.origins.sort();
            loc.origins.dedup();
        }
        Ok(out)
    }

    /// All real definition locations for one logical identity, optionally
    /// restricted to one origin. The API should normally use the exact
    /// evidence-origin set via [`Self::definitions_for_symbol_in_origins`].
    pub fn definitions_for_symbol(
        &self,
        symbol_id: i64,
        origin: Option<&str>,
    ) -> Result<Vec<DefinitionLoc>> {
        let allowed: Option<HashSet<String>> =
            origin.map(|o| std::iter::once(o.to_string()).collect());
        self.definitions_for_symbol_in_origins(symbol_id, allowed.as_ref())
    }

    /// The unique definition location, or None when there are zero/multiple.
    /// Kept for callers that explicitly want a single navigation target.
    pub fn definition_for_symbol(
        &self,
        symbol_id: i64,
        origin: Option<&str>,
    ) -> Result<Option<XrefLocSpan>> {
        let mut defs = self.definitions_for_symbol(symbol_id, origin)?;
        if defs.len() != 1 {
            return Ok(None);
        }
        let d = defs.remove(0);
        Ok(Some(XrefLocSpan {
            path: d.path,
            line: d.line,
            col: d.col,
            end_line: d.end_line,
            end_col: d.end_col,
            start_byte: d.start_byte,
            end_byte: d.end_byte,
        }))
    }

    /// Resolve the cursor position to a four-state status plus ranked
    /// candidate targets. References are not embedded: clients page them
    /// through `refs_for_symbol_page` using the target's symbol id.
    pub fn xref_at(&self, file_id: i64, line: u32, col: u32) -> Result<XrefResult> {
        self.xref_at_with_origin(file_id, line, col, None)
    }

    /// Same as [`xref_at`] restricted to one import origin. `None` merges
    /// every valid origin (never "latest wins").
    pub fn xref_at_with_origin(
        &self,
        file_id: i64,
        line: u32,
        col: u32,
        origin: Option<&str>,
    ) -> Result<XrefResult> {
        // 1. Cursor inside one or more symbol definitions/declarations.
        let targets = self.target_at_symbol(file_id, line, col, origin)?;
        if !targets.is_empty() {
            let evidence = evaluate_overlap_evidence(&[EvidenceOccurrence {
                is_definition: true,
                target_ids: targets.iter().map(|t| t.symbol_id).collect(),
                ..Default::default()
            }]);
            return Ok(XrefResult {
                status: evidence.status.to_string(),
                primary_symbol_id: evidence.primary_symbol_id,
                targets,
                via_ref: false,
                candidate_count: evidence.candidate_count,
                candidate_count_raw: evidence.candidate_count_raw,
                candidates_truncated: evidence.candidates_truncated,
            });
        }
        // 2. Cursor inside one or more reference occurrences (one per origin).
        let refs = self.refs_at(file_id, line, col, origin)?;
        if refs.is_empty() {
            return Ok(XrefResult {
                status: STATUS_UNRESOLVED.to_string(),
                primary_symbol_id: None,
                targets: Vec::new(),
                via_ref: false,
                candidate_count: None,
                candidate_count_raw: None,
                candidates_truncated: false,
            });
        }
        let mut merged: Vec<XrefTarget> = Vec::new();
        let mut by_id: HashMap<i64, usize> = HashMap::new();
        let mut occurrences: Vec<EvidenceOccurrence> = Vec::with_capacity(refs.len());
        for m in &refs {
            // The location must come from the origin that supplied this
            // occurrence, not from the request's global origin selector.
            let targets = self.targets_for_ref(m.id, Some(m.origin.as_str()))?;
            let resolved_primary_ids = if m.status == STATUS_RESOLVED {
                targets
                    .first()
                    .map(|first| vec![first.symbol_id])
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            occurrences.push(EvidenceOccurrence {
                is_definition: false,
                target_ids: targets.iter().map(|t| t.symbol_id).collect(),
                resolved_primary_ids,
                any_ambiguous: m.status == STATUS_AMBIGUOUS,
                any_unsupported: m.status == STATUS_UNSUPPORTED,
                candidate_count_raw: m.candidate_count,
                candidates_truncated: m.candidates_truncated,
            });
            for mut t in targets {
                if !t.origins.iter().any(|o| o == &m.origin) {
                    t.origins.push(m.origin.clone());
                }
                if let Some(&i) = by_id.get(&t.symbol_id) {
                    let e = &mut merged[i];
                    e.origins.append(&mut t.origins);
                    e.origins.sort();
                    e.origins.dedup();
                    if t.confidence == "exact" {
                        e.confidence = "exact".to_string();
                    }
                    if t.via.is_some() {
                        e.via = t.via;
                    }
                } else {
                    by_id.insert(t.symbol_id, merged.len());
                    merged.push(t);
                }
            }
        }
        for t in &mut merged {
            t.origins.sort();
            t.origins.dedup();
        }
        // Point, refs and spans share the same evidence rule. The evaluator
        // yields the explicit primary (never target display order), candidate
        // counts (`Some(0)` for an observed occurrence with no candidates)
        // and truncation flags.
        let evidence = evaluate_overlap_evidence(&occurrences);
        Ok(XrefResult {
            status: evidence.status.to_string(),
            primary_symbol_id: evidence.primary_symbol_id,
            candidate_count: evidence.candidate_count,
            candidate_count_raw: evidence.candidate_count_raw,
            targets: merged,
            via_ref: true,
            candidates_truncated: evidence.candidates_truncated,
        })
    }

    /// All symbol identities overlapping the cursor, merged per identity.
    /// With an explicit origin, only that origin's view is used when it
    /// covers the document; L1 is a fallback only for uncovered documents
    /// (never a same-span heuristic). The default view uses all L2 origins
    /// and excludes L1 for covered documents.
    fn target_at_symbol(
        &self,
        file_id: i64,
        line: u32,
        col: u32,
        origin: Option<&str>,
    ) -> Result<Vec<XrefTarget>> {
        let covered_by_origin: Option<bool> = match origin {
            Some(o) => Some(self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM document_coverage WHERE file_id=?1 AND origin=?2)",
                params![file_id, o],
                |r| r.get::<_, i64>(0).map(|v| v != 0),
            )?),
            None => None,
        };
        let filter: Option<&str> = match (origin, covered_by_origin) {
            (Some(o), Some(true)) => Some(o),
            (Some(_), Some(false)) => Some("l1"),
            _ => {
                let covered: bool = self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM document_coverage WHERE file_id=?1)",
                    params![file_id],
                    |r| r.get::<_, i64>(0).map(|v| v != 0),
                )?;
                if covered {
                    None
                } else {
                    Some("l1")
                }
            }
        };

        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.name, s.kind, s.scheme, COALESCE(s.raw_symbol, s.key),
                    f.path, l.line, l.col, l.end_line, l.end_col,
                    l.start_byte, l.end_byte, l.role, l.confidence, l.origin
             FROM symbols s
             JOIN symbol_locations l ON l.symbol_id = s.id
             JOIN files f ON f.id = l.file_id
             WHERE l.file_id=?1
               AND (l.line < ?2 OR (l.line = ?2 AND l.col <= ?3))
               AND (l.end_line > ?2 OR (l.end_line = ?2 AND l.end_col > ?3))
               AND ((?4 IS NOT NULL AND l.origin=?4)
                    OR (?4 IS NULL AND l.origin!='l1'))
             ORDER BY (l.end_byte - l.start_byte) ASC, l.id ASC",
        )?;
        let rows = stmt.query_map(params![file_id, line, col, filter], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, u32>(6)?,
                r.get::<_, u32>(7)?,
                r.get::<_, u32>(8)?,
                r.get::<_, u32>(9)?,
                r.get::<_, u32>(10)?,
                r.get::<_, u32>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
            ))
        })?;

        // symbol id -> (representative target, span, all origins, any exact).
        // Aggregate across every overlapping row first; the shortest span
        // supplies the displayed location, but all origins and exact evidence
        // survive regardless of row order.
        let mut best: HashMap<i64, (XrefTarget, u32, HashSet<String>, bool)> = HashMap::new();
        for row in rows {
            let (
                symbol_id,
                name,
                kind,
                scheme,
                raw_symbol,
                path,
                l_line,
                l_col,
                end_line,
                end_col,
                start_byte,
                end_byte,
                role,
                confidence,
                origin,
            ) = row?;
            let span = end_byte.saturating_sub(start_byte);
            let exact = confidence == "exact";
            let target = XrefTarget {
                symbol_id,
                rank: 0,
                confidence,
                name,
                kind,
                scheme,
                raw_symbol,
                location: Some(XrefLocSpan {
                    path,
                    line: l_line,
                    col: l_col,
                    end_line,
                    end_col,
                    start_byte,
                    end_byte,
                }),
                role,
                via: None,
                origins: Vec::new(),
            };
            match best.get_mut(&symbol_id) {
                Some((existing, best_span, origins, any_exact)) => {
                    origins.insert(origin);
                    *any_exact |= exact;
                    if span < *best_span {
                        *existing = target;
                        *best_span = span;
                    }
                }
                None => {
                    let mut origins = HashSet::new();
                    origins.insert(origin);
                    best.insert(symbol_id, (target, span, origins, exact));
                }
            }
        }
        let mut targets: Vec<(XrefTarget, u32)> = best
            .into_values()
            .map(|(mut t, span, origins, exact)| {
                t.origins = origins.into_iter().collect();
                t.origins.sort();
                if exact {
                    t.confidence = "exact".to_string();
                }
                (t, span)
            })
            .collect();
        // Deterministic display order: proven confidence, SCIP identity,
        // shortest span, symbol id.
        targets.sort_by(|a, b| {
            (a.0.confidence != "exact")
                .cmp(&(b.0.confidence != "exact"))
                .then((a.0.scheme != "scip").cmp(&(b.0.scheme != "scip")))
                .then(a.1.cmp(&b.1))
                .then(a.0.symbol_id.cmp(&b.0.symbol_id))
        });
        Ok(targets.into_iter().map(|(t, _)| t).collect())
    }

    /// References whose span covers the cursor. With an explicit origin the
    /// L1 refs of documents not covered by that origin are used as fallback.
    fn refs_at(
        &self,
        file_id: i64,
        line: u32,
        col: u32,
        origin: Option<&str>,
    ) -> Result<Vec<RefMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, resolution_status, candidate_count, candidates_truncated, origin
             FROM refs
             WHERE file_id=?1
               AND (line < ?2 OR (line = ?2 AND col <= ?3))
               AND (end_line > ?2 OR (end_line = ?2 AND end_col > ?3))
               AND ((?4 IS NULL AND (origin!='l1' OR NOT EXISTS (
                       SELECT 1 FROM document_coverage dc WHERE dc.file_id=refs.file_id)))
                    OR (?4 IS NOT NULL AND (origin=?4 OR (origin='l1' AND NOT EXISTS (
                       SELECT 1 FROM document_coverage dc
                       WHERE dc.file_id=refs.file_id AND dc.origin=?4)))))
             ORDER BY (end_byte - start_byte) ASC, origin, id",
        )?;
        let rows = stmt.query_map(params![file_id, line, col, origin], |r| {
            Ok(RefMeta {
                id: r.get(0)?,
                status: r.get(1)?,
                candidate_count: r.get::<_, Option<i64>>(2)?.map(|c| c as u32),
                candidates_truncated: r.get::<_, i64>(3)? != 0,
                origin: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Symbols whose locations exactly overlap `symbol_id`'s locations, in
    /// the given peer scheme. Uses idx_symloc_symbol + idx_symloc_file; never
    /// scans the whole table.
    fn overlapping(&self, symbol_id: i64, peer_scheme: &str) -> Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT s.id, s.kind
             FROM symbol_locations mine
             JOIN symbol_locations peer
               ON peer.file_id=mine.file_id
              AND peer.start_byte=mine.start_byte
              AND peer.end_byte=mine.end_byte
             JOIN symbols s ON s.id=peer.symbol_id AND s.scheme=?2
             WHERE mine.symbol_id=?1",
        )?;
        let rows = stmt.query_map(params![symbol_id, peer_scheme], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Layer, display name and kind for one symbol id. Used by span
    /// canonicalization to keep alias metadata consistent with point queries.
    fn symbol_identity(&self, id: i64) -> Result<(String, String, String)> {
        Ok(self.conn.query_row(
            "SELECT scheme, name, kind FROM symbols WHERE id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    /// Unique alias in the other layer, proven by exact bidirectional
    /// location overlap with compatible kinds. Conflicts are aggregated, not
    /// logged per request.
    fn alias_of(&self, symbol_id: i64) -> Result<Option<i64>> {
        let Some((scheme, kind)) = self
            .conn
            .query_row(
                "SELECT scheme, kind FROM symbols WHERE id=?1",
                params![symbol_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let peer_scheme = match scheme.as_str() {
            "l1" => "scip",
            "scip" => "l1",
            _ => return Ok(None),
        };
        let forward = self.overlapping(symbol_id, peer_scheme)?;
        if forward.len() != 1 {
            if forward.len() > 1 {
                ALIAS_CONFLICTS.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(None);
        }
        let (peer_id, peer_kind) = &forward[0];
        if !kinds_compatible(&kind, peer_kind) {
            ALIAS_CONFLICTS.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        let back = self.overlapping(*peer_id, &scheme)?;
        if back.len() != 1 || back[0].0 != symbol_id {
            ALIAS_CONFLICTS.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        }
        Ok(Some(*peer_id))
    }

    /// One target row with its representative location (definition first).
    fn target_for_symbol(
        &self,
        symbol_id: i64,
        via: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Option<XrefTarget>> {
        Ok(self
            .conn
            .query_row(
                "SELECT s.id, s.name, s.kind, s.scheme, COALESCE(s.raw_symbol, s.key), s.confidence,
                        f.path, l.line, l.col, l.end_line, l.end_col, l.start_byte, l.end_byte, l.role
                 FROM symbols s
                 LEFT JOIN symbol_locations l ON l.id = (
                     SELECT l2.id FROM symbol_locations l2 WHERE l2.symbol_id=s.id
                       AND (?2 IS NULL OR l2.origin=?2)
                     ORDER BY CASE l2.role WHEN 'definition' THEN 0 ELSE 1 END, l2.id
                     LIMIT 1
                 )
                 LEFT JOIN files f ON f.id=l.file_id
                 WHERE s.id=?1",
                params![symbol_id, origin],
                |r| {
                    let path: Option<String> = r.get(6)?;
                    let line: Option<u32> = r.get(7)?;
                    let col: Option<u32> = r.get(8)?;
                    let end_line: Option<u32> = r.get(9)?;
                    let end_col: Option<u32> = r.get(10)?;
                    let start_byte: Option<u32> = r.get(11)?;
                    let end_byte: Option<u32> = r.get(12)?;
                    let location = match (path, line, col, end_line, end_col, start_byte, end_byte)
                    {
                        (
                            Some(path),
                            Some(line),
                            Some(col),
                            Some(end_line),
                            Some(end_col),
                            Some(start_byte),
                            Some(end_byte),
                        ) => Some(XrefLocSpan {
                            path,
                            line,
                            col,
                            end_line,
                            end_col,
                            start_byte,
                            end_byte,
                        }),
                        _ => None,
                    };
                    Ok(XrefTarget {
                        symbol_id: r.get(0)?,
                        rank: 0,
                        confidence: r.get(5)?,
                        name: r.get(1)?,
                        kind: r.get(2)?,
                        scheme: r.get(3)?,
                        raw_symbol: r.get(4)?,
                        location,
                        role: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
                        via: via.map(str::to_string),
                        origins: Vec::new(),
                    })
                },
            )
            .optional()?)
    }

    fn targets_for_ref(&self, ref_id: i64, origin: Option<&str>) -> Result<Vec<XrefTarget>> {
        // LEFT JOIN: a placeholder symbol has no location and must still be
        // returned as a target.
        let mut stmt = self.conn.prepare(
            "SELECT t.symbol_id, t.rank, t.confidence, s.name, s.kind, s.scheme, COALESCE(s.raw_symbol, s.key),
                    f.path, l.line, l.col, l.end_line, l.end_col,
                    l.start_byte, l.end_byte, l.role
             FROM ref_targets t
             JOIN symbols s ON s.id = t.symbol_id
             LEFT JOIN symbol_locations l ON l.id = (
                 SELECT l2.id FROM symbol_locations l2 WHERE l2.symbol_id = s.id
                   AND (?2 IS NULL OR l2.origin=?2)
                 ORDER BY CASE l2.role WHEN 'definition' THEN 0 ELSE 1 END, l2.id
                 LIMIT 1
             )
             LEFT JOIN files f ON f.id = l.file_id
             WHERE t.ref_id=?1
             ORDER BY t.rank, CASE WHEN s.scheme='scip' THEN 0 ELSE 1 END, t.symbol_id
             LIMIT 100",
        )?;
        let rows = stmt.query_map(params![ref_id, origin], |r| {
            let path: Option<String> = r.get(7)?;
            let line: Option<u32> = r.get(8)?;
            let col: Option<u32> = r.get(9)?;
            let end_line: Option<u32> = r.get(10)?;
            let end_col: Option<u32> = r.get(11)?;
            let start_byte: Option<u32> = r.get(12)?;
            let end_byte: Option<u32> = r.get(13)?;
            // All-or-nothing: a partial row is treated as no location.
            let location = match (path, line, col, end_line, end_col, start_byte, end_byte) {
                (
                    Some(path),
                    Some(line),
                    Some(col),
                    Some(end_line),
                    Some(end_col),
                    Some(start_byte),
                    Some(end_byte),
                ) => Some(XrefLocSpan {
                    path,
                    line,
                    col,
                    end_line,
                    end_col,
                    start_byte,
                    end_byte,
                }),
                _ => None,
            };
            Ok(XrefTarget {
                symbol_id: r.get(0)?,
                rank: r.get(1)?,
                confidence: r.get(2)?,
                name: r.get(3)?,
                kind: r.get(4)?,
                scheme: r.get(5)?,
                raw_symbol: r.get(6)?,
                location,
                role: r.get::<_, Option<String>>(14)?.unwrap_or_default(),
                via: None,
                origins: Vec::new(),
            })
        })?;
        let targets: Vec<XrefTarget> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out: Vec<XrefTarget> = Vec::with_capacity(targets.len());
        let mut seen: HashSet<i64> = HashSet::new();
        for t in targets {
            if t.scheme == "l1" {
                if let Some(alias_id) = self.alias_of(t.symbol_id)? {
                    if let Some(mut a) =
                        self.target_for_symbol(alias_id, Some("l1+scip"), origin)?
                    {
                        // Only replace the L1 identity when the alias has a
                        // navigable location in this evidence context. An
                        // uncovered-origin fallback must keep the L1 target
                        // instead of dropping it because the SCIP row belongs
                        // to a different origin.
                        if a.location.is_some() {
                            a.rank = t.rank;
                            // L2 proves the definition identity, not the L1
                            // resolution relation: keep the L1 confidence.
                            a.confidence = t.confidence.clone();
                            if seen.insert(a.symbol_id) {
                                out.push(a);
                            }
                            continue;
                        }
                    }
                }
            }
            if seen.insert(t.symbol_id) {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// Rebuild ordered occurrence keys after refs/targets/coverage change:
    /// default-view keys plus explicit-origin keysets (including L1 fallback
    /// visibility per origin). Applied to staged copies only; old snapshots
    /// without the origin marker stay on the bounded fallback query.
    ///
    /// Only this posting-rebuild scope switches SQLite temporary storage to
    /// FILE (`PRAGMA temp_store=1`, matching compile-time TEMP_STORE=1) before
    /// the transaction starts, so the large origin sort spills instead of
    /// accumulating memory/VMA mappings (see #142/#145). The caller's actual
    /// pragma value is restored on both success and failure because writer
    /// connections are reused.
    pub fn rebuild_ref_occurrence_keys(&mut self) -> Result<()> {
        let original_temp_store = query_temp_store(&self.conn)
            .context("rebuild_ref_occurrence_keys: read caller PRAGMA temp_store")?;
        if original_temp_store == 1 {
            // No temp_store transition occurs: preserve any caller TEMP
            // schema objects/data and run with the already-active FILE mode.
            return self.rebuild_ref_occurrence_keys_with_file_temp_store();
        }
        ensure_posting_temp_store_switch_safe(&self.conn).context(
            "rebuild_ref_occurrence_keys: inspect connection TEMP schema before temp_store switch",
        )?;
        let result = (|| -> Result<()> {
            set_temp_store_exact(
                &self.conn,
                1,
                "rebuild_ref_occurrence_keys bounded temporary storage",
            )?;
            self.rebuild_ref_occurrence_keys_with_file_temp_store()
        })();
        let restore = set_temp_store_exact(
            &self.conn,
            original_temp_store,
            "rebuild_ref_occurrence_keys restore caller PRAGMA temp_store",
        );
        match (result, restore) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(restore_error)) => Err(restore_error),
            (Err(error), Err(restore_error)) => Err(error.context(format!(
                "restore caller PRAGMA temp_store after posting rebuild also failed: {restore_error:#}"
            ))),
        }
    }

    fn rebuild_ref_occurrence_keys_with_file_temp_store(&mut self) -> Result<()> {
        // Staged copies of pre-origin-postings snapshots have the marker
        // absent and may lack the optional cache table/index; create them only
        // in the writable staging generation (never in read-only opens).
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS ref_origin_occurrence_keys (
               origin     TEXT NOT NULL,
               symbol_id  INTEGER NOT NULL,
               file_id    INTEGER NOT NULL,
               path       TEXT NOT NULL,
               start_byte INTEGER NOT NULL,
               end_byte   INTEGER NOT NULL,
               line       INTEGER NOT NULL,
               col        INTEGER NOT NULL,
               end_line   INTEGER NOT NULL,
               end_col    INTEGER NOT NULL,
               PRIMARY KEY(origin, symbol_id, path, start_byte, end_byte)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS idx_coverage_origin
               ON document_coverage(origin);",
            )
            .context("rebuild_ref_occurrence_keys: create posting cache tables/index")?;
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM ref_occurrence_keys", [])
            .context("rebuild_ref_occurrence_keys: clear default posting cache")?;
        tx.execute(
            "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE r.origin!='l1'
                OR NOT EXISTS (
                    SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)",
            [],
        )
        .context("rebuild_ref_occurrence_keys: build default posting cache (stmt1)")?;
        #[cfg(test)]
        maybe_fail_test_posting_rebuild("after_stmt1")?;
        tx.execute("DELETE FROM ref_origin_occurrence_keys", [])
            .context("rebuild_ref_occurrence_keys: clear origin posting cache")?;
        tx.execute(
            "WITH origins(origin) AS (
                 SELECT DISTINCT origin FROM refs
                 UNION
                 SELECT DISTINCT origin FROM document_coverage
                 UNION
                 SELECT 'l1'
             )
             INSERT OR IGNORE INTO ref_origin_occurrence_keys(
                 origin,symbol_id,file_id,path,start_byte,end_byte,
                 line,col,end_line,end_col)
             SELECT o.origin, t.symbol_id, r.file_id, f.path,
                    r.start_byte, r.end_byte,
                    MIN(r.line), MIN(r.col), MIN(r.end_line), MIN(r.end_col)
             FROM origins o
             JOIN refs r ON r.origin=o.origin OR (
                 r.origin='l1' AND NOT EXISTS (
                     SELECT 1 FROM document_coverage dc
                     WHERE dc.file_id=r.file_id AND dc.origin=o.origin))
             JOIN ref_targets t ON t.ref_id=r.id
             JOIN files f ON f.id=r.file_id
             GROUP BY o.origin, t.symbol_id, r.file_id, f.path,
                      r.start_byte, r.end_byte",
            [],
        )
        .context("rebuild_ref_occurrence_keys: build origin posting cache (stmt2)")?;
        #[cfg(test)]
        maybe_fail_test_posting_rebuild("after_stmt2")?;
        tx.execute(
            "INSERT INTO meta(key,value) VALUES('ref_occurrence_keys','1')
             ON CONFLICT(key) DO UPDATE SET value='1'",
            [],
        )
        .context("rebuild_ref_occurrence_keys: mark default postings")?;
        tx.execute(
            "INSERT INTO meta(key,value) VALUES('ref_origin_occurrence_keys','1')
             ON CONFLICT(key) DO UPDATE SET value='1'",
            [],
        )
        .context("rebuild_ref_occurrence_keys: mark origin postings")?;
        tx.commit()
            .context("rebuild_ref_occurrence_keys: commit posting cache transaction")?;
        Ok(())
    }

    /// A symbol with its representative location (definition first).
    pub fn symbol_by_id(&self, id: i64) -> Result<Option<XrefSymbol>> {
        Ok(self
            .conn
            .query_row(
                "SELECT s.id, s.name, s.kind, l.file_id, l.line, l.col, l.end_line, l.end_col,
                        l.start_byte, l.end_byte, l.role, f.path
                 FROM symbols s
                 JOIN symbol_locations l ON l.id = (
                     SELECT l2.id FROM symbol_locations l2 WHERE l2.symbol_id = s.id
                     ORDER BY CASE l2.role WHEN 'definition' THEN 0 ELSE 1 END, l2.id
                     LIMIT 1
                 )
                 JOIN files f ON f.id = l.file_id
                 WHERE s.id=?1",
                params![id],
                |r| {
                    Ok(XrefSymbol {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        kind: r.get(2)?,
                        file_id: r.get(3)?,
                        line: r.get(4)?,
                        col: r.get(5)?,
                        end_line: r.get(6)?,
                        end_col: r.get(7)?,
                        start_byte: r.get(8)?,
                        end_byte: r.get(9)?,
                        role: r.get(10)?,
                        path: r.get(11)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn refs_for_symbol(&self, symbol_id: i64) -> Result<Vec<XrefLocation>> {
        // Legacy unbounded helper: keep it bounded and fail loudly instead of
        // returning a silently truncated collection. Callers that need pages
        // must use `refs_for_symbol_page*`.
        let result = self.refs_for_symbol_query_internal(
            symbol_id,
            Some(REFS_PAGE_LIMIT_MAX + 1),
            0,
            None,
            None,
            None,
        )?;
        let page = result.page;
        if page.budget_reached || page.locations.len() > REFS_PAGE_LIMIT_MAX {
            anyhow::bail!(
                "reference set exceeds the bounded Store helper; use refs_for_symbol_page* (reason: {})",
                page.budget_reason.unwrap_or_else(|| "page limit".to_string())
            );
        }
        Ok(page.locations)
    }

    /// One page of a symbol's references, bounded in SQL. Fetch
    /// `limit + 1` rows to detect whether more remain.
    pub fn refs_for_symbol_page(
        &self,
        symbol_id: i64,
        limit: usize,
        offset: usize,
    ) -> Result<RefsPage> {
        self.refs_for_symbol_page_with_origin(symbol_id, limit, offset, None)
    }

    /// Keyset page after one occurrence. `offset` must be zero; the caller is
    /// responsible for binding the cursor to snapshot/symbol/origin.
    pub fn refs_for_symbol_page_after(
        &self,
        symbol_id: i64,
        limit: usize,
        origin: Option<&str>,
        after: &RefOccurrenceCursor,
    ) -> Result<RefsPage> {
        self.refs_for_symbol_query_internal(symbol_id, Some(limit), 0, origin, Some(after), None)
            .map(|result| result.page)
    }

    /// Bounded keyset page of a symbol's references restricted to one exact,
    /// normalized index-relative file path. Only immutable fixed snapshots
    /// with materialized postings are accepted; missing postings return a
    /// typed unavailable error with rebuild guidance instead of scanning all
    /// refs or opening a write path.
    pub fn refs_for_symbol_page_with_exact_path(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        limit: usize,
        offset: usize,
        origin: Option<&str>,
        path: &str,
    ) -> Result<RefPathPage, RefPathQueryError> {
        self.refs_for_symbol_exact_path_query(
            snapshot_id,
            symbol_id,
            limit,
            offset,
            origin,
            path,
            None,
        )
    }

    /// Keyset continuation for exact-path references. The cursor is bound to
    /// snapshot/symbol/origin/path and to the last returned occurrence; the
    /// store rejects any cross-condition reuse.
    pub fn refs_for_symbol_page_after_with_exact_path(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        limit: usize,
        origin: Option<&str>,
        path: &str,
        after: &RefPathCursor,
    ) -> Result<RefPathPage, RefPathQueryError> {
        self.refs_for_symbol_exact_path_query(
            snapshot_id,
            symbol_id,
            limit,
            0,
            origin,
            path,
            Some(after),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn refs_for_symbol_exact_path_query(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        limit: usize,
        offset: usize,
        origin: Option<&str>,
        path: &str,
        after: Option<&RefPathCursor>,
    ) -> Result<RefPathPage, RefPathQueryError> {
        let storage = |error: &dyn std::fmt::Display| RefPathQueryError::Storage {
            message: error.to_string(),
        };
        if !is_safe_repo_relative_path(path) {
            return Err(RefPathQueryError::InvalidPath {
                reason: "path must be a normalized index-relative path (non-empty, <=4096 bytes, no control/backslash/colon/absolute/traversal/empty component)",
            });
        }
        if limit == 0 || limit > REFS_PAGE_LIMIT_MAX {
            return Err(RefPathQueryError::InvalidLimit {
                limit,
                max: REFS_PAGE_LIMIT_MAX,
            });
        }
        if offset > REFS_PAGE_OFFSET_MAX {
            return Err(RefPathQueryError::InvalidOffset {
                offset,
                max: REFS_PAGE_OFFSET_MAX,
            });
        }
        if after.is_some() && offset != 0 {
            return Err(RefPathQueryError::CursorWithOffset { offset });
        }
        let loaded = self
            .get_meta("generation")
            .map_err(|error| storage(&error))?
            .filter(|value| !value.is_empty())
            .ok_or(RefPathQueryError::SnapshotUnavailable)?;
        if snapshot_id != loaded {
            return Err(RefPathQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded,
            });
        }
        if let Some(cursor) = after {
            let requested_origin = origin.map(str::to_string);
            let checks: [(&'static str, String, String); 4] = [
                ("snapshot", cursor.snapshot_id.clone(), loaded.clone()),
                (
                    "symbol",
                    cursor.symbol_id.to_string(),
                    symbol_id.to_string(),
                ),
                (
                    "origin",
                    format!("{:?}", cursor.origin),
                    format!("{:?}", requested_origin),
                ),
                ("path", cursor.path.clone(), path.to_string()),
            ];
            for (condition, cursor_value, requested_value) in checks {
                if cursor_value != requested_value {
                    return Err(RefPathQueryError::CursorConditionMismatch {
                        condition,
                        cursor_value,
                        requested_value,
                    });
                }
            }
        }
        if !self.read_only {
            return Err(RefPathQueryError::MutableStoreUnavailable);
        }
        let default_postings_ready = self
            .get_meta("ref_occurrence_keys")
            .map_err(|error| storage(&error))?
            .as_deref()
            == Some("1")
            && self
                .has_table("ref_occurrence_keys")
                .map_err(|error| storage(&error))?;
        let origin_postings_ready = self
            .get_meta("ref_origin_occurrence_keys")
            .map_err(|error| storage(&error))?
            .as_deref()
            == Some("1")
            && self
                .has_table("ref_origin_occurrence_keys")
                .map_err(|error| storage(&error))?;
        match origin {
            None if !default_postings_ready => {
                return Err(RefPathQueryError::PostingsUnavailable {
                    snapshot_id: loaded,
                    required: "ref_occurrence_keys",
                });
            }
            Some(_) if !origin_postings_ready => {
                return Err(RefPathQueryError::PostingsUnavailable {
                    snapshot_id: loaded,
                    required: "ref_origin_occurrence_keys",
                });
            }
            _ => {}
        }
        let position = after.map(|cursor| RefOccurrenceCursor {
            path: cursor.path.clone(),
            start_byte: cursor.start_byte,
            end_byte: cursor.end_byte,
        });
        let result = self
            .refs_for_symbol_query_internal(
                symbol_id,
                Some(limit),
                offset,
                origin,
                position.as_ref(),
                Some(path),
            )
            .map_err(|error| storage(&error))?;
        let page = result.page;
        let partial = page.budget_reached
            || page
                .locations
                .iter()
                .any(|location| location.evidence_partial);
        let has_continuation = page.budget_reached || result.has_more_keys;
        let next_cursor = if has_continuation {
            page.locations.last().map(|last| RefPathCursor {
                snapshot_id: loaded.clone(),
                symbol_id,
                origin: origin.map(str::to_string),
                path: path.to_string(),
                start_byte: last.start_byte,
                end_byte: last.end_byte,
            })
        } else {
            None
        };
        let terminal = !has_continuation;
        Ok(RefPathPage {
            algorithm: REF_PATH_ALGORITHM,
            snapshot_id: loaded,
            symbol_id,
            origin: origin.map(str::to_string),
            path: path.to_string(),
            limit,
            locations: page.locations,
            terminal,
            partial,
            next_cursor,
            budget_reached: page.budget_reached,
            budget_reason: page.budget_reason,
            ref_rows_scanned: page.ref_rows_scanned,
            target_rows_scanned: page.target_rows_scanned,
            evidence_tuples_scanned: page.evidence_tuples_scanned,
            posting_rows_fetched: result.posting_rows_fetched,
            sqlite_vm_steps: result.sqlite_vm_steps,
        })
    }

    /// Merged reference list for one identity, optionally restricted to one
    /// origin. References are grouped by occurrence `(file, start, end, name)`
    /// across origins and ref ids. Occurrence selection is driven by
    /// `idx_reftargets_symbol`; each selected occurrence then reads its
    /// complete visible evidence, including refs that do not themselves
    /// target the requested identity. Scalar relation/rank/confidence are
    /// only emitted when they come from one real target tuple; mixed evidence
    /// is reported as `mixed`/null instead of borrowing another origin's
    /// strongest value.
    pub fn refs_for_symbol_page_with_origin(
        &self,
        symbol_id: i64,
        limit: usize,
        offset: usize,
        origin: Option<&str>,
    ) -> Result<RefsPage> {
        self.refs_for_symbol_query_internal(symbol_id, Some(limit), offset, origin, None, None)
            .map(|result| result.page)
    }

    fn refs_for_symbol_query_internal(
        &self,
        symbol_id: i64,
        limit: Option<usize>,
        offset: usize,
        origin: Option<&str>,
        after: Option<&RefOccurrenceCursor>,
        exact_path: Option<&str>,
    ) -> Result<RefsQueryInternal> {
        // Bounded per occurrence; hitting either limit is explicit partial
        // evidence, never a silently complete primary.
        const EVIDENCE_LIMIT: usize = 512;
        const REF_ROW_LIMIT: usize = 1024;

        #[derive(Debug)]
        struct Key {
            file_id: i64,
            start_byte: u32,
            end_byte: u32,
            line: u32,
            col: u32,
            end_line: u32,
            end_col: u32,
            path: String,
        }
        #[derive(Debug)]
        struct RefRow {
            id: i64,
            kind: String,
            status: String,
            candidates_truncated: bool,
            candidate_count: Option<u32>,
            origin: String,
        }

        let other = self.alias_of(symbol_id)?.unwrap_or(symbol_id);
        // Hard store-level bounds: a direct caller cannot request an unbounded
        // page or overflow the i64 LIMIT/OFFSET casts.
        let limit = limit.map(|l| l.clamp(1, REFS_PAGE_LIMIT_MAX + 1));
        let offset = offset.min(REFS_PAGE_OFFSET_MAX);
        let mut evidence_budget = REFS_PAGE_EVIDENCE_BUDGET;
        let mut ref_rows_left = REFS_PAGE_ROW_BUDGET;
        let mut target_rows_left = REFS_PAGE_TARGET_ROW_BUDGET;
        let mut ref_rows_scanned = 0usize;
        let mut target_rows_scanned = 0usize;
        let mut evidence_tuples_scanned = 0usize;
        let mut page_budget_reached = false;
        let mut budget_reason: Option<String> = None;
        let limit_arg = limit.map(|l| l as i64).unwrap_or(-1);
        #[derive(Clone, Copy)]
        enum PostingSource<'a> {
            Default,
            Origin(&'a str),
            Fallback,
        }
        let default_postings_ready = self.read_only
            && limit.is_some()
            && self
                .get_meta("ref_occurrence_keys")?
                .is_some_and(|v| v == "1");
        let origin_postings_ready = self.read_only
            && limit.is_some()
            && self
                .get_meta("ref_origin_occurrence_keys")?
                .is_some_and(|v| v == "1")
            && self.has_table("ref_origin_occurrence_keys")?;
        let posting_source = match origin {
            None if default_postings_ready => PostingSource::Default,
            Some(o) if origin_postings_ready => {
                // An origin absent from both refs and coverage has the same
                // visibility as 'l1' (every L1 ref is uncovered fallback in
                // both cases); serve it from the materialized 'l1' keyset
                // instead of falling back to a full scan.
                let posting_origin = if o == "l1" {
                    "l1"
                } else {
                    let known: i64 = self.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM refs WHERE origin=?1)
                             OR EXISTS(SELECT 1 FROM document_coverage WHERE origin=?1)",
                        params![o],
                        |r| r.get(0),
                    )?;
                    if known != 0 {
                        o
                    } else {
                        "l1"
                    }
                };
                PostingSource::Origin(posting_origin)
            }
            _ if exact_path.is_some() => {
                anyhow::bail!("exact-path reference postings are unavailable")
            }
            _ => PostingSource::Fallback,
        };
        let mut posting_rows_fetched = 0usize;
        let mut posting_vm_steps = 0usize;
        let mut has_more_keys = false;
        let keys = match posting_source {
            PostingSource::Default | PostingSource::Origin(_) => {
                let origin_arg = match posting_source {
                    PostingSource::Origin(o) => Some(o),
                    _ => None,
                };
                let sql = match (origin_arg.is_some(), exact_path.is_some(), after.is_some()) {
                    (false, false, _) => REFS_POSTINGS_KEYS_SQL,
                    (true, false, _) => REFS_ORIGIN_POSTINGS_KEYS_SQL,
                    (false, true, false) => REFS_EXACT_PATH_POSTINGS_KEYS_SQL,
                    (false, true, true) => REFS_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL,
                    (true, true, false) => REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_SQL,
                    (true, true, true) => REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL,
                };
                let need = limit.unwrap_or(100).saturating_add(offset);
                let fetch = if exact_path.is_some() {
                    need.saturating_add(1).min(i64::MAX as usize) as i64
                } else {
                    need.saturating_mul(2).min(i64::MAX as usize) as i64
                };
                let mut stmt = self.conn.prepare(sql)?;
                let mut merged = {
                    let key_from_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Key> {
                        Ok(Key {
                            file_id: r.get(1)?,
                            start_byte: r.get(2)?,
                            end_byte: r.get(3)?,
                            line: r.get(4)?,
                            col: r.get(5)?,
                            end_line: r.get(6)?,
                            end_col: r.get(7)?,
                            path: r.get(0)?,
                        })
                    };
                    let mut fetch_for = |sym: i64| -> Result<Vec<Key>> {
                        let rows = match (origin_arg, exact_path, after) {
                            (_, None, _) => {
                                if let Some(post_origin) = origin_arg {
                                    let mapped = stmt.query_map(
                                        params![
                                            post_origin,
                                            sym,
                                            after.map(|c| c.path.as_str()).unwrap_or(""),
                                            after.map(|c| c.start_byte).unwrap_or(0),
                                            after.map(|c| c.end_byte).unwrap_or(0),
                                            fetch
                                        ],
                                        key_from_row,
                                    )?;
                                    mapped.collect::<rusqlite::Result<Vec<_>>>()?
                                } else {
                                    let mapped = stmt.query_map(
                                        params![
                                            sym,
                                            after.map(|c| c.path.as_str()).unwrap_or(""),
                                            after.map(|c| c.start_byte).unwrap_or(0),
                                            after.map(|c| c.end_byte).unwrap_or(0),
                                            fetch
                                        ],
                                        key_from_row,
                                    )?;
                                    mapped.collect::<rusqlite::Result<Vec<_>>>()?
                                }
                            }
                            (None, Some(path), None) => {
                                let mapped =
                                    stmt.query_map(params![sym, path, fetch], key_from_row)?;
                                mapped.collect::<rusqlite::Result<Vec<_>>>()?
                            }
                            (None, Some(path), Some(cursor)) => {
                                let mapped = stmt.query_map(
                                    params![sym, path, cursor.start_byte, cursor.end_byte, fetch],
                                    key_from_row,
                                )?;
                                mapped.collect::<rusqlite::Result<Vec<_>>>()?
                            }
                            (Some(post_origin), Some(path), None) => {
                                let mapped = stmt.query_map(
                                    params![post_origin, sym, path, fetch],
                                    key_from_row,
                                )?;
                                mapped.collect::<rusqlite::Result<Vec<_>>>()?
                            }
                            (Some(post_origin), Some(path), Some(cursor)) => {
                                let mapped = stmt.query_map(
                                    params![
                                        post_origin,
                                        sym,
                                        path,
                                        cursor.start_byte,
                                        cursor.end_byte,
                                        fetch
                                    ],
                                    key_from_row,
                                )?;
                                mapped.collect::<rusqlite::Result<Vec<_>>>()?
                            }
                        };
                        posting_rows_fetched = posting_rows_fetched.saturating_add(rows.len());
                        Ok(rows)
                    };
                    let mut merged = fetch_for(symbol_id)?;
                    if other != symbol_id {
                        merged.extend(fetch_for(other)?);
                    }
                    merged
                };
                posting_vm_steps = posting_vm_steps.saturating_add(
                    stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize,
                );
                merged.sort_by(|a, b| {
                    a.path
                        .cmp(&b.path)
                        .then(a.start_byte.cmp(&b.start_byte))
                        .then(a.end_byte.cmp(&b.end_byte))
                });
                merged.dedup_by(|a, b| {
                    a.path == b.path && a.start_byte == b.start_byte && a.end_byte == b.end_byte
                });
                if exact_path.is_some() {
                    has_more_keys = merged.len() > need;
                }
                merged
                    .into_iter()
                    .skip(offset)
                    .take(limit.unwrap_or(100))
                    .collect()
            }
            PostingSource::Fallback => {
                let mut stmt = self.conn.prepare(REFS_PAGE_KEYS_SQL)?;
                let rows = stmt.query_map(
                    params![
                        symbol_id,
                        other,
                        origin,
                        limit_arg,
                        offset as i64,
                        after.map(|c| c.path.as_str()),
                        after.map(|c| c.start_byte),
                        after.map(|c| c.end_byte)
                    ],
                    |r| {
                        Ok(Key {
                            file_id: r.get(0)?,
                            start_byte: r.get(1)?,
                            end_byte: r.get(2)?,
                            line: r.get(3)?,
                            col: r.get(4)?,
                            end_line: r.get(5)?,
                            end_col: r.get(6)?,
                            path: r.get(7)?,
                        })
                    },
                )?;
                let keys = rows.collect::<rusqlite::Result<Vec<_>>>()?;
                posting_rows_fetched = keys.len();
                posting_vm_steps = posting_vm_steps.saturating_add(
                    stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize,
                );
                keys
            }
        };

        let mut out: Vec<XrefLocation> = Vec::with_capacity(keys.len());
        let mut canon = RefCanonCache::default();
        let mut refs_stmt = self.conn.prepare(REFS_EXPANSION_SQL)?;
        let mut targets_stmt = self.conn.prepare(
            "SELECT symbol_id, rank, confidence FROM ref_targets
             WHERE ref_id=?1 ORDER BY rank, symbol_id LIMIT ?2",
        )?;
        for key in keys {
            let mut occurrence_page_cut = false;
            // Stop before touching another occurrence when the page budget is
            // already exhausted or too little remains to make useful progress.
            if !out.is_empty() {
                let reason = if evidence_budget == 0 {
                    Some("request evidence budget reached")
                } else if ref_rows_left < REFS_OCCURRENCE_MIN_ROWS {
                    Some("request ref-row budget reached")
                } else if target_rows_left < REFS_OCCURRENCE_MIN_TARGETS {
                    Some("request target-lookup budget reached")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    page_budget_reached = true;
                    budget_reason = Some(reason.to_string());
                    break;
                }
            }
            let row_query_limit = (REF_ROW_LIMIT + 1).min(ref_rows_left.saturating_add(1).max(1));
            let refs = {
                let rows = refs_stmt.query_map(
                    params![
                        key.file_id,
                        key.start_byte,
                        key.end_byte,
                        origin,
                        row_query_limit as i64
                    ],
                    |r| {
                        Ok(RefRow {
                            id: r.get(0)?,
                            kind: r.get(1)?,
                            status: r.get(2)?,
                            candidates_truncated: r.get::<_, i64>(3)? != 0,
                            candidate_count: r.get::<_, Option<i64>>(4)?.map(|c| c.max(0) as u32),
                            origin: r.get(5)?,
                        })
                    },
                )?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            // One sentinel row above the remaining budget distinguishes a
            // complete occurrence that exactly consumes the page from one
            // that needs another row on a fresh page.
            let row_budget_cut = refs.len() > ref_rows_left;
            ref_rows_scanned += refs.len();
            ref_rows_left = ref_rows_left.saturating_sub(refs.len());
            let mut partial_reason: Option<String> = if refs.len() > REF_ROW_LIMIT {
                Some(
                    "occurrence ref-row budget reached; origins and status are observed values"
                        .to_string(),
                )
            } else if row_budget_cut {
                page_budget_reached = true;
                occurrence_page_cut = true;
                budget_reason = Some("request ref-row budget reached".to_string());
                Some(
                    "request ref-row budget reached; origins and status are observed values"
                        .to_string(),
                )
            } else {
                None
            };
            let refs = refs.into_iter().take(REF_ROW_LIMIT).collect::<Vec<_>>();

            let mut origins: BTreeSet<String> = BTreeSet::new();
            let mut untargeted_origins: BTreeSet<String> = BTreeSet::new();
            let mut evidence: Vec<RefTargetEvidence> = Vec::new();
            let mut occurrence_evidence: Vec<EvidenceOccurrence> = Vec::new();
            let mut primary_groups: HashSet<(i64, i64)> = HashSet::new();
            let mut candidates_truncated = false;
            let mut kind: Option<String> = None;

            'refs: for row in &refs {
                origins.insert(row.origin.clone());
                if kind.is_none() {
                    kind = Some(row.kind.clone());
                }
                candidates_truncated |= row.candidates_truncated;
                let mut occurrence = EvidenceOccurrence {
                    is_definition: false,
                    any_ambiguous: row.status == STATUS_AMBIGUOUS,
                    any_unsupported: row.status == STATUS_UNSUPPORTED,
                    candidate_count_raw: row.candidate_count,
                    candidates_truncated: row.candidates_truncated,
                    ..Default::default()
                };

                let target_query_limit =
                    (EVIDENCE_LIMIT + 1).min(target_rows_left.saturating_add(1).max(1));
                let target_budget_limited = target_query_limit < EVIDENCE_LIMIT + 1;
                let mut targets = targets_stmt.query(params![row.id, target_query_limit as i64])?;
                let mut target_count = 0usize;
                let mut any_target = false;
                while let Some(target) = targets.next()? {
                    target_count += 1;
                    target_rows_scanned += 1;
                    evidence_tuples_scanned += 1;
                    target_rows_left = target_rows_left.saturating_sub(1);
                    any_target = true;
                    if target_count > EVIDENCE_LIMIT || evidence.len() >= EVIDENCE_LIMIT {
                        partial_reason.get_or_insert_with(|| {
                            "occurrence evidence budget reached; status and primary are observed values"
                                .to_string()
                        });
                        occurrence_evidence.push(occurrence);
                        break 'refs;
                    }
                    if evidence_budget == 0 {
                        partial_reason.get_or_insert_with(|| {
                            "request evidence budget reached; status, primary and later occurrences are observed values"
                                .to_string()
                        });
                        page_budget_reached = true;
                        occurrence_page_cut = true;
                        budget_reason = Some("request evidence budget reached".to_string());
                        occurrence_evidence.push(occurrence);
                        break 'refs;
                    }
                    let raw_id: i64 = target.get(0)?;
                    let rank: i64 = target.get(1)?;
                    let confidence: String = target.get(2)?;
                    let (canonical_id, via_alias) =
                        self.canonical_ref_target(raw_id, &row.origin, &mut canon)?;
                    occurrence.target_ids.push(canonical_id);
                    if row.status == STATUS_RESOLVED && rank == 0 {
                        occurrence.resolved_primary_ids.push(canonical_id);
                    }
                    let relation = if canonical_id == symbol_id {
                        if row.status == STATUS_RESOLVED && rank == 0 {
                            "primary"
                        } else {
                            "candidate"
                        }
                    } else if canonical_id == other && other != symbol_id {
                        if row.status == STATUS_RESOLVED && rank == 0 {
                            "alias_primary"
                        } else {
                            "alias_candidate"
                        }
                    } else {
                        "other"
                    };
                    if row.status == STATUS_RESOLVED && rank == 0 {
                        primary_groups.insert(self.ref_identity_group(canonical_id, &mut canon)?);
                    }
                    evidence.push(RefTargetEvidence {
                        origin: row.origin.clone(),
                        target_symbol_id: canonical_id,
                        raw_target_symbol_id: raw_id,
                        rank,
                        confidence,
                        status: row.status.clone(),
                        relation: relation.to_string(),
                        via_alias,
                    });
                    evidence_budget -= 1;
                }
                if target_budget_limited && target_count >= target_query_limit {
                    partial_reason.get_or_insert_with(|| {
                        "request target-lookup budget reached; status and primary are observed values"
                            .to_string()
                    });
                    page_budget_reached = true;
                    occurrence_page_cut = true;
                    budget_reason = Some("request target-lookup budget reached".to_string());
                    occurrence_evidence.push(occurrence);
                    break 'refs;
                }
                if !any_target {
                    untargeted_origins.insert(row.origin.clone());
                }
                occurrence_evidence.push(occurrence);
            }
            let occurrence_summary = evaluate_overlap_evidence(&occurrence_evidence);

            evidence.sort_by(|a, b| {
                a.origin
                    .cmp(&b.origin)
                    .then(a.relation.cmp(&b.relation))
                    .then(a.rank.cmp(&b.rank))
                    .then(a.target_symbol_id.cmp(&b.target_symbol_id))
            });
            let requested: Vec<&RefTargetEvidence> = evidence
                .iter()
                .filter(|e| e.target_symbol_id == symbol_id)
                .collect();
            let alias: Vec<&RefTargetEvidence> = if other != symbol_id {
                evidence
                    .iter()
                    .filter(|e| e.target_symbol_id == other)
                    .collect()
            } else {
                Vec::new()
            };
            let use_alias = requested.is_empty() && !alias.is_empty();
            let chosen = if requested.is_empty() {
                &alias
            } else {
                &requested
            };
            let (relation, target_symbol_id, target_rank, confidence) =
                summarize_ref_evidence(chosen, use_alias);
            let partial = partial_reason.is_some();
            // If the page remainder would cut an occurrence that a fresh page
            // can read completely, defer it instead of publishing a partial
            // one. The first occurrence of a page is still returned (partial
            // if intrinsically too large) so continuation always progresses.
            if occurrence_page_cut && !out.is_empty() {
                break;
            }
            out.push(XrefLocation {
                symbol_id: Some(symbol_id),
                line: key.line,
                col: key.col,
                end_line: key.end_line,
                end_col: key.end_col,
                start_byte: key.start_byte,
                end_byte: key.end_byte,
                path: key.path,
                kind: kind.unwrap_or_default(),
                status: Some(occurrence_summary.status.to_string()),
                confidence,
                relation: Some(relation),
                target_symbol_id,
                target_rank,
                origins: origins.into_iter().collect(),
                primary_conflict: primary_groups.len() > 1,
                primary_is_final: !partial,
                evidence,
                evidence_partial: partial,
                partial_reason,
                untargeted_origins: untargeted_origins.into_iter().collect(),
                candidates_truncated,
            });
            if page_budget_reached {
                break;
            }
        }
        let expansion_vm_steps = refs_stmt
            .get_status(rusqlite::StatementStatus::VmStep)
            .max(0) as usize
            + targets_stmt
                .get_status(rusqlite::StatementStatus::VmStep)
                .max(0) as usize;
        let sqlite_vm_steps = posting_vm_steps.saturating_add(expansion_vm_steps);
        let page = RefsPage {
            locations: out,
            budget_reached: page_budget_reached,
            budget_reason,
            ref_rows_scanned,
            target_rows_scanned,
            evidence_tuples_scanned,
        };
        Ok(RefsQueryInternal {
            page,
            posting_rows_fetched,
            sqlite_vm_steps,
            has_more_keys,
        })
    }

    /// Search symbols by name. Each row is one symbol with a single
    /// representative location (definition first), ordered by a total order
    /// (exact name, length, name, symbol id) so pages are stable.
    pub fn search_symbols(
        &self,
        name: &str,
        limit: usize,
        role: Option<&str>,
    ) -> Result<Vec<XrefSymbol>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.name, s.kind, l.file_id, l.line, l.col, l.end_line, l.end_col,
                    l.start_byte, l.end_byte, l.role, f.path
             FROM symbols s
             JOIN symbol_locations l ON l.id = (
                 SELECT l2.id FROM symbol_locations l2 WHERE l2.symbol_id = s.id
                   AND (?4 IS NULL OR l2.role = ?4)
                 ORDER BY CASE l2.role WHEN 'definition' THEN 0 ELSE 1 END, l2.id
                 LIMIT 1
             )
             JOIN files f ON f.id = l.file_id
             WHERE s.name LIKE ?1 ESCAPE '\\'
             ORDER BY (s.name = ?2) DESC, length(s.name), s.name, s.id
             LIMIT ?3",
        )?;
        let like = format!("%{}%", escape_like(name));
        let rows = stmt.query_map(params![like, name, limit as i64, role], |r| {
            Ok(XrefSymbol {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                file_id: r.get(3)?,
                line: r.get(4)?,
                col: r.get(5)?,
                end_line: r.get(6)?,
                end_col: r.get(7)?,
                start_byte: r.get(8)?,
                end_byte: r.get(9)?,
                role: r.get(10)?,
                path: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Canonical identity for one raw ref target in the evidence context that
    /// supplied it. This is the same L1→SCIP rule as the point query: an alias
    /// only replaces the stored target when it has a navigable location in
    /// that origin. Cached by (symbol, origin) so a page never mixes views.
    fn canonical_ref_target(
        &self,
        symbol_id: i64,
        origin: &str,
        cache: &mut RefCanonCache,
    ) -> Result<(i64, bool)> {
        let scheme = match cache.scheme.get(&symbol_id) {
            Some(s) => s.clone(),
            None => {
                let s = self.symbol_identity(symbol_id)?.0;
                cache.scheme.insert(symbol_id, s.clone());
                s
            }
        };
        if scheme != "l1" {
            return Ok((symbol_id, false));
        }
        let alias = match cache.alias.get(&symbol_id) {
            Some(a) => *a,
            None => {
                let a = self.alias_of(symbol_id)?;
                cache.alias.insert(symbol_id, a);
                a
            }
        };
        let Some(alias_id) = alias else {
            return Ok((symbol_id, false));
        };
        let key = (alias_id, origin.to_string());
        let navigable = match cache.navigable.get(&key) {
            Some(v) => *v,
            None => {
                let v = self
                    .target_for_symbol(alias_id, None, Some(origin))?
                    .is_some_and(|t| t.location.is_some());
                cache.navigable.insert(key, v);
                v
            }
        };
        Ok(if navigable {
            (alias_id, true)
        } else {
            (symbol_id, false)
        })
    }

    /// Logical identity group used for primary-conflict detection. An L1/SCIP
    /// alias pair is one group even when their canonical display ids differ by
    /// evidence context.
    fn ref_identity_group(&self, symbol_id: i64, cache: &mut RefCanonCache) -> Result<(i64, i64)> {
        let alias = match cache.alias.get(&symbol_id) {
            Some(a) => *a,
            None => {
                let a = self.alias_of(symbol_id)?;
                cache.alias.insert(symbol_id, a);
                a
            }
        };
        Ok(match alias {
            Some(other) => (symbol_id.min(other), symbol_id.max(other)),
            None => (symbol_id, symbol_id),
        })
    }
}

/// Caches canonical identity lookups for one refs page. The navigable key is
/// `(alias symbol, evidence origin)`: an alias location in another origin must
/// never justify replacing this origin's target.
#[derive(Default)]
struct RefCanonCache {
    scheme: HashMap<i64, String>,
    alias: HashMap<i64, Option<i64>>,
    navigable: HashMap<(i64, String), bool>,
}

/// Summarize only evidence tuples for one real target identity. If origins
/// disagree about rank/confidence the scalar is null; `mixed` says why.
fn summarize_ref_evidence(
    chosen: &[&RefTargetEvidence],
    alias: bool,
) -> (String, Option<i64>, Option<i64>, Option<String>) {
    let Some(first) = chosen.first() else {
        return ("other".to_string(), None, None, None);
    };
    let primary_name = if alias { "alias_primary" } else { "primary" };
    let candidate_name = if alias {
        "alias_candidate"
    } else {
        "candidate"
    };
    let all_primary = chosen.iter().all(|e| e.relation == primary_name);
    let all_candidate = chosen.iter().all(|e| e.relation == candidate_name);
    let relation = if all_primary {
        primary_name
    } else if all_candidate {
        candidate_name
    } else if alias {
        "alias_mixed"
    } else {
        "mixed"
    };
    let rank = chosen
        .iter()
        .all(|e| e.rank == first.rank)
        .then_some(first.rank);
    let confidence = chosen
        .iter()
        .all(|e| e.confidence == first.confidence)
        .then(|| first.confidence.clone());
    (
        relation.to_string(),
        Some(first.target_symbol_id),
        rank,
        confidence,
    )
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Debug, Clone)]
pub struct XrefSymbol {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub file_id: i64,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start_byte: u32,
    pub end_byte: u32,
    pub role: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct XrefLocation {
    pub symbol_id: Option<i64>,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start_byte: u32,
    pub end_byte: u32,
    pub path: String,
    pub kind: String,
    pub status: Option<String>,
    pub confidence: Option<String>,
    /// How this occurrence relates to the requested symbol identity, when the
    /// page query can prove it: primary/candidate/alias_primary/other.
    pub relation: Option<String>,
    pub target_symbol_id: Option<i64>,
    pub target_rank: Option<i64>,
    /// Evidence origins merged into this occurrence.
    pub origins: Vec<String>,
    /// More than one resolved rank-0 primary exists across the joined evidence.
    pub primary_conflict: bool,
    /// False when the evidence budget cut this occurrence; status and conflict
    /// are then observed values, not a final primary.
    pub primary_is_final: bool,
    /// Complete visible target tuples for this occurrence, including targets
    /// that do not belong to the requested identity.
    pub evidence: Vec<RefTargetEvidence>,
    /// True when `evidence` is a bounded prefix of the occurrence evidence.
    pub evidence_partial: bool,
    pub partial_reason: Option<String>,
    /// Origins that contributed a ref row with no target at all.
    pub untargeted_origins: Vec<String>,
    /// Any contributing ref hit its index-time candidate cap.
    pub candidates_truncated: bool,
}

#[derive(Debug, Clone)]
pub struct RefTargetEvidence {
    pub origin: String,
    /// Canonical identity after the point-query L1→SCIP alias rule.
    pub target_symbol_id: i64,
    /// Identity actually stored in `ref_targets`.
    pub raw_target_symbol_id: i64,
    pub rank: i64,
    pub confidence: String,
    pub status: String,
    /// primary/candidate/alias_primary/alias_candidate/other.
    pub relation: String,
    pub via_alias: bool,
}

#[derive(Debug, Clone)]
pub struct SymbolAt {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start_byte: u32,
    pub end_byte: u32,
}

#[derive(Debug, Clone)]
pub struct RefAt {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub status: String,
    pub target: Option<i64>,
    pub enclosing: Option<i64>,
}

/// One clickable symbol or reference span for the code viewer.
#[derive(Debug, Clone)]
pub struct DefinitionLoc {
    pub path: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start_byte: u32,
    pub end_byte: u32,
    /// Every valid evidence origin at this exact location.
    pub origins: Vec<String>,
    pub confidence: String,
    /// `definition` or `declaration`.
    pub role: String,
}

#[derive(Debug, Clone)]
pub struct IncludeAt {
    pub target: String,
    pub quoted: bool,
    /// 1-based source line (same convention as the DB).
    pub line: u32,
    pub col: u32,
}

#[derive(Debug)]
pub struct IncludesPage {
    pub includes: Vec<IncludeAt>,
    /// True when a row/byte budget cut this page (not when a decoration was
    /// skipped as invalid by the server).
    pub truncated: bool,
    pub rows_scanned: usize,
    pub target_bytes_scanned: usize,
}

#[derive(Debug, Clone)]
pub struct SpanAt {
    pub symbol_id: Option<i64>,
    pub name: String,
    pub kind: String,
    pub role: String,
    pub status: String,
    pub candidate_count: Option<u32>,
    /// Raw per-ref count before the index-time cap; diagnostic only.
    pub candidate_count_raw: Option<u32>,
    pub start_byte: u32,
    pub end_byte: u32,
    pub origins: Vec<String>,
    pub scheme: Option<String>,
    pub confidence: Option<String>,
    /// True when a raw-row cap may have cut this span's evidence before the
    /// semantic merge. Unlike `truncated`, this is about this span's own
    /// evidence, not about more spans existing beyond the page.
    pub incomplete: bool,
    /// Explicit reason when the displayed status/count is only observed
    /// evidence and must not be treated as a final primary.
    pub partial_reason: Option<String>,
    /// A reference's own candidate list hit its index-time limit. This is
    /// different from page truncation and from `incomplete`.
    pub candidates_truncated: bool,
}

#[derive(Debug, Clone)]
pub struct SpanPage {
    pub spans: Vec<SpanAt>,
    pub truncated: bool,
    /// Rows materialized by the definition and reference joins. The two
    /// layers share SPANS_PAGE_EVIDENCE_ROW_BUDGET per page.
    pub definition_rows_scanned: usize,
    pub reference_rows_scanned: usize,
}

#[derive(Debug, Clone)]
enum OriginFilter {
    L1,
    Only(String),
    L2,
}

struct DefAgg {
    name: String,
    kind: String,
    role: String,
    origins: HashSet<String>,
    symbol_ids: HashSet<i64>,
    /// Location-level confidence per symbol id (L1 evidence, not alias).
    evidence: HashMap<i64, String>,
    /// Per-identity display metadata from this span's own rows.
    meta: HashMap<i64, (String, String, String)>,
}

struct RefAgg {
    name: String,
    kind: String,
    origins: HashSet<String>,
    any_ambiguous: bool,
    any_unsupported: bool,
    target_ids: HashSet<i64>,
    /// Evidence origins in which this raw target was observed.
    target_origins: HashMap<i64, HashSet<String>>,
    /// Rank-0 target origins, kept separate so canonicalization uses the
    /// origin that actually proved the primary.
    resolved_primaries: HashMap<i64, HashSet<String>>,
    candidate_count: Option<u32>,
    candidates_truncated: bool,
    /// Rank-0 target confidence per `(symbol id, evidence origin)`. Never take
    /// the max across origins or identities.
    evidence: HashMap<(i64, String), String>,
}

/// One identity after applying the same L1→SCIP alias rule as the point
/// query. `confidence` stays the evidence-layer confidence (L1 for aliased
/// targets), matching `targets_for_ref`.
struct CanonicalTarget {
    id: i64,
    scheme: String,
    name: String,
    kind: String,
    confidence: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SymbolFileRole {
    pub symbol_id: i64,
    pub lang: String,
    pub name: String,
    pub kind: String,
    pub params: Option<String>,
    /// Encoded scope path; equality means the same enclosing scope.
    pub scope: Option<String>,
    pub internal_linkage: bool,
    pub file_id: i64,
    pub has_decl: bool,
    pub has_def: bool,
}

/// One candidate update produced by name resolution.
#[derive(Debug, Clone)]
pub struct Resolution {
    pub ref_id: i64,
    pub symbol_id: i64,
    pub rank: i32,
    pub status: &'static str,
    pub candidate_count: Option<u32>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
struct RefMeta {
    id: i64,
    status: String,
    candidate_count: Option<u32>,
    candidates_truncated: bool,
    origin: String,
}

#[derive(Debug, Clone)]
pub struct XrefTarget {
    pub symbol_id: i64,
    pub rank: i32,
    pub confidence: String,
    pub name: String,
    pub kind: String,
    /// Symbol identity: `l1`/`scip`/... and the raw key (SCIP symbol or
    /// internal L1 key).
    pub scheme: String,
    pub raw_symbol: String,
    /// One optional location: either every field is present or none is.
    /// External / placeholder symbols have no location.
    pub location: Option<XrefLocSpan>,
    pub role: String,
    /// Set when an L1 target was promoted to its proven SCIP alias:
    /// `"l1+scip"`. Identity is only merged on exact location overlap.
    pub via: Option<String>,
    /// Contexts that support this target (ref origins and/or definition
    /// location origins). Empty for an unproven/placeholder target.
    pub origins: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct XrefLocSpan {
    pub path: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start_byte: u32,
    pub end_byte: u32,
}

#[derive(Debug, Clone)]
pub struct XrefResult {
    pub status: String,
    /// The one rank-0 symbol supported by every resolved origin. Only set
    /// when `status == "resolved"`; array order is never the primary contract.
    pub primary_symbol_id: Option<i64>,
    pub targets: Vec<XrefTarget>,
    pub via_ref: bool,
    pub candidate_count: Option<u32>,
    /// Raw per-reference candidate count before the index-time cap. Diagnostic
    /// only; the public `candidate_count` is the stored/returned lower bound.
    pub candidate_count_raw: Option<u32>,
    pub candidates_truncated: bool,
}

/// One occurrence's already-canonicalized evidence at a cursor/segment.
/// Definition occurrences carry only their visible symbol ids; reference
/// occurrences carry canonical targets, ranked primaries and index-time
/// truncation metadata. This is the single input shape shared by point xref,
/// reference-page occurrence summaries and span overlap evaluation.
#[derive(Debug, Clone, Default)]
struct EvidenceOccurrence {
    is_definition: bool,
    target_ids: Vec<i64>,
    resolved_primary_ids: Vec<i64>,
    any_ambiguous: bool,
    any_unsupported: bool,
    candidate_count_raw: Option<u32>,
    candidates_truncated: bool,
}

/// Outcome of applying the point-evidence rule to all overlapping
/// occurrences. `candidate_ids` is the sorted canonical identity set visible
/// at this position (definition identities win over references).
#[derive(Debug, Clone, PartialEq, Eq)]
struct OverlapEvidence {
    status: &'static str,
    primary_symbol_id: Option<i64>,
    candidate_count: Option<u32>,
    candidate_count_raw: Option<u32>,
    candidates_truncated: bool,
    candidate_ids: Vec<i64>,
}

/// Shared status/primary rule for point xref and the spans batch view.
fn evidence_status(
    resolved_primaries: &HashSet<i64>,
    any_ambiguous: bool,
    any_unsupported: bool,
    has_targets: bool,
) -> (&'static str, Option<i64>) {
    if resolved_primaries.len() == 1 {
        let primary = *resolved_primaries.iter().next().unwrap();
        (STATUS_RESOLVED, Some(primary))
    } else if resolved_primaries.len() > 1 || any_ambiguous || has_targets {
        (STATUS_AMBIGUOUS, None)
    } else if any_unsupported {
        (STATUS_UNSUPPORTED, None)
    } else {
        (STATUS_UNRESOLVED, None)
    }
}

/// The one store-level pure evaluator for point xref, reference occurrence
/// summaries and span overlap segments. Definitions short-circuit references
/// exactly like `target_at_symbol`; otherwise the point rule for merged
/// reference evidence applies. `candidate_count` is `Some(n)` (including `0`
/// and `1`) whenever an occurrence was observed; `None` means no occurrence
/// or no observable evidence.
fn evaluate_overlap_evidence(occurrences: &[EvidenceOccurrence]) -> OverlapEvidence {
    let mut def_ids: HashSet<i64> = HashSet::new();
    for occurrence in occurrences.iter().filter(|o| o.is_definition) {
        def_ids.extend(occurrence.target_ids.iter().copied());
    }
    if !def_ids.is_empty() {
        let mut candidate_ids: Vec<i64> = def_ids.into_iter().collect();
        candidate_ids.sort_unstable();
        let count = candidate_ids.len() as u32;
        let (status, primary_symbol_id) = if candidate_ids.len() == 1 {
            (STATUS_RESOLVED, Some(candidate_ids[0]))
        } else {
            (STATUS_AMBIGUOUS, None)
        };
        return OverlapEvidence {
            status,
            primary_symbol_id,
            candidate_count: Some(count),
            candidate_count_raw: Some(count),
            candidates_truncated: false,
            candidate_ids,
        };
    }

    let refs: Vec<&EvidenceOccurrence> = occurrences.iter().filter(|o| !o.is_definition).collect();
    if refs.is_empty() {
        return OverlapEvidence {
            status: STATUS_UNRESOLVED,
            primary_symbol_id: None,
            candidate_count: None,
            candidate_count_raw: None,
            candidates_truncated: false,
            candidate_ids: Vec::new(),
        };
    }
    let mut target_ids: HashSet<i64> = HashSet::new();
    let mut resolved_primaries: HashSet<i64> = HashSet::new();
    let mut any_ambiguous = false;
    let mut any_unsupported = false;
    let mut candidates_truncated = false;
    let mut raw_max: Option<u32> = None;
    for occurrence in &refs {
        target_ids.extend(occurrence.target_ids.iter().copied());
        resolved_primaries.extend(occurrence.resolved_primary_ids.iter().copied());
        any_ambiguous |= occurrence.any_ambiguous;
        any_unsupported |= occurrence.any_unsupported;
        candidates_truncated |= occurrence.candidates_truncated;
        if let Some(raw) = occurrence.candidate_count_raw {
            raw_max = Some(raw_max.map_or(raw, |old| old.max(raw)));
        }
    }
    let mut candidate_ids: Vec<i64> = target_ids.into_iter().collect();
    candidate_ids.sort_unstable();
    let (status, primary_symbol_id) = evidence_status(
        &resolved_primaries,
        any_ambiguous,
        any_unsupported,
        !candidate_ids.is_empty(),
    );
    let known = candidate_ids.len() as u32;
    OverlapEvidence {
        status,
        primary_symbol_id,
        candidate_count: Some(known),
        candidate_count_raw: Some(raw_max.unwrap_or(known)),
        candidates_truncated,
        candidate_ids,
    }
}

/// Mark a span as conservatively ambiguous because its overlap/evidence
/// coverage is incomplete. It can never advertise `resolved` once partial.
fn mark_span_incomplete(span: &mut SpanAt, reason: &str, candidates_truncated: bool) {
    span.incomplete = true;
    span.partial_reason
        .get_or_insert_with(|| reason.to_string());
    span.status = STATUS_AMBIGUOUS.to_string();
    span.symbol_id = None;
    span.scheme = None;
    span.confidence = None;
    if candidates_truncated {
        span.candidates_truncated = true;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(&dir.path().join("t.db")).unwrap();
        (dir, store)
    }

    fn add_file_with_doc(s: &mut Store, path: &str, doc_id: u32) -> i64 {
        s.insert_file(&FileInsert {
            doc_id,
            path,
            repo: None,
            lang: "c",
            size: 64,
            mtime: 1,
            hash: "h",
            is_ascii: true,
            content_pack: "gen-1",
            content_offset: 0,
            content_length: 64,
        })
        .unwrap()
    }

    fn add_file(s: &mut Store, path: &str) -> i64 {
        add_file_with_doc(s, path, 0)
    }

    /// Published generations are queried through a read-only store; mutable
    /// build/test stores intentionally fall back instead of trusting postings.
    fn reopen_read_only(s: &Store) -> Store {
        Store::open(s.database_path()).unwrap()
    }

    fn add_symbol(s: &mut Store, key: &str, name: &str, kind: &str) -> i64 {
        s.upsert_symbol(
            "l1",
            key,
            None,
            "c",
            name,
            kind,
            None,
            None,
            None,
            None,
            false,
            "tree-sitter",
        )
        .unwrap()
    }

    fn assert_same_ref_locations(actual: &[XrefLocation], expected: &[XrefLocation]) {
        assert_eq!(
            format!("{actual:?}"),
            format!("{expected:?}"),
            "postings result must match the exact fallback semantics field by field"
        );
    }

    #[test]
    fn file_metas_by_paths_uses_path_key_index_and_preserves_input_order() {
        let (_d, mut s) = tmp_store();
        for index in 0..300u32 {
            add_file_with_doc(&mut s, &format!("f{index:03}.c"), index);
        }
        let requested = vec![
            "f250.c".to_string(),
            "f001.c".to_string(),
            "missing.c".to_string(),
            "f010.c".to_string(),
        ];
        let metas = s.file_metas_by_paths(&requested).unwrap();
        let paths: Vec<&str> = metas.iter().map(|meta| meta.path.as_str()).collect();
        assert_eq!(paths, vec!["f250.c", "f001.c", "f010.c"]);
        assert!(s.file_metas_by_paths(&[]).unwrap().is_empty());

        let mut stmt = s
            .conn()
            .prepare("EXPLAIN QUERY PLAN SELECT id FROM files WHERE path_key IN (?1, ?2)")
            .unwrap();
        let details: Vec<String> = stmt
            .query_map(["a.c", "b.c"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let plan = details.join("; ");
        assert!(
            plan.contains("USING INDEX") || plan.contains("USING COVERING INDEX"),
            "candidate lookup must use the path_key unique index, got: {plan}"
        );
        assert!(
            !plan.contains("SCAN files"),
            "candidate lookup must not scan the full files table, got: {plan}"
        );
    }

    #[test]
    fn spans_merge_definitions_and_refs_by_byte_range() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let sym = add_symbol(&mut s, "c::panic", "panic", "function");
        s.insert_symbol_location(sym, fid, 0, 5, 1, 1, 1, 6, "definition")
            .unwrap();
        let ref_id = s
            .insert_ref(
                fid,
                10,
                15,
                2,
                1,
                2,
                6,
                "panic",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id,
            symbol_id: sym,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        assert!(!page.truncated);
        assert_eq!(page.spans.len(), 2);
        let def = &page.spans[0];
        assert_eq!(def.name, "panic");
        assert_eq!(def.role, "definition");
        assert_eq!(def.status, STATUS_RESOLVED);
        assert_eq!(def.symbol_id, Some(sym));
        assert_eq!(def.origins, vec!["l1"]);
        let reference = &page.spans[1];
        assert_eq!(reference.role, "reference");
        assert_eq!(reference.status, STATUS_RESOLVED);
        assert_eq!(reference.symbol_id, Some(sym));
    }

    #[test]
    fn spans_do_not_let_a_ref_override_a_definition_at_the_same_span() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let sym = add_symbol(&mut s, "c::panic", "panic", "function");
        s.insert_symbol_location(sym, fid, 0, 5, 1, 1, 1, 6, "definition")
            .unwrap();
        let ref_id = s
            .insert_ref(
                fid,
                0,
                5,
                1,
                1,
                1,
                6,
                "other",
                "identifier",
                None,
                STATUS_AMBIGUOUS,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id,
            symbol_id: sym,
            rank: 0,
            status: STATUS_AMBIGUOUS,
            candidate_count: Some(2),
            truncated: false,
        }])
        .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert_eq!(page.spans[0].role, "definition");
        assert_eq!(page.spans[0].status, STATUS_RESOLVED);
        assert_eq!(page.spans[0].symbol_id, Some(sym));
    }

    #[test]
    fn spans_mark_overlapping_identities_ambiguous() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        s.insert_symbol_location(a, fid, 0, 1, 1, 1, 1, 2, "declaration")
            .unwrap();
        s.insert_symbol_location(b, fid, 0, 1, 1, 1, 1, 2, "declaration")
            .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert_eq!(page.spans[0].status, STATUS_AMBIGUOUS);
        assert_eq!(page.spans[0].symbol_id, None);
        assert_eq!(page.spans[0].candidate_count, Some(2));
        assert_eq!(page.spans[0].origins, vec!["l1"]);
    }

    #[test]
    fn spans_follow_xref_origin_visibility() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c::l1", "l1", "function");
        let l2 = s
            .upsert_symbol(
                "scip", "scip::l2", None, "c", "l2", "function", None, None, None, None, false,
                "scip",
            )
            .unwrap();
        s.insert_symbol_location(l1, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();
        s.insert_symbol_location(l2, fid, 10, 11, 1, 11, 1, 12, "definition")
            .unwrap();
        s.conn()
            .execute(
                "UPDATE symbol_locations SET origin='scip', confidence='exact' WHERE symbol_id=?1",
                params![l2],
            )
            .unwrap();
        s.conn()
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state) VALUES(?1,'scip','covered')",
                params![fid],
            )
            .unwrap();

        let default = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        assert_eq!(default.spans.len(), 1);
        assert_eq!(default.spans[0].name, "l2");
        assert_eq!(default.spans[0].origins, vec!["scip"]);
        assert_eq!(default.spans[0].confidence.as_deref(), Some("exact"));

        let explicit = s.spans_in_file(fid, 0, 10, Some("scip"), 100).unwrap();
        assert_eq!(explicit.spans.len(), 1);
        assert_eq!(explicit.spans[0].name, "l2");

        // An uncovered explicit origin falls back to L1, like xref_at.
        let fallback = s.spans_in_file(fid, 0, 10, Some("other"), 100).unwrap();
        assert_eq!(fallback.spans.len(), 1);
        assert_eq!(fallback.spans[0].name, "l1");
        assert_eq!(fallback.spans[0].origins, vec!["l1"]);
    }

    #[test]
    fn xref_primary_is_explicit_not_target_order() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let x = add_symbol(&mut s, "c::x", "x", "function");
        let y = add_symbol(&mut s, "c::y", "y", "function");

        // Origin A: ambiguous X/Y. Origin B: resolved Y.
        let a = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "x",
                "function",
                None,
                STATUS_AMBIGUOUS,
            )
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: a,
                symbol_id: x,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: a,
                symbol_id: y,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
        ])
        .unwrap();
        s.conn()
            .execute("UPDATE refs SET origin='scip-a' WHERE id=?1", params![a])
            .unwrap();

        let b = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "x",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: b,
            symbol_id: y,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        s.conn()
            .execute("UPDATE refs SET origin='scip-b' WHERE id=?1", params![b])
            .unwrap();
        for origin in ["scip-a", "scip-b"] {
            s.conn()
                .execute(
                    "INSERT INTO document_coverage(file_id,origin,state)
                     VALUES(?1,?2,'covered')",
                    params![fid, origin],
                )
                .unwrap();
        }

        let result = s.xref_at(fid, 1, 1).unwrap();
        assert_eq!(result.status, STATUS_RESOLVED);
        assert_eq!(result.primary_symbol_id, Some(y));
        assert!(result.targets.len() >= 2, "targets: {:?}", result.targets);
        assert_ne!(
            result.targets[0].symbol_id, y,
            "test must exercise primary != targets[0]"
        );

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let span = page
            .spans
            .iter()
            .find(|span| span.start_byte == 0 && span.end_byte == 1)
            .unwrap();
        assert_eq!(span.status, STATUS_RESOLVED);
        assert_eq!(span.symbol_id, Some(y));

        // Reverse insertion order: the primary must not change even though
        // the array order now starts with Y.
        s.conn().execute("DELETE FROM refs", []).unwrap();
        let b2 = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "x",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: b2,
            symbol_id: y,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        s.conn()
            .execute("UPDATE refs SET origin='scip-b' WHERE id=?1", params![b2])
            .unwrap();
        let a2 = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "x",
                "function",
                None,
                STATUS_AMBIGUOUS,
            )
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: a2,
                symbol_id: x,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: a2,
                symbol_id: y,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
        ])
        .unwrap();
        s.conn()
            .execute("UPDATE refs SET origin='scip-a' WHERE id=?1", params![a2])
            .unwrap();
        let reversed = s.xref_at(fid, 1, 1).unwrap();
        assert_eq!(reversed.status, STATUS_RESOLVED);
        assert_eq!(reversed.primary_symbol_id, Some(y));
    }

    #[test]
    fn definition_for_symbol_skips_declarations() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let sym = add_symbol(&mut s, "c::foo", "foo", "function");
        s.insert_symbol_location(sym, fid, 0, 3, 1, 1, 1, 4, "declaration")
            .unwrap();
        s.insert_symbol_location(sym, fid, 10, 13, 2, 1, 2, 4, "definition")
            .unwrap();
        let def = s.definition_for_symbol(sym, None).unwrap().unwrap();
        assert_eq!(def.line, 2);
        assert_eq!(def.col, 1);

        let decl_only = add_symbol(&mut s, "c::decl_only", "decl_only", "function");
        s.insert_symbol_location(decl_only, fid, 20, 29, 3, 1, 3, 10, "declaration")
            .unwrap();
        assert!(s.definition_for_symbol(decl_only, None).unwrap().is_none());

        let scoped = add_symbol(&mut s, "c::scoped", "scoped", "function");
        s.insert_symbol_location(scoped, fid, 30, 36, 4, 1, 4, 7, "definition")
            .unwrap();
        s.insert_symbol_location(scoped, fid, 40, 46, 5, 1, 5, 7, "definition")
            .unwrap();
        s.conn()
            .execute(
                "UPDATE symbol_locations SET origin='ctx-a' WHERE symbol_id=?1 AND line=4",
                params![scoped],
            )
            .unwrap();
        s.conn()
            .execute(
                "UPDATE symbol_locations SET origin='ctx-b' WHERE symbol_id=?1 AND line=5",
                params![scoped],
            )
            .unwrap();
        assert_eq!(
            s.definition_for_symbol(scoped, Some("ctx-a"))
                .unwrap()
                .unwrap()
                .line,
            4
        );
        assert_eq!(
            s.definition_for_symbol(scoped, Some("ctx-b"))
                .unwrap()
                .unwrap()
                .line,
            5
        );
        assert!(
            s.definition_for_symbol(scoped, None).unwrap().is_none(),
            "multiple definitions must not silently choose the first"
        );
    }

    #[test]
    fn xref_point_query_uses_half_open_end_boundary() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let sym = add_symbol(&mut s, "c::foo", "foo", "function");
        // 1-based byte columns 1..6, i.e. [start, end).
        s.insert_symbol_location(sym, fid, 0, 5, 1, 1, 1, 6, "definition")
            .unwrap();
        assert_eq!(s.xref_at(fid, 1, 5).unwrap().status, STATUS_RESOLVED);
        assert_eq!(s.xref_at(fid, 1, 6).unwrap().status, STATUS_UNRESOLVED);
    }

    #[test]
    fn xref_target_location_respects_explicit_origin() {
        let (_d, mut s) = tmp_store();
        let use_fid = add_file_with_doc(&mut s, "use.c", 0);
        let a_fid = add_file_with_doc(&mut s, "a.c", 1);
        let b_fid = add_file_with_doc(&mut s, "b.c", 2);
        let sym = add_symbol(&mut s, "c::foo", "foo", "function");
        s.insert_symbol_location(sym, a_fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.insert_symbol_location(sym, b_fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.conn()
            .execute(
                "UPDATE symbol_locations SET origin='ctx-a' WHERE symbol_id=?1 AND file_id=?2",
                params![sym, a_fid],
            )
            .unwrap();
        s.conn()
            .execute(
                "UPDATE symbol_locations SET origin='ctx-b' WHERE symbol_id=?1 AND file_id=?2",
                params![sym, b_fid],
            )
            .unwrap();
        for origin in ["ctx-a", "ctx-b"] {
            let ref_id = s
                .insert_ref(
                    use_fid,
                    0,
                    3,
                    1,
                    1,
                    1,
                    4,
                    "foo",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
            s.conn()
                .execute(
                    "UPDATE refs SET origin=?1 WHERE id=?2",
                    params![origin, ref_id],
                )
                .unwrap();
            s.conn()
                .execute(
                    "INSERT INTO document_coverage(file_id,origin,state)
                     VALUES(?1,?2,'covered')",
                    params![use_fid, origin],
                )
                .unwrap();
        }

        let a = s.xref_at_with_origin(use_fid, 1, 1, Some("ctx-a")).unwrap();
        assert_eq!(a.targets[0].location.as_ref().unwrap().path, "a.c");
        let b = s.xref_at_with_origin(use_fid, 1, 1, Some("ctx-b")).unwrap();
        assert_eq!(b.targets[0].location.as_ref().unwrap().path, "b.c");
    }

    #[test]
    fn xref_half_open_boundaries_are_adjacent_and_multiline_safe() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let m = add_symbol(&mut s, "c::m", "m", "function");
        s.insert_symbol_location(a, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();
        s.insert_symbol_location(b, fid, 1, 2, 1, 2, 1, 3, "definition")
            .unwrap();
        s.insert_symbol_location(m, fid, 10, 20, 2, 1, 3, 3, "definition")
            .unwrap();

        assert_eq!(s.xref_at(fid, 1, 1).unwrap().targets[0].symbol_id, a);
        assert_eq!(s.xref_at(fid, 1, 2).unwrap().targets[0].symbol_id, b);
        assert_eq!(s.xref_at(fid, 2, 1).unwrap().targets[0].symbol_id, m);
        assert_eq!(s.xref_at(fid, 3, 2).unwrap().targets[0].symbol_id, m);
        assert_eq!(s.xref_at(fid, 3, 3).unwrap().status, STATUS_UNRESOLVED);

        let first_line = s.spans_in_file(fid, 0, 1, None, 100).unwrap();
        assert!(first_line.spans.iter().all(|span| span.start_byte < 2));
        let second_line = s.spans_in_file(fid, 1, 2, None, 100).unwrap();
        assert!(second_line
            .spans
            .iter()
            .any(|span| span.symbol_id == Some(m)));
    }

    #[test]
    fn spans_are_bounded_by_window_and_cap() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        for i in 0..3 {
            let name = format!("f{i}");
            let key = format!("c::{name}");
            let sym = add_symbol(&mut s, &key, &name, "function");
            let line = i + 1;
            s.insert_symbol_location(sym, fid, i * 10, i * 10 + 1, line, 1, line, 2, "definition")
                .unwrap();
        }

        let page = s.spans_in_file(fid, 0, 2, None, 100).unwrap();
        assert_eq!(page.spans.len(), 2);
        assert!(!page.truncated);

        // Exactly at the cap: all spans are present and complete.
        let page = s.spans_in_file(fid, 0, 10, None, 3).unwrap();
        assert_eq!(page.spans.len(), 3);
        assert!(!page.truncated);
        assert!(page.spans.iter().all(|span| !span.incomplete));

        let page = s.spans_in_file(fid, 0, 10, None, 2).unwrap();
        assert_eq!(page.spans.len(), 2);
        assert!(page.truncated);
        // Page truncation only means another span exists; the selected
        // ranges carry complete evidence, so they are not partial.
        assert!(page.spans.iter().all(|span| !span.incomplete));
        assert!(page.spans.iter().all(|span| span.partial_reason.is_none()));
        assert!(page
            .spans
            .iter()
            .all(|span| span.status == STATUS_RESOLVED && span.symbol_id.is_some()));
    }

    #[test]
    fn spans_cap_counts_refs_not_target_rows_and_keeps_all_targets() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let mut symbols = Vec::new();
        for i in 0..3 {
            let name = format!("t{i}");
            let id = add_symbol(&mut s, &format!("c::{name}"), &name, "function");
            s.insert_symbol_location(id, fid, i * 10, i * 10 + 1, 1, 1, 1, 2, "definition")
                .unwrap();
            symbols.push(id);
        }
        for i in 0..4u32 {
            let ref_id = s
                .insert_ref(
                    fid,
                    100 + i * 10,
                    105 + i * 10,
                    10 + i,
                    1,
                    10 + i,
                    6,
                    "target",
                    "function",
                    None,
                    STATUS_AMBIGUOUS,
                )
                .unwrap();
            let updates: Vec<Resolution> = symbols
                .iter()
                .enumerate()
                .map(|(rank, id)| Resolution {
                    ref_id,
                    symbol_id: *id,
                    rank: rank as i32,
                    status: STATUS_AMBIGUOUS,
                    candidate_count: Some(3),
                    truncated: false,
                })
                .collect();
            s.apply_resolutions(&updates).unwrap();
        }
        let page = s.spans_in_file(fid, 9, 20, None, 2).unwrap();
        assert!(page.truncated);
        assert_eq!(page.spans.len(), 2);
        for span in &page.spans {
            assert_eq!(span.status, STATUS_AMBIGUOUS);
            assert_eq!(
                span.candidate_count,
                Some(3),
                "cap must count refs, not target rows"
            );
            assert!(!span.candidates_truncated);
        }
    }

    #[test]
    fn spans_canonicalize_alias_per_evidence_origin() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c::foo", "foo", "function");
        let scip = s
            .upsert_symbol(
                "scip",
                "cxx foo",
                Some("cxx foo"),
                "c",
                "foo",
                "function",
                None,
                None,
                None,
                None,
                false,
                "ctx-a",
            )
            .unwrap();
        s.insert_symbol_location(l1, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.insert_symbol_location(scip, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.conn
            .execute(
                "UPDATE symbol_locations SET origin='ctx-a' WHERE symbol_id=?1",
                params![scip],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state)
                 VALUES(?1,'ctx-a','covered'),(?1,'ctx-b','covered')",
                params![fid],
            )
            .unwrap();
        let ra = s
            .insert_ref(
                fid,
                10,
                13,
                2,
                1,
                2,
                4,
                "foo",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        let rb = s
            .insert_ref(
                fid,
                10,
                13,
                2,
                1,
                2,
                4,
                "foo",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-a' WHERE id=?1", params![ra])
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-b' WHERE id=?1", params![rb])
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: ra,
                symbol_id: l1,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
            Resolution {
                ref_id: rb,
                symbol_id: l1,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
        ])
        .unwrap();

        // ctx-a resolves the alias to SCIP; ctx-b has no alias location and
        // must keep L1. The merged span matches the point query's ambiguity.
        let point = s.xref_at(fid, 2, 1).unwrap();
        assert_eq!(point.status, STATUS_AMBIGUOUS);
        assert_eq!(point.targets.len(), 2);
        let page = s.spans_in_file(fid, 0, 10, None, 10).unwrap();
        let span = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert_eq!(span.status, STATUS_AMBIGUOUS);
        assert_eq!(span.candidate_count, Some(2));
        assert_eq!(span.origins, vec!["ctx-a", "ctx-b"]);
        assert!(!span.incomplete);

        let only_a = s.spans_in_file(fid, 0, 10, Some("ctx-a"), 10).unwrap();
        let span_a = only_a
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert_eq!(span_a.status, STATUS_RESOLVED);
        assert_eq!(span_a.symbol_id, Some(scip));
        assert_eq!(span_a.origins, vec!["ctx-a"]);
    }

    #[test]
    fn spans_same_range_keeps_all_origin_evidence_at_small_cap() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state)
                 VALUES(?1,'ctx-a','covered'),(?1,'ctx-b','covered')",
                params![fid],
            )
            .unwrap();
        let ra = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "x",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        let rb = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "x",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-a' WHERE id=?1", params![ra])
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-b' WHERE id=?1", params![rb])
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: ra,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
            Resolution {
                ref_id: rb,
                symbol_id: b,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
        ])
        .unwrap();

        let page = s.spans_in_file(fid, 0, 1, None, 1).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert!(!page.truncated, "one selected range is complete");
        let span = &page.spans[0];
        assert_eq!(span.status, STATUS_AMBIGUOUS);
        assert_eq!(span.candidate_count, Some(2));
        assert_eq!(span.origins, vec!["ctx-a", "ctx-b"]);
        assert!(!span.incomplete);
    }

    #[test]
    fn spans_cap_boundary_still_sweeps_overlap_evidence() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        for (start, end, sym) in [(0u32, 10u32, a), (5, 15, b)] {
            let r = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    1,
                    1,
                    end - start + 1,
                    if sym == a { "a" } else { "b" },
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: r,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        }

        let point = s.xref_at(fid, 1, 6).unwrap();
        assert_eq!(point.status, STATUS_AMBIGUOUS);
        let page = s.spans_in_file(fid, 0, 2, None, 1).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert!(page.truncated);
        let span = &page.spans[0];
        assert_eq!(span.status, STATUS_AMBIGUOUS);
        assert_eq!(span.candidate_count, Some(2));
        assert!(
            !span.incomplete,
            "this is real ambiguity, not partial evidence"
        );
        assert!(span.partial_reason.is_none());
        assert_eq!(span.symbol_id, None);
    }

    #[test]
    fn spans_mark_omitted_overlap_coverage_as_partial() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let s1 = add_symbol(&mut s, "c::s1", "s1", "function");
        let s2 = add_symbol(&mut s, "c::s2", "s2", "function");
        for (start, end, sym) in [(0u32, 100u32, s1), (10, 15, s1), (20, 25, s2)] {
            let r = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    1,
                    1,
                    end,
                    "x",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: r,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        }
        let page = s.spans_in_file(fid, 0, 1, None, 1).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert!(page.truncated);
        let span = &page.spans[0];
        assert_eq!(span.start_byte, 0);
        assert!(
            span.incomplete,
            "the omitted third range overlaps the returned long span"
        );
        assert!(span
            .partial_reason
            .as_deref()
            .is_some_and(|r| r.contains("overlap coverage")));
    }

    #[test]
    fn spans_do_not_mark_disjoint_omitted_ranges_as_partial() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let s1 = add_symbol(&mut s, "c::s1", "s1", "function");
        let s2 = add_symbol(&mut s, "c::s2", "s2", "function");
        for (start, end, sym) in [(0u32, 10u32, s1), (11, 20, s1), (21, 30, s2)] {
            let r = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    1,
                    1,
                    end,
                    "x",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: r,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        }
        let page = s.spans_in_file(fid, 0, 1, None, 1).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert!(page.truncated);
        assert!(
            !page.spans[0].incomplete,
            "a disjoint omitted range cannot invalidate this span"
        );
        assert!(page.spans[0].partial_reason.is_none());
    }

    #[test]
    fn spans_combine_budget_frontier_with_omitted_overlap() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let s1 = add_symbol(&mut s, "c::s1", "s1", "function");
        let s2 = add_symbol(&mut s, "c::s2", "s2", "function");
        let mut insert = |start: u32, end: u32, sym: i64| {
            let r = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    start,
                    1,
                    end,
                    "x",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: r,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        };
        insert(0, 100, s1);
        insert(20, 25, s2);
        // 4097 dense rows at B exhaust the 4096-row budget before C is read.
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 10, 15, 1, 10, 1, 15, 'x', 'function', 'resolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?2, 0, 'l1', 'heuristic'
                 FROM refs WHERE file_id=?1 AND start_byte=10",
                params![fid, s1],
            )
            .unwrap();

        let point = s.xref_at(fid, 1, 22).unwrap();
        assert_eq!(point.status, STATUS_AMBIGUOUS, "{point:?}");
        assert_eq!(point.targets.len(), 2);
        let page = s.spans_in_file(fid, 0, 1, None, 1).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert!(page.truncated);
        assert_eq!(page.spans[0].start_byte, 0);
        assert!(
            page.spans[0].incomplete,
            "A overlaps the cut/unread frontier and must be partial"
        );
        assert!(page.spans[0]
            .partial_reason
            .as_deref()
            .is_some_and(|r| r.contains("overlap coverage")));
    }

    #[test]
    fn spans_budget_frontier_does_not_touch_disjoint_spans() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let s1 = add_symbol(&mut s, "c::s1", "s1", "function");
        let s2 = add_symbol(&mut s, "c::s2", "s2", "function");
        let mut insert = |start: u32, end: u32, sym: i64| {
            let r = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    start,
                    1,
                    end,
                    "x",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: r,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        };
        insert(0, 10, s1);
        insert(30, 40, s2);
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 11, 20, 1, 11, 1, 20, 'x', 'function', 'resolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?2, 0, 'l1', 'heuristic'
                 FROM refs WHERE file_id=?1 AND start_byte=11",
                params![fid, s1],
            )
            .unwrap();

        let page = s.spans_in_file(fid, 0, 1, None, 1).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert!(page.truncated);
        assert!(
            !page.spans[0].incomplete,
            "A ends before the cut frontier, so it stays complete"
        );
        assert!(page.spans[0].partial_reason.is_none());
    }

    #[test]
    fn spans_report_evidence_budget_instead_of_silent_partial_primary() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let d = add_symbol(&mut s, "c::d", "d", "function");
        s.insert_symbol_location(d, fid, 100, 101, 1, 10, 1, 11, "definition")
            .unwrap();
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 0, 1, 1, 1, 1, 2, 'x', 'function', 'resolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?2, 0, 'l1', 'heuristic'
                 FROM refs WHERE file_id=?1 AND start_byte=0",
                params![fid, a],
            )
            .unwrap();

        let page = s.spans_in_file(fid, 0, 1, None, 2).unwrap();
        assert_eq!(page.spans.len(), 2);
        assert!(page.truncated);
        let reference = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert!(reference.incomplete);
        assert!(reference
            .partial_reason
            .as_deref()
            .is_some_and(|r| r.contains("row budget")));
        let definition = page
            .spans
            .iter()
            .find(|span| span.symbol_id == Some(d))
            .unwrap();
        assert!(
            !definition.incomplete,
            "an independent complete definition must not be marked partial"
        );
        assert!(definition.partial_reason.is_none());
    }

    #[test]
    fn overlapping_spans_with_different_primaries_are_both_ambiguous() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let x = add_symbol(&mut s, "c::x", "x", "function");
        let y = add_symbol(&mut s, "c::y", "y", "function");
        for (id, off) in [(x, 0), (y, 10)] {
            s.insert_symbol_location(id, fid, off, off + 1, 1, 1, 1, 2, "definition")
                .unwrap();
        }
        let r1 = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "x",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        let r2 = s
            .insert_ref(
                fid,
                5,
                15,
                1,
                1,
                1,
                16,
                "y",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: r1,
                symbol_id: x,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r1,
                symbol_id: y,
                rank: 1,
                status: STATUS_RESOLVED,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r2,
                symbol_id: y,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r2,
                symbol_id: x,
                rank: 1,
                status: STATUS_RESOLVED,
                candidate_count: Some(2),
                truncated: false,
            },
        ])
        .unwrap();
        let page = s.spans_in_file(fid, 0, 2, None, 100).unwrap();
        let refs: Vec<_> = page
            .spans
            .iter()
            .filter(|span| span.role == "reference")
            .collect();
        assert_eq!(refs.len(), 2);
        assert!(refs.iter().all(|span| span.status == STATUS_AMBIGUOUS));
        assert!(refs.iter().all(|span| span.symbol_id.is_none()));
    }

    #[test]
    fn overlap_ambiguity_does_not_propagate_through_already_downgraded_spans() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let refs = [(0u32, 5u32, a, b), (4, 9, b, a), (8, 13, b, a)];
        for (start, end, primary, secondary) in refs {
            let id = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    start + 1,
                    1,
                    end + 1,
                    "x",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[
                Resolution {
                    ref_id: id,
                    symbol_id: primary,
                    rank: 0,
                    status: STATUS_RESOLVED,
                    candidate_count: Some(2),
                    truncated: false,
                },
                Resolution {
                    ref_id: id,
                    symbol_id: secondary,
                    rank: 1,
                    status: STATUS_RESOLVED,
                    candidate_count: Some(2),
                    truncated: false,
                },
            ])
            .unwrap();
        }
        let page = s.spans_in_file(fid, 0, 2, None, 100).unwrap();
        let spans: Vec<_> = page
            .spans
            .iter()
            .filter(|span| span.role == "reference")
            .collect();
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].status, STATUS_AMBIGUOUS);
        assert_eq!(spans[1].status, STATUS_AMBIGUOUS);
        assert_eq!(spans[2].status, STATUS_RESOLVED);
        assert_eq!(spans[2].symbol_id, Some(b));
    }

    #[test]
    fn spans_apply_the_same_l1_scip_ref_alias_as_point_query() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c::foo", "foo", "function");
        s.insert_symbol_location(l1, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        let scip = s
            .upsert_symbol(
                "scip",
                "cxx foo",
                Some("cxx foo"),
                "c",
                "foo",
                "function",
                None,
                None,
                None,
                None,
                false,
                "ctx",
            )
            .unwrap();
        s.insert_symbol_location(scip, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        let ref_id = s
            .insert_ref(
                fid,
                10,
                13,
                2,
                1,
                2,
                4,
                "foo",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id,
            symbol_id: l1,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let ref_span = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        let point = s.xref_at(fid, 2, 1).unwrap();
        assert_eq!(point.targets[0].symbol_id, scip);
        assert_eq!(point.targets[0].scheme, "scip");
        assert_eq!(ref_span.symbol_id, Some(point.targets[0].symbol_id));
        assert_eq!(ref_span.scheme.as_deref(), Some("scip"));
        assert_eq!(ref_span.confidence.as_deref(), Some("heuristic"));
    }

    #[test]
    fn partially_overlapping_spans_do_not_claim_unique_resolution() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        s.insert_symbol_location(a, fid, 0, 10, 1, 1, 1, 11, "definition")
            .unwrap();
        s.insert_symbol_location(b, fid, 5, 15, 1, 6, 1, 16, "definition")
            .unwrap();

        let page = s.spans_in_file(fid, 0, 2, None, 100).unwrap();
        assert_eq!(page.spans.len(), 2);
        assert!(page.spans.iter().all(|span| {
            span.status == STATUS_AMBIGUOUS
                && span.symbol_id.is_none()
                && span.candidate_count == Some(2)
        }));
        // The point query is still exact outside the shared bytes and
        // ambiguous inside them; the overlap marking is conservative.
        assert_eq!(s.xref_at(fid, 1, 1).unwrap().status, STATUS_RESOLVED);
        assert_eq!(s.xref_at(fid, 1, 8).unwrap().status, STATUS_AMBIGUOUS);
    }

    #[test]
    fn ambiguous_spans_do_not_inherit_exact_confidence() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        s.insert_symbol_location(a, fid, 0, 5, 1, 1, 1, 6, "definition")
            .unwrap();
        s.insert_symbol_location(b, fid, 0, 5, 1, 1, 1, 6, "definition")
            .unwrap();
        s.conn
            .execute(
                "UPDATE symbol_locations SET confidence='exact' WHERE symbol_id=?1",
                params![a],
            )
            .unwrap();

        let page = s.spans_in_file(fid, 0, 1, None, 100).unwrap();
        assert_eq!(page.spans.len(), 1);
        assert_eq!(page.spans[0].status, STATUS_AMBIGUOUS);
        assert!(page.spans[0].confidence.is_none());
        assert!(page.spans[0].scheme.is_none());
        assert_eq!(s.xref_at(fid, 1, 1).unwrap().status, STATUS_AMBIGUOUS);
    }

    #[test]
    fn span_candidate_count_matches_point_targets_for_ranked_candidates() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let c = add_symbol(&mut s, "c::c", "c", "function");
        let ref_id = s
            .insert_ref(fid, 0, 1, 1, 1, 1, 2, "x", "call", None, STATUS_AMBIGUOUS)
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id,
                symbol_id: a,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id,
                symbol_id: b,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
            Resolution {
                ref_id,
                symbol_id: c,
                rank: 2,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
        ])
        .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let span = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        let point = s.xref_at(fid, 1, 1).unwrap();
        assert_eq!(point.targets.len(), 3);
        assert_eq!(span.candidate_count, Some(3));
        assert!(!span.candidates_truncated);

        // Real shape: 5 candidates existed, only 3 were stored. Public count
        // is the stored lower bound; the raw pre-truncation count is separate.
        s.conn
            .execute(
                "UPDATE refs SET candidate_count=5, candidates_truncated=1 WHERE id=?1",
                params![ref_id],
            )
            .unwrap();
        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let span = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        let point = s.xref_at(fid, 1, 1).unwrap();
        assert!(span.candidates_truncated);
        assert_eq!(span.candidate_count, Some(3));
        assert_eq!(span.candidate_count_raw, Some(5));
        assert_eq!(point.candidate_count, Some(3));
        assert_eq!(point.candidate_count_raw, Some(5));
        assert!(point.candidates_truncated);
    }

    #[test]
    fn spans_candidate_count_matches_point_across_origins_with_ranked_targets() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let c = add_symbol(&mut s, "c::c", "c", "function");
        let r1 = s
            .insert_ref(fid, 0, 1, 1, 1, 1, 2, "x", "call", None, STATUS_AMBIGUOUS)
            .unwrap();
        let r2 = s
            .insert_ref(fid, 0, 1, 1, 1, 1, 2, "x", "call", None, STATUS_AMBIGUOUS)
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-a' WHERE id=?1", params![r1])
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-b' WHERE id=?1", params![r2])
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state)
                 VALUES(?1,'ctx-a','covered'),(?1,'ctx-b','covered')",
                params![fid],
            )
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: r1,
                symbol_id: a,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r1,
                symbol_id: b,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
            Resolution {
                ref_id: r2,
                symbol_id: a,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r2,
                symbol_id: c,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
        ])
        .unwrap();

        let point = s.xref_at(fid, 1, 1).unwrap();
        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let span = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert_eq!(point.targets.len(), 3);
        assert_eq!(span.status, point.status);
        assert_eq!(span.symbol_id, point.primary_symbol_id);
        assert_eq!(span.candidate_count, point.candidate_count);
        assert_eq!(span.candidate_count_raw, point.candidate_count_raw);
        assert_eq!(span.candidates_truncated, point.candidates_truncated);

        let point_a = s.xref_at_with_origin(fid, 1, 1, Some("ctx-a")).unwrap();
        let page_a = s.spans_in_file(fid, 0, 10, Some("ctx-a"), 100).unwrap();
        let span_a = page_a
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert_eq!(point_a.targets.len(), 2);
        assert_eq!(span_a.status, point_a.status);
        assert_eq!(span_a.symbol_id, point_a.primary_symbol_id);
        assert_eq!(span_a.candidate_count, Some(2));
        assert_eq!(span_a.candidate_count, point_a.candidate_count);
    }

    fn evidence_ref(
        targets: &[i64],
        primaries: &[i64],
        ambiguous: bool,
        unsupported: bool,
        raw: Option<u32>,
        truncated: bool,
    ) -> EvidenceOccurrence {
        EvidenceOccurrence {
            is_definition: false,
            target_ids: targets.to_vec(),
            resolved_primary_ids: primaries.to_vec(),
            any_ambiguous: ambiguous,
            any_unsupported: unsupported,
            candidate_count_raw: raw,
            candidates_truncated: truncated,
        }
    }

    #[test]
    fn overlap_evidence_evaluator_unit_matrix() {
        let empty = evaluate_overlap_evidence(&[]);
        assert_eq!(empty.status, STATUS_UNRESOLVED);
        assert_eq!(empty.primary_symbol_id, None);
        assert_eq!(empty.candidate_count, None);
        assert_eq!(empty.candidate_count_raw, None);
        assert!(!empty.candidates_truncated);
        assert!(empty.candidate_ids.is_empty());

        let single_def = evaluate_overlap_evidence(&[EvidenceOccurrence {
            is_definition: true,
            target_ids: vec![1],
            ..Default::default()
        }]);
        assert_eq!(single_def.status, STATUS_RESOLVED);
        assert_eq!(single_def.primary_symbol_id, Some(1));
        assert_eq!(single_def.candidate_count, Some(1));
        assert_eq!(single_def.candidate_count_raw, Some(1));
        assert_eq!(single_def.candidate_ids, vec![1]);

        let conflicting_defs = evaluate_overlap_evidence(&[EvidenceOccurrence {
            is_definition: true,
            target_ids: vec![1, 2],
            ..Default::default()
        }]);
        assert_eq!(conflicting_defs.status, STATUS_AMBIGUOUS);
        assert_eq!(conflicting_defs.primary_symbol_id, None);
        assert_eq!(conflicting_defs.candidate_count, Some(2));
        assert_eq!(conflicting_defs.candidate_count_raw, Some(2));

        // One consistent resolved primary wins even beside an ambiguous
        // occurrence, matching the #14/#49 point contract.
        let mixed = evaluate_overlap_evidence(&[
            evidence_ref(&[1], &[1], false, false, Some(1), false),
            evidence_ref(&[1, 2], &[], true, false, Some(2), false),
        ]);
        assert_eq!(mixed.status, STATUS_RESOLVED);
        assert_eq!(mixed.primary_symbol_id, Some(1));
        assert_eq!(mixed.candidate_count, Some(2));
        assert_eq!(mixed.candidate_count_raw, Some(2));

        let conflict = evaluate_overlap_evidence(&[
            evidence_ref(&[1], &[1], false, false, Some(1), false),
            evidence_ref(&[2], &[2], false, false, Some(1), false),
        ]);
        assert_eq!(conflict.status, STATUS_AMBIGUOUS);
        assert_eq!(conflict.primary_symbol_id, None);
        assert_eq!(conflict.candidate_count, Some(2));

        let no_resolved_primary =
            evaluate_overlap_evidence(&[evidence_ref(&[1, 2], &[], false, false, Some(2), false)]);
        assert_eq!(no_resolved_primary.status, STATUS_AMBIGUOUS);
        assert_eq!(no_resolved_primary.primary_symbol_id, None);
        assert_eq!(no_resolved_primary.candidate_count, Some(2));

        let unsupported =
            evaluate_overlap_evidence(&[evidence_ref(&[], &[], false, true, None, false)]);
        assert_eq!(unsupported.status, STATUS_UNSUPPORTED);
        assert_eq!(unsupported.candidate_count, Some(0));

        let zero_candidates =
            evaluate_overlap_evidence(&[evidence_ref(&[], &[], false, false, None, false)]);
        assert_eq!(zero_candidates.status, STATUS_UNRESOLVED);
        assert_eq!(zero_candidates.primary_symbol_id, None);
        assert_eq!(zero_candidates.candidate_count, Some(0));
        assert_eq!(zero_candidates.candidate_count_raw, Some(0));

        let truncated =
            evaluate_overlap_evidence(&[evidence_ref(&[1], &[1], false, false, Some(5), true)]);
        assert_eq!(truncated.status, STATUS_RESOLVED);
        assert_eq!(truncated.primary_symbol_id, Some(1));
        assert_eq!(truncated.candidate_count, Some(1));
        assert_eq!(truncated.candidate_count_raw, Some(5));
        assert!(truncated.candidates_truncated);

        // Multiple origins/target rows deduplicate canonically while keeping
        // the point-rule conflict.
        let multi_origin = evaluate_overlap_evidence(&[
            evidence_ref(&[3, 4], &[3], false, false, Some(2), false),
            evidence_ref(&[4, 3], &[3], false, false, Some(2), false),
        ]);
        assert_eq!(multi_origin.status, STATUS_RESOLVED);
        assert_eq!(multi_origin.primary_symbol_id, Some(3));
        assert_eq!(multi_origin.candidate_count, Some(2));
    }

    #[test]
    fn span_and_point_share_unified_known_counts() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let sym = add_symbol(&mut s, "c::f", "f", "function");
        s.insert_symbol_location(sym, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let def = page
            .spans
            .iter()
            .find(|span| span.role == "definition")
            .unwrap();
        assert_eq!(def.status, STATUS_RESOLVED);
        assert_eq!(def.symbol_id, Some(sym));
        assert_eq!(def.candidate_count, Some(1));
        assert_eq!(def.candidate_count_raw, Some(1));
        let point_def = s.xref_at(fid, 1, 1).unwrap();
        assert_eq!(point_def.status, STATUS_RESOLVED);
        assert_eq!(point_def.candidate_count, Some(1));
        assert_eq!(point_def.candidate_count_raw, Some(1));

        // An unresolved reference occurrence with no target rows is an
        // observed zero-candidate occurrence (not null); a blank byte without
        // any occurrence remains null.
        let rid = s
            .insert_ref(
                fid,
                10,
                11,
                1,
                11,
                1,
                12,
                "x",
                "function",
                None,
                STATUS_UNRESOLVED,
            )
            .unwrap();
        let point_unresolved = s.xref_at(fid, 1, 11).unwrap();
        assert_eq!(point_unresolved.status, STATUS_UNRESOLVED);
        assert_eq!(point_unresolved.candidate_count, Some(0));
        assert_eq!(point_unresolved.candidate_count_raw, Some(0));
        assert!(point_unresolved.targets.is_empty());
        let blank = s.xref_at(fid, 1, 20).unwrap();
        assert_eq!(blank.candidate_count, None);
        assert_eq!(blank.candidate_count_raw, None);

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let reference = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert_eq!(reference.status, STATUS_UNRESOLVED);
        assert_eq!(reference.symbol_id, None);
        assert_eq!(reference.candidate_count, Some(0));
        assert_eq!(reference.candidate_count_raw, Some(0));
        assert!(!reference.incomplete);
        s.conn
            .execute("DELETE FROM refs WHERE id=?1", params![rid])
            .unwrap();
    }

    #[test]
    fn span_non_candidate_status_priority_prefers_unsupported() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        // Base unresolved occurrence [0,10) overlaps an unsupported occurrence
        // [5,10): segments are unresolved then unsupported (no resolved or
        // ambiguous segment), so the span status is unsupported.
        let unresolved = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "a",
                "function",
                None,
                STATUS_UNRESOLVED,
            )
            .unwrap();
        let unsupported = s
            .insert_ref(
                fid,
                5,
                10,
                1,
                6,
                1,
                11,
                "b",
                "attribute",
                None,
                STATUS_UNSUPPORTED,
            )
            .unwrap();
        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let base = page
            .spans
            .iter()
            .find(|span| span.start_byte == 0 && span.end_byte == 10)
            .unwrap();
        assert_eq!(base.status, STATUS_UNSUPPORTED);
        assert_eq!(base.symbol_id, None);
        assert_eq!(base.candidate_count, Some(0));
        assert!(!base.incomplete);
        let inner = page
            .spans
            .iter()
            .find(|span| span.start_byte == 5 && span.end_byte == 10)
            .unwrap();
        assert_eq!(inner.status, STATUS_UNSUPPORTED);
        assert_eq!(inner.symbol_id, None);
        assert_eq!(inner.candidate_count, Some(0));
        let _ = (unresolved, unsupported);
    }

    #[test]
    fn span_is_conservative_lower_bound_of_point_evidence() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let d = add_symbol(&mut s, "c::d", "d", "function");
        // UTF-8 span: byte range [0,4) crosses a four-byte emoji.
        s.insert_symbol_location(a, fid, 0, 4, 1, 1, 1, 5, "definition")
            .unwrap();
        s.insert_symbol_location(b, fid, 30, 32, 1, 31, 1, 33, "definition")
            .unwrap();
        s.insert_symbol_location(d, fid, 20, 24, 1, 21, 1, 25, "definition")
            .unwrap();

        // ref1: ambiguous (targets A rank0, B rank1) over [4,12).
        let r1 = s
            .insert_ref(
                fid,
                4,
                12,
                1,
                5,
                1,
                13,
                "a",
                "function",
                None,
                STATUS_AMBIGUOUS,
            )
            .unwrap();
        // ref2: resolved primary A with A/B candidates over [9,16).
        let r2 = s
            .insert_ref(
                fid,
                9,
                16,
                1,
                10,
                1,
                17,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: r1,
                symbol_id: a,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r1,
                symbol_id: b,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
            Resolution {
                ref_id: r2,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
        ])
        .unwrap();
        // ref3 resolved primary B over [16,22), overlapping definition D at
        // [20,22): inside the definition point resolves D, outside it B.
        let r3 = s
            .insert_ref(
                fid,
                16,
                22,
                1,
                17,
                1,
                23,
                "b",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: r3,
            symbol_id: b,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let find = |start: u32, end: u32| {
            page.spans
                .iter()
                .find(|span| span.start_byte == start && span.end_byte == end)
                .unwrap()
        };
        // Unique definition spans report Some(1)/Some(1).
        let def_a = find(0, 4);
        assert_eq!(def_a.status, STATUS_RESOLVED);
        assert_eq!(def_a.symbol_id, Some(a));
        assert_eq!(def_a.candidate_count, Some(1));
        assert_eq!(def_a.candidate_count_raw, Some(1));

        // [4,12): [4,9) only ambiguous ref1; [9,12) ref1+ref2 resolve A;
        // conservative lower bound is ambiguous with observed union {A,B}.
        let ref1_span = find(4, 12);
        assert_eq!(ref1_span.status, STATUS_AMBIGUOUS);
        assert_eq!(ref1_span.symbol_id, None);
        assert_eq!(ref1_span.candidate_count, Some(2));

        // [9,16): [9,12) resolves A (mixed ambiguous+resolved rule), [12,16)
        // resolves A => whole span resolved A. Candidate union is {A,B}.
        let ref2_span = find(9, 16);
        assert_eq!(ref2_span.status, STATUS_RESOLVED);
        assert_eq!(ref2_span.symbol_id, Some(a));
        assert_eq!(ref2_span.candidate_count, Some(2));
        assert!(!ref2_span.candidates_truncated);

        // [16,22): [16,20) resolves B; [20,22) point returns definition D
        // because definitions take precedence in point semantics.
        let ref3_span = find(16, 22);
        assert_eq!(ref3_span.status, STATUS_AMBIGUOUS);
        assert_eq!(ref3_span.symbol_id, None);

        // Differential sampling per span: if a span advertises resolved(P),
        // every sampled byte position must be point-resolved to the same P.
        // Positions cover start, end-1, midpoint and each occurrence boundary
        // side (clamped into the span).
        let boundaries = [0u32, 4, 9, 12, 16, 20, 22, 24];
        for span in &page.spans {
            let mut samples: Vec<u32> = vec![
                span.start_byte,
                span.end_byte.saturating_sub(1),
                span.start_byte + (span.end_byte - span.start_byte) / 2,
            ];
            for boundary in boundaries {
                if boundary >= span.start_byte && boundary < span.end_byte {
                    samples.push(boundary);
                }
                if boundary > span.start_byte && boundary <= span.end_byte {
                    samples.push(boundary - 1);
                }
            }
            samples.sort_unstable();
            samples.dedup();
            for byte in samples {
                let point = s.xref_at(fid, 1, byte + 1).unwrap();
                if span.status == STATUS_RESOLVED {
                    assert_eq!(
                        point.status,
                        STATUS_RESOLVED,
                        "span {:?} resolved but point at byte {byte} is {:?}",
                        (span.start_byte, span.end_byte),
                        point
                    );
                    assert_eq!(point.primary_symbol_id, span.symbol_id);
                }
                // The span-level candidate set is the union of observed
                // segment candidate sets and is always a valid lower bound.
                assert!(span.candidate_count.unwrap_or(0) >= point.candidate_count.unwrap_or(0));
            }
        }
    }

    #[test]
    fn span_candidate_count_and_primary_match_point_for_single_segment_spans() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let c = add_symbol(&mut s, "c::c", "c", "function");
        let rid = s
            .insert_ref(fid, 0, 3, 1, 1, 1, 4, "x", "call", None, STATUS_AMBIGUOUS)
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: rid,
                symbol_id: a,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: rid,
                symbol_id: b,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
            Resolution {
                ref_id: rid,
                symbol_id: c,
                rank: 2,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
        ])
        .unwrap();
        let page = s.spans_in_file(fid, 0, 3, None, 100).unwrap();
        let span = page.spans.iter().find(|s| s.role == "reference").unwrap();
        let point = s.xref_at(fid, 1, 2).unwrap();
        assert_eq!(span.status, point.status);
        assert_eq!(span.symbol_id, point.primary_symbol_id);
        assert_eq!(span.candidate_count, point.candidate_count);
        assert_eq!(span.candidate_count_raw, point.candidate_count_raw);
        assert_eq!(span.candidates_truncated, point.candidates_truncated);
    }

    #[test]
    fn pathological_overlap_segment_cap_is_conservative_ambiguous() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let base = s
            .insert_ref(
                fid,
                0,
                1000,
                1,
                1,
                1,
                1001,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        let mut resolutions = vec![Resolution {
            ref_id: base,
            symbol_id: a,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }];
        // 40 narrow occurrences add 80 distinct boundaries inside the base
        // span => 81 elementary segments, over MAX_SPAN_EVIDENCE_SEGMENTS=64.
        for i in 0..40u32 {
            let start = 10 + i * 4;
            let end = start + 2;
            let rid = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    start + 1,
                    1,
                    end + 1,
                    "a",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            resolutions.push(Resolution {
                ref_id: rid,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            });
        }
        s.apply_resolutions(&resolutions).unwrap();

        let page = s.spans_in_file(fid, 0, 1000, None, 100).unwrap();
        assert!(page.truncated, "segment cap must mark the page truncated");
        let span = page
            .spans
            .iter()
            .find(|span| span.start_byte == 0 && span.end_byte == 1000)
            .unwrap();
        assert_eq!(span.status, STATUS_AMBIGUOUS);
        assert_eq!(span.symbol_id, None);
        assert!(span.incomplete);
        assert!(span.candidates_truncated);
        assert!(span
            .partial_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("segment cap")));
        let small = page
            .spans
            .iter()
            .find(|span| span.start_byte == 10 && span.end_byte == 12)
            .unwrap();
        assert_eq!(small.status, STATUS_RESOLVED);
        assert_eq!(small.symbol_id, Some(a));
    }

    #[test]
    fn page_segment_budget_exhaustion_is_conservative_per_span() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        for (start, end, sym) in [(0u32, 10u32, a), (20, 30, b)] {
            let rid = s
                .insert_ref(
                    fid,
                    start,
                    end,
                    1,
                    start + 1,
                    1,
                    end + 1,
                    "x",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: rid,
                symbol_id: sym,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        }
        // Budget of one segment: first span consumes it and resolves, second
        // span is conservatively ambiguous/partial instead of resolved.
        let page = s
            .spans_in_file_with_segment_budget(fid, 0, 100, None, 100, 1)
            .unwrap();
        assert!(page.truncated);
        let first = page.spans.iter().find(|span| span.start_byte == 0).unwrap();
        assert_eq!(first.status, STATUS_RESOLVED);
        assert_eq!(first.symbol_id, Some(a));
        let second = page
            .spans
            .iter()
            .find(|span| span.start_byte == 20)
            .unwrap();
        assert_eq!(second.status, STATUS_AMBIGUOUS);
        assert_eq!(second.symbol_id, None);
        assert!(second.incomplete);
        assert!(second.candidates_truncated);
        assert!(second
            .partial_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("segment budget")));
    }

    #[test]
    fn ambig_plus_resolved_overlap_keeps_span_lower_bound_and_point_rule() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        let r1 = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "x",
                "function",
                None,
                STATUS_AMBIGUOUS,
            )
            .unwrap();
        let r2 = s
            .insert_ref(
                fid,
                5,
                15,
                1,
                6,
                1,
                16,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: r1,
                symbol_id: a,
                rank: 0,
                status: STATUS_AMBIGUOUS,
                candidate_count: Some(2),
                truncated: false,
            },
            Resolution {
                ref_id: r1,
                symbol_id: b,
                rank: 1,
                status: STATUS_AMBIGUOUS,
                candidate_count: None,
                truncated: false,
            },
            Resolution {
                ref_id: r2,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
        ])
        .unwrap();
        let point = s.xref_at(fid, 1, 8).unwrap();
        assert_eq!(
            point.status, STATUS_RESOLVED,
            "point keeps one resolved primary beside an ambiguous occurrence"
        );
        assert_eq!(point.primary_symbol_id, Some(a));
        assert_eq!(point.candidate_count, Some(2));

        let page = s.spans_in_file(fid, 0, 10, None, 100).unwrap();
        let first = page
            .spans
            .iter()
            .find(|span| span.start_byte == 0 && span.end_byte == 10)
            .unwrap();
        assert_eq!(first.status, STATUS_AMBIGUOUS);
        assert_eq!(first.symbol_id, None);
        assert_eq!(first.candidate_count, Some(2));
        assert_eq!(first.candidate_count_raw, Some(2));
        let second = page
            .spans
            .iter()
            .find(|span| span.start_byte == 5 && span.end_byte == 15)
            .unwrap();
        assert_eq!(second.status, STATUS_RESOLVED);
        assert_eq!(second.symbol_id, Some(a));
        assert_eq!(second.candidate_count, Some(2));
    }

    #[test]
    fn partial_overlap_evidence_never_claims_resolved_primary() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let d = add_symbol(&mut s, "c::d", "d", "function");
        s.insert_symbol_location(d, fid, 100, 101, 1, 101, 1, 102, "definition")
            .unwrap();
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 0, 1, 1, 1, 1, 2, 'x', 'function', 'resolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?2, 0, 'l1', 'heuristic'
                 FROM refs WHERE file_id=?1 AND start_byte=0",
                params![fid, a],
            )
            .unwrap();
        let page = s.spans_in_file(fid, 0, 1, None, 2).unwrap();
        let reference = page
            .spans
            .iter()
            .find(|span| span.role == "reference")
            .unwrap();
        assert!(reference.incomplete);
        assert_eq!(reference.status, STATUS_AMBIGUOUS);
        assert_eq!(reference.symbol_id, None);
        assert!(reference.partial_reason.is_some());
        let definition = page
            .spans
            .iter()
            .find(|span| span.symbol_id == Some(d))
            .unwrap();
        assert_eq!(definition.status, STATUS_RESOLVED);
        assert_eq!(definition.candidate_count, Some(1));
        assert_eq!(definition.candidate_count_raw, Some(1));
        assert!(!definition.incomplete);
    }

    #[test]
    fn symbol_location_materialization_is_explicitly_row_limited() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let sym = add_symbol(&mut s, "c::many", "many", "function");
        let rows = SYMBOL_LOCATIONS_ROW_LIMIT + 1;
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x < ?2)
                 INSERT INTO symbol_locations(
                   symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,
                   role,origin,confidence)
                 SELECT ?1, ?3, x, x+1, 1, 1, 1, 2, 'reference', 'l1', 'heuristic'
                 FROM n",
                params![sym, (rows - 1) as i64, fid],
            )
            .unwrap();
        let err = s
            .locations_for_symbol_in_origins(sym, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("more than") && err.contains("locations"),
            "row limit must fail closed instead of truncating: {err}"
        );
        s.conn
            .execute(
                "DELETE FROM symbol_locations WHERE symbol_id=?1 AND start_byte=0",
                params![sym],
            )
            .unwrap();
        let locs = s.locations_for_symbol_in_origins(sym, None).unwrap();
        assert_eq!(locs.len(), SYMBOL_LOCATIONS_ROW_LIMIT);
    }

    #[test]
    fn include_index_is_reused_across_queries() {
        let (_d, mut s) = tmp_store();
        add_file(&mut s, "a.c");
        add_file_with_doc(&mut s, "dir/b.h", 1);
        let first = s.include_index().unwrap() as *const IncludePathIndex;
        let second = s.include_index().unwrap() as *const IncludePathIndex;
        assert_eq!(first, second, "the snapshot path index must be built once");
        assert_eq!(s.include_index().unwrap().exact("dir/b.h"), Some(2));
        assert_eq!(s.include_index().unwrap().exact("DIR/b.h"), None);
    }

    #[test]
    fn include_index_is_shared_across_store_workers() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut s1 = Store::create(&db).unwrap();
        add_file(&mut s1, "a.c");
        let s2 = Store::open(&db).unwrap();
        let first = s1.include_index().unwrap() as *const IncludePathIndex;
        let second = s2.include_index().unwrap() as *const IncludePathIndex;
        assert_eq!(
            first, second,
            "workers on the same generation DB share one immutable index"
        );
    }

    #[test]
    fn inserts_and_reads_files() {
        let (_d, mut s) = tmp_store();
        let id = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "src/a.c",
                repo: None,
                lang: "c",
                size: 10,
                mtime: 1,
                hash: "abc",
                is_ascii: true,
                content_pack: "content.bin",
                content_offset: 0,
                content_length: 10,
            })
            .unwrap();
        let files = s.all_files().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, id);
        assert_eq!(files[0].doc_id, 0);
        assert_eq!(files[0].path, "src/a.c");
        assert_eq!(files[0].content_length, 10);
        // Path identity preserves spelling on every platform.
        let second_doc = 1;
        let id2 = s
            .insert_file(&FileInsert {
                doc_id: second_doc,
                path: "SRC/A.C",
                repo: None,
                lang: "c",
                size: 3,
                mtime: 2,
                hash: "def",
                is_ascii: true,
                content_pack: "content.bin",
                content_offset: 10,
                content_length: 3,
            })
            .unwrap();
        assert_ne!(id, id2);
        assert_eq!(s.file_by_path("src/a.c").unwrap().unwrap().path, "src/a.c");
        assert_eq!(s.file_by_path("SRC/A.C").unwrap().unwrap().path, "SRC/A.C");
        // A mixed-case spelling matches two distinct paths: refuse to guess.
        assert!(s.file_by_path("Src/a.c").unwrap().is_none());
    }

    #[test]
    fn refs_report_multi_origin_primary_conflict() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state)
                 VALUES(?1,'ctx-a','covered'),(?1,'ctx-b','covered')",
                params![fid],
            )
            .unwrap();
        let ra = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        let rb = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-a' WHERE id=?1", params![ra])
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-b' WHERE id=?1", params![rb])
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: ra,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
            Resolution {
                ref_id: rb,
                symbol_id: b,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
        ])
        .unwrap();

        let page = s.refs_for_symbol_page(a, 10, 0).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].relation.as_deref(), Some("primary"));
        assert_eq!(page[0].target_symbol_id, Some(a));
        assert_eq!(page[0].target_rank, Some(0));
        assert_eq!(page[0].confidence.as_deref(), Some("heuristic"));
        assert_eq!(page[0].origins, vec!["ctx-a", "ctx-b"]);
        assert!(
            page[0].primary_conflict,
            "two rank-0 primaries must conflict"
        );
        assert!(page[0].primary_is_final);
        assert_eq!(page[0].evidence.len(), 2, "both origins' tuples");
        assert!(page[0]
            .evidence
            .iter()
            .any(|e| { e.origin == "ctx-b" && e.target_symbol_id == b && e.relation == "other" }));

        // An explicit origin must not borrow the other context's primary.
        let only_a = s
            .refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-a"))
            .unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].origins, vec!["ctx-a"]);
        assert_eq!(only_a[0].evidence.len(), 1);
        assert!(!only_a[0].primary_conflict);
        assert_eq!(only_a[0].relation.as_deref(), Some("primary"));
    }

    #[test]
    fn refs_mixed_rank_does_not_borrow_another_targets_confidence() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let b = add_symbol(&mut s, "c::b", "b", "function");
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state)
                 VALUES(?1,'ctx-a','covered'),(?1,'ctx-b','covered')",
                params![fid],
            )
            .unwrap();
        let ra = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        let rb = s
            .insert_ref(
                fid,
                0,
                10,
                1,
                1,
                1,
                11,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-a' WHERE id=?1", params![ra])
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-b' WHERE id=?1", params![rb])
            .unwrap();
        s.apply_resolutions(&[
            Resolution {
                ref_id: ra,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
            Resolution {
                ref_id: rb,
                symbol_id: b,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            },
            Resolution {
                ref_id: rb,
                symbol_id: a,
                rank: 1,
                status: STATUS_RESOLVED,
                candidate_count: Some(2),
                truncated: false,
            },
        ])
        .unwrap();
        // The exact proof belongs to B, not to the retained A candidate.
        s.conn
            .execute(
                "UPDATE ref_targets SET confidence='exact'
                 WHERE ref_id=?1 AND symbol_id=?2",
                params![rb, b],
            )
            .unwrap();

        let page = s.refs_for_symbol_page(a, 10, 0).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].relation.as_deref(), Some("mixed"));
        assert_eq!(page[0].target_rank, None, "rank 0 and rank 1 disagree");
        assert_eq!(page[0].confidence.as_deref(), Some("heuristic"));
        assert!(page[0].primary_conflict);
        assert!(page[0].evidence.iter().any(|e| {
            e.origin == "ctx-b"
                && e.target_symbol_id == b
                && e.rank == 0
                && e.confidence == "exact"
                && e.relation == "other"
        }));

        // In ctx-b, A is only a rank-1 candidate and B is the primary.
        let only_b = s
            .refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-b"))
            .unwrap();
        assert_eq!(only_b.len(), 1);
        assert_eq!(only_b[0].relation.as_deref(), Some("candidate"));
        assert_eq!(only_b[0].target_rank, Some(1));
        assert_eq!(only_b[0].confidence.as_deref(), Some("heuristic"));
        assert_eq!(only_b[0].origins, vec!["ctx-b"]);
    }

    #[test]
    fn refs_keep_lossless_origin_strings_and_alias_evidence() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c::foo", "foo", "function");
        let scip = s
            .upsert_symbol(
                "scip",
                "cxx foo",
                Some("cxx foo"),
                "c",
                "foo",
                "function",
                None,
                None,
                None,
                None,
                false,
                "ctx",
            )
            .unwrap();
        s.insert_symbol_location(l1, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.insert_symbol_location(scip, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state)
                 VALUES(?1,'ctx,a','covered')",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "UPDATE symbol_locations SET origin='ctx,a' WHERE symbol_id=?1",
                params![scip],
            )
            .unwrap();
        let r = s
            .insert_ref(
                fid,
                10,
                13,
                2,
                1,
                2,
                4,
                "foo",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx,a' WHERE id=?1", params![r])
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: r,
            symbol_id: l1,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();

        let page = s.refs_for_symbol_page(scip, 10, 0).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].origins, vec!["ctx,a"], "origin is not comma-split");
        assert_eq!(page[0].relation.as_deref(), Some("primary"));
        assert_eq!(page[0].target_symbol_id, Some(scip));
        assert_eq!(page[0].evidence.len(), 1);
        let e = &page[0].evidence[0];
        assert_eq!(e.origin, "ctx,a");
        assert_eq!(e.raw_target_symbol_id, l1);
        assert_eq!(e.target_symbol_id, scip);
        assert!(e.via_alias);
    }

    #[test]
    fn refs_page_selection_uses_reverse_index() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        // Unrelated dense evidence: a rare requested symbol must not scan it.
        s.conn
            .execute_batch(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<2000)
                 INSERT INTO symbols(scheme,key,lang,name,kind,origin)
                 SELECT 'l1','noise'||x,'c','noise'||x,'function','l1' FROM n;",
            )
            .unwrap();
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<2000)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 100000+x*2, 100001+x*2, 10000+x, 1, 10000+x, 2,
                        'noise'||x, 'function', 'resolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, s.id, 0, 'l1', 'heuristic'
                 FROM refs r JOIN symbols s ON s.scheme='l1' AND s.name=r.name
                 WHERE r.name LIKE 'noise%'",
                [],
            )
            .unwrap();

        let a = add_symbol(&mut s, "c::a", "a", "function");
        let r = s
            .insert_ref(
                fid,
                10,
                11,
                2,
                1,
                2,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: r,
            symbol_id: a,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();

        let postings_plan: Vec<String> = s
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {REFS_POSTINGS_KEYS_SQL}"))
            .unwrap()
            .query_map(params![a, "", 0u32, 0u32, 20i64], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let postings_plan = postings_plan.join("\n");
        assert!(
            postings_plan.contains("ref_occurrence_keys") && postings_plan.contains("PRIMARY KEY"),
            "default-view keyset must seek the ordered postings: {postings_plan}"
        );
        assert!(
            !postings_plan.contains("TEMP B-TREE"),
            "postings seek must not sort the target posting: {postings_plan}"
        );

        let plan: Vec<String> = s
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {REFS_PAGE_KEYS_SQL}"))
            .unwrap()
            .query_map(
                params![
                    a,
                    a,
                    Option::<String>::None,
                    10i64,
                    0i64,
                    Option::<String>::None,
                    Option::<u32>::None,
                    Option::<u32>::None
                ],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let plan = plan.join("\n");
        assert!(
            plan.contains("idx_reftargets_symbol"),
            "occurrence selection must start from the target index: {plan}"
        );
        assert!(
            !plan.contains("SCAN req"),
            "occurrence selection must not scan all ref targets: {plan}"
        );
        let page = reopen_read_only(&s).refs_for_symbol_page(a, 10, 0).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].evidence.len(), 1);

        let expansion_plan: Vec<String> = s
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {REFS_EXPANSION_SQL}"))
            .unwrap()
            .query_map(
                params![fid, 10u32, 11u32, Option::<String>::None, 1025i64],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let expansion_plan = expansion_plan.join("\n");
        assert!(
            expansion_plan.contains("idx_refs_occurrence"),
            "range expansion must use the composite occurrence index: {expansion_plan}"
        );
        assert!(
            !expansion_plan.contains("idx_refs_file"),
            "range expansion must not fall back to a whole-file scan: {expansion_plan}"
        );
    }

    #[test]
    fn rare_alias_postings_match_the_fallback_scan() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c::a", "a", "function");
        s.insert_symbol_location(l1, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();
        let scip = s
            .upsert_symbol(
                "scip",
                "scip|test|a",
                Some("cxx . a.c/ a#"),
                "c",
                "a",
                "function",
                None,
                None,
                None,
                None,
                false,
                "scip:test",
            )
            .unwrap();
        s.insert_symbol_location(scip, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();
        let r = s
            .insert_ref(
                fid,
                10,
                11,
                2,
                1,
                2,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: r,
            symbol_id: l1,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();

        let keys: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(keys, 1, "rare postings stay bounded");

        let via_postings = {
            let ro = reopen_read_only(&s);
            assert!(ro.is_read_only());
            ro.refs_for_symbol_page(l1, 10, 0).unwrap()
        };
        assert_eq!(via_postings.len(), 1);
        assert_eq!(via_postings[0].target_symbol_id, Some(scip));
        assert_eq!(via_postings[0].relation.as_deref(), Some("alias_primary"));
        assert_eq!(via_postings[0].start_byte, 10);
        assert_eq!(via_postings[0].end_byte, 11);
        assert!(via_postings[0]
            .evidence
            .iter()
            .any(|e| e.via_alias && e.target_symbol_id == scip));

        // The mutable store must use its explicit fallback even though the
        // postings marker exists; the two paths must agree on identity and
        // evidence, not just occurrence count.
        assert!(!s.is_read_only());
        let fallback = s.refs_for_symbol_page(l1, 10, 0).unwrap();
        assert_eq!(fallback.len(), via_postings.len());
        let a = &via_postings[0];
        let b = &fallback[0];
        assert_eq!(a.path, b.path);
        assert_eq!(a.start_byte, b.start_byte);
        assert_eq!(a.end_byte, b.end_byte);
        assert_eq!(a.target_symbol_id, b.target_symbol_id);
        assert_eq!(a.relation, b.relation);
        assert_eq!(a.status, b.status);
        assert_eq!(a.evidence.len(), b.evidence.len());
        assert_eq!(a.primary_is_final, b.primary_is_final);
    }

    #[test]
    fn refs_page_evidence_budget_stops_between_occurrences() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<6000)
                 INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic'
                 FROM n",
                [],
            )
            .unwrap();
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<9)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, x*10, x*10+1, x+1, 1, x+1, 2,
                        'a', 'function', 'resolved', 'ctx-a' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, ?1, 0, 'l1', 'heuristic'
                 FROM refs r WHERE r.name='a'",
                params![a],
            )
            .unwrap();
        s.conn
            .execute(
                "WITH t AS (
                   SELECT r.id AS rid, s.id AS sid,
                          ROW_NUMBER() OVER (PARTITION BY r.id ORDER BY s.id) AS rn
                   FROM refs r
                   JOIN symbols s ON s.scheme='scip' AND s.key LIKE 'ev-%'
                   WHERE r.name='a'
                 )
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT rid, sid, 1, 'l1', 'heuristic' FROM t WHERE rn<=511",
                [],
            )
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();

        let page = s.refs_for_symbol_page(a, 10, 0).unwrap();
        assert!(page.budget_reached, "must stop before the 9th occurrence");
        assert_eq!(page.locations.len(), 8);
        assert!(page
            .locations
            .iter()
            .all(|location| location.evidence.len() == 512));
        assert_eq!(
            page.locations
                .iter()
                .map(|location| location.evidence.len())
                .sum::<usize>(),
            4_096
        );
        let last = page.locations.last().unwrap();
        let rest = s
            .refs_for_symbol_page_after(
                a,
                10,
                None,
                &RefOccurrenceCursor {
                    path: last.path.clone(),
                    start_byte: last.start_byte,
                    end_byte: last.end_byte,
                },
            )
            .unwrap();
        assert!(!rest.budget_reached, "the remaining two rows fit");
        assert_eq!(rest.locations.len(), 2);
        let mut ranges: HashSet<(String, u32, u32)> = HashSet::new();
        for location in page.locations.iter().chain(rest.locations.iter()) {
            assert!(ranges.insert((
                location.path.clone(),
                location.start_byte,
                location.end_byte
            )));
        }
        assert_eq!(ranges.len(), 10, "continuation must not lose or repeat");
    }

    #[test]
    fn refs_page_row_budget_defers_dense_untargeted_occurrences() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        s.conn
            .execute(
                "WITH RECURSIVE occ(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM occ WHERE x<9),
                 origin(y) AS (SELECT 0 UNION ALL SELECT y+1 FROM origin WHERE y<1023)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, x*100, x*100+1, x+1, 1, x+1, 2,
                        'a', 'function', 'resolved', 'o'||y
                 FROM occ, origin",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?1, 0, 'l1', 'heuristic'
                 FROM refs WHERE file_id=?2 AND origin='o0'",
                params![a, fid],
            )
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();

        let page = s.refs_for_symbol_page(a, 100, 0).unwrap();
        assert!(page.budget_reached);
        assert!(page
            .budget_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("ref-row")));
        assert_eq!(
            page.locations.len(),
            8,
            "1024 rows each, 8192-row page budget"
        );
        assert_eq!(page.ref_rows_scanned, 8_192);
        assert_eq!(page.target_rows_scanned, 8);
        assert_eq!(page.evidence_tuples_scanned, 8);
        assert!(page
            .locations
            .iter()
            .all(|location| location.evidence.len() == 1));

        let last = page.locations.last().unwrap();
        let rest = s
            .refs_for_symbol_page_after(
                a,
                100,
                None,
                &RefOccurrenceCursor {
                    path: last.path.clone(),
                    start_byte: last.start_byte,
                    end_byte: last.end_byte,
                },
            )
            .unwrap();
        assert!(!rest.budget_reached);
        assert_eq!(rest.locations.len(), 2);
        let mut ranges = HashSet::new();
        for location in page.locations.iter().chain(rest.locations.iter()) {
            assert!(ranges.insert((
                location.path.clone(),
                location.start_byte,
                location.end_byte
            )));
        }
        assert_eq!(ranges.len(), 10, "continuation must cover every occurrence");
    }

    #[test]
    fn refs_defer_occurrence_that_would_be_partial_only_by_page_remainder() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<5000)
                 INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 SELECT 'scip','ev-'||x,NULL,'c','ev'||x,'function','scip:test','heuristic'
                 FROM n",
                [],
            )
            .unwrap();
        // Seven full occurrences (512 tuples), one 500-tuple occurrence:
        // 4084 tuples, leaving 12 of the 4096 page budget. The ninth
        // occurrence needs 20 and must be deferred, not published partial.
        let counts = [512, 512, 512, 512, 512, 512, 512, 500, 20];
        for (index, count) in counts.iter().enumerate() {
            let start = (index as u32) * 10;
            let rid = s
                .insert_ref(
                    fid,
                    start,
                    start + 1,
                    index as u32 + 1,
                    1,
                    index as u32 + 1,
                    2,
                    "a",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.conn
                .execute(
                    "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                     VALUES(?1,?2,0,'l1','heuristic')",
                    params![rid, a],
                )
                .unwrap();
            if *count > 1 {
                s.conn
                    .execute(
                        "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                         SELECT ?1, id, 1, 'l1', 'heuristic' FROM symbols
                         WHERE scheme='scip' AND key LIKE 'ev-%' ORDER BY id LIMIT ?2",
                        params![rid, count - 1],
                    )
                    .unwrap();
            }
            s.conn
                .execute(
                    "INSERT INTO ref_occurrence_keys(
                         symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
                     VALUES(?1,?2,'a.c',?3,?4,?5,1,?5,2)",
                    params![a, fid, start, start + 1, index as u32 + 1],
                )
                .unwrap();
        }
        s.set_meta("ref_occurrence_keys", "1").unwrap();

        let page = s.refs_for_symbol_page(a, 20, 0).unwrap();
        assert_eq!(page.locations.len(), 8, "ninth occurrence is deferred");
        assert!(page.budget_reached);
        assert!(page
            .budget_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("evidence")));
        assert!(
            page.locations
                .iter()
                .all(|location| !location.evidence_partial),
            "no occurrence may be permanently partial at the page boundary"
        );
        assert_eq!(
            page.locations
                .iter()
                .map(|location| location.evidence.len())
                .sum::<usize>(),
            4_084
        );

        let last = page.locations.last().unwrap();
        let rest = s
            .refs_for_symbol_page_after(
                a,
                20,
                None,
                &RefOccurrenceCursor {
                    path: last.path.clone(),
                    start_byte: last.start_byte,
                    end_byte: last.end_byte,
                },
            )
            .unwrap();
        assert!(!rest.budget_reached);
        assert_eq!(rest.locations.len(), 1);
        assert_eq!(rest.locations[0].evidence.len(), 20);
        assert!(!rest.locations[0].evidence_partial);
    }

    #[test]
    fn explicit_origin_postings_match_fallback_for_multi_origin_alias_and_empty_origin() {
        let (_d, mut s) = tmp_store();
        let fa = add_file_with_doc(&mut s, "a.c", 0);
        let fb = add_file_with_doc(&mut s, "b.c", 1);
        let l1 = add_symbol(&mut s, "c::foo", "foo", "function");
        let scip = s
            .upsert_symbol(
                "scip",
                "scip|foo",
                Some("cxx foo"),
                "c",
                "foo",
                "function",
                None,
                None,
                None,
                None,
                false,
                "ctx-scip",
            )
            .unwrap();
        // Bidirectional unique alias by exact location overlap.
        s.insert_symbol_location(l1, fa, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.insert_symbol_location(scip, fa, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.conn
            .execute(
                "UPDATE symbol_locations SET origin='A' WHERE symbol_id=?1",
                params![scip],
            )
            .unwrap();
        // fc/fb visibility: A covers both; B covers only a.c (b.c L1 fallback
        // is visible to B); empty covers both with no refs of its own (empty
        // result); unknown origin sees exactly all L1 refs.
        s.set_coverage(fa, "A", "covered").unwrap();
        s.set_coverage(fa, "B", "covered").unwrap();
        s.set_coverage(fb, "A", "covered").unwrap();
        s.set_coverage(fa, "empty", "covered").unwrap();
        s.set_coverage(fb, "empty", "covered").unwrap();
        let add_ref =
            |s: &mut Store, file: i64, start: u32, origin: &str, targets: &[(i64, i64)]| -> i64 {
                let rid = s
                    .insert_ref(
                        file,
                        start,
                        start + 1,
                        start / 10 + 1,
                        1,
                        start / 10 + 1,
                        2,
                        "foo",
                        "function",
                        None,
                        STATUS_RESOLVED,
                    )
                    .unwrap();
                s.conn
                    .execute(
                        "UPDATE refs SET origin=?1 WHERE id=?2",
                        params![origin, rid],
                    )
                    .unwrap();
                for (sym, rank) in targets {
                    s.conn
                        .execute(
                            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                         VALUES(?1,?2,?3,?4,'heuristic')",
                            params![rid, sym, rank, origin],
                        )
                        .unwrap();
                }
                rid
            };
        add_ref(&mut s, fa, 10, "A", &[(l1, 0)]);
        add_ref(&mut s, fa, 10, "B", &[(l1, 0)]);
        // Alias-only occurrence: target is only the SCIP alias id.
        add_ref(&mut s, fa, 20, "A", &[(scip, 0)]);
        // Same occurrence linked to both identities (rank 0 + alias rank 1).
        add_ref(&mut s, fa, 30, "A", &[(l1, 0), (scip, 1)]);
        // Uncovered-by-B L1 fallback; hidden from A/default because a.c/b.c
        // have coverage rows.
        add_ref(&mut s, fb, 40, "l1", &[(l1, 0)]);

        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(
            s.get_meta("ref_origin_occurrence_keys").unwrap().as_deref(),
            Some("1")
        );
        let origin_rows: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM ref_origin_occurrence_keys", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(origin_rows > 0);
        let ro = reopen_read_only(&s);
        assert!(ro.is_read_only());

        let origins: [Option<&str>; 6] = [
            None,
            Some("A"),
            Some("B"),
            Some("empty"),
            Some("l1"),
            Some("missing-origin"),
        ];
        let mut counts = Vec::new();
        for origin in origins {
            let ro_page = ro
                .refs_for_symbol_page_with_origin(l1, 10, 0, origin)
                .unwrap();
            let fb_page = s
                .refs_for_symbol_page_with_origin(l1, 10, 0, origin)
                .unwrap();
            assert_same_ref_locations(&ro_page.locations, &fb_page.locations);
            counts.push(ro_page.locations.len());
            assert_eq!(
                ro_page.budget_reached, fb_page.budget_reached,
                "origin {origin:?} budget flag must match fallback"
            );
            assert_eq!(
                ro_page.budget_reason, fb_page.budget_reason,
                "origin {origin:?} budget reason must match fallback"
            );

            // Keyset traversal from page 0 must agree item-by-item with the
            // fallback on every page for every origin filter.
            let page_len = 2usize;
            let mut cursor: Option<RefOccurrenceCursor> = None;
            let mut total = 0usize;
            for _ in 0..10 {
                let ro_next = match &cursor {
                    Some(c) => ro
                        .refs_for_symbol_page_after(l1, page_len, origin, c)
                        .unwrap(),
                    None => ro
                        .refs_for_symbol_page_with_origin(l1, page_len, 0, origin)
                        .unwrap(),
                };
                let fb_next = match &cursor {
                    Some(c) => s
                        .refs_for_symbol_page_after(l1, page_len, origin, c)
                        .unwrap(),
                    None => s
                        .refs_for_symbol_page_with_origin(l1, page_len, 0, origin)
                        .unwrap(),
                };
                assert_same_ref_locations(&ro_next.locations, &fb_next.locations);
                if ro_next.locations.is_empty() {
                    break;
                }
                total += ro_next.locations.len();
                let last = ro_next.locations.last().unwrap();
                cursor = Some(RefOccurrenceCursor {
                    path: last.path.clone(),
                    start_byte: last.start_byte,
                    end_byte: last.end_byte,
                });
            }
            assert_eq!(
                total,
                ro_page.locations.len(),
                "origin {origin:?} keyset traversal count must equal single page"
            );
        }
        assert_eq!(
            counts,
            vec![3, 3, 2, 0, 1, 1],
            "default, A, B, empty, l1 and unknown-origin exact counts"
        );

        // Explicit A includes the alias-only and both-identity occurrences.
        let a_page = ro
            .refs_for_symbol_page_with_origin(l1, 10, 0, Some("A"))
            .unwrap();
        let alias_only = a_page
            .locations
            .iter()
            .find(|l| l.start_byte == 20)
            .expect("alias-only occurrence");
        assert_eq!(alias_only.target_symbol_id, Some(scip));
        assert_eq!(alias_only.relation.as_deref(), Some("alias_primary"));
        assert!(
            a_page
                .locations
                .iter()
                .any(|l| l.evidence.iter().any(|e| e.via_alias)),
            "origin A should canonicalize at least one L1 target through its navigable SCIP alias"
        );
        let combo = a_page
            .locations
            .iter()
            .find(|l| l.start_byte == 30)
            .expect("both-identity occurrence");
        assert_eq!(combo.evidence.len(), 2);
        // Explicit B sees its own a.c occurrence + uncovered L1 fallback only.
        let b_page = ro
            .refs_for_symbol_page_with_origin(l1, 10, 0, Some("B"))
            .unwrap();
        assert_eq!(
            b_page
                .locations
                .iter()
                .map(|l| (l.path.as_str(), l.start_byte, l.origins.clone()))
                .collect::<Vec<_>>(),
            vec![
                ("a.c", 10, vec!["B".to_string()]),
                ("b.c", 40, vec!["l1".to_string()]),
            ]
        );
        // Empty origin is a real known-origin empty result (postings, not
        // fallback): no occurrence survives despite L1 refs elsewhere.
        assert!(ro
            .refs_for_symbol_page_with_origin(l1, 10, 0, Some("empty"))
            .unwrap()
            .is_empty());
        // Default view merges A/B same-position refs through its own postings.
        let default_page = ro.refs_for_symbol_page(l1, 10, 0).unwrap();
        let same = default_page
            .locations
            .iter()
            .find(|l| l.start_byte == 10)
            .unwrap();
        assert_eq!(same.origins, vec!["A".to_string(), "B".to_string()]);
    }

    #[test]
    fn explicit_origin_postings_deep_keyset_is_bounded_and_alias_complete_over_10k_refs() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c::foo", "foo", "function");
        let scip = s
            .upsert_symbol(
                "scip",
                "scip|foo",
                Some("cxx foo"),
                "c",
                "foo",
                "function",
                None,
                None,
                None,
                None,
                false,
                "ctx-scip",
            )
            .unwrap();
        s.insert_symbol_location(l1, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.insert_symbol_location(scip, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.set_coverage(fid, "ctx-a", "covered").unwrap();
        s.set_coverage(fid, "ctx-b", "covered").unwrap();
        const COUNT: u32 = 10_250;
        s.conn
            .execute_batch(&format!(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<{COUNT}-1)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT {fid}, x*4, x*4+1, x+1, 1, x+1, 2,
                        'foo', 'function', 'resolved', 'ctx-a' FROM n;
                 -- Every 7th occurrence carries both identities; every 3rd
                 -- carries only the alias identity; the rest target L1.
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, {l1}, 0, 'ctx-a', 'heuristic'
                 FROM refs r
                 WHERE r.file_id={fid} AND r.origin='ctx-a'
                   AND (((r.start_byte/4) % 7 = 0) OR ((r.start_byte/4) % 3 != 0));
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, {scip},
                        CASE WHEN (r.start_byte/4) % 7 = 0 THEN 1 ELSE 0 END,
                        'ctx-a', 'heuristic'
                 FROM refs r
                 WHERE r.file_id={fid} AND r.origin='ctx-a'
                   AND (((r.start_byte/4) % 7 = 0) OR ((r.start_byte/4) % 3 = 0));
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 VALUES({fid}, 900000, 900001, 999999, 1, 999999, 2,
                        'foo', 'function', 'resolved', 'ctx-b');
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, {l1}, 0, 'ctx-b', 'heuristic'
                 FROM refs WHERE origin='ctx-b';"
            ))
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        let ro = reopen_read_only(&s);
        assert_eq!(
            ro.get_meta("ref_origin_occurrence_keys")
                .unwrap()
                .as_deref(),
            Some("1")
        );
        let origin_rows: i64 = ro
            .conn()
            .query_row("SELECT COUNT(*) FROM ref_origin_occurrence_keys", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(origin_rows > i64::from(COUNT));

        // Query plan gates cover both the first (after=None) and deep cursor
        // variants; both must seek the ordered origin postings PK without a
        // TEMP B-TREE or full postings scan.
        for (path, start, end, limit) in [
            ("", 0u32, 0u32, 21i64),
            ("a.c", 40_000u32, 40_001u32, 101i64),
        ] {
            let plan = ro
                .conn()
                .prepare(&format!(
                    "EXPLAIN QUERY PLAN {REFS_ORIGIN_POSTINGS_KEYS_SQL}"
                ))
                .unwrap()
                .query_map(params!["ctx-a", l1, path, start, end, limit], |r| {
                    r.get::<_, String>(3)
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n");
            assert!(
                plan.contains("ref_origin_occurrence_keys") && plan.contains("PRIMARY KEY"),
                "origin postings seek must use the ordered PK: {plan}"
            );
            assert!(
                !plan.contains("TEMP B-TREE"),
                "origin postings seek must not sort: {plan}"
            );
            assert!(
                !plan.contains("SCAN ref_origin_occurrence_keys"),
                "origin postings must not full-scan the table: {plan}"
            );
        }

        // Deep cursor page after occurrence #10000: only one page worth of
        // evidence is materialized, not the 10k prefix.
        let deep_cursor = RefOccurrenceCursor {
            path: "a.c".into(),
            start_byte: 40_000,
            end_byte: 40_001,
        };
        let deep_ro = ro
            .refs_for_symbol_page_after(l1, 100, Some("ctx-a"), &deep_cursor)
            .unwrap();
        let deep_fb = s
            .refs_for_symbol_page_after(l1, 100, Some("ctx-a"), &deep_cursor)
            .unwrap();
        assert_eq!(deep_ro.locations.len(), 100);
        assert_eq!(deep_ro.locations[0].start_byte, 10_001 * 4);
        assert_eq!(deep_ro.locations[99].start_byte, 10_100 * 4);
        assert_eq!(
            deep_ro.ref_rows_scanned, 100,
            "deep cursor page must only expand its 100 occurrences"
        );
        assert!(
            deep_ro.target_rows_scanned >= 100 && deep_ro.target_rows_scanned <= 200,
            "target lookups stay page-bounded: {}",
            deep_ro.target_rows_scanned
        );
        assert_eq!(deep_ro.evidence_tuples_scanned, deep_ro.target_rows_scanned);
        assert_same_ref_locations(&deep_ro.locations, &deep_fb.locations);
        let alias_only = deep_ro
            .locations
            .iter()
            .find(|l| l.start_byte == 10_002 * 4)
            .expect("alias-only occurrence in deep page");
        assert_eq!(alias_only.target_symbol_id, Some(scip));
        assert_eq!(alias_only.relation.as_deref(), Some("alias_primary"));

        // Deep offset page also materializes only the returned page, not the
        // discarded prefix; exact rows match the fallback query.
        let off_ro = ro
            .refs_for_symbol_page_with_origin(l1, 100, 10_000, Some("ctx-a"))
            .unwrap();
        let off_fb = s
            .refs_for_symbol_page_with_origin(l1, 100, 10_000, Some("ctx-a"))
            .unwrap();
        assert_eq!(off_ro.locations.len(), 100);
        assert_eq!(off_ro.locations[0].start_byte, 10_000 * 4);
        assert_eq!(off_ro.ref_rows_scanned, 100);
        assert_eq!(off_ro.target_rows_scanned, deep_ro.target_rows_scanned);
        assert_same_ref_locations(&off_ro.locations, &off_fb.locations);

        // Full cursor traversal of >10k mixed L1/alias occurrences: no loss,
        // no duplicate, and every page remains bounded.
        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        let mut page = ro
            .refs_for_symbol_page_with_origin(l1, 500, 0, Some("ctx-a"))
            .unwrap();
        let mut pages = 0usize;
        loop {
            pages += 1;
            assert!(
                !page.budget_reached,
                "clean page must not hit page evidence budget"
            );
            assert!(
                page.ref_rows_scanned <= 500,
                "page {} scanned {} ref rows",
                pages,
                page.ref_rows_scanned
            );
            assert!(page.target_rows_scanned <= 1_000);
            for loc in &page.locations {
                assert!(
                    seen.insert((loc.start_byte, loc.end_byte)),
                    "duplicate occurrence {}..{}",
                    loc.start_byte,
                    loc.end_byte
                );
            }
            if page.locations.len() < 500 {
                break;
            }
            let last = page.locations.last().unwrap();
            let cursor = RefOccurrenceCursor {
                path: last.path.clone(),
                start_byte: last.start_byte,
                end_byte: last.end_byte,
            };
            page = ro
                .refs_for_symbol_page_after(l1, 500, Some("ctx-a"), &cursor)
                .unwrap();
            assert!(pages <= 30, "cursor traversal must terminate");
        }
        assert_eq!(pages, 21, "10250 occurrences / 500 per page");
        assert_eq!(seen.len(), COUNT as usize);
        // Origin B has a single independent occurrence and must not leak A.
        let b_page = ro
            .refs_for_symbol_page_with_origin(l1, 10, 0, Some("ctx-b"))
            .unwrap();
        assert_eq!(b_page.locations.len(), 1);
        assert_eq!(b_page.locations[0].start_byte, 900_000);
    }

    #[test]
    fn legacy_snapshot_without_origin_postings_falls_back_and_rebuild_clears_stale_keys() {
        let (_d, mut s) = tmp_store();
        let fa = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let r1 = s
            .insert_ref(
                fa,
                10,
                11,
                2,
                1,
                2,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='l1' WHERE id=?1", params![r1])
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,0,'l1','heuristic')",
                params![r1, a],
            )
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        let ro = reopen_read_only(&s);
        assert_eq!(
            ro.refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-a"))
                .unwrap()
                .len(),
            1
        );
        drop(ro);

        // Mutable stores always use the fallback and see coverage/ref changes
        // immediately, never stale materialized origin postings.
        s.set_coverage(fa, "ctx-a", "covered").unwrap();
        assert!(s
            .refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-a"))
            .unwrap()
            .is_empty());
        let r2 = s
            .insert_ref(
                fa,
                20,
                21,
                3,
                1,
                3,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.conn
            .execute("UPDATE refs SET origin='ctx-a' WHERE id=?1", params![r2])
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,0,'ctx-a','heuristic')",
                params![r2, a],
            )
            .unwrap();
        let mutable_page = s
            .refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-a"))
            .unwrap();
        assert_eq!(mutable_page.len(), 1);
        assert_eq!(mutable_page[0].start_byte, 20);
        // Rebuild refreshes the snapshot keysets for subsequent read-only open.
        s.rebuild_ref_occurrence_keys().unwrap();
        let ro2 = reopen_read_only(&s);
        let fresh = ro2
            .refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-a"))
            .unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].start_byte, 20);
        drop(ro2);

        // Old format-22 snapshot without the origin marker/table: explicit
        // origin falls back to the exact bounded SQL (default postings marker
        // alone does not authorize the origin table).
        s.conn
            .execute(
                "DELETE FROM meta WHERE key='ref_origin_occurrence_keys'",
                [],
            )
            .unwrap();
        s.conn
            .execute("DROP TABLE ref_origin_occurrence_keys", [])
            .unwrap();
        let legacy = reopen_read_only(&s);
        let legacy_page = legacy
            .refs_for_symbol_page_with_origin(a, 10, 0, Some("ctx-a"))
            .unwrap();
        assert_same_ref_locations(&legacy_page.locations, &fresh.locations);
        assert_eq!(legacy.refs_for_symbol_page(a, 10, 0).unwrap().len(), 1);
    }

    #[test]
    fn mutable_store_never_serves_stale_postings() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let first = s
            .insert_ref(
                fid,
                10,
                11,
                2,
                1,
                2,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: first,
            symbol_id: a,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(
            s.get_meta("ref_occurrence_keys").unwrap().as_deref(),
            Some("1")
        );
        {
            let ro = reopen_read_only(&s);
            assert_eq!(ro.refs_for_symbol_page(a, 10, 0).unwrap().len(), 1);
        }

        // A post-rebuild insertion must be visible through the mutable store's
        // fallback; stale postings would still contain only one occurrence.
        let second = s
            .insert_ref(
                fid,
                20,
                21,
                3,
                1,
                3,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: second,
            symbol_id: a,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        let page = s.refs_for_symbol_page(a, 10, 0).unwrap();
        assert_eq!(page.len(), 2, "mutable path must not use stale postings");

        // Coverage changes after materialization must hide L1 references
        // immediately, without a rebuild being required for correctness.
        s.set_coverage(fid, "scip:test", "covered").unwrap();
        assert!(
            s.refs_for_symbol_page(a, 10, 0).unwrap().is_empty(),
            "mutable path must apply current coverage, not stale postings"
        );
    }

    #[test]
    fn covered_hidden_refs_use_empty_postings_without_fallback() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<2000)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, x*2, x*2+1, x+1, 1, x+1, 2, 'a', 'function', 'resolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id, ?2, 0, 'l1', 'heuristic' FROM refs WHERE file_id=?1",
                params![fid, a],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO document_coverage(file_id,origin,state) VALUES(?1,'ctx-a','covered')",
                params![fid],
            )
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(
            s.get_meta("ref_occurrence_keys").unwrap().as_deref(),
            Some("1")
        );
        let visible: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(visible, 0, "L1 refs are hidden in a covered document");
        let ro = reopen_read_only(&s);
        assert!(
            ro.refs_for_symbol_page(a, 10, 0).unwrap().is_empty(),
            "empty postings must be served by the immutable snapshot path"
        );
        assert!(s.refs_for_symbol_page(a, 10, 0).unwrap().is_empty());
    }

    #[test]
    fn refs_bound_dense_untargeted_origins() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        let r = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "a",
                "function",
                None,
                STATUS_RESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id: r,
            symbol_id: a,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        // Same range, no targets: these used to be collected without a limit.
        s.conn
            .execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<2000)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, 0, 1, 1, 1, 1, 2, 'x', 'function', 'unresolved', 'l1' FROM n",
                params![fid],
            )
            .unwrap();

        let page = s.refs_for_symbol_page(a, 10, 0).unwrap();
        assert_eq!(page.len(), 1);
        let occurrence = &page[0];
        assert!(occurrence.evidence_partial);
        assert!(!occurrence.primary_is_final);
        assert!(occurrence
            .partial_reason
            .as_deref()
            .is_some_and(|r| r.contains("ref-row budget")));
        assert_eq!(occurrence.origins, vec!["l1"]);
        assert_eq!(occurrence.untargeted_origins, vec!["l1"]);
        assert_eq!(occurrence.target_symbol_id, Some(a));
        assert_eq!(occurrence.evidence.len(), 1);
    }

    #[test]
    fn refs_paging_is_stable_over_merged_occurrences() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let a = add_symbol(&mut s, "c::a", "a", "function");
        for i in 0..3u32 {
            let r = s
                .insert_ref(
                    fid,
                    10 + i * 10,
                    11 + i * 10,
                    2 + i,
                    1,
                    2 + i,
                    2,
                    "a",
                    "function",
                    None,
                    STATUS_RESOLVED,
                )
                .unwrap();
            s.apply_resolutions(&[Resolution {
                ref_id: r,
                symbol_id: a,
                rank: 0,
                status: STATUS_RESOLVED,
                candidate_count: Some(1),
                truncated: false,
            }])
            .unwrap();
        }
        let mut seen = Vec::new();
        for offset in 0..3 {
            let page = s.refs_for_symbol_page(a, 1, offset as usize).unwrap();
            assert_eq!(page.len(), 1);
            seen.push((page[0].start_byte, page[0].line));
        }
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 3, "pages do not duplicate an occurrence");
    }

    #[test]
    fn symbol_upsert_merges_by_scheme_key() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "content.bin",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        let a = s
            .upsert_symbol(
                "l1",
                "c::f",
                None,
                "c",
                "f",
                "function",
                None,
                Some("int f()"),
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        let b = s
            .upsert_symbol(
                "l1",
                "c::f",
                None,
                "c",
                "f",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        assert_eq!(a, b);
        s.insert_symbol_location(a, fid, 0, 5, 1, 1, 1, 6, "definition")
            .unwrap();
        let rows = s.symbols_by_name().unwrap();
        assert_eq!(rows["f"].len(), 1);
    }

    #[test]
    fn upsert_linkage_never_overwrites_scip_symbols() {
        let (_d, mut s) = tmp_store();
        // A SCIP row is inserted through the same upsert path here to prove
        // the guard: only L1 updates flip internal_linkage.
        s.upsert_symbol_with_linkage(
            "scip",
            "cxx . a.c/ f#",
            Some("cxx . a.c/ f#"),
            "c",
            "f",
            "function",
            None,
            None,
            None,
            None,
            false,
            false,
            "scip",
        )
        .unwrap();
        s.upsert_symbol_with_linkage(
            "scip",
            "cxx . a.c/ f#",
            Some("cxx . a.c/ f#"),
            "c",
            "f",
            "function",
            None,
            None,
            None,
            None,
            false,
            true,
            "scip",
        )
        .unwrap();
        let v: i64 = s
            .conn
            .query_row(
                "SELECT internal_linkage FROM symbols WHERE scheme='scip' AND key='cxx . a.c/ f#'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, 0, "SCIP linkage must not be overwritten by an upsert");

        // L1 rows do update it.
        s.upsert_symbol_with_linkage(
            "l1",
            "c::g",
            None,
            "c",
            "g",
            "function",
            None,
            None,
            None,
            None,
            false,
            true,
            "tree-sitter",
        )
        .unwrap();
        let v: i64 = s
            .conn
            .query_row(
                "SELECT internal_linkage FROM symbols WHERE scheme='l1' AND key='c::g'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, 1);
    }

    #[test]
    fn external_target_keeps_a_nullable_location() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        // An external symbol has no local location.
        let ext = s
            .upsert_symbol(
                "scip",
                "cxx ext#",
                Some("cxx ext#"),
                "c",
                "ext",
                "class",
                None,
                None,
                None,
                None,
                false,
                "scip",
            )
            .unwrap();
        let ref_id = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "ext",
                "reference",
                None,
                STATUS_UNRESOLVED,
            )
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id,
            symbol_id: ext,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        let x = s.xref_at(fid, 1, 1).unwrap();
        assert_eq!(x.targets.len(), 1);
        assert_eq!(x.targets[0].name, "ext");
        assert_eq!(x.targets[0].scheme, "scip");
        assert_eq!(x.targets[0].raw_symbol, "cxx ext#");
        assert!(
            x.targets[0].location.is_none(),
            "external target must keep location=None"
        );
    }

    #[test]
    fn external_placeholder_materializes_without_splitting_identity() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let placeholder = s.upsert_external_symbol("ctx-a", "cxx ext#").unwrap();
        let facts = xref_scip::ScipDocumentFacts {
            path: "a.c".into(),
            encoding: xref_scip::Encoding::Utf8,
            encoding_defaulted: false,
            occurrences: vec![xref_scip::ScipOccurrenceFacts {
                symbol_key: "cxx ext#".into(),
                raw_symbol: "cxx ext#".into(),
                start_byte: 0,
                end_byte: 3,
                line: 1,
                col: 1,
                end_line: 1,
                end_col: 4,
                role: xref_scip::OccurrenceRole::Definition,
            }],
            symbols: vec![xref_scip::ScipSymbolFacts {
                key: "cxx ext#".into(),
                raw_symbol: "cxx ext#".into(),
                name: "ext".into(),
                kind: "class".into(),
                container: None,
                document: None,
            }],
            relationships: vec![],
        };
        s.apply_scip_document(fid, "ctx-b", "exact", &facts)
            .unwrap();
        let (id, name, kind) = s
            .conn()
            .query_row(
                "SELECT id, name, kind FROM symbols WHERE scheme='scip' AND key='cxx ext#'",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(id, placeholder);
        assert_eq!(name, "ext");
        assert_eq!(kind, "class");
        let locations: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1 AND file_id=?2",
                params![placeholder, fid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(locations, 1);
    }

    #[test]
    fn unresolved_without_targets_keeps_its_status() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        s.insert_ref(
            fid,
            0,
            1,
            1,
            1,
            1,
            2,
            "missing",
            "reference",
            None,
            STATUS_UNRESOLVED,
        )
        .unwrap();
        let x = s.xref_at(fid, 1, 1).unwrap();
        assert_eq!(x.status, STATUS_UNRESOLVED);
        assert!(x.targets.is_empty());
    }

    #[test]
    fn resolved_without_targets_is_not_reported_as_resolved() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        let ref_id = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "orphan",
                "reference",
                None,
                STATUS_UNRESOLVED,
            )
            .unwrap();
        // Corrupt state: resolved but no ref_targets rows.
        s.conn()
            .execute(
                "UPDATE refs SET resolution_status='resolved' WHERE id=?1",
                params![ref_id],
            )
            .unwrap();
        let x = s.xref_at(fid, 1, 1).unwrap();
        assert_ne!(x.status, STATUS_RESOLVED);
        assert!(x.targets.is_empty());
    }

    #[test]
    fn scip_document_replaces_refs_but_keeps_l1_locations() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        // L1 definition in this file, and a L1 reference to it.
        let l1 = s
            .upsert_symbol(
                "l1",
                "c|a.c||function|foo",
                None,
                "c",
                "foo",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(l1, fid, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        s.insert_ref(
            fid,
            100,
            103,
            5,
            1,
            5,
            4,
            "foo",
            "call",
            None,
            STATUS_UNRESOLVED,
        )
        .unwrap();

        let occ = |role, start, end| xref_scip::ScipOccurrenceFacts {
            symbol_key: "scip|a.c|local 7".into(),
            raw_symbol: "local 7".into(),
            start_byte: start,
            end_byte: end,
            line: 1,
            col: 1,
            end_line: 1,
            end_col: 4,
            role,
        };
        let facts = xref_scip::ScipDocumentFacts {
            path: "a.c".into(),
            encoding: xref_scip::Encoding::Utf8,
            encoding_defaulted: false,
            occurrences: vec![
                occ(xref_scip::OccurrenceRole::Definition, 0, 3),
                // Same span, different role: both are kept.
                occ(xref_scip::OccurrenceRole::Declaration, 0, 3),
                occ(xref_scip::OccurrenceRole::Reference, 100, 103),
                // Same span and symbol twice: stored once.
                occ(xref_scip::OccurrenceRole::Reference, 100, 103),
            ],
            symbols: vec![xref_scip::ScipSymbolFacts {
                key: "scip|a.c|local 7".into(),
                raw_symbol: "local 7".into(),
                name: "local 7".into(),
                kind: "local".into(),
                container: None,
                document: Some("a.c".into()),
            }],
            relationships: vec![],
        };
        s.apply_scip_document(fid, "scip:test", "heuristic", &facts)
            .unwrap();

        // L1 location survives (other files may still reference it).
        let kept: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
                params![l1],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, 1);
        // L1 and L2 refs coexist; coverage-aware queries choose the view.
        let mut counts: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = s
                .conn()
                .prepare("SELECT origin, COUNT(*) FROM refs WHERE file_id=?1 GROUP BY origin")
                .unwrap();
            let rows = stmt
                .query_map(params![fid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .unwrap();
            for row in rows {
                let (origin, n) = row.unwrap();
                counts.insert(origin, n);
            }
        }
        assert_eq!(counts.get("l1"), Some(&1));
        assert_eq!(counts.get("scip:test"), Some(&1));
        let status: String = s
            .conn()
            .query_row(
                "SELECT resolution_status FROM refs WHERE file_id=?1 AND origin='scip:test'",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "resolved");
        // Raw symbol is preserved next to the internal key.
        let (key, raw): (String, String) = s
            .conn()
            .query_row(
                "SELECT key, raw_symbol FROM symbols WHERE scheme='scip'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(key, "scip|a.c|local 7");
        assert_eq!(raw, "local 7");
        assert_eq!(
            s.coverage_summary().unwrap(),
            vec![("scip:test".to_string(), "covered".to_string(), 1)]
        );

        // Re-importing the same document is idempotent: no growth.
        let l2_before: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations WHERE file_id=?1 AND symbol_id IN
                 (SELECT id FROM symbols WHERE scheme='scip')",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        // Same span with two roles yields two locations.
        assert_eq!(l2_before, 2);
        s.apply_scip_document(fid, "scip:test", "heuristic", &facts)
            .unwrap();
        let l2_after: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations WHERE file_id=?1 AND symbol_id IN
                 (SELECT id FROM symbols WHERE scheme='scip')",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            l2_after, l2_before,
            "re-import must not duplicate locations"
        );
        let scip_refs: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM refs WHERE file_id=?1 AND origin='scip:test'",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(scip_refs, 1, "re-import must not duplicate L2 refs");
        let l1_refs: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM refs WHERE file_id=?1 AND origin='l1'",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(l1_refs, 1, "re-import must preserve independent L1 refs");
    }

    #[test]
    fn deleting_a_symbol_nulls_enclosing_and_keeps_the_reference() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "gen-1",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        let sym = s
            .upsert_symbol(
                "l1",
                "c|a.c||function|f",
                None,
                "c",
                "f",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        let ref_id = s
            .insert_ref(
                fid,
                0,
                1,
                1,
                1,
                1,
                2,
                "v",
                "reference",
                None,
                STATUS_UNRESOLVED,
            )
            .unwrap();
        s.conn()
            .execute(
                "UPDATE refs SET enclosing_symbol_id=?2 WHERE id=?1",
                params![ref_id, sym],
            )
            .unwrap();

        // Deleting the referenced symbol must SET NULL, not fail or delete.
        s.conn()
            .execute("DELETE FROM symbols WHERE id=?1", params![sym])
            .unwrap();
        let (enclosing, refs): (Option<i64>, i64) = s
            .conn()
            .query_row(
                "SELECT enclosing_symbol_id, (SELECT COUNT(*) FROM refs WHERE id=?1)
                 FROM refs WHERE id=?1",
                params![ref_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(refs, 1, "the reference row must survive");
        assert_eq!(enclosing, None, "enclosing must be cleared");
        // The index that makes the FK cheap exists.
        let idx: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type='index' AND name='idx_refs_enclosing'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1);
    }

    #[test]
    fn schema_pragmas_and_indexes() {
        let (_d, s) = tmp_store();
        let page: i64 = s
            .conn()
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap();
        assert_eq!(page, 8192);
        // No query uses refs.name; the index must stay removed.
        let n: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type='index' AND name='idx_refs_name'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn xref_follows_reference_to_definition() {
        let (_d, mut s) = tmp_store();
        let fid = s
            .insert_file(&FileInsert {
                doc_id: 0,
                path: "a.c",
                repo: None,
                lang: "c",
                size: 1,
                mtime: 1,
                hash: "h",
                is_ascii: true,
                content_pack: "content.bin",
                content_offset: 0,
                content_length: 1,
            })
            .unwrap();
        let sym = s
            .upsert_symbol(
                "l1",
                "c::f",
                None,
                "c",
                "f",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(sym, fid, 20, 25, 3, 5, 3, 6, "definition")
            .unwrap();
        let ref_id = s
            .insert_ref(fid, 100, 101, 10, 2, 10, 3, "f", "call", None, "unresolved")
            .unwrap();
        s.apply_resolutions(&[Resolution {
            ref_id,
            symbol_id: sym,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
        let x = s.xref_at(fid, 10, 2).unwrap();
        assert_eq!(x.status, STATUS_RESOLVED);
        assert_eq!(x.targets.len(), 1);
        assert_eq!(x.targets[0].name, "f");
        assert!(x.via_ref);
        assert_eq!(s.refs_for_symbol(sym).unwrap().len(), 1);
        assert!(s.unresolved_refs().unwrap().is_empty());
    }

    #[test]
    fn union_kind_compatibility_group() {
        for incompatible in ["function", "variable", "field"] {
            assert!(
                !kinds_compatible("union", incompatible),
                "union vs {incompatible}"
            );
            assert!(
                !kinds_compatible(incompatible, "union"),
                "{incompatible} vs union"
            );
        }
        for compatible in ["struct", "class", "type_alias", "union"] {
            assert!(
                kinds_compatible("union", compatible),
                "union vs {compatible}"
            );
            assert!(
                kinds_compatible(compatible, "union"),
                "{compatible} vs union"
            );
        }
        // Unknown kinds keep the existing conservative behavior.
        assert!(kinds_compatible("symbol", "function"));
    }

    #[test]
    fn alias_exact_overlap_checks_union_kind_group() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let l1 = add_symbol(&mut s, "c|a.c||union|U", "U", "union");
        let scip = s
            .upsert_symbol(
                "scip",
                "scip|U",
                None,
                "c",
                "U",
                "function",
                None,
                None,
                None,
                None,
                false,
                "scip:test",
            )
            .unwrap();
        s.insert_symbol_location(l1, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();
        s.insert_symbol_location(scip, fid, 0, 1, 1, 1, 1, 2, "definition")
            .unwrap();
        assert_eq!(
            s.alias_of(l1).unwrap(),
            None,
            "union vs function exact overlap must not alias"
        );
        assert_eq!(
            s.alias_of(scip).unwrap(),
            None,
            "function vs union exact overlap must not alias"
        );

        s.conn
            .execute(
                "UPDATE symbols SET kind='struct' WHERE id=?1",
                params![scip],
            )
            .unwrap();
        assert_eq!(
            s.alias_of(l1).unwrap(),
            Some(scip),
            "union and struct in the type group may alias"
        );
        assert_eq!(s.alias_of(scip).unwrap(), Some(l1));
    }

    #[test]
    fn one_hop_relationship_query_is_sql_limited_indexed_and_ordered() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let source = add_symbol(&mut s, "c::source", "source", "function");
        let target = add_symbol(&mut s, "c::target", "target", "function");
        for index in 0..120 {
            s.conn
                .execute(
                    "INSERT INTO symbol_relationships(
                        origin, source_symbol_id, target_symbol_id,
                        source_raw_symbol, target_raw_symbol, source_file_id,
                        is_reference, is_implementation, is_type_definition, is_definition
                     ) VALUES('A', ?1, ?2, 'source', ?3, ?4, 0, 0, 0, 0)",
                    params![source, target, format!("target_{index:03}"), fid],
                )
                .unwrap();
        }

        let (outgoing, truncated) = s
            .relationships_one_hop_for_symbol(source, RelationshipDirection::Outgoing, None, 5)
            .unwrap();
        assert_eq!(outgoing.len(), 5);
        assert!(truncated);
        assert!(outgoing
            .windows(2)
            .all(|pair| pair[0].relationship_id < pair[1].relationship_id));
        assert_eq!(outgoing[0].origin, "A");
        assert_eq!(outgoing[0].source_symbol, "source");
        assert_eq!(outgoing[0].source_file.as_deref(), Some("a.c"));
        assert_eq!(outgoing[0].source_file_id, Some(fid));
        assert!(!outgoing[0].is_reference && !outgoing[0].is_implementation);
        assert!(!outgoing[0].is_type_definition && !outgoing[0].is_definition);
        assert!(outgoing.iter().all(|edge| edge.source_file_id == Some(fid)));

        let (incoming, incoming_truncated) = s
            .relationships_one_hop_for_symbol(
                target,
                RelationshipDirection::Incoming,
                Some("A"),
                10,
            )
            .unwrap();
        assert_eq!(incoming.len(), 10);
        assert!(incoming_truncated);
        assert!(incoming
            .windows(2)
            .all(|pair| pair[0].relationship_id < pair[1].relationship_id));
        let (filtered, filtered_truncated) = s
            .relationships_one_hop_for_symbol(
                source,
                RelationshipDirection::Outgoing,
                Some("missing-origin"),
                5,
            )
            .unwrap();
        assert!(filtered.is_empty());
        assert!(!filtered_truncated);

        let outgoing_plan: String = s
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {RELATIONSHIP_ONE_HOP_OUTGOING_SQL}"
            ))
            .unwrap()
            .query_map(params![source, 6i64], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(
            outgoing_plan.contains("idx_relationships_source"),
            "one-hop outgoing must seek source index: {outgoing_plan}"
        );
        assert!(
            !outgoing_plan.contains("SCAN r") && !outgoing_plan.contains("TEMP B-TREE"),
            "one-hop outgoing must not scan/sort all edges: {outgoing_plan}"
        );
        let incoming_plan: String = s
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {RELATIONSHIP_ONE_HOP_INCOMING_SQL}"
            ))
            .unwrap()
            .query_map(params![target, 6i64], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(
            incoming_plan.contains("idx_relationships_target"),
            "one-hop incoming must seek target index: {incoming_plan}"
        );
        assert!(
            !incoming_plan.contains("SCAN r") && !incoming_plan.contains("TEMP B-TREE"),
            "one-hop incoming must not scan/sort all edges: {incoming_plan}"
        );
        let origin_plan: String = s
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {RELATIONSHIP_ONE_HOP_OUTGOING_ORIGIN_SQL}"
            ))
            .unwrap()
            .query_map(params![source, "A", 6i64], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(
            origin_plan.contains("idx_relationships_source_origin")
                && !origin_plan.contains("SCAN r")
                && !origin_plan.contains("TEMP B-TREE"),
            "origin-filtered one-hop outgoing must seek the composite index: {origin_plan}"
        );
        let incoming_origin_plan: String = s
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {RELATIONSHIP_ONE_HOP_INCOMING_ORIGIN_SQL}"
            ))
            .unwrap()
            .query_map(params![target, "A", 6i64], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(
            incoming_origin_plan.contains("idx_relationships_target_origin")
                && !incoming_origin_plan.contains("SCAN r")
                && !incoming_origin_plan.contains("TEMP B-TREE"),
            "origin-filtered one-hop incoming must seek the composite index: {incoming_origin_plan}"
        );
    }

    #[test]
    fn one_hop_origin_filter_work_is_bounded_under_endpoint_fanout() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let source = add_symbol(&mut s, "c::source", "source", "function");
        let target = add_symbol(&mut s, "c::target", "target", "function");
        fn insert_fanout(
            conn: &Connection,
            origin: &str,
            source: i64,
            target: i64,
            fid: i64,
            start: usize,
            count: usize,
        ) {
            let mut stmt = conn
                .prepare(
                    "INSERT INTO symbol_relationships(
                        origin, source_symbol_id, target_symbol_id,
                        source_raw_symbol, target_raw_symbol, source_file_id,
                        is_reference, is_implementation, is_type_definition, is_definition
                     ) VALUES(?1, ?2, ?3, 'source', ?4, ?5, 0, 0, 0, 0)",
                )
                .unwrap();
            for index in start..start + count {
                stmt.execute(params![
                    origin,
                    source,
                    target,
                    format!("target_{index:06}"),
                    fid
                ])
                .unwrap();
            }
        }
        fn vm_steps(
            conn: &Connection,
            sql: &str,
            symbol_id: i64,
            origin: &str,
            limit: i64,
        ) -> (usize, i32) {
            let mut stmt = conn.prepare(sql).unwrap();
            let rows = stmt
                .query_map(params![symbol_id, origin, limit], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let steps = stmt.get_status(rusqlite::StatementStatus::VmStep);
            (rows.len(), steps)
        }

        s.conn.execute_batch("BEGIN").unwrap();
        insert_fanout(&s.conn, "A", source, target, fid, 0, 100);
        s.conn
            .execute(
                "INSERT INTO symbol_relationships(
                    origin, source_symbol_id, target_symbol_id,
                    source_raw_symbol, target_raw_symbol, source_file_id,
                    is_reference, is_implementation, is_type_definition, is_definition
                 ) VALUES('B', ?1, ?2, 'source', 'target_B', ?3, 0, 0, 0, 0)",
                params![source, target, fid],
            )
            .unwrap();
        s.conn.execute_batch("COMMIT").unwrap();

        let measure = |label: &str| {
            let mut result = Vec::new();
            for (direction, sql, symbol_id) in [
                ("outgoing", RELATIONSHIP_ONE_HOP_OUTGOING_ORIGIN_SQL, source),
                ("incoming", RELATIONSHIP_ONE_HOP_INCOMING_ORIGIN_SQL, target),
            ] {
                let (rows, steps) = vm_steps(&s.conn, sql, symbol_id, "B", 6);
                assert_eq!(rows, 1, "{label} {direction} origin B row");
                let (missing_rows, missing_steps) =
                    vm_steps(&s.conn, sql, symbol_id, "missing-origin", 6);
                assert_eq!(missing_rows, 0, "{label} {direction} missing origin");
                result.push((direction, steps, missing_steps));
            }
            result
        };

        let small = measure("fanout=100");
        s.conn.execute_batch("BEGIN").unwrap();
        insert_fanout(&s.conn, "A", source, target, fid, 100, 99_900);
        s.conn.execute_batch("COMMIT").unwrap();
        let large = measure("fanout=100000");

        for ((direction, small_steps, small_missing), (_, large_steps, large_missing)) in
            small.iter().zip(large.iter())
        {
            let (small_steps, small_missing, large_steps, large_missing) =
                (*small_steps, *small_missing, *large_steps, *large_missing);
            assert!(
                large_steps <= small_steps + 100 && large_steps < 2_000,
                "{direction} origin B VM steps must not grow with endpoint fan-out: \
                 small={small_steps}, large={large_steps}"
            );
            assert!(
                large_missing <= small_missing + 100 && large_missing < 2_000,
                "{direction} missing origin VM steps must not grow with endpoint fan-out: \
                 small={small_missing}, large={large_missing}"
            );
        }
    }

    #[test]
    fn one_hop_origin_query_fails_closed_without_composite_index() {
        let (_d, mut s) = tmp_store();
        let fid = add_file(&mut s, "a.c");
        let source = add_symbol(&mut s, "c::source", "source", "function");
        let target = add_symbol(&mut s, "c::target", "target", "function");
        s.conn
            .execute(
                "INSERT INTO symbol_relationships(
                    origin, source_symbol_id, target_symbol_id,
                    source_raw_symbol, target_raw_symbol, source_file_id,
                    is_reference, is_implementation, is_type_definition, is_definition
                 ) VALUES('A', ?1, ?2, 'source', 'target', ?3, 0, 0, 0, 0)",
                params![source, target, fid],
            )
            .unwrap();
        s.conn
            .execute_batch(
                "DROP INDEX idx_relationships_source_origin;
                 DROP INDEX idx_relationships_target_origin;",
            )
            .unwrap();

        let outgoing = s
            .relationships_one_hop_for_symbol(source, RelationshipDirection::Outgoing, Some("A"), 5)
            .unwrap_err()
            .to_string();
        assert!(
            outgoing.contains("idx_relationships_source_origin")
                && outgoing.contains("fresh index")
                && outgoing.contains("re-import SCIP"),
            "{outgoing}"
        );
        let incoming = s
            .relationships_one_hop_for_symbol(target, RelationshipDirection::Incoming, Some("A"), 5)
            .unwrap_err()
            .to_string();
        assert!(
            incoming.contains("idx_relationships_target_origin")
                && incoming.contains("fresh index")
                && incoming.contains("re-import SCIP"),
            "{incoming}"
        );
        // The unfiltered path does not need the origin composite indexes.
        let (all, _) = s
            .relationships_one_hop_for_symbol(source, RelationshipDirection::Outgoing, None, 5)
            .unwrap();
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn exact_path_postings_plans_use_path_constrained_primary_key_seeks() {
        fn explain(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map(params, |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n")
        }
        let (_d, s) = tmp_store();
        let cases = [
            (
                "default first",
                REFS_EXACT_PATH_POSTINGS_KEYS_SQL,
                explain(
                    &s.conn,
                    REFS_EXACT_PATH_POSTINGS_KEYS_SQL,
                    params![1i64, "src/a.c", 20i64],
                ),
                "ref_occurrence_keys",
            ),
            (
                "default after",
                REFS_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL,
                explain(
                    &s.conn,
                    REFS_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL,
                    params![1i64, "src/a.c", 10u32, 11u32, 20i64],
                ),
                "ref_occurrence_keys",
            ),
            (
                "origin first",
                REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_SQL,
                explain(
                    &s.conn,
                    REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_SQL,
                    params!["ctx-a", 1i64, "src/a.c", 20i64],
                ),
                "ref_origin_occurrence_keys",
            ),
            (
                "origin after",
                REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL,
                explain(
                    &s.conn,
                    REFS_ORIGIN_EXACT_PATH_POSTINGS_KEYS_AFTER_SQL,
                    params!["ctx-a", 1i64, "src/a.c", 10u32, 11u32, 20i64],
                ),
                "ref_origin_occurrence_keys",
            ),
        ];
        for (label, _sql, plan, table) in cases {
            assert!(
                plan.contains(&format!("SEARCH {table} USING PRIMARY KEY")),
                "{label}: exact-path seek must use the postings PK: {plan}"
            );
            assert!(
                plan.contains("path=?"),
                "{label}: path equality must be part of the PK seek: {plan}"
            );
            assert!(
                !plan.contains("SCAN"),
                "{label}: exact-path seek must not scan the posting table: {plan}"
            );
            assert!(
                !plan.to_ascii_uppercase().contains("TEMP B-TREE"),
                "{label}: exact-path seek must not sort: {plan}"
            );
        }
    }

    fn seed_posting_temp_store_fixture(s: &mut Store) -> (i64, i64) {
        let fa = add_file_with_doc(s, "src/a.c", 0);
        let fb = add_file_with_doc(s, "src/b.c", 1);
        let target = add_symbol(s, "l1::temp_target", "temp_target", "function");
        s.set_coverage(fa, "ctx-a", "covered").unwrap();
        s.set_coverage(fa, "ctx-b", "covered").unwrap();
        let refs = [
            (fa, 2u32, 3u32, "ctx-a", Some(target)),
            (fa, 4, 5, "ctx-b", None),
            (fb, 6, 7, "l1", Some(target)),
        ];
        for (index, (file_id, start, end, origin, target_id)) in refs.into_iter().enumerate() {
            let rid = s
                .insert_ref(
                    file_id,
                    start,
                    end,
                    index as u32 + 1,
                    1,
                    index as u32 + 1,
                    2,
                    "temp_target",
                    "function",
                    None,
                    if target_id.is_some() {
                        STATUS_RESOLVED
                    } else {
                        "unresolved"
                    },
                )
                .unwrap();
            s.conn
                .execute(
                    "UPDATE refs SET origin=?1 WHERE id=?2",
                    params![origin, rid],
                )
                .unwrap();
            if let Some(symbol_id) = target_id {
                s.apply_resolutions(&[Resolution {
                    ref_id: rid,
                    symbol_id,
                    rank: 0,
                    status: STATUS_RESOLVED,
                    candidate_count: Some(1),
                    truncated: false,
                }])
                .unwrap();
            }
        }
        (fa, target)
    }

    fn posting_snapshot(s: &Store) -> (Vec<String>, Vec<String>, i64, i64) {
        let collect = |sql: &str| -> Vec<String> {
            let mut stmt = s.conn.prepare(sql).unwrap();
            stmt.query_map([], |row| {
                Ok((0..row.as_ref().column_count())
                    .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                    .collect::<Vec<_>>()
                    .join("|"))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        let default_rows = collect(
            "SELECT symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
             FROM ref_occurrence_keys ORDER BY symbol_id,path,start_byte,end_byte",
        );
        let origin_rows = collect(
            "SELECT origin,symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
             FROM ref_origin_occurrence_keys
             ORDER BY origin,symbol_id,path,start_byte,end_byte",
        );
        let markers = s
            .conn
            .query_row(
                "SELECT
                   (SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys' AND value='1'),
                   (SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys' AND value='1')",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .unwrap();
        (default_rows, origin_rows, markers.0, markers.1)
    }

    #[test]
    fn posting_rebuild_file_temp_store_restores_caller_pragma_and_commits() {
        let (_dir, mut s) = tmp_store();
        seed_posting_temp_store_fixture(&mut s);
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let mut expected_snapshot = None;
        for original in [0i32, 1, 2] {
            set_temp_store_exact(&s.conn, original, "test setup").unwrap();
            // Success proves the production method observed FILE (1) after its
            // pre-transaction pragma check and still restored the caller value.
            s.rebuild_ref_occurrence_keys().unwrap();
            assert_eq!(
                query_temp_store(&s.conn).unwrap(),
                original,
                "caller temp_store must be restored after success"
            );
            let snapshot = posting_snapshot(&s);
            assert_eq!(snapshot.2, 1);
            assert_eq!(snapshot.3, 1);
            assert!(!snapshot.0.is_empty());
            assert!(!snapshot.1.is_empty());
            if let Some(expected) = &expected_snapshot {
                assert_eq!(&snapshot, expected);
            } else {
                expected_snapshot = Some(snapshot);
            }
        }
    }

    #[test]
    fn posting_rebuild_failure_restores_temp_store_and_rolls_back_partial_writes() {
        // Fresh staged-like DB: no prior posting rows or meta markers.
        let (_dir, mut s) = tmp_store();
        seed_posting_temp_store_fixture(&mut s);
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        crate::store::arm_test_posting_rebuild_failpoint("after_stmt1");
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("injected posting rebuild failure"),
            "{message}"
        );
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let snapshot = posting_snapshot(&s);
        assert!(snapshot.0.is_empty());
        assert!(snapshot.1.is_empty());
        assert_eq!((snapshot.2, snapshot.3), (0, 0));

        // Same connection is fully reusable after the failed transaction.
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let good = posting_snapshot(&s);
        assert!(!good.0.is_empty());
        assert_eq!((good.2, good.3), (1, 1));

        // A later failure after stmt2 preserves the previous committed
        // postings/markers atomically and still restores caller pragma.
        crate::store::arm_test_posting_rebuild_failpoint("after_stmt2");
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        assert!(format!("{err:#}").contains("injected posting rebuild failure"));
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        assert_eq!(posting_snapshot(&s), good);
    }

    #[test]
    fn posting_rebuild_propagates_sqlite_error_with_explicit_stage_and_rolls_back() {
        let (_dir, mut s) = tmp_store();
        seed_posting_temp_store_fixture(&mut s);
        s.conn
            .execute_batch(
                "CREATE TRIGGER fail_origin_posting_insert
                 BEFORE INSERT ON ref_origin_occurrence_keys
                 BEGIN
                   SELECT RAISE(FAIL, 'injected origin posting write failure');
                 END;",
            )
            .unwrap();
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("build origin posting cache (stmt2)"),
            "SQLite failure must carry the posting stage context: {message}"
        );
        assert!(
            message.contains("injected origin posting write failure"),
            "underlying SQLite error/message must be preserved: {message}"
        );
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let rolled_back = posting_snapshot(&s);
        assert!(rolled_back.0.is_empty());
        assert!(rolled_back.1.is_empty());
        assert_eq!((rolled_back.2, rolled_back.3), (0, 0));

        s.conn
            .execute_batch("DROP TRIGGER fail_origin_posting_insert")
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let committed = posting_snapshot(&s);
        assert!(!committed.0.is_empty());
        assert!(!committed.1.is_empty());
        assert_eq!((committed.2, committed.3), (1, 1));
    }

    fn caller_temp_schema_fixture(s: &Store) {
        s.conn
            .execute_batch(
                "CREATE TEMP TABLE caller_state(x TEXT);
                 INSERT INTO caller_state VALUES('keep me');
                 CREATE TEMP VIEW caller_view AS SELECT x FROM caller_state;
                 CREATE TEMP TRIGGER caller_trg BEFORE INSERT ON caller_state
                 BEGIN
                   SELECT RAISE(ABORT, 'keep caller trigger');
                 END;",
            )
            .unwrap();
    }

    #[test]
    fn posting_rebuild_refuses_to_discard_caller_temp_schema() {
        let (_dir, mut s) = tmp_store();
        seed_posting_temp_store_fixture(&mut s);
        s.rebuild_ref_occurrence_keys().unwrap();
        let committed = posting_snapshot(&s);
        for original in [0i32, 2] {
            set_temp_store_exact(&s.conn, original, "test setup").unwrap();
            caller_temp_schema_fixture(&s);
            let before = temp_schema_objects(&s.conn).unwrap();
            assert!(before.iter().any(|(_, name)| name == "caller_state"));
            assert!(before.iter().any(|(_, name)| name == "caller_view"));
            assert!(before.iter().any(|(_, name)| name == "caller_trg"));

            let err = s.rebuild_ref_occurrence_keys().unwrap_err();
            let message = format!("{err:#}");
            assert!(
                message.contains("refusing to change PRAGMA temp_store"),
                "{message}"
            );
            assert!(message.contains("caller_state"), "{message}");
            assert_eq!(query_temp_store(&s.conn).unwrap(), original);
            assert_eq!(temp_schema_objects(&s.conn).unwrap(), before);
            let kept: String = s
                .conn
                .query_row("SELECT x FROM temp.caller_state", [], |r| r.get(0))
                .unwrap();
            assert_eq!(kept, "keep me");
            assert_eq!(posting_snapshot(&s), committed);
            s.conn
                .execute_batch(
                    "DROP TRIGGER temp.caller_trg;
                     DROP VIEW temp.caller_view;
                     DROP TABLE temp.caller_state;",
                )
                .unwrap();
        }
        // Once caller TEMP objects are gone, the same connection can rebuild.
        set_temp_store_exact(&s.conn, 2, "test setup").unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        assert_eq!(posting_snapshot(&s), committed);
    }

    #[test]
    fn posting_rebuild_preserves_caller_temp_schema_when_already_file() {
        let (_dir, mut s) = tmp_store();
        seed_posting_temp_store_fixture(&mut s);
        set_temp_store_exact(&s.conn, 1, "test setup").unwrap();
        caller_temp_schema_fixture(&s);
        let before = temp_schema_objects(&s.conn).unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(query_temp_store(&s.conn).unwrap(), 1);
        assert_eq!(temp_schema_objects(&s.conn).unwrap(), before);
        let kept: String = s
            .conn
            .query_row("SELECT x FROM temp.caller_state", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, "keep me");
        let snapshot = posting_snapshot(&s);
        assert!(!snapshot.0.is_empty());
        assert_eq!((snapshot.2, snapshot.3), (1, 1));
    }

    #[test]
    fn posting_rebuild_only_discards_known_empty_internal_temp_scratch() {
        let (_dir, mut s) = tmp_store();
        seed_posting_temp_store_fixture(&mut s);
        // Empty internal scratch left behind by resolver helpers is allowed;
        // switching temp_store clears it without caller state loss.
        s.conn
            .execute_batch(
                "CREATE TEMP TABLE enclosing_plan(
                   r INTEGER PRIMARY KEY, s INTEGER NOT NULL);
                 CREATE TEMP TABLE merge_plan(
                   decl INTEGER PRIMARY KEY, def INTEGER NOT NULL);",
            )
            .unwrap();
        s.rebuild_ref_occurrence_keys().unwrap();
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let committed = posting_snapshot(&s);
        assert_eq!((committed.2, committed.3), (1, 1));
        assert!(temp_schema_objects(&s.conn).unwrap().is_empty());

        // Non-empty internal scratch is not discardable: refuse without
        // touching pragma, TEMP data, schema, or persistent postings.
        s.conn
            .execute_batch(
                "CREATE TEMP TABLE enclosing_plan(
                   r INTEGER PRIMARY KEY, s INTEGER NOT NULL);
                 INSERT INTO enclosing_plan VALUES(1, 2);",
            )
            .unwrap();
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        assert!(
            format!("{err:#}").contains("is not empty (1 rows)"),
            "{err:#}"
        );
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let rows: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM temp.enclosing_plan", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(posting_snapshot(&s), committed);

        // A caller table merely sharing an internal scratch name but with a
        // different schema is also refused (not treated as discardable).
        s.conn
            .execute_batch(
                "DROP TABLE temp.enclosing_plan;
                 CREATE TEMP TABLE merge_plan(wrong TEXT);
                 INSERT INTO merge_plan VALUES('caller data');",
            )
            .unwrap();
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        assert!(
            format!("{err:#}").contains("does not match the exact internal scratch schema"),
            "{err:#}"
        );
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        let kept: String = s
            .conn
            .query_row("SELECT wrong FROM temp.merge_plan", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, "caller data");
        assert_eq!(posting_snapshot(&s), committed);

        // Same table name and same column names, but different types/defaults
        // and empty: still NOT internal scratch; must be refused/preserved.
        s.conn
            .execute_batch(
                "DROP TABLE temp.merge_plan;
                 CREATE TEMP TABLE enclosing_plan(
                   r TEXT, s TEXT DEFAULT 'caller-owned schema');",
            )
            .unwrap();
        let before = temp_schema_objects(&s.conn).unwrap();
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("does not match the exact internal scratch schema"),
            "{message}"
        );
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        assert_eq!(temp_schema_objects(&s.conn).unwrap(), before);
        let stored_sql: String = s
            .conn
            .query_row(
                "SELECT sql FROM temp.sqlite_master WHERE type='table' AND name='enclosing_plan'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            stored_sql.contains("caller-owned schema"),
            "caller TEMP table definition must be preserved: {stored_sql}"
        );
        assert_eq!(posting_snapshot(&s), committed);

        // Same columns/types/PK/NOT NULL but an extra CHECK constraint must
        // also be rejected by the exact DDL/constraint guard.
        s.conn
            .execute_batch(
                "DROP TABLE temp.enclosing_plan;
                 CREATE TEMP TABLE enclosing_plan(
                   r INTEGER PRIMARY KEY,
                   s INTEGER NOT NULL CHECK(length(s) > 0));",
            )
            .unwrap();
        let before = temp_schema_objects(&s.conn).unwrap();
        let err = s.rebuild_ref_occurrence_keys().unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("definition/constraints do not exactly match"),
            "{message}"
        );
        assert_eq!(query_temp_store(&s.conn).unwrap(), 2);
        assert_eq!(temp_schema_objects(&s.conn).unwrap(), before);
        assert_eq!(posting_snapshot(&s), committed);
    }
}
