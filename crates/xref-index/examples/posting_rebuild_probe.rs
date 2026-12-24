//! Deterministic synthetic probe for `rebuild_ref_occurrence_keys` (#142).
//!
//! Public diagnostic only: creates a fresh scratch SQLite DB with the
//! production schema and deterministic synthetic files/symbols/refs/targets
//! (and optional coverage), then runs the production reset + two posting SQL
//! statements in one transaction. It reports per-phase timing, SQLite memory
//! high-water, process RSS/VM size/VMA peak, limits, error stage/sqlite code
//! and committed/rolled-back transaction state.
//!
//! Modes:
//! - default: create a new scratch DB, generate fixture, rebuild postings
//! - `--prepare-only`: create a new scratch DB + deterministic fixture only
//!   (checkpointed single file, marked with the synthetic spec digest, actual
//!   logical row counts and content digest)
//! - `--rebuild-only`: open an explicit copy of a previously prepared probe
//!   fixture (verified by version/spec/row-count/content digest), replay reset
//!   + both posting statements in one transaction, and report
//! - `--verify-only`: read-only open + full fixture integrity verification and
//!   report durable posting/meta state
//!
//! Supported fixture shape is intentionally narrow: `--targets` must equal
//! `--refs` so every synthetic ref has exactly one unique rank-0 target row.
//! It never opens existing indexes, workspaces or CURRENT files, refuses to
//! overwrite an existing file or symlink path, refuses symlink DB paths, and
//! refuses `--rebuild-only`/`--verify-only` unless the database carries a
//! matching synthetic probe fixture with verified row counts/content digest.

#![recursion_limit = "256"]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension};
use xref_index::store::{Store, SCHEMA};

const SQL_STMT1: &str = "INSERT OR IGNORE INTO ref_occurrence_keys(
                 symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col)
             SELECT t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte,
                    r.line, r.col, r.end_line, r.end_col
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE r.origin!='l1'
                OR NOT EXISTS (
                    SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)";

const SQL_STMT2: &str = "WITH origins(origin) AS (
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
                      r.start_byte, r.end_byte";

const SQL_META1: &str = "INSERT INTO meta(key,value) VALUES('ref_occurrence_keys','1')
             ON CONFLICT(key) DO UPDATE SET value='1'";
const SQL_META2: &str = "INSERT INTO meta(key,value) VALUES('ref_origin_occurrence_keys','1')
             ON CONFLICT(key) DO UPDATE SET value='1'";

const MAP_BUCKETS: [&str; 6] = ["<64K", "64-128K", "128-256K", "256K-1M", "1M-64M", ">64M"];

const PROBE_FIXTURE_VERSION: &str = "3";
// Parameter/schema/SQL digest formula version is kept at v2 so the spec digest
// values recorded in #142 evidence remain comparable after adding fixture
// row-count/content integrity checks in fixture version 3.
const PROBE_SPEC_DIGEST_PREFIX: &str = "v2";

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn parse_usize(args: &[String], name: &str, default: usize) -> Result<usize> {
    match arg(args, name) {
        Some(raw) => raw
            .parse::<usize>()
            .with_context(|| format!("invalid {name}: {raw}")),
        None => Ok(default),
    }
}

fn parse_seed(args: &[String]) -> u64 {
    match arg(args, "--seed") {
        Some(raw) => raw.parse::<u64>().unwrap_or_else(|_| {
            raw.bytes()
                .fold(0u64, |acc, b| acc.wrapping_mul(131).wrapping_add(b as u64))
        }),
        None => 0x1420_2026,
    }
}

fn proc_status_kb(key: &str) -> Option<u64> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        }
    }
    None
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

#[derive(Clone)]
struct MapsSnapshot {
    count: u64,
    virtual_bytes: u64,
    histogram: [u64; 6],
}

impl MapsSnapshot {
    fn empty() -> Self {
        Self {
            count: 0,
            virtual_bytes: 0,
            histogram: [0; 6],
        }
    }
}

fn read_maps() -> Option<MapsSnapshot> {
    let text = fs::read_to_string("/proc/self/maps").ok()?;
    let mut snapshot = MapsSnapshot::empty();
    for line in text.lines() {
        let Some(range) = line.split_whitespace().next() else {
            continue;
        };
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(start, 16), u64::from_str_radix(end, 16))
        else {
            continue;
        };
        if end <= start {
            continue;
        }
        let size = end - start;
        let kb = size / 1024;
        let bucket = if kb < 64 {
            0
        } else if kb < 128 {
            1
        } else if kb < 256 {
            2
        } else if kb < 1024 {
            3
        } else if kb < 65536 {
            4
        } else {
            5
        };
        snapshot.count += 1;
        snapshot.virtual_bytes += size;
        snapshot.histogram[bucket] += 1;
    }
    Some(snapshot)
}

fn maps_histogram_json(hist: &[u64; 6]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (label, count) in MAP_BUCKETS.iter().zip(hist.iter()) {
        map.insert((*label).to_string(), serde_json::json!(count));
    }
    serde_json::Value::Object(map)
}

fn sqlite_highwater_and_used() -> (u64, u64) {
    let mut current = 0i64;
    let mut highwater = 0i64;
    unsafe {
        rusqlite::ffi::sqlite3_status64(
            rusqlite::ffi::SQLITE_STATUS_MEMORY_USED,
            &mut current,
            &mut highwater,
            0,
        );
    }
    (highwater.max(0) as u64, current.max(0) as u64)
}

fn sqlite_compile_options(conn: &Connection) -> (Vec<String>, serde_json::Value) {
    let mut options = Vec::new();
    unsafe {
        let mut index = 0i32;
        loop {
            let raw = rusqlite::ffi::sqlite3_compileoption_get(index);
            if raw.is_null() {
                break;
            }
            if let Ok(opt) = std::ffi::CStr::from_ptr(raw).to_str() {
                options.push(opt.to_string());
            }
            index += 1;
        }
    }
    options.sort();
    let pragma = |name: &str, conn: &Connection| -> serde_json::Value {
        let sql = format!("PRAGMA {name}");
        match conn.query_row(&sql, [], |r| r.get::<_, rusqlite::types::Value>(0)) {
            Ok(rusqlite::types::Value::Integer(v)) => serde_json::json!(v),
            Ok(rusqlite::types::Value::Text(v)) => serde_json::json!(v),
            Ok(other) => serde_json::json!(format!("{other:?}")),
            Err(_) => serde_json::Value::Null,
        }
    };
    let pragmas = serde_json::json!({
        "page_size": pragma("page_size", conn),
        "journal_mode": pragma("journal_mode", conn),
        "synchronous": pragma("synchronous", conn),
        "foreign_keys": pragma("foreign_keys", conn),
        "temp_store": pragma("temp_store", conn),
        "cache_size": pragma("cache_size", conn),
        "mmap_size": pragma("mmap_size", conn),
    });
    (options, pragmas)
}

fn sqlite_error_fields(error: &rusqlite::Error) -> (i32, Option<i32>, String) {
    match error {
        rusqlite::Error::SqliteFailure(ffi_err, message) => (
            ffi_err.extended_code & 0xff,
            Some(ffi_err.extended_code),
            message
                .clone()
                .unwrap_or_else(|| "sqlite failure".to_string()),
        ),
        _ => (0, None, "non_sqlite_error".to_string()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FixtureCounts {
    files: u64,
    symbols: u64,
    refs: u64,
    ref_targets: u64,
    document_coverage: u64,
}

impl FixtureCounts {
    fn expected(refs: usize, files: usize, symbols: usize, coverage_mode: &str) -> Self {
        Self {
            files: files as u64,
            symbols: symbols as u64,
            refs: refs as u64,
            ref_targets: refs as u64,
            document_coverage: if coverage_mode == "mixed" {
                files as u64
            } else {
                0
            },
        }
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "files": self.files,
            "symbols": self.symbols,
            "refs": self.refs,
            "ref_targets": self.ref_targets,
            "document_coverage": self.document_coverage,
        })
    }

    fn from_json(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            files: value.get("files")?.as_u64()?,
            symbols: value.get("symbols")?.as_u64()?,
            refs: value.get("refs")?.as_u64()?,
            ref_targets: value.get("ref_targets")?.as_u64()?,
            document_coverage: value.get("document_coverage")?.as_u64()?,
        })
    }

    fn to_meta_string(&self) -> String {
        self.to_json().to_string()
    }
}

struct FixtureAudit {
    counts: FixtureCounts,
    content_digest: String,
}

fn hash_sqlite_value(hasher: &mut blake3::Hasher, value: ValueRef<'_>) {
    match value {
        ValueRef::Null => {
            hasher.update(b"N");
        }
        ValueRef::Integer(v) => {
            hasher.update(b"I");
            hasher.update(&v.to_le_bytes());
        }
        ValueRef::Real(v) => {
            hasher.update(b"R");
            hasher.update(&v.to_bits().to_le_bytes());
        }
        ValueRef::Text(bytes) => {
            hasher.update(b"T");
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
        ValueRef::Blob(bytes) => {
            hasher.update(b"B");
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
    }
}

fn hash_fixture_table(
    conn: &Connection,
    label: &str,
    sql: &str,
    hasher: &mut blake3::Hasher,
) -> rusqlite::Result<u64> {
    hasher.update(b"table:");
    hasher.update(label.as_bytes());
    hasher.update(b"\0");
    let mut stmt = conn.prepare(sql)?;
    let columns = stmt.column_count();
    let mut rows = stmt.query([])?;
    let mut count = 0u64;
    while let Some(row) = rows.next()? {
        hasher.update(b"row");
        for i in 0..columns {
            hash_sqlite_value(hasher, row.get_ref(i)?);
        }
        count += 1;
    }
    Ok(count)
}

fn audit_fixture(conn: &Connection) -> rusqlite::Result<FixtureAudit> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"openxref-posting-probe-fixture-v3");
    let files = hash_fixture_table(
        conn,
        "files",
        "SELECT id,doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,
                content_pack,content_offset,content_length,indexed_at
         FROM files ORDER BY id",
        &mut hasher,
    )?;
    let symbols = hash_fixture_table(
        conn,
        "symbols",
        "SELECT id,scheme,key,raw_symbol,lang,name,kind,container,signature,params,scope,
                origin,confidence,is_local,internal_linkage
         FROM symbols ORDER BY id",
        &mut hasher,
    )?;
    let refs = hash_fixture_table(
        conn,
        "refs",
        "SELECT id,file_id,start_byte,end_byte,line,col,end_line,end_col,name,kind,
                enclosing_key,enclosing_symbol_id,resolution_status,candidate_count,
                candidates_truncated,origin
         FROM refs ORDER BY id",
        &mut hasher,
    )?;
    let ref_targets = hash_fixture_table(
        conn,
        "ref_targets",
        "SELECT ref_id,symbol_id,rank,origin,confidence
         FROM ref_targets ORDER BY ref_id,symbol_id",
        &mut hasher,
    )?;
    let document_coverage = hash_fixture_table(
        conn,
        "document_coverage",
        "SELECT file_id,origin,state FROM document_coverage ORDER BY file_id,origin",
        &mut hasher,
    )?;
    Ok(FixtureAudit {
        counts: FixtureCounts {
            files,
            symbols,
            refs,
            ref_targets,
            document_coverage,
        },
        content_digest: hasher.finalize().to_hex().to_string(),
    })
}

fn meta_value(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?)
}

/// Validate the synthetic marker version and recompute actual logical row
/// counts/content digest. Callers pass the expected spec digest / row counts
/// when they know the requested fixture parameters (prepare/rebuild); verify-
/// only checks stored-vs-actual consistency and reports the stored values.
fn verify_synthetic_fixture(
    conn: &Connection,
    expected_spec_digest: Option<&str>,
    expected_counts: Option<&FixtureCounts>,
) -> Result<(String, String, FixtureCounts)> {
    let version = meta_value(conn, "probe_fixture_version")?
        .ok_or_else(|| anyhow::anyhow!("missing synthetic probe fixture version marker"))?;
    if version != PROBE_FIXTURE_VERSION {
        anyhow::bail!("unsupported synthetic probe fixture version: {version}");
    }
    let spec_digest = meta_value(conn, "probe_fixture_spec_digest")?
        .ok_or_else(|| anyhow::anyhow!("missing synthetic probe fixture spec digest"))?;
    let stored_content = meta_value(conn, "probe_fixture_content_digest")?
        .ok_or_else(|| anyhow::anyhow!("missing synthetic probe fixture content digest"))?;
    let stored_counts_raw = meta_value(conn, "probe_fixture_row_counts")?
        .ok_or_else(|| anyhow::anyhow!("missing synthetic probe fixture row counts"))?;
    let stored_counts_value: serde_json::Value = serde_json::from_str(&stored_counts_raw)
        .context("invalid synthetic probe fixture row counts marker")?;
    let stored_counts = FixtureCounts::from_json(&stored_counts_value)
        .ok_or_else(|| anyhow::anyhow!("incomplete synthetic probe fixture row counts marker"))?;
    if let Some(expected) = expected_counts {
        if stored_counts != *expected {
            anyhow::bail!(
                "synthetic probe fixture row-count marker does not match requested spec (stored={}, expected={})",
                stored_counts.to_meta_string(),
                expected.to_meta_string()
            );
        }
    }
    if let Some(expected) = expected_spec_digest {
        if spec_digest != expected {
            anyhow::bail!(
                "synthetic probe fixture spec digest mismatch (stored={spec_digest}, expected={expected})"
            );
        }
    }
    let audit = audit_fixture(conn).context("audit synthetic probe fixture rows")?;
    if audit.counts != stored_counts {
        anyhow::bail!(
            "synthetic probe fixture actual row counts mismatch (stored={}, actual={})",
            stored_counts.to_meta_string(),
            audit.counts.to_meta_string()
        );
    }
    if audit.content_digest != stored_content {
        anyhow::bail!(
            "synthetic probe fixture actual content digest mismatch (stored={stored_content}, actual={})",
            audit.content_digest
        );
    }
    if let Some(expected) = expected_counts {
        if audit.counts != *expected {
            anyhow::bail!(
                "synthetic probe fixture actual row counts do not match requested spec (actual={}, expected={})",
                audit.counts.to_meta_string(),
                expected.to_meta_string()
            );
        }
    }
    Ok((spec_digest, audit.content_digest, audit.counts))
}

struct FixtureSpec<'a> {
    refs: usize,
    files: usize,
    symbols: usize,
    coverage_mode: &'a str,
    seed: u64,
    spec_digest: &'a str,
}

fn generate(store: &Store, spec: &FixtureSpec<'_>) -> Result<FixtureAudit> {
    let FixtureSpec {
        refs,
        files,
        symbols,
        coverage_mode,
        seed,
        spec_digest,
    } = *spec;
    let conn = store.conn();
    conn.execute_batch("BEGIN IMMEDIATE")?;
    {
        let mut ins_file = conn.prepare(
            "INSERT INTO files(id,doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,
                               content_pack,content_offset,content_length,indexed_at)
             VALUES(?1,?2,?3,?4,NULL,'c',1,1,'h',1,'probe-pack',0,1,1)",
        )?;
        for i in 0..files {
            let path = format!(
                "repo-a/src/feature_{:03}/module_{:03}/subdir/file_{:07}.c",
                i % 97,
                (i / 97) % 89,
                i
            );
            ins_file.execute(rusqlite::params![i as i64 + 1, i as i64 + 1, path, path])?;
        }
        let mut ins_symbol = conn.prepare(
            "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             VALUES('l1',?1,NULL,'c',?2,'function','l1','heuristic')",
        )?;
        for i in 0..symbols {
            ins_symbol.execute(rusqlite::params![
                format!("probe::sym_{i}"),
                format!("sym_{i}")
            ])?;
        }
        if coverage_mode == "mixed" {
            let mut ins_cov = conn.prepare(
                "INSERT INTO document_coverage(file_id,origin,state) VALUES(?1,?2,'covered')",
            )?;
            for i in 0..files {
                let file_id = i as i64 + 1;
                if i % 2 == 0 {
                    ins_cov.execute(rusqlite::params![file_id, "ctx-a"])?;
                } else {
                    ins_cov.execute(rusqlite::params![file_id, "ctx-b"])?;
                }
            }
        }
        let mut ins_ref = conn.prepare(
            "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             VALUES(?1,?2,?3,?4,1,?5,2,'target','function','resolved',?6)",
        )?;
        let mut ins_target = conn.prepare(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             VALUES(?1,?2,?3,'l1','heuristic')",
        )?;
        let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut next = || -> u64 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state ^ (state >> 29)
        };
        for i in 0..refs {
            let file_id = (next() % files as u64) as i64 + 1;
            let origin = match coverage_mode {
                "mixed" => match i % 3 {
                    0 => "l1",
                    1 => "ctx-a",
                    _ => "ctx-b",
                },
                _ => "l1",
            };
            let start = (i as u32).saturating_mul(2);
            let end = start.saturating_add(1);
            ins_ref.execute(rusqlite::params![
                file_id,
                start,
                end,
                i as i64 + 1,
                i as i64 + 1,
                origin
            ])?;
            let rid = conn.last_insert_rowid();
            // `--targets == --refs` is enforced at CLI parse time: exactly one
            // unique rank-0 target row per synthetic ref.
            let symbol_id = (next() % symbols as u64) as i64 + 1;
            ins_target.execute(rusqlite::params![rid, symbol_id, 0])?;
        }
        conn.execute(
            "INSERT INTO meta(key,value) VALUES('probe_fixture_version',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [PROBE_FIXTURE_VERSION],
        )?;
        conn.execute(
            "INSERT INTO meta(key,value) VALUES('probe_fixture_spec_digest',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [spec_digest],
        )?;
    }
    let audit = audit_fixture(conn)?;
    let expected = FixtureCounts::expected(refs, files, symbols, coverage_mode);
    if audit.counts != expected {
        anyhow::bail!(
            "generated synthetic fixture row counts mismatch (actual={}, expected={})",
            audit.counts.to_meta_string(),
            expected.to_meta_string()
        );
    }
    conn.execute(
        "INSERT INTO meta(key,value) VALUES('probe_fixture_content_digest',?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [audit.content_digest.as_str()],
    )?;
    conn.execute(
        "INSERT INTO meta(key,value) VALUES('probe_fixture_row_counts',?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [audit.counts.to_meta_string()],
    )?;
    conn.execute_batch("COMMIT")?;
    Ok(audit)
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

struct ProbeContext {
    peak: Mutex<MapsSnapshot>,
    last_sample: Mutex<Instant>,
}

unsafe extern "C" fn progress_callback(data: *mut std::ffi::c_void) -> std::ffi::c_int {
    if data.is_null() {
        return 0;
    }
    let ctx = &*(data as *const ProbeContext);
    let now = Instant::now();
    {
        let mut last = ctx.last_sample.lock().unwrap();
        if now.duration_since(*last) < Duration::from_millis(250) {
            return 0;
        }
        *last = now;
    }
    if let Some(snapshot) = read_maps() {
        let mut peak = ctx.peak.lock().unwrap();
        if snapshot.count > peak.count {
            *peak = snapshot;
        }
    }
    0
}

/// Execute the production reset/SQL/meta/commit sequence in one explicit
/// transaction and return `(result, failed_phase, phase_timings_ms)`.
fn run_rebuild(
    conn: &Connection,
) -> (
    std::result::Result<(), rusqlite::Error>,
    &'static str,
    Vec<(String, f64)>,
) {
    let mut phase = "begin";
    let mut timings: Vec<(String, f64)> = Vec::new();
    macro_rules! timed_phase {
        ($name:expr, $body:expr) => {{
            phase = $name;
            let t = Instant::now();
            let r = $body;
            timings.push(($name.to_string(), t.elapsed().as_secs_f64() * 1000.0));
            r
        }};
    }
    let result = (|| -> std::result::Result<(), rusqlite::Error> {
        timed_phase!("begin", conn.execute_batch("BEGIN"))?;
        timed_phase!(
            "delete_default",
            conn.execute("DELETE FROM ref_occurrence_keys", [])
                .map(|_| ())
        )?;
        timed_phase!("stmt1", conn.execute(SQL_STMT1, []).map(|_| ()))?;
        timed_phase!(
            "delete_origin",
            conn.execute("DELETE FROM ref_origin_occurrence_keys", [])
                .map(|_| ())
        )?;
        timed_phase!("stmt2", conn.execute(SQL_STMT2, []).map(|_| ()))?;
        timed_phase!(
            "meta",
            conn.execute_batch(&format!("{SQL_META1}; {SQL_META2}"))
        )?;
        timed_phase!("commit", conn.execute_batch("COMMIT"))?;
        Ok(())
    })();
    (result, phase, timings)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let db = arg(&args, "--db").context("--db is required")?;
    let db = PathBuf::from(db);
    let prepare_only = args.iter().any(|a| a == "--prepare-only");
    let rebuild_only = args.iter().any(|a| a == "--rebuild-only");
    let verify_only = args.iter().any(|a| a == "--verify-only");
    if [prepare_only, rebuild_only, verify_only]
        .iter()
        .filter(|flag| **flag)
        .count()
        > 1
    {
        anyhow::bail!("--prepare-only, --rebuild-only and --verify-only are mutually exclusive");
    }
    let mode = if prepare_only {
        "prepare"
    } else if rebuild_only {
        "rebuild-only"
    } else if verify_only {
        "verify"
    } else {
        "full"
    };
    if let Ok(meta) = fs::symlink_metadata(&db) {
        if meta.file_type().is_symlink() {
            anyhow::bail!("refusing symlink probe DB path {}", db.display());
        }
        if !rebuild_only && !verify_only {
            anyhow::bail!("refusing to overwrite existing probe DB {}", db.display());
        }
        if (rebuild_only || verify_only) && !meta.file_type().is_file() {
            anyhow::bail!("probe DB path must be a regular file {}", db.display());
        }
    }
    if verify_only {
        if !db.exists() {
            anyhow::bail!(
                "--verify-only requires an existing probe DB {}",
                db.display()
            );
        }
        let opened = Store::open(&db)?;
        let conn = opened.conn();
        let (fixture_spec_digest, fixture_content_digest, fixture_row_counts) =
            verify_synthetic_fixture(conn, None, None)?;
        let fixture_version =
            meta_value(conn, "probe_fixture_version")?.unwrap_or_else(|| "unknown".to_string());
        let sqlite_version = unsafe {
            std::ffi::CStr::from_ptr(rusqlite::ffi::sqlite3_libversion())
                .to_string_lossy()
                .into_owned()
        };
        let (compile_options, _) = sqlite_compile_options(conn);
        let schema_digest = blake3::hash(SCHEMA.as_bytes()).to_hex().to_string();
        let sql_spec = format!("{SQL_STMT1}|{SQL_STMT2}|{SQL_META1}|{SQL_META2}");
        let sql_digest = blake3::hash(sql_spec.as_bytes()).to_hex().to_string();
        let rec1: i64 = conn
            .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
            .unwrap_or(-1);
        let rec2: i64 = conn
            .query_row("SELECT COUNT(*) FROM ref_origin_occurrence_keys", [], |r| {
                r.get(0)
            })
            .unwrap_or(-1);
        let meta1: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys' AND value='1'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        let meta2: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys' AND value='1'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        let out = serde_json::json!({
            "schema_version": 3,
            "probe": "posting_rebuild_probe",
            "mode": "verify",
            "target_env": if cfg!(target_env = "musl") { "musl" } else if cfg!(target_env = "gnu") { "gnu" } else { "other" },
            "sqlite_version": sqlite_version,
            "compile_options": compile_options,
            "status": "ok",
            "post_close_open_ok": true,
            "post_close_posting_rows": {
                "ref_occurrence_keys": rec1,
                "ref_origin_occurrence_keys": rec2,
            },
            "post_close_meta_markers_present": {
                "ref_occurrence_keys": meta1,
                "ref_origin_occurrence_keys": meta2,
            },
            "fixture_version": fixture_version,
            "fixture_row_counts": fixture_row_counts.to_json(),
            "schema_digest_blake3": schema_digest,
            "sql_digest_blake3": sql_digest,
            "spec_digest_blake3": fixture_spec_digest,
            "fixture_content_digest_blake3": fixture_content_digest,
            "db_bytes": {
                "main": file_size(&db),
                "wal": file_size(&PathBuf::from(format!("{}-wal", db.display()))),
                "shm": file_size(&PathBuf::from(format!("{}-shm", db.display()))),
            },
        });
        println!("{}", serde_json::to_string(&out)?);
        return Ok(());
    }
    let refs = parse_usize(&args, "--refs", 10_000)?;
    let targets = parse_usize(&args, "--targets", refs)?;
    let files = parse_usize(&args, "--files", (refs / 50).max(1))?;
    let symbols = parse_usize(&args, "--symbols", 64)?;
    let coverage_mode = arg(&args, "--coverage").unwrap_or_else(|| "none".to_string());
    if !matches!(coverage_mode.as_str(), "none" | "mixed") {
        anyhow::bail!("--coverage must be none or mixed");
    }
    let temp_store_mode = arg(&args, "--temp-store").unwrap_or_else(|| "memory".to_string());
    if !matches!(temp_store_mode.as_str(), "memory" | "file" | "default") {
        anyhow::bail!("--temp-store must be memory, file or default");
    }
    if targets != refs {
        anyhow::bail!(
            "--targets ({targets}) must equal --refs ({refs}): supported synthetic fixture has exactly one unique rank-0 target per ref"
        );
    }
    if files == 0 || symbols == 0 {
        anyhow::bail!("files/symbols must be >0");
    }
    let seed = parse_seed(&args);

    let schema_digest = blake3::hash(SCHEMA.as_bytes()).to_hex().to_string();
    let sql_spec = format!("{SQL_STMT1}|{SQL_STMT2}|{SQL_META1}|{SQL_META2}");
    let sql_digest = blake3::hash(sql_spec.as_bytes()).to_hex().to_string();
    let spec_digest = blake3::hash(
        format!(
            "{PROBE_SPEC_DIGEST_PREFIX}|refs={refs}|targets={targets}|files={files}|symbols={symbols}|coverage={coverage_mode}|seed={seed}|schema={schema_digest}|sql={sql_digest}"
        )
        .as_bytes(),
    )
    .to_hex()
    .to_string();
    let expected_counts = FixtureCounts::expected(refs, files, symbols, &coverage_mode);

    let mut generate_ms: Option<f64> = None;
    let (store, fixture_content_digest, fixture_row_counts) = if rebuild_only {
        let read_only = Store::open(&db)
            .with_context(|| format!("open existing probe fixture {}", db.display()))?;
        let (_, content_digest, counts) =
            verify_synthetic_fixture(read_only.conn(), Some(&spec_digest), Some(&expected_counts))
                .context("refusing --rebuild-only: synthetic probe fixture verification failed")?;
        drop(read_only);
        (Store::open_rw(&db)?, content_digest, counts)
    } else {
        if let Some(parent) = db.parent() {
            fs::create_dir_all(parent)?;
        }
        let store = Store::create(&db)?;
        let gen_start = Instant::now();
        let spec = FixtureSpec {
            refs,
            files,
            symbols,
            coverage_mode: &coverage_mode,
            seed,
            spec_digest: &spec_digest,
        };
        let gen_result = generate(&store, &spec);
        generate_ms = Some(gen_start.elapsed().as_secs_f64() * 1000.0);
        let audit = match gen_result {
            Ok(audit) => audit,
            Err(error) => {
                let sqlite_code = error
                    .downcast_ref::<rusqlite::Error>()
                    .map(|sqlite_error| sqlite_error_fields(sqlite_error).0);
                anyhow::bail!(
                    "synthetic fixture generation failed: sqlite_code={sqlite_code:?} message={error}"
                );
            }
        };
        (store, audit.content_digest, audit.counts)
    };

    if temp_store_mode != "memory" {
        let pragma = match temp_store_mode.as_str() {
            "file" => "PRAGMA temp_store=FILE",
            _ => "PRAGMA temp_store=DEFAULT",
        };
        store.conn().execute_batch(pragma)?;
    }

    let sqlite_version = unsafe {
        std::ffi::CStr::from_ptr(rusqlite::ffi::sqlite3_libversion())
            .to_string_lossy()
            .into_owned()
    };
    let (compile_options, pragmas) = sqlite_compile_options(store.conn());
    let conn = store.conn();

    let maps_before_rebuild = read_maps();
    let mut status = "prepared";
    let mut error_stage: Option<&str> = None;
    let mut error_code: Option<i32> = None;
    let mut error_ext: Option<i32> = None;
    let mut error_message: Option<String> = None;
    let mut transaction_state = "not_started";
    let mut transaction_committed: Option<bool> = None;
    let mut rollback_ok: Option<bool> = None;
    let mut rollback_error_message: Option<String> = None;
    let mut rebuild_ms: Option<f64> = None;
    let mut phase_timings: Vec<(String, f64)> = Vec::new();
    let mut peak_maps = maps_before_rebuild
        .clone()
        .unwrap_or_else(MapsSnapshot::empty);
    let mut maps_after_statement = peak_maps.count;
    let mut maps_after_rollback = peak_maps.count;
    let mut maps_at_report = peak_maps.count;
    let (mut sqlite_highwater, mut sqlite_used) = sqlite_highwater_and_used();

    if !prepare_only {
        let probe_ctx = Box::new(ProbeContext {
            peak: Mutex::new(peak_maps.clone()),
            last_sample: Mutex::new(Instant::now()),
        });
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(
                conn.handle(),
                100_000,
                Some(progress_callback),
                &*probe_ctx as *const ProbeContext as *mut std::ffi::c_void,
            );
        }
        let rebuild_start = Instant::now();
        let (result, phase, timings) = run_rebuild(conn);
        rebuild_ms = Some(rebuild_start.elapsed().as_secs_f64() * 1000.0);
        phase_timings = timings;
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 0, None, std::ptr::null_mut());
        }
        let after = read_maps().unwrap_or_else(MapsSnapshot::empty);
        maps_after_statement = after.count;
        {
            let mut current = probe_ctx.peak.lock().unwrap();
            if after.count > current.count {
                *current = after;
            }
            peak_maps = current.clone();
        }
        let (hw, used) = sqlite_highwater_and_used();
        sqlite_highwater = hw;
        sqlite_used = used;
        transaction_committed = Some(result.is_ok());
        match &result {
            Ok(()) => {
                status = "ok";
                transaction_state = "committed";
            }
            Err(error) => {
                let (code, ext, message) = sqlite_error_fields(error);
                status = if code == 7 { "sqlite_nomem" } else { "error" };
                error_stage = Some(phase);
                error_code = Some(code);
                error_ext = ext;
                error_message = Some(message);
                if phase == "begin" {
                    transaction_state = "not_started";
                } else if conn.is_autocommit() {
                    // SQLITE_NOMEM (or another statement error) ended and
                    // rolled back the transaction; there is nothing left to
                    // roll back, and no posting/meta row is committed.
                    transaction_state = "rolled_back_on_error";
                } else {
                    match conn.execute_batch("ROLLBACK") {
                        Ok(()) => {
                            rollback_ok = Some(true);
                            transaction_state = "rolled_back";
                        }
                        Err(rollback_error) => {
                            let (_, _, message) = sqlite_error_fields(&rollback_error);
                            rollback_ok = Some(false);
                            rollback_error_message = Some(message);
                            transaction_state = "rollback_failed";
                        }
                    }
                }
            }
        }
        maps_after_rollback = read_maps().map(|m| m.count).unwrap_or(maps_after_rollback);
    } else {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    }

    let rec1: i64 = conn
        .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
        .unwrap_or(-1);
    let rec2: i64 = conn
        .query_row("SELECT COUNT(*) FROM ref_origin_occurrence_keys", [], |r| {
            r.get(0)
        })
        .unwrap_or(-1);
    let meta1: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys' AND value='1'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(-1);
    let meta2: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys' AND value='1'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(-1);
    maps_at_report = read_maps().map(|m| m.count).unwrap_or(maps_at_report);

    let vm_peak_kb = proc_status_kb("VmPeak:");
    let vm_size_kb = proc_status_kb("VmSize:");
    let vm_hwm_kb = proc_status_kb("VmHWM:");
    let vm_rss_kb = proc_status_kb("VmRSS:");
    drop(store);

    // Verify durable state through a fresh connection after close. This also
    // checks that an auto-rolled-back/failed transaction under VMA pressure
    // leaves no committed partial postings or meta markers (SQLite rolls back
    // on close/recovery).
    let (post_close_open_ok, post_close_rec1, post_close_rec2, post_close_meta1, post_close_meta2) =
        match Store::open_rw(&db) {
            Ok(opened) => {
                let conn = opened.conn();
                let r1 = conn
                    .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
                    .unwrap_or(-1);
                let r2 = conn
                    .query_row("SELECT COUNT(*) FROM ref_origin_occurrence_keys", [], |r| {
                        r.get(0)
                    })
                    .unwrap_or(-1);
                let m1 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys' AND value='1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(-1);
                let m2 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys' AND value='1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(-1);
                (true, r1, r2, m1, m2)
            }
            Err(_) => (false, -1, -1, -1, -1),
        };

    let wal = PathBuf::from(format!("{}-wal", db.display()));
    let shm = PathBuf::from(format!("{}-shm", db.display()));
    let db_bytes = serde_json::json!({
        "main": file_size(&db),
        "wal": file_size(&wal),
        "shm": file_size(&shm),
    });

    let phases_json: serde_json::Map<String, serde_json::Value> = phase_timings
        .iter()
        .map(|(name, ms)| (name.clone(), serde_json::json!(ms)))
        .collect();

    let proc_limits = fs::read_to_string("/proc/self/limits").unwrap_or_default();
    let limit_line = |prefix: &str| -> Option<String> {
        proc_limits
            .lines()
            .find(|line| line.starts_with(prefix))
            .map(|line| {
                line.split_whitespace()
                    .skip(2)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
    };
    let max_map_count =
        read_trimmed("/proc/sys/vm/max_map_count").and_then(|v| v.parse::<u64>().ok());
    let overcommit_memory =
        read_trimmed("/proc/sys/vm/overcommit_memory").and_then(|v| v.parse::<u64>().ok());
    let cgroup_memory_max = read_trimmed("/sys/fs/cgroup/memory.max")
        .or_else(|| read_trimmed("/sys/fs/cgroup/memory/memory.limit_in_bytes"));

    let out = serde_json::json!({
        "schema_version": 3,
        "probe": "posting_rebuild_probe",
        "mode": mode,
        "target_env": if cfg!(target_env = "musl") { "musl" } else if cfg!(target_env = "gnu") { "gnu" } else { "other" },
        "target_pointer_width": std::mem::size_of::<usize>() * 8,
        "sqlite_version": sqlite_version,
        "compile_options": compile_options,
        "pragmas": pragmas,
        "temp_store_requested": temp_store_mode,
        "seed": seed,
        "rows": {
            "files": files,
            "symbols": symbols,
            "refs": refs,
            "ref_targets": targets,
            "coverage_mode": coverage_mode,
        },
        "schema_digest_blake3": schema_digest,
        "sql_digest_blake3": sql_digest,
        "spec_digest_blake3": spec_digest,
        "fixture_version": PROBE_FIXTURE_VERSION,
        "fixture_row_counts": fixture_row_counts.to_json(),
        "fixture_content_digest_blake3": fixture_content_digest,
        "generate_ms": generate_ms,
        "rebuild_ms": rebuild_ms,
        "phase_ms": phases_json,
        "status": status,
        "error_stage": error_stage,
        "error_sqlite_code": error_code,
        "error_sqlite_extended_code": error_ext,
        "error_message": error_message,
        "transaction_state": transaction_state,
        "transaction_committed": transaction_committed,
        "rollback_ok": rollback_ok,
        "rollback_error_message": rollback_error_message,
        "posting_rows": {
            "ref_occurrence_keys": rec1,
            "ref_origin_occurrence_keys": rec2,
        },
        "meta_markers_present": {
            "ref_occurrence_keys": meta1,
            "ref_origin_occurrence_keys": meta2,
        },
        "post_close_open_ok": post_close_open_ok,
        "post_close_posting_rows": {
            "ref_occurrence_keys": post_close_rec1,
            "ref_origin_occurrence_keys": post_close_rec2,
        },
        "post_close_meta_markers_present": {
            "ref_occurrence_keys": post_close_meta1,
            "ref_origin_occurrence_keys": post_close_meta2,
        },
        "resources": {
            "sqlite_memory_highwater_bytes": sqlite_highwater,
            "sqlite_memory_used_bytes": sqlite_used,
            "proc_vm_peak_kb": vm_peak_kb,
            "proc_vm_size_kb": vm_size_kb,
            "proc_vm_hwm_kb": vm_hwm_kb,
            "proc_vm_rss_kb": vm_rss_kb,
            "maps_before_rebuild": maps_before_rebuild.map(|m| m.count),
            "maps_peak_during_rebuild": peak_maps.count,
            "maps_peak_virtual_bytes": peak_maps.virtual_bytes,
            "maps_peak_histogram": maps_histogram_json(&peak_maps.histogram),
            "maps_after_statement": maps_after_statement,
            "maps_after_rollback": maps_after_rollback,
            "maps_at_report": maps_at_report,
        },
        "limits": {
            "max_map_count": max_map_count,
            "overcommit_memory": overcommit_memory,
            "cgroup_memory_max": cgroup_memory_max,
            "rlimit_as": limit_line("Max address space"),
            "rlimit_data": limit_line("Max data size"),
            "rlimit_resident_set": limit_line("Max resident set"),
        },
        "db_bytes": db_bytes,
    });
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}
