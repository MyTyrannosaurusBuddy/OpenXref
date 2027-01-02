//! Fixed-snapshot symbol-name prefix Top-K candidate identity query (#102).
//!
//! This module is library-only. The public entry point is the pinned
//! [`crate::search::Searcher::symbol_name_prefix_top_k`] method; the low-level
//! SQLite helper stays `pub(crate)` so external callers cannot mix metadata or
//! bypass the snapshot pin check.
//!
//! The query reuses the existing `idx_symbols_name` SQLite index and a
//! case-sensitive UTF-8 byte range predicate (`name >= prefix AND name <
//! upper`) with `ORDER BY name ASC, id ASC LIMIT K + 1`. It never uses `LIKE`
//! (whose default collation is case-insensitive and whose `%`/`_` are
//! wildcards), performs no sort/full-table scan, and does not change
//! [`crate::pipeline::INDEX_FORMAT`].
//!
//! The low-level SQLite helper is crate-private; external callers must use
//! the pinned [`crate::search::Searcher::symbol_name_prefix_top_k`] entry:
//!
//! ```compile_fail
//! use xref_index::symbol_prefix::query_symbol_name_prefix_top_k;
//! ```

use rusqlite::{params, Connection};
use thiserror::Error;

/// Default K for symbol-name prefix Top-K candidate queries.
pub const DEFAULT_SYMBOL_PREFIX_LIMIT: usize = 20;
/// Hard cap for symbol-name prefix Top-K candidate queries.
pub const MAX_SYMBOL_PREFIX_LIMIT: usize = 100;
/// Maximum accepted UTF-8 byte length for a literal symbol-name prefix.
pub const MAX_SYMBOL_PREFIX_BYTES: usize = 4096;

/// One symbol identity candidate from a fixed snapshot.
///
/// Only identity fields stored in the snapshot's `symbols` table are exposed:
/// no location/path is joined or fabricated, and candidates are not filtered
/// by whether they have a navigable location. `container` is `None` when the
/// stored value is SQL NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolPrefixEntry {
    pub symbol_id: i64,
    pub name: String,
    pub scheme: String,
    pub kind: String,
    pub lang: String,
    pub container: Option<String>,
}

/// Typed errors for the library symbol-name prefix Top-K query.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SymbolPrefixQueryError {
    #[error(
        "symbol prefix query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("symbol prefix limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid symbol name prefix: {message}")]
    InvalidPrefix { message: String },
    #[error("symbol prefix query storage error: {message}")]
    Storage { message: String },
}

/// Work counters for one bounded prefix query. `candidate_rows_accessed` is
/// independently capped at `limit + 1` (K entries plus one truncation
/// lookahead); `sqlite_vm_steps` is the measured SQLite VM step count for the
/// executed bounded query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SymbolPrefixTopKWork {
    pub algorithm: &'static str,
    pub candidate_rows_accessed: usize,
    pub entries_returned: usize,
    pub sqlite_vm_steps: usize,
}

/// Result of the pinned symbol-name prefix Top-K query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolPrefixTopKPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Echoed literal UTF-8 byte prefix.
    pub prefix: String,
    pub limit: usize,
    /// Candidates ordered by `name` UTF-8 bytes ascending, then stable
    /// `symbols.id` ascending; equal-name identities are never merged.
    pub entries: Vec<SymbolPrefixEntry>,
    /// True iff at least one additional matching identity exists beyond K
    /// (decided by the K+1 lookahead row).
    pub truncated: bool,
    pub work: SymbolPrefixTopKWork,
}

const SYMBOL_PREFIX_ALGORITHM: &str = "sqlite_symbols_name_range_index";

/// Main bounded index-range query. Existing `idx_symbols_name` supplies both
/// the range seek and `ORDER BY name, id` order (SQLite index entries for a
/// rowid table are already ordered by name then rowid id), so the query plan
/// is `SEARCH symbols USING INDEX idx_symbols_name` without a full scan or
/// temporary sort B-tree.
pub(crate) const SYMBOL_PREFIX_RANGE_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name >= ?1 AND name < ?2
ORDER BY name ASC, id ASC
LIMIT ?3";

/// Fallback for the only case with no finite valid-UTF-8 upper bound: a
/// prefix consisting only of `char::MAX` (U+10FFFF) scalar values. Every
/// valid UTF-8 string `>= prefix` then starts with `prefix`, so the lower
/// index range plus `LIMIT K+1` remains exact and bounded.
pub(crate) const SYMBOL_PREFIX_OPEN_UPPER_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name >= ?1
ORDER BY name ASC, id ASC
LIMIT ?2";

fn storage_error(error: rusqlite::Error) -> SymbolPrefixQueryError {
    SymbolPrefixQueryError::Storage {
        message: error.to_string(),
    }
}

pub(crate) fn validate_symbol_prefix_limit(limit: usize) -> Result<(), SymbolPrefixQueryError> {
    if !(1..=MAX_SYMBOL_PREFIX_LIMIT).contains(&limit) {
        return Err(SymbolPrefixQueryError::InvalidLimit {
            limit,
            max: MAX_SYMBOL_PREFIX_LIMIT,
        });
    }
    Ok(())
}

/// Literal prefix validation: non-empty, <= 4096 UTF-8 bytes, no NUL. There is
/// no trimming or Unicode normalization, and `%`, `_`, `*` are ordinary
/// characters (only the byte range predicate is used).
pub(crate) fn validate_symbol_prefix(prefix: &str) -> Result<(), SymbolPrefixQueryError> {
    if prefix.is_empty() {
        return Err(SymbolPrefixQueryError::InvalidPrefix {
            message: "symbol name prefix must not be empty".to_string(),
        });
    }
    if prefix.len() > MAX_SYMBOL_PREFIX_BYTES {
        return Err(SymbolPrefixQueryError::InvalidPrefix {
            message: format!("symbol name prefix exceeds {MAX_SYMBOL_PREFIX_BYTES} bytes"),
        });
    }
    if prefix.contains('\0') {
        return Err(SymbolPrefixQueryError::InvalidPrefix {
            message: "symbol name prefix must not contain NUL".to_string(),
        });
    }
    Ok(())
}

/// Smallest valid UTF-8 string strictly greater than every string that starts
/// with `prefix`, or `None` when no such finite string exists (the prefix is
/// composed solely of `char::MAX`, where `name >= prefix` is already exact).
///
/// UTF-8 preserves Unicode scalar order, so this is the same as incrementing
/// the last scalar (skipping the surrogate gap) and truncating after it; if
/// the last scalar is already U+10FFFF, carry to the previous scalar.
pub(crate) fn symbol_prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next = (last as u32).saturating_add(1);
        while next <= 0x10_FFFF {
            if let Some(ch) = char::from_u32(next) {
                let mut upper = String::with_capacity(prefix.len() + 1);
                upper.extend(chars.iter());
                upper.push(ch);
                return Some(upper);
            }
            next += 1;
        }
    }
    None
}

/// Crate-internal low-level query used by the pinned public `Searcher` entry
/// and module work-count tests. Returns candidates in deterministic
/// `(name bytes asc, id asc)` order with an independent K+1 access cap.
pub(crate) fn query_symbol_name_prefix_top_k(
    conn: &Connection,
    prefix: &str,
    limit: usize,
) -> Result<(Vec<SymbolPrefixEntry>, bool, SymbolPrefixTopKWork), SymbolPrefixQueryError> {
    validate_symbol_prefix_limit(limit)?;
    validate_symbol_prefix(prefix)?;
    let max_candidate_rows = limit.saturating_add(1);
    let upper = symbol_prefix_upper_bound(prefix);
    let sql = if upper.is_some() {
        SYMBOL_PREFIX_RANGE_SQL
    } else {
        SYMBOL_PREFIX_OPEN_UPPER_SQL
    };
    let mut stmt = conn.prepare(sql).map_err(storage_error)?;
    let mut entries = Vec::with_capacity(limit);
    let mut truncated = false;
    let mut candidate_rows_accessed = 0usize;
    {
        let mut rows = if let Some(upper_bound) = upper.as_deref() {
            stmt.query(params![prefix, upper_bound, max_candidate_rows as i64])
                .map_err(storage_error)?
        } else {
            stmt.query(params![prefix, max_candidate_rows as i64])
                .map_err(storage_error)?
        };
        loop {
            // Independent hard access cap: stop before fetching/reading any
            // row after K+1, regardless of row parse success.
            if candidate_rows_accessed == max_candidate_rows {
                break;
            }
            let Some(row) = rows.next().map_err(storage_error)? else {
                break;
            };
            candidate_rows_accessed += 1;
            if entries.len() == limit {
                // The K+1th matching identity exists: lookahead only.
                truncated = true;
                break;
            }
            let symbol_id: i64 = row.get(0).map_err(storage_error)?;
            let name: String = row.get(1).map_err(storage_error)?;
            let scheme: String = row.get(2).map_err(storage_error)?;
            let kind: String = row.get(3).map_err(storage_error)?;
            let lang: String = row.get(4).map_err(storage_error)?;
            let container: Option<String> = row.get(5).map_err(storage_error)?;
            debug_assert!(
                name.starts_with(prefix),
                "range predicate returned a nonmatching symbol name {name:?} for {prefix:?}"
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
    let sqlite_vm_steps = stmt.get_status(rusqlite::StatementStatus::VmStep).max(0) as usize;
    let work = SymbolPrefixTopKWork {
        algorithm: SYMBOL_PREFIX_ALGORITHM,
        candidate_rows_accessed,
        entries_returned: entries.len(),
        sqlite_vm_steps,
    };
    Ok((entries, truncated, work))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    type SymbolPrefixRow<'a> = (
        i64,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        Option<&'a str>,
    );

    fn build_store(rows: &[SymbolPrefixRow<'_>]) -> Store {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.keep().join("symbol-prefix-test.sqlite");
        let store = Store::create(&path).unwrap();
        store.conn().execute_batch("BEGIN").unwrap();
        {
            let mut stmt = store
                .conn()
                .prepare(
                    "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                     VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, 'l1', 'exact')",
                )
                .unwrap();
            for (id, scheme, key, lang, name, kind, container) in rows {
                stmt.execute(params![id, scheme, key, lang, name, kind, container,])
                    .unwrap();
            }
        }
        store.conn().execute_batch("COMMIT").unwrap();
        store
    }

    fn plan_details(conn: &Connection, sql: &str, prefix: &str, upper: Option<&str>) -> String {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&explain).unwrap();
        let mut details = Vec::new();
        match upper {
            Some(upper) => {
                let rows = stmt
                    .query_map(params![prefix, upper, 21i64], |row| row.get::<_, String>(3))
                    .unwrap();
                for row in rows {
                    details.push(row.unwrap());
                }
            }
            None => {
                let rows = stmt
                    .query_map(params![prefix, 21i64], |row| row.get::<_, String>(3))
                    .unwrap();
                for row in rows {
                    details.push(row.unwrap());
                }
            }
        }
        details.join("; ")
    }

    #[test]
    fn upper_bound_handles_ascii_unicode_surrogates_and_max_scalar_carry() {
        assert_eq!(symbol_prefix_upper_bound("abc").as_deref(), Some("abd"));
        assert_eq!(symbol_prefix_upper_bound("a").as_deref(), Some("b"));
        assert_eq!(
            symbol_prefix_upper_bound("caf\u{e9}").as_deref(),
            Some("caf\u{ea}")
        );
        // U+D7FF increments past the surrogate gap to U+E000.
        assert_eq!(
            symbol_prefix_upper_bound("x\u{d7ff}").as_deref(),
            Some("x\u{e000}")
        );
        // U+10FFFF carries to the preceding scalar and truncates.
        assert_eq!(
            symbol_prefix_upper_bound("ab\u{10ffff}").as_deref(),
            Some("ac")
        );
        assert_eq!(
            symbol_prefix_upper_bound("a\u{10ffff}").as_deref(),
            Some("b")
        );
        assert_eq!(symbol_prefix_upper_bound("\u{10ffff}"), None);
        assert_eq!(symbol_prefix_upper_bound("\u{10ffff}\u{10ffff}"), None);
    }

    #[test]
    fn validation_rejects_empty_nul_overlong_and_out_of_range_limits() {
        let store = build_store(&[(1, "l1", "k1", "c", "alpha", "function", None)]);
        for (limit, expected) in [
            (0usize, 0usize),
            (MAX_SYMBOL_PREFIX_LIMIT + 1, MAX_SYMBOL_PREFIX_LIMIT + 1),
        ] {
            match query_symbol_name_prefix_top_k(store.conn(), "alpha", limit) {
                Err(SymbolPrefixQueryError::InvalidLimit { limit: got, max }) => {
                    assert_eq!(got, expected);
                    assert_eq!(max, MAX_SYMBOL_PREFIX_LIMIT);
                }
                other => panic!("expected InvalidLimit for {limit}, got {other:?}"),
            }
        }
        for bad in ["", "alpha\0beta"] {
            assert!(matches!(
                query_symbol_name_prefix_top_k(store.conn(), bad, 20),
                Err(SymbolPrefixQueryError::InvalidPrefix { .. })
            ));
        }
        assert!(matches!(
            query_symbol_name_prefix_top_k(
                store.conn(),
                &"x".repeat(MAX_SYMBOL_PREFIX_BYTES + 1),
                20,
            ),
            Err(SymbolPrefixQueryError::InvalidPrefix { .. })
        ));
        // Validation order: limit before prefix.
        assert!(matches!(
            query_symbol_name_prefix_top_k(store.conn(), "", 0),
            Err(SymbolPrefixQueryError::InvalidLimit { .. })
        ));
        // Exact 4096-byte boundary is accepted (no hits here).
        let boundary =
            query_symbol_name_prefix_top_k(store.conn(), &"x".repeat(MAX_SYMBOL_PREFIX_BYTES), 20)
                .unwrap();
        assert!(boundary.0.is_empty());
        assert!(!boundary.1);
        assert_eq!(boundary.2.candidate_rows_accessed, 0);
    }

    #[test]
    fn query_plan_uses_symbols_name_index_without_scan_or_temp_sort() {
        let store = build_store(&[
            (1, "l1", "k1", "c", "alpha", "function", None),
            (2, "scip", "k2", "c", "alphabet", "function", Some("ns")),
        ]);
        let upper = symbol_prefix_upper_bound("alpha").unwrap();
        let plan = plan_details(store.conn(), SYMBOL_PREFIX_RANGE_SQL, "alpha", Some(&upper));
        eprintln!("[symbol-prefix] EXPLAIN QUERY PLAN: {plan}");
        assert!(
            plan.contains("idx_symbols_name"),
            "plan must use existing symbols(name) index: {plan}"
        );
        assert!(
            plan.contains("SEARCH"),
            "plan must be an index range search: {plan}"
        );
        assert!(
            !plan.contains("SCAN symbols"),
            "plan must not full-scan symbols: {plan}"
        );
        assert!(
            !plan.to_ascii_uppercase().contains("TEMP B-TREE"),
            "plan must not sort matches in a temp B-tree: {plan}"
        );
        let open_upper_plan = plan_details(
            store.conn(),
            SYMBOL_PREFIX_OPEN_UPPER_SQL,
            "\u{10ffff}",
            None,
        );
        assert!(open_upper_plan.contains("idx_symbols_name"));
        assert!(!open_upper_plan.contains("SCAN symbols"));
        assert!(!open_upper_plan.to_ascii_uppercase().contains("TEMP B-TREE"));
    }

    fn insert_mass_symbols(
        store: &mut Store,
        start_id: i64,
        names: impl Iterator<Item = (i64, String, String)>,
    ) {
        let conn = store.conn();
        conn.execute_batch("BEGIN").unwrap();
        let mut stmt = conn
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
            )
            .unwrap();
        let mut next_id = start_id;
        for (id_override, name, key) in names {
            let id = if id_override > 0 {
                id_override
            } else {
                next_id
            };
            next_id = next_id.max(id + 1);
            stmt.execute(params![id, key, name]).unwrap();
        }
        drop(stmt);
        conn.execute_batch("COMMIT").unwrap();
    }

    #[test]
    fn ten_k_to_hundred_k_unrelated_and_same_name_bucket_stay_bounded_with_index_plan() {
        let mut measurements = Vec::new();
        for count in [10_000usize, 100_000usize] {
            let mut unrelated_rows = Vec::with_capacity(count);
            for index in 0..count {
                unrelated_rows.push((
                    0,
                    format!("noise_{index:06}"),
                    format!("noise_key_{index:06}"),
                ));
            }
            let mut store = build_store(&[]);
            insert_mass_symbols(&mut store, 1, unrelated_rows.into_iter());
            insert_mass_symbols(
                &mut store,
                count as i64 + 1,
                (0..25).map(|index| {
                    (
                        0,
                        format!("zz_target_{index:02}"),
                        format!("target_key_{index:02}"),
                    )
                }),
            );
            let (entries, truncated, work) =
                query_symbol_name_prefix_top_k(store.conn(), "zz_target_", 20).unwrap();
            assert_eq!(entries.len(), 20);
            assert!(truncated);
            assert_eq!(work.entries_returned, 20);
            assert_eq!(work.candidate_rows_accessed, 21);
            assert_eq!(work.algorithm, SYMBOL_PREFIX_ALGORITHM);
            assert!(work.sqlite_vm_steps > 0);
            assert_eq!(
                entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<Vec<_>>(),
                (0..20)
                    .map(|index| format!("zz_target_{index:02}"))
                    .collect::<Vec<_>>()
            );

            // Same-name bucket: many identities share one name and must keep
            // name,id order with only K+1 rows touched.
            insert_mass_symbols(
                &mut store,
                count as i64 + 1000,
                (0..count).map(|index| (0, "dup".to_string(), format!("dup_key_{index:06}"))),
            );
            let (same, same_truncated, same_work) =
                query_symbol_name_prefix_top_k(store.conn(), "dup", 20).unwrap();
            assert_eq!(same.len(), 20);
            assert!(same_truncated);
            assert_eq!(same_work.candidate_rows_accessed, 21);
            assert_eq!(same_work.entries_returned, 20);
            assert!(same.iter().all(|entry| entry.name == "dup"));
            let ids: Vec<i64> = same.iter().map(|entry| entry.symbol_id).collect();
            let mut sorted_ids = ids.clone();
            sorted_ids.sort_unstable();
            assert_eq!(ids, sorted_ids, "same-name order must be stable id asc");
            assert!(same_work.sqlite_vm_steps > 0);

            let plan = plan_details(store.conn(), SYMBOL_PREFIX_RANGE_SQL, "dup", Some("duq"));
            eprintln!(
                "[symbol-prefix] rows={count} plan={plan} unrelated_steps={} same_name_steps={} accessed={}/{}",
                work.sqlite_vm_steps,
                same_work.sqlite_vm_steps,
                work.candidate_rows_accessed,
                same_work.candidate_rows_accessed,
            );
            assert!(plan.contains("idx_symbols_name"), "{plan}");
            assert!(!plan.contains("SCAN symbols"), "{plan}");
            assert!(!plan.to_ascii_uppercase().contains("TEMP B-TREE"), "{plan}");

            measurements.push((count, work.sqlite_vm_steps, same_work.sqlite_vm_steps));
        }
        let (small_count, small_steps, small_same_steps) = measurements[0];
        let (large_count, large_steps, large_same_steps) = measurements[1];
        assert_eq!((small_count, large_count), (10_000, 100_000));
        assert!(
            large_steps <= small_steps + 100,
            "unrelated 10k->100k VM steps must stay bounded: {small_steps} -> {large_steps}"
        );
        assert!(
            large_same_steps <= small_same_steps + 100,
            "same-name 10k->100k VM steps must stay bounded: {small_same_steps} -> {large_same_steps}"
        );
        assert!(
            large_steps < 2_000,
            "bounded unrelated steps: {large_steps}"
        );
        assert!(
            large_same_steps < 2_000,
            "bounded same-name steps: {large_same_steps}"
        );
    }
}
