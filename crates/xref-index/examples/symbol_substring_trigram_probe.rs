//! Offline Rust UTF-8 trigram candidate probe and cost measurement (#113).
//!
//! This example is benchmark/probe tooling only: it opens one explicitly pinned
//! generation read-only through the snapshot-bound offline entry, builds the
//! in-memory trigram index once, runs a fixed literal query file and writes a
//! JSON report (no persistent sidecar, no schema/index/service/API/Web change).
//! It never writes CURRENT or the SQLite snapshot.
//!
//! Build and run:
//!   cargo build --release --locked -p xref-index \
//!     --example symbol_substring_trigram_probe
//!   target/release/examples/symbol_substring_trigram_probe \
//!     --index <index-dir> --snapshot <generation> \
//!     --queries tools/symbol-substring-trigram-probe-queries.json \
//!     --repeats 100 --out rust-probe.json

use std::collections::HashSet;
use std::fs;
use std::hint::black_box;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;

use xref_index::build_info;
use xref_index::symbol_trigram_offline::{
    validate_report_output_path, write_report_new, OfflineTrigramIndex,
    OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED, OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
    OFFLINE_MAX_TOTAL_POSTINGS_READS, OFFLINE_TRIGRAM_K,
};

fn parse_args() -> Result<(PathBuf, String, PathBuf, usize, Option<PathBuf>)> {
    let mut index: Option<PathBuf> = None;
    let mut snapshot: Option<String> = None;
    let mut queries: Option<PathBuf> = None;
    let mut repeats = 100usize;
    let mut out: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| -> Result<String> {
            args.next()
                .ok_or_else(|| anyhow!("missing value for {name}"))
        };
        match arg.as_str() {
            "--index" => index = Some(PathBuf::from(value("--index")?)),
            "--snapshot" => snapshot = Some(value("--snapshot")?),
            "--queries" => queries = Some(PathBuf::from(value("--queries")?)),
            "--repeats" => {
                repeats = value("--repeats")?
                    .parse::<usize>()
                    .context("--repeats must be a positive integer")?;
            }
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            other => bail!("unknown argument: {other}"),
        }
    }
    let index = index.ok_or_else(|| anyhow!("--index is required"))?;
    let snapshot = snapshot.ok_or_else(|| anyhow!("--snapshot is required"))?;
    if snapshot.is_empty() {
        bail!("--snapshot must be non-empty");
    }
    let queries = queries.ok_or_else(|| anyhow!("--queries is required"))?;
    if !(1..=10_000).contains(&repeats) {
        bail!("--repeats must be in 1..=10000");
    }
    Ok((index, snapshot, queries, repeats, out))
}

fn load_queries(path: &Path) -> Result<Vec<(String, String)>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("read query file {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text).context("parse query file JSON")?;
    let items = value
        .get("queries")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| anyhow!("query file must contain a 'queries' array"))?;
    if items.is_empty() {
        bail!("query file has no queries");
    }
    let mut out = Vec::with_capacity(items.len());
    let mut seen_ids = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow!("queries[{index}].id must be a string"))?;
        let query = item
            .get("query")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow!("queries[{index}].query must be a string"))?;
        if id.is_empty() || !seen_ids.insert(id.to_string()) {
            bail!("query id {id:?} is empty or duplicated");
        }
        if query.is_empty() {
            bail!("query {id:?} must be non-empty");
        }
        out.push((id.to_string(), query.to_string()));
    }
    Ok(out)
}

fn read_proc_memory_kb() -> (Option<u64>, Option<u64>) {
    let mut rss = None;
    let mut hwm = None;
    let Ok(text) = fs::read_to_string("/proc/self/status") else {
        return (rss, hwm);
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok());
        }
    }
    (rss, hwm)
}

fn environment() -> serde_json::Value {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|text| text.trim().to_string());
    let mut cpu_model = None;
    if let Ok(text) = fs::read_to_string("/proc/cpuinfo") {
        for line in text.lines() {
            if let Some((key, value)) = line.split_once(':') {
                if key.trim() == "model name" {
                    cpu_model = Some(value.trim().to_string());
                    break;
                }
            }
        }
    }
    let mut ram_total_kb = None;
    if let Ok(text) = fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                ram_total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<u64>().ok());
                break;
            }
        }
    }
    let load_average = fs::read_to_string("/proc/loadavg").ok().and_then(|text| {
        let values: Vec<f64> = text
            .split_whitespace()
            .take(3)
            .filter_map(|value| value.parse::<f64>().ok())
            .collect();
        if values.len() == 3 {
            Some(values)
        } else {
            None
        }
    });
    let cpu_count = std::thread::available_parallelism()
        .ok()
        .map(|value| value.get());
    json!({
        "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "kernel_release": kernel,
        "cpu_model": cpu_model,
        "cpu_count": cpu_count,
        "ram_total_kb": ram_total_kb,
        "load_average_start": load_average,
        "os_page_cache_dropped": false,
        "timing_note": "Rust offline probe single-process observations; no cache drop, no SLO/pass threshold",
    })
}

fn percentile(sorted: &[u64], p: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = ((p * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted.get(rank).copied()
}

fn latency_summary(samples: &[u64]) -> serde_json::Value {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let sum: u128 = samples.iter().map(|&value| value as u128).sum();
    let mean = if samples.is_empty() {
        None
    } else {
        Some((sum as f64) / (samples.len() as f64))
    };
    json!({
        "repeat_count": samples.len(),
        "min_ns": sorted.first().copied(),
        "p50_ns": percentile(&sorted, 0.50),
        "p95_ns": percentile(&sorted, 0.95),
        "p99_ns": percentile(&sorted, 0.99),
        "max_ns": sorted.last().copied(),
        "mean_ns": mean,
        "sum_ns": sum as u64,
    })
}

fn entries_json(
    entries: &[xref_index::symbol_substring::SymbolSubstringEntry],
) -> Vec<serde_json::Value> {
    entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect()
}

fn main() -> Result<()> {
    let probe_started = Instant::now();
    let (index_dir, snapshot, query_path, repeats, out) = parse_args()?;
    // Report output must be outside the read-only index tree and must be a
    // fresh path created without overwriting. Validate before any work.
    let output_target = match out.as_ref() {
        Some(path) => Some(
            validate_report_output_path(&index_dir, path)
                .with_context(|| format!("invalid probe report output path {}", path.display()))?,
        ),
        None => None,
    };
    let queries = load_queries(&query_path)?;
    let probe_environment = environment();
    let (rss_before_open_kb, vm_hwm_before_open_kb) = read_proc_memory_kb();

    let index = OfflineTrigramIndex::open_generation(&index_dir, &snapshot).with_context(|| {
        format!(
            "open bound offline trigram generation {snapshot} in {}",
            index_dir.display()
        )
    })?;
    let binding = index.binding();
    let build = index.build_measurements();
    let stats = index.stats();
    let logical_memory = index.logical_memory();
    let (rss_after_build_kb, vm_hwm_after_build_kb) = read_proc_memory_kb();

    let mut results = Vec::with_capacity(queries.len());
    let pin = index.snapshot_id().to_string();
    for (id, query) in &queries {
        let started = Instant::now();
        let first = index
            .query(&pin, query)
            .with_context(|| format!("query {id:?} ({query:?}) failed"))?;
        let first_elapsed_ns = to_ns(started.elapsed().as_nanos());
        let mut samples = Vec::with_capacity(repeats);
        for _ in 0..repeats {
            let repeat_started = Instant::now();
            let page = index
                .query(&pin, query)
                .with_context(|| format!("repeat query {id:?} failed"))?;
            let elapsed = to_ns(repeat_started.elapsed().as_nanos());
            black_box(&page);
            if page != first {
                bail!("non-deterministic repeat result for query {id:?}");
            }
            samples.push(elapsed);
        }
        let work = &first.work;
        results.push(json!({
            "id": id,
            "query": query,
            "snapshot_id": &first.snapshot_id,
            "outcome": first.outcome.as_str(),
            "partial_reason": first.partial_reason.map(|reason| reason.as_str()),
            "entries": entries_json(&first.entries),
            "work": {
                "algorithm": work.algorithm,
                "trigram_bytes": work.trigram_bytes,
                "k": work.k,
                "max_postings_entries_accessed": work.max_postings_entries_accessed,
                "max_total_postings_reads": work.max_total_postings_reads,
                "max_candidate_rows_accessed": work.max_candidate_rows_accessed,
                "query_bytes_len": work.query_bytes_len,
                "query_trigram_occurrences": work.query_trigram_occurrences,
                "distinct_query_trigrams": work.distinct_query_trigrams,
                "postings_lists_fetched": work.postings_lists_fetched,
                "missing_trigram_count": work.missing_trigram_count,
                "postings_entries_accessed": work.postings_entries_accessed,
                "total_postings_reads": work.total_postings_reads,
                "postings_membership_probes": work.postings_membership_probes,
                "postings_membership_equality_reads": work.postings_membership_equality_reads,
                "gram_membership_checks": work.gram_membership_checks,
                "candidate_rows_accessed": work.candidate_rows_accessed,
                "exact_matches_seen": work.exact_matches_seen,
                "entries_returned": work.entries_returned,
                "driver_gram_hex": work.driver_gram_hex,
                "driver_postings_length": work.driver_postings_length,
            },
            "first_elapsed_ns": first_elapsed_ns,
            "repeat_count": samples.len(),
            "repeat_elapsed_ns": latency_summary(&samples),
            "repeat_samples_ns": samples,
        }));
    }
    let (rss_after_queries_kb, vm_hwm_after_queries_kb) = read_proc_memory_kb();
    let peak_rss_kb = vm_hwm_after_queries_kb
        .or(vm_hwm_after_build_kb)
        .or(vm_hwm_before_open_kb);
    let build_info = build_info();
    let report = json!({
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-rust-probe",
        "tool": {
            "source": "crates/xref-index/examples/symbol_substring_trigram_probe.rs",
            "version": build_info.version,
            "commit": build_info.commit,
            "dirty": build_info.dirty,
            "index_format": build_info.index_format,
        },
        "snapshot_id": snapshot,
        "binding": {
            "snapshot_id": &binding.snapshot_id,
            "database_path": &binding.database_path,
            "read_only": binding.read_only,
            "symbol_count": binding.symbol_count,
            "symbol_table_fingerprint_algorithm": &binding.symbol_table_fingerprint_algorithm,
            "symbol_table_fingerprint": &binding.symbol_table_fingerprint,
        },
        "budgets": {
            "k": OFFLINE_TRIGRAM_K,
            "max_postings_entries_accessed": OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
            "max_total_postings_reads": OFFLINE_MAX_TOTAL_POSTINGS_READS,
            "max_candidate_rows_accessed": OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED,
        },
        "repeats": repeats,
        "environment": probe_environment,
        "memory_process": {
            "measurement": "Linux /proc/self/status VmRSS/VmHWM in this Rust probe process; includes binary, runtime, allocator and SQLite/open history; separate from logical_memory below",
            "rss_before_open_kb": rss_before_open_kb,
            "vm_hwm_before_open_kb": vm_hwm_before_open_kb,
            "rss_after_build_kb": rss_after_build_kb,
            "vm_hwm_after_build_kb": vm_hwm_after_build_kb,
            "rss_after_queries_kb": rss_after_queries_kb,
            "vm_hwm_after_queries_kb": vm_hwm_after_queries_kb,
            "peak_rss_kb": peak_rss_kb,
            "peak_rss_source": if vm_hwm_after_queries_kb.is_some() { "VmHWM" } else { "unavailable" },
        },
        "build": {
            "open_searcher_ns": build.open_searcher_ns,
            "load_symbols_ns": build.load_symbols_ns,
            "sort_symbols_ns": build.sort_symbols_ns,
            "symbol_table_fingerprint_ns": build.symbol_table_fingerprint_ns,
            "build_postings_ns": build.build_postings_ns,
            "total_build_ns": build.total_build_ns,
            "rss_before_kb": build.rss_before_kb,
            "vm_hwm_before_kb": build.vm_hwm_before_kb,
            "rss_after_open_kb": build.rss_after_open_kb,
            "rss_after_symbols_load_kb": build.rss_after_symbols_load_kb,
            "rss_after_store_drop_kb": build.rss_after_store_drop_kb,
            "rss_after_sort_kb": build.rss_after_sort_kb,
            "rss_after_index_build_kb": build.rss_after_index_build_kb,
            "vm_hwm_after_index_build_kb": build.vm_hwm_after_index_build_kb,
            "logical_memory": {
                "measurement": "Structural estimate only: string/ordinal payload lengths + struct sizes + HashMap bucket estimate; excludes allocator metadata/slack and SQLite buffers; not process RSS",
                "binding_text_bytes": logical_memory.binding_text_bytes,
                "symbols_vec_struct_bytes": logical_memory.symbols_vec_struct_bytes,
                "symbol_struct_bytes": logical_memory.symbol_struct_bytes,
                "symbol_text_payload_bytes": logical_memory.symbol_text_payload_bytes,
                "postings_hashmap_struct_bytes": logical_memory.postings_hashmap_struct_bytes,
                "hashmap_capacity_entries": logical_memory.hashmap_capacity_entries,
                "hashmap_bucket_estimate_bytes": logical_memory.hashmap_bucket_estimate_bytes,
                "postings_gram_key_bytes": logical_memory.postings_gram_key_bytes,
                "postings_vec_header_bytes": logical_memory.postings_vec_header_bytes,
                "postings_ordinal_payload_bytes": logical_memory.postings_ordinal_payload_bytes,
                "total_estimated_bytes": logical_memory.total_estimated_bytes,
            },
            "stats": {
                "symbols_total": stats.symbols_total,
                "symbols_skipped_short_than_3_bytes": stats.symbols_skipped_short_than_3_bytes,
                "symbols_indexed_with_trigrams": stats.symbols_indexed_with_trigrams,
                "raw_trigram_occurrences": stats.raw_trigram_occurrences,
                "duplicate_occurrences_removed_within_symbol": stats.duplicate_occurrences_removed_within_symbol,
                "distinct_grams": stats.distinct_grams,
                "postings_entries": stats.postings_entries,
                "min_postings_length": stats.min_postings_length,
                "max_postings_length": stats.max_postings_length,
                "mean_postings_length": stats.mean_postings_length,
            },
        },
        "query_count": results.len(),
        "queries": results,
        "total_probe_wall_ns": to_ns(probe_started.elapsed().as_nanos()),
    });
    let text = serde_json::to_string_pretty(&report)? + "\n";
    if let Some(path) = output_target {
        write_report_new(&path, &text)
            .with_context(|| format!("write probe output {}", path.display()))?;
    } else {
        io::stdout().write_all(text.as_bytes())?;
    }
    Ok(())
}

fn to_ns(nanos: u128) -> u64 {
    u64::try_from(nanos).unwrap_or(u64::MAX)
}
