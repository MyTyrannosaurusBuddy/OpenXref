//! Persistent `path -> doc_id` allocator for one index lineage.
//!
//! Invariants:
//! - Monotonic: a new id is always `next_id`, and `next_id` only grows.
//! - Idempotent per path: re-allocating a known path returns its old id.
//! - No reuse: mappings are never deleted, so a removed path keeps its id if
//!   it comes back (a newer generation replaces the old postings/tombstones).
//! - Committed-but-unpublished ids are holes and are never reused; ids from
//!   a rolled-back transaction were never allocated and may be reused.
//!
//! SQLite provides the transactionality: allocation happens inside
//! `BEGIN IMMEDIATE`, so concurrent allocators serialize and a crash leaves
//! either the whole allocation or nothing.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS docids (
  path   TEXT PRIMARY KEY,
  doc_id INTEGER NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value INTEGER NOT NULL
);
INSERT OR IGNORE INTO meta(key, value) VALUES ('next_id', 0);
"#;

pub struct DocIdAllocator {
    conn: Connection,
}

impl DocIdAllocator {
    /// Open (or create) the allocator database under an index root.
    pub fn open(index_root: &Path) -> Result<Self> {
        std::fs::create_dir_all(index_root)?;
        let conn = Connection::open(index_root.join("docids.sqlite"))
            .with_context(|| format!("open doc id store in {}", index_root.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;",
        )?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    /// Allocate (or return) the stable id for `path`.
    ///
    /// Paths are normalized to the index's relative form; absolute paths and
    /// paths escaping the root are rejected.
    pub fn allocate(&mut self, path: &str) -> Result<u32> {
        let path = normalize(path)?;
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let r = (|| -> Result<u32> {
            if let Some(id) = self
                .conn
                .query_row(
                    "SELECT doc_id FROM docids WHERE path=?1",
                    params![path],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            {
                return Ok(id as u32);
            }
            let next: i64 =
                self.conn
                    .query_row("SELECT value FROM meta WHERE key='next_id'", [], |r| {
                        r.get(0)
                    })?;
            // IndexBuilder::doc_count() is `max_doc + 1` in u32, so
            // u32::MAX itself cannot be assigned without overflowing it.
            anyhow::ensure!(next < u32::MAX as i64, "doc id exhausted");
            let id = next as u32;
            self.conn.execute(
                "INSERT INTO docids(path, doc_id) VALUES(?1, ?2)",
                params![path, next],
            )?;
            self.conn
                .execute("UPDATE meta SET value=value+1 WHERE key='next_id'", [])?;
            Ok(id)
        })();
        match r {
            Ok(id) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(id)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Existing id for a path, without allocating.
    pub fn get(&self, path: &str) -> Result<Option<u32>> {
        let path = normalize(path)?;
        Ok(self
            .conn
            .query_row(
                "SELECT doc_id FROM docids WHERE path=?1",
                params![path],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|v| v as u32))
    }

    /// Number of allocated ids (including holes from unpublished generations).
    /// u64 so an exhausted u32 space does not wrap.
    pub fn allocated(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key='next_id'", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }
}

/// Canonical relative path for the allocator.
fn normalize(path: &str) -> Result<String> {
    anyhow::ensure!(
        !path.starts_with('/') && !path.starts_with('\\') && !path.contains(':'),
        "absolute path not allowed: {path}"
    );
    xref_core::path::clean_rel_path(path).with_context(|| format!("invalid path: {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let first = {
            let mut a = DocIdAllocator::open(dir.path()).unwrap();
            let id = a.allocate("src/a.c").unwrap();
            a.allocate("src/b.c").unwrap();
            id
        };
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        assert_eq!(a.allocate("src/a.c").unwrap(), first);
        assert_eq!(a.get("src/a.c").unwrap(), Some(first));
    }

    #[test]
    fn rename_gets_a_new_id_and_revert_keeps_old_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let orig = a.allocate("src/a.c").unwrap();
        let renamed = a.allocate("src/renamed.c").unwrap();
        assert_ne!(orig, renamed);
        // Renaming back re-uses the original id (mappings are never deleted).
        assert_eq!(a.allocate("src/a.c").unwrap(), orig);
    }

    #[test]
    fn delete_then_readd_keeps_the_id() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let id = a.allocate("src/gone.c").unwrap();
        // The file disappears from the tree, but the mapping is retained.
        assert_eq!(a.allocate("src/gone.c").unwrap(), id);
    }

    #[test]
    fn ids_are_unique_under_concurrency() {
        let dir = tempfile::tempdir().unwrap();
        // Prime the db so all threads open an existing file.
        DocIdAllocator::open(dir.path()).unwrap();
        // Repeat to exercise lock contention beyond a single lucky run;
        // busy_timeout bounds waiting.
        for round in 0..3 {
            let handles: Vec<_> = (0..8)
                .map(|t| {
                    let dir = dir.path().to_path_buf();
                    std::thread::spawn(move || {
                        let mut a = DocIdAllocator::open(&dir).unwrap();
                        (0..25)
                            .map(|i| a.allocate(&format!("f{round}_{t}_{i}.c")).unwrap())
                            .collect::<Vec<u32>>()
                    })
                })
                .collect();
            let mut all: Vec<u32> = handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect();
            all.sort_unstable();
            let n = all.len();
            all.dedup();
            assert_eq!(all.len(), n, "doc ids must be unique (round {round})");
        }
    }

    #[test]
    fn same_path_concurrently_gets_one_id() {
        let dir = tempfile::tempdir().unwrap();
        DocIdAllocator::open(dir.path()).unwrap();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    let mut a = DocIdAllocator::open(&dir).unwrap();
                    a.allocate("shared/path.c").unwrap()
                })
            })
            .collect();
        let ids: std::collections::HashSet<u32> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn committed_ids_are_never_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = {
            let mut a = DocIdAllocator::open(dir.path()).unwrap();
            // Allocated but the generation was never published: a hole.
            a.allocate("unpublished.c").unwrap()
        };
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let next = a.allocate("other.c").unwrap();
        assert!(next > first, "committed ids must never be reused");
        assert_eq!(a.allocated().unwrap(), 2);
    }

    #[test]
    fn id_space_exhaustion_is_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        a.conn
            .execute(
                "UPDATE meta SET value=?1 WHERE key='next_id'",
                params![u32::MAX as i64 - 1],
            )
            .unwrap();
        // The last usable id is u32::MAX - 1: IndexBuilder::doc_count() is
        // max_doc + 1 in u32 and would overflow on u32::MAX.
        assert_eq!(a.allocate("last.c").unwrap(), u32::MAX - 1);
        let err = a.allocate("beyond.c").unwrap_err().to_string();
        assert!(err.contains("exhausted"), "unexpected error: {err}");
        // No wraparound: the exhausted id is not handed out again.
        assert_eq!(a.allocate("last.c").unwrap(), u32::MAX - 1);
        assert_eq!(a.allocated().unwrap(), u32::MAX as u64);
    }

    #[test]
    fn paths_are_normalized_and_absolute_paths_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let b = a.allocate("src/b.c").unwrap();
        assert_eq!(a.allocate("src/./x/../b.c").unwrap(), b);
        assert!(a.allocate("/etc/passwd").is_err());
        assert!(a.allocate("C:/Windows").is_err());
        assert!(a.allocate("../outside").is_err());
    }

    #[test]
    fn rolled_back_ids_may_be_reused() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        a.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        a.conn
            .execute("INSERT INTO docids(path, doc_id) VALUES('tmp.c', 0)", [])
            .unwrap();
        a.conn.execute_batch("ROLLBACK").unwrap();
        // Never allocated: the id is free again.
        assert_eq!(a.allocate("real.c").unwrap(), 0);
    }
}
