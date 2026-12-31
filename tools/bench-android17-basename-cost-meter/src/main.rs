//! Independent library-level measurement meter for #280.
//!
//! This binary is measurement-only: it links `xref-index` from one exact
//! checkout, opens one existing immutable generation read-only, reports
//! process memory + `DirectoryIndexStats`, and executes a JSON list of
//! unscoped / (candidate-only, feature-gated) mount-scoped basename queries.
//! It never writes the index, never reads source files, and does not change
//! production routes, APIs, defaults, or the on-disk format.
//!
//! Build variants:
//! - baseline/default (no `mount_scoped`): only unscoped `file_basename_top_k`
//!   and the common `DirectoryIndexStats` fields are compiled in;
//! - candidate (`--features mount_scoped`): adds `file_basename_top_k_in_mount`
//!   and the three #278 scoped stats fields.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use xref_index::search::Searcher;

#[derive(Debug, Deserialize)]
struct QueryInput {
    id: String,
    kind: String,
    #[allow(dead_code)]
    #[serde(default)]
    mount: Option<String>,
    basename: String,
    limit: usize,
    #[allow(dead_code)]
    #[serde(default)]
    requested_pin: Option<String>,
}

#[derive(Debug, Deserialize)]
struct QueryBatch {
    #[serde(default)]
    queries: Vec<QueryInput>,
}

#[derive(Debug, Serialize)]
struct MemorySnapshot {
    rss_bytes: Option<u64>,
    peak_rss_bytes: Option<u64>,
    pss_bytes: Option<u64>,
    private_bytes: Option<u64>,
}

fn build_info_json() -> Value {
    let info = xref_index::build_info();
    json!({
        "version": info.version,
        "commit": info.commit,
        "dirty": info.dirty,
        "index_format": info.index_format,
    })
}

#[cfg(target_os = "linux")]
fn read_mem_kb(path: &str, keys: &[&str]) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        for key in keys {
            if let Some(rest) = line.strip_prefix(key) {
                let value = rest
                    .trim()
                    .split_whitespace()
                    .next()
                    .and_then(|raw| raw.parse::<u64>().ok())?;
                return Some(value.saturating_mul(1024));
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn memory_snapshot() -> MemorySnapshot {
    MemorySnapshot {
        rss_bytes: read_mem_kb("/proc/self/status", &["VmRSS:"]),
        peak_rss_bytes: read_mem_kb("/proc/self/status", &["VmHWM:"]),
        pss_bytes: read_mem_kb("/proc/self/smaps_rollup", &["Pss:"]),
        private_bytes: read_mem_kb("/proc/self/status", &["RssAnon:"]),
    }
}

#[cfg(windows)]
mod windows_memory {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
    }

    #[link(name = "psapi")]
    extern "system" {
        fn GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    pub fn snapshot() -> (Option<u64>, Option<u64>, Option<u64>) {
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<ProcessMemoryCounters>() as u32,
            )
        };
        if ok == 0 {
            (None, None, None)
        } else {
            (
                Some(counters.working_set_size as u64),
                Some(counters.peak_working_set_size as u64),
                Some(counters.pagefile_usage as u64),
            )
        }
    }
}

#[cfg(windows)]
fn memory_snapshot() -> MemorySnapshot {
    let (rss, peak, private) = windows_memory::snapshot();
    MemorySnapshot {
        rss_bytes: rss,
        peak_rss_bytes: peak,
        pss_bytes: None,
        private_bytes: private,
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn memory_snapshot() -> MemorySnapshot {
    MemorySnapshot {
        rss_bytes: None,
        peak_rss_bytes: None,
        pss_bytes: None,
        private_bytes: None,
    }
}

fn directory_stats_json(searcher: &Searcher) -> Value {
    let stats = searcher.directory_index_stats();
    let mut map = Map::new();
    map.insert("directory_nodes".to_string(), json!(stats.directory_nodes));
    map.insert("child_dir_links".to_string(), json!(stats.child_dir_links));
    map.insert("file_links".to_string(), json!(stats.file_links));
    map.insert(
        "estimated_heap_bytes".to_string(),
        json!(stats.estimated_heap_bytes),
    );
    map.insert("basename_keys".to_string(), json!(stats.basename_keys));
    map.insert(
        "basename_file_links".to_string(),
        json!(stats.basename_file_links),
    );
    map.insert(
        "basename_estimated_heap_bytes".to_string(),
        json!(stats.basename_estimated_heap_bytes),
    );
    map.insert(
        "basename_sorted_keys_estimated_heap_bytes".to_string(),
        json!(stats.basename_sorted_keys_estimated_heap_bytes),
    );
    map.insert(
        "directory_paths_sorted_estimated_heap_bytes".to_string(),
        json!(stats.directory_paths_sorted_estimated_heap_bytes),
    );
    #[cfg(feature = "mount_scoped")]
    {
        map.insert(
            "mount_basename_keys".to_string(),
            json!(stats.mount_basename_keys),
        );
        map.insert(
            "mount_basename_file_links".to_string(),
            json!(stats.mount_basename_file_links),
        );
        map.insert(
            "mount_basename_estimated_heap_bytes".to_string(),
            json!(stats.mount_basename_estimated_heap_bytes),
        );
    }
    #[cfg(not(feature = "mount_scoped"))]
    {
        map.insert("mount_basename_keys".to_string(), Value::Null);
        map.insert("mount_basename_file_links".to_string(), Value::Null);
        map.insert(
            "mount_basename_estimated_heap_bytes".to_string(),
            Value::Null,
        );
    }
    Value::Object(map)
}

fn entries_json(entries: &[xref_index::tree_index::BasenameEntry]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|entry| {
                json!({
                    "file_id": entry.file_id,
                    "path": entry.path,
                    "lang": entry.lang,
                    "size": entry.size,
                    "mtime": entry.mtime,
                })
            })
            .collect(),
    )
}

fn unscoped_work_json(work: &xref_index::tree_index::BasenameTopKWork) -> Value {
    json!({
        "algorithm": work.algorithm,
        "bucket_lookups": work.bucket_lookups,
        "candidate_entries_accessed": work.candidate_entries_accessed,
        "path_comparisons": work.path_comparisons,
        "entries_returned": work.entries_returned,
    })
}

#[cfg(feature = "mount_scoped")]
fn scoped_work_json(work: &xref_index::tree_index::BasenameMountTopKWork) -> Value {
    json!({
        "algorithm": work.algorithm,
        "selector_validation_probes": work.selector_validation_probes,
        "mount_scope_lookups": work.mount_scope_lookups,
        "bucket_lookups": work.bucket_lookups,
        "ownership_checks": work.ownership_checks,
        "candidate_entries_accessed": work.candidate_entries_accessed,
        "path_comparisons": work.path_comparisons,
        "entries_returned": work.entries_returned,
    })
}

#[cfg(feature = "mount_scoped")]
fn scoped_error_kind(error: &xref_index::search::BasenameMountQueryError) -> &'static str {
    use xref_index::search::BasenameMountQueryError as E;
    match error {
        E::SnapshotMismatch { .. } => "SnapshotMismatch",
        E::EmptyMountSelector => "EmptyMountSelector",
        E::InvalidMountSelector { .. } => "InvalidMountSelector",
        E::WorkspaceMountCatalogUnavailable { .. } => "WorkspaceMountCatalogUnavailable",
        E::UnsupportedWorkspaceMountCatalog { .. } => "UnsupportedWorkspaceMountCatalog",
        E::UnknownMount { .. } => "UnknownMount",
        E::MountNotInCapturedSelection { .. } => "MountNotInCapturedSelection",
        E::InvalidLimit { .. } => "InvalidLimit",
        E::InvalidBasename { .. } => "InvalidBasename",
        E::MissingMetadata { .. } => "MissingMetadata",
    }
}

#[cfg(feature = "mount_scoped")]
fn run_scoped_query(
    searcher: &Searcher,
    query: &QueryInput,
    loaded_pin: &str,
) -> (Value, Option<u64>, Option<u64>) {
    let mount = query.mount.clone().unwrap_or_default();
    let requested_pin = query
        .requested_pin
        .as_deref()
        .unwrap_or(loaded_pin)
        .to_string();
    let started = Instant::now();
    let result = searcher.file_basename_top_k_in_mount(
        &requested_pin,
        &mount,
        &query.basename,
        Some(query.limit),
    );
    let elapsed_ns = started.elapsed().as_nanos() as u64;
    match result {
        Ok(page) => {
            let rows = page.entries.len() as u64;
            let out = json!({
                "id": query.id,
                "kind": "scoped",
                "status": "ok",
                "elapsed_ns": elapsed_ns,
                "limit": page.limit,
                "snapshot_id_echo_matches_requested": page.snapshot_id == requested_pin,
                "snapshot_id_echo": page.snapshot_id,
                "mount_echo": page.mount,
                "basename_echo": page.basename,
                "entries": entries_json(&page.entries),
                "truncated": page.truncated,
                "work": scoped_work_json(&page.work),
            });
            (out, Some(elapsed_ns), Some(rows))
        }
        Err(error) => {
            let probes = error.selector_validation_probes();
            let out = json!({
                "id": query.id,
                "kind": "scoped",
                "status": "error",
                "elapsed_ns": elapsed_ns,
                "error_kind": scoped_error_kind(&error),
                "selector_validation_probes": probes,
            });
            (out, Some(elapsed_ns), None)
        }
    }
}

fn run_one(searcher: &Searcher, query: &QueryInput, _loaded_pin: &str) -> Value {
    match query.kind.as_str() {
        "unscoped" => {
            let started = Instant::now();
            let result = searcher.file_basename_top_k(&query.basename, Some(query.limit));
            let elapsed_ns = started.elapsed().as_nanos() as u64;
            match result {
                Ok(page) => json!({
                    "id": query.id,
                    "kind": "unscoped",
                    "status": "ok",
                    "elapsed_ns": elapsed_ns,
                    "limit": page.limit,
                    "entries": entries_json(&page.entries),
                    "truncated": page.truncated,
                    "work": unscoped_work_json(&page.work),
                }),
                Err(_) => json!({
                    "id": query.id,
                    "kind": "unscoped",
                    "status": "error",
                    "elapsed_ns": elapsed_ns,
                    "error_kind": "UnscopedQueryError",
                }),
            }
        }
        "scoped" => {
            #[cfg(feature = "mount_scoped")]
            {
                run_scoped_query(searcher, query, _loaded_pin).0
            }
            #[cfg(not(feature = "mount_scoped"))]
            {
                json!({
                    "id": query.id,
                    "kind": "scoped",
                    "status": "error",
                    "elapsed_ns": 0u64,
                    "error_kind": "MountScopedApiNotBuilt",
                })
            }
        }
        other => json!({
            "id": query.id,
            "kind": other,
            "status": "error",
            "elapsed_ns": 0u64,
            "error_kind": "UnknownQueryKind",
        }),
    }
}

fn print_build_info() {
    let value = json!({
        "type": "build_info",
        "meter_package": env!("CARGO_PKG_NAME"),
        "meter_version": env!("CARGO_PKG_VERSION"),
        "library": build_info_json(),
        "supports_mount_scoped": cfg!(feature = "mount_scoped"),
    });
    println!("{value}");
}

fn parse_args() -> Result<(PathBuf, String), String> {
    let mut args = std::env::args().skip(1);
    let mut index: Option<PathBuf> = None;
    let mut generation: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--index" => {
                let value = args.next().ok_or("--index requires a path")?;
                index = Some(PathBuf::from(value));
            }
            "--generation" => {
                let value = args.next().ok_or("--generation requires a pin")?;
                generation = Some(value);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    match (index, generation) {
        (Some(index), Some(generation)) if !generation.is_empty() => Ok((index, generation)),
        _ => Err("usage: xref-basename-cost-meter --index <dir> --generation <pin> | --print-build-info".to_string()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--print-build-info") {
        print_build_info();
        return;
    }
    let (index, generation) = match parse_args() {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let memory_start = memory_snapshot();
    let open_started = Instant::now();
    let searcher = match Searcher::open_generation_immutable(&index, &generation) {
        Ok(searcher) => searcher,
        Err(_) => {
            eprintln!("meter_open_failed");
            std::process::exit(3);
        }
    };
    let load_elapsed_ns = open_started.elapsed().as_nanos() as u64;
    let memory_after_load = memory_snapshot();
    let stats = directory_stats_json(&searcher);
    let loaded_pin = searcher.snapshot_id().to_string();
    let ready = json!({
        "event": "ready",
        "meter_package": env!("CARGO_PKG_NAME"),
        "meter_version": env!("CARGO_PKG_VERSION"),
        "supports_mount_scoped": cfg!(feature = "mount_scoped"),
        "library": build_info_json(),
        "load_elapsed_ns": load_elapsed_ns,
        "memory_start": memory_start,
        "memory_after_load": memory_after_load,
        "loaded_snapshot_id": loaded_pin,
        "loaded_snapshot_matches_requested": loaded_pin == generation,
        "file_count": searcher.file_count(),
        "directory_index_stats": stats,
        "directory_index_stats_kind": "in_memory_capacity_estimate_not_process_memory",
    });
    println!("{ready}");
    let _ = std::io::stdout().flush();

    let mut stdin_text = String::new();
    if std::io::stdin().read_to_string(&mut stdin_text).is_err() {
        eprintln!("meter_stdin_read_failed");
        std::process::exit(4);
    }
    let batch: QueryBatch = if stdin_text.trim().is_empty() {
        QueryBatch {
            queries: Vec::new(),
        }
    } else {
        match serde_json::from_str(&stdin_text) {
            Ok(batch) => batch,
            Err(_) => {
                eprintln!("meter_query_json_invalid");
                std::process::exit(5);
            }
        }
    };
    let mut results = Vec::with_capacity(batch.queries.len());
    for query in &batch.queries {
        results.push(run_one(&searcher, query, &loaded_pin));
    }
    let memory_end = memory_snapshot();
    let output = json!({
        "event": "results",
        "loaded_snapshot_id": loaded_pin,
        "memory_end": memory_end,
        "results": results,
    });
    println!("{output}");
    let _ = std::io::stdout().flush();
}
