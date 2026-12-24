//! Optional scale validation for #145 production posting rebuild path.
//!
//! Run (isolated scratch, no shared/private index):
//!   XREF_145_SCALE_DIR=/path/to/fresh-scratch \
//!   cargo test --release -p xref-index --test posting_rebuild_production_scale \
//!     -- --ignored --nocapture
//! Optional env: XREF_145_MODE=production|reference-memory (default production),
//! XREF_145_REFS=500000, XREF_145_FILES=10000, XREF_145_SYMBOLS=64.
//! Production mode calls the real `Store::rebuild_ref_occurrence_keys`; the
//! reference-memory mode replays the same SQL under `PRAGMA temp_store=MEMORY`
//! as the pre-#145 oracle. The test refuses to overwrite an existing DB.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;
use rusqlite::Connection;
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

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn proc_status_kb(key: &str) -> Option<u64> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            return rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
    }
    None
}

fn sqlite_highwater() -> u64 {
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
    highwater.max(0) as u64
}

#[derive(Clone, Default)]
struct MapsPeak {
    count: u64,
    virtual_bytes: u64,
}

fn read_maps() -> Option<MapsPeak> {
    let text = fs::read_to_string("/proc/self/maps").ok()?;
    let mut peak = MapsPeak::default();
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
        if end > start {
            peak.count += 1;
            peak.virtual_bytes += end - start;
        }
    }
    Some(peak)
}

struct ProbeContext {
    peak: Mutex<MapsPeak>,
    last: Mutex<Instant>,
}

unsafe extern "C" fn progress_callback(data: *mut std::ffi::c_void) -> std::ffi::c_int {
    if data.is_null() {
        return 0;
    }
    let ctx = &*(data as *const ProbeContext);
    let now = Instant::now();
    {
        let mut last = ctx.last.lock().unwrap();
        if now.duration_since(*last) < Duration::from_millis(200) {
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

fn install_maps_sampler(conn: &Connection) -> Box<ProbeContext> {
    let ctx = Box::new(ProbeContext {
        peak: Mutex::new(read_maps().unwrap_or_default()),
        last: Mutex::new(Instant::now()),
    });
    unsafe {
        rusqlite::ffi::sqlite3_progress_handler(
            conn.handle(),
            100_000,
            Some(progress_callback),
            &*ctx as *const ProbeContext as *mut std::ffi::c_void,
        );
    }
    ctx
}

fn remove_maps_sampler(conn: &Connection) {
    unsafe {
        rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 0, None, std::ptr::null_mut());
    }
}

fn sample_maps_now(ctx: &ProbeContext) -> MapsPeak {
    if let Some(snapshot) = read_maps() {
        let mut peak = ctx.peak.lock().unwrap();
        if snapshot.count > peak.count {
            *peak = snapshot;
        }
    }
    ctx.peak.lock().unwrap().clone()
}

struct TempMonitor {
    stop: Arc<AtomicBool>,
    peak_files: Arc<AtomicU64>,
    peak_bytes: Arc<AtomicU64>,
    handle: thread::JoinHandle<()>,
}

impl TempMonitor {
    fn start(dir: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak_files = Arc::new(AtomicU64::new(0));
        let peak_bytes = Arc::new(AtomicU64::new(0));
        let handle = {
            let stop = Arc::clone(&stop);
            let peak_files = Arc::clone(&peak_files);
            let peak_bytes = Arc::clone(&peak_bytes);
            let dir_prefix = dir.to_string_lossy().into_owned();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut files = 0u64;
                    let mut bytes = 0u64;
                    // SQLite may unlink DELETEONCLOSE temp files immediately
                    // on unix (or use O_TMPFILE `#inode (deleted)` names);
                    // inspect /proc/self/fd to observe live temp files under
                    // SQLITE_TMPDIR and their actual sizes, with directory
                    // scan as fallback.
                    if let Ok(fd_entries) = fs::read_dir("/proc/self/fd") {
                        for entry in fd_entries.flatten() {
                            if let Ok(target) = fs::read_link(entry.path()) {
                                let target = target.to_string_lossy();
                                if target.starts_with(&dir_prefix) || target.contains("etilqs_") {
                                    if let Ok(meta) = fs::metadata(entry.path()) {
                                        files += 1;
                                        bytes += meta.len();
                                    }
                                }
                            }
                        }
                    } else if let Ok(entries) = fs::read_dir(&dir) {
                        for entry in entries.flatten() {
                            if let Ok(meta) = entry.metadata() {
                                if meta.is_file() {
                                    files += 1;
                                    bytes += meta.len();
                                }
                            }
                        }
                    }
                    peak_files.fetch_max(files, Ordering::Relaxed);
                    peak_bytes.fetch_max(bytes, Ordering::Relaxed);
                    thread::sleep(Duration::from_millis(5));
                }
            })
        };
        Self {
            stop,
            peak_files,
            peak_bytes,
            handle,
        }
    }

    fn finish(self) -> (u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
        (
            self.peak_files.load(Ordering::Relaxed),
            self.peak_bytes.load(Ordering::Relaxed),
        )
    }
}

fn generate_fixture(
    store: &Store,
    refs: usize,
    files: usize,
    symbols: usize,
    seed: u64,
) -> rusqlite::Result<()> {
    let conn = store.conn();
    conn.execute_batch("BEGIN IMMEDIATE")?;
    {
        let mut ins_file = conn.prepare(
            "INSERT INTO files(id,doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,
                               content_pack,content_offset,content_length,indexed_at)
             VALUES(?1,?2,?3,?4,NULL,'c',1,1,'h',1,'scale-pack',0,1,1)",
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
                format!("scale::sym_{i}"),
                format!("sym_{i}")
            ])?;
        }
        let mut ins_cov = conn.prepare(
            "INSERT INTO document_coverage(file_id,origin,state) VALUES(?1,?2,'covered')",
        )?;
        for i in 0..files {
            let file_id = i as i64 + 1;
            ins_cov.execute(rusqlite::params![
                file_id,
                if i % 2 == 0 { "ctx-a" } else { "ctx-b" }
            ])?;
        }
        let mut ins_ref = conn.prepare(
            "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             VALUES(?1,?2,?3,?4,1,?5,2,'target','function','resolved',?6)",
        )?;
        let mut ins_target = conn.prepare(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             VALUES(?1,?2,0,'l1','heuristic')",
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
            let origin = match i % 3 {
                0 => "l1",
                1 => "ctx-a",
                _ => "ctx-b",
            };
            let start = (i as u32).saturating_mul(2);
            ins_ref.execute(rusqlite::params![
                file_id,
                start,
                start + 1,
                i as i64 + 1,
                i as i64 + 1,
                origin
            ])?;
            let rid = conn.last_insert_rowid();
            let symbol_id = (next() % symbols as u64) as i64 + 1;
            ins_target.execute(rusqlite::params![rid, symbol_id])?;
        }
    }
    conn.execute_batch("COMMIT")?;
    Ok(())
}

fn hash_value(hasher: &mut blake3::Hasher, value: ValueRef<'_>) {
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

fn posting_counts_and_digest(conn: &Connection) -> (u64, u64, String) {
    let mut hasher = blake3::Hasher::new();
    let hash_table = |sql: &str, label: &str, hasher: &mut blake3::Hasher| -> u64 {
        hasher.update(label.as_bytes());
        hasher.update(b"\0");
        let mut stmt = conn.prepare(sql).unwrap();
        let cols = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        let mut count = 0u64;
        while let Some(row) = rows.next().unwrap() {
            hasher.update(b"R");
            for i in 0..cols {
                hash_value(hasher, row.get_ref(i).unwrap());
            }
            count += 1;
        }
        count
    };
    let default_count = hash_table(
        "SELECT symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
         FROM ref_occurrence_keys ORDER BY symbol_id,path,start_byte,end_byte",
        "ref_occurrence_keys",
        &mut hasher,
    );
    let origin_count = hash_table(
        "SELECT origin,symbol_id,file_id,path,start_byte,end_byte,line,col,end_line,end_col
         FROM ref_origin_occurrence_keys
         ORDER BY origin,symbol_id,path,start_byte,end_byte",
        "ref_origin_occurrence_keys",
        &mut hasher,
    );
    (
        default_count,
        origin_count,
        hasher.finalize().to_hex().to_string(),
    )
}

#[test]
#[ignore = "optional #145 production scale check; run explicitly with XREF_145_SCALE_DIR"]
fn production_posting_rebuild_scale_metrics() {
    let mode = std::env::var("XREF_145_MODE").unwrap_or_else(|_| "production".to_string());
    assert!(
        matches!(mode.as_str(), "production" | "reference-memory"),
        "XREF_145_MODE must be production or reference-memory"
    );
    let refs = env_usize("XREF_145_REFS", 500_000);
    let files = env_usize("XREF_145_FILES", (refs / 50).max(1));
    let symbols = env_usize("XREF_145_SYMBOLS", 64);
    let seed = env_usize("XREF_145_SEED", 142) as u64;
    let scratch_from_env = std::env::var("XREF_145_SCALE_DIR").ok();
    let _tmp_guard = if scratch_from_env.is_none() {
        Some(tempfile::tempdir().unwrap())
    } else {
        None
    };
    let scratch: PathBuf = match scratch_from_env {
        Some(path) => PathBuf::from(path),
        None => _tmp_guard.as_ref().unwrap().path().to_path_buf(),
    };
    fs::create_dir_all(&scratch).unwrap();
    let db_path = scratch.join("scale.sqlite");
    assert!(
        !db_path.exists(),
        "refusing to overwrite existing DB {}; use a fresh XREF_145_SCALE_DIR",
        db_path.display()
    );
    let sqlite_tmp = scratch.join("sqlite-tmp");
    if std::env::var_os("SQLITE_TMPDIR").is_none() {
        fs::create_dir_all(&sqlite_tmp).unwrap();
        // Process is single-threaded here and this is an isolated ignored test.
        unsafe {
            std::env::set_var("SQLITE_TMPDIR", &sqlite_tmp);
        }
    }
    let temp_dir = PathBuf::from(std::env::var("SQLITE_TMPDIR").unwrap());
    fs::create_dir_all(&temp_dir).unwrap();

    let generate_start = Instant::now();
    {
        let store = Store::create(&db_path).unwrap();
        generate_fixture(&store, refs, files, symbols, seed).unwrap();
    }
    let generate_ms = generate_start.elapsed().as_secs_f64() * 1000.0;

    let monitor = TempMonitor::start(temp_dir.clone());
    let rebuild_start = Instant::now();
    let (caller_before, caller_after, sqlite_version, maps_peak, highwater) =
        if mode == "production" {
            let mut store = Store::open_rw(&db_path).unwrap();
            let before: i32 = store
                .conn()
                .query_row("PRAGMA temp_store", [], |r| r.get(0))
                .unwrap();
            let sqlite_version = unsafe {
                std::ffi::CStr::from_ptr(rusqlite::ffi::sqlite3_libversion())
                    .to_string_lossy()
                    .into_owned()
            };
            let ctx = install_maps_sampler(store.conn());
            store.rebuild_ref_occurrence_keys().unwrap();
            remove_maps_sampler(store.conn());
            let maps_peak = sample_maps_now(&ctx);
            let after: i32 = store
                .conn()
                .query_row("PRAGMA temp_store", [], |r| r.get(0))
                .unwrap();
            let highwater = sqlite_highwater();
            drop(store);
            (before, after, sqlite_version, maps_peak, highwater)
        } else {
            let conn = Connection::open(&db_path).unwrap();
            let before: i32 = conn
                .query_row("PRAGMA temp_store", [], |r| r.get(0))
                .unwrap();
            conn.execute_batch("PRAGMA temp_store=MEMORY").unwrap();
            let sqlite_version = unsafe {
                std::ffi::CStr::from_ptr(rusqlite::ffi::sqlite3_libversion())
                    .to_string_lossy()
                    .into_owned()
            };
            let ctx = install_maps_sampler(&conn);
            conn.execute_batch("BEGIN").unwrap();
            conn.execute("DELETE FROM ref_occurrence_keys", []).unwrap();
            conn.execute(SQL_STMT1, []).unwrap();
            conn.execute("DELETE FROM ref_origin_occurrence_keys", [])
                .unwrap();
            conn.execute(SQL_STMT2, []).unwrap();
            conn.execute_batch(
                "INSERT INTO meta(key,value) VALUES('ref_occurrence_keys','1')
             ON CONFLICT(key) DO UPDATE SET value='1';
             INSERT INTO meta(key,value) VALUES('ref_origin_occurrence_keys','1')
             ON CONFLICT(key) DO UPDATE SET value='1';",
            )
            .unwrap();
            conn.execute_batch("COMMIT").unwrap();
            remove_maps_sampler(&conn);
            let maps_peak = sample_maps_now(&ctx);
            let after: i32 = conn
                .query_row("PRAGMA temp_store", [], |r| r.get(0))
                .unwrap();
            let highwater = sqlite_highwater();
            drop(conn);
            // reference-memory reports caller_before=2/driver=2 for comparison.
            (before, after, sqlite_version, maps_peak, highwater)
        };
    let rebuild_ms = rebuild_start.elapsed().as_secs_f64() * 1000.0;
    let (temp_peak_files, temp_peak_bytes) = monitor.finish();
    let leftover_files = fs::read_dir(&temp_dir).map(|d| d.count()).unwrap_or(0);

    let ro = Store::open(&db_path).unwrap();
    let (default_count, origin_count, digest) = posting_counts_and_digest(ro.conn());
    let vm_hwm_kb = proc_status_kb("VmHWM:");
    let vm_peak_kb = proc_status_kb("VmPeak:");
    let out = serde_json::json!({
        "mode": mode,
        "target_env": if cfg!(target_env = "musl") { "musl" } else if cfg!(target_env = "gnu") { "gnu" } else { "other" },
        "sqlite_version": sqlite_version,
        "refs": refs,
        "files": files,
        "symbols": symbols,
        "coverage": "mixed",
        "seed": seed,
        "schema_digest": blake3::hash(SCHEMA.as_bytes()).to_hex().to_string(),
        "generate_ms": generate_ms,
        "rebuild_ms": rebuild_ms,
        "caller_temp_store_before": caller_before,
        "caller_temp_store_after": caller_after,
        "maps_peak_during_rebuild": maps_peak.count,
        "maps_peak_virtual_bytes": maps_peak.virtual_bytes,
        "sqlite_memory_highwater_bytes": highwater,
        "proc_vm_hwm_kb": vm_hwm_kb,
        "proc_vm_peak_kb": vm_peak_kb,
        "temp_dir": temp_dir.display().to_string(),
        "temp_peak_files": temp_peak_files,
        "temp_peak_bytes": temp_peak_bytes,
        "temp_leftover_files": leftover_files,
        "posting_rows": {
            "ref_occurrence_keys": default_count,
            "ref_origin_occurrence_keys": origin_count,
        },
        "posting_digest_blake3": digest,
    });
    println!("{}", serde_json::to_string(&out).unwrap());
}
