//! Offline fixed-snapshot short/long substring routing probe (#115).
//!
//! Validation-only offline entry: `<3` UTF-8 bytes routes exclusively to the
//! accepted #108 bounded SQLite path; `>=3` bytes routes exclusively to the
//! #113 in-memory trigram prototype. One backend is called once per valid
//! query; results are never merged and backend partial/errors are never
//! retried on the other backend. No production search/HTTP/Web/schema/index
//! release/default-budget or persistent sidecar behavior is changed.

#![recursion_limit = "256"]

use std::collections::HashSet;
use std::fs;
use std::hint::black_box;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;

use xref_index::build_info;
use xref_index::symbol_substring_offline_router::OfflineSubstringRouter;
use xref_index::symbol_trigram_offline::{
    validate_report_output_path, write_report_new, OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED,
    OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED, OFFLINE_MAX_TOTAL_POSTINGS_READS, OFFLINE_TRIGRAM_K,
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
        "timing_note": "Rust offline routing probe single-process observations; no cache drop, no SLO/pass threshold",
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

fn baseline_work_json(
    work: &xref_index::symbol_substring::SymbolSubstringTopKWork,
) -> serde_json::Value {
    json!({
        "algorithm": work.algorithm,
        "scan_budget": work.scan_budget,
        "scanned_rows": work.scanned_rows,
        "matches_seen": work.matches_seen,
        "entries_returned": work.entries_returned,
        "cursor_probes": work.cursor_probes,
        "sqlite_vm_steps": work.sqlite_vm_steps,
    })
}

fn prototype_work_json(
    work: &xref_index::symbol_trigram_offline::OfflineTrigramQueryWork,
) -> serde_json::Value {
    json!({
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
    })
}

fn to_ns(nanos: u128) -> u64 {
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

fn main() -> Result<()> {
    let probe_started = Instant::now();
    let (index_dir, snapshot, query_path, repeats, out) = parse_args()?;
    let output_target =
        match out.as_ref() {
            Some(path) => Some(validate_report_output_path(&index_dir, path).with_context(
                || format!("invalid router probe report output path {}", path.display()),
            )?),
            None => None,
        };
    let queries = load_queries(&query_path)?;
    let probe_environment = environment();
    let (rss_before_open_kb, vm_hwm_before_open_kb) = read_proc_memory_kb();

    let init_started = Instant::now();
    let router =
        OfflineSubstringRouter::open_generation(&index_dir, &snapshot).with_context(|| {
            format!(
                "open offline substring router for generation {snapshot} in {}",
                index_dir.display()
            )
        })?;
    let outer_init_wall_ns = to_ns(init_started.elapsed().as_nanos());
    let (rss_after_init_kb, vm_hwm_after_init_kb) = read_proc_memory_kb();
    let binding = router.binding();
    let init = router.init_measurements();
    let prototype_build = router.prototype_build_measurements();
    let prototype_stats = router.prototype_stats();
    let logical_memory = router.prototype_logical_memory();

    let pin = router.snapshot_id().to_string();
    let mut results = Vec::with_capacity(queries.len());
    for (id, query) in &queries {
        let (short_before, long_before) = router.backend_call_counts();
        let started = Instant::now();
        let first = router
            .query(&pin, query)
            .with_context(|| format!("routed query {id:?} ({query:?}) failed"))?;
        let first_elapsed_ns = to_ns(started.elapsed().as_nanos());
        let mut samples = Vec::with_capacity(repeats);
        for _ in 0..repeats {
            let repeat_started = Instant::now();
            let page = router
                .query(&pin, query)
                .with_context(|| format!("routed repeat query {id:?} failed"))?;
            let elapsed = to_ns(repeat_started.elapsed().as_nanos());
            black_box(&page);
            if page != first {
                bail!("non-deterministic routed repeat result for query {id:?}");
            }
            samples.push(elapsed);
        }
        let (short_after, long_after) = router.backend_call_counts();
        let (work_backend, work) = match (
            first.backend.as_str(),
            &first.baseline_108,
            &first.prototype_113,
        ) {
            (backend, Some(page), None) => (backend, baseline_work_json(&page.work)),
            (backend, None, Some(page)) => (backend, prototype_work_json(&page.work)),
            _ => bail!("router result must carry exactly one selected backend page"),
        };
        results.push(json!({
            "id": id,
            "query": query,
            "query_bytes_len": query.len(),
            "snapshot_id": &first.snapshot_id,
            "backend": first.backend.as_str(),
            "work_backend": work_backend,
            "outcome": first.outcome_str(),
            "partial_reason": first.partial_reason_str(),
            "entries": entries_json(first.entries()),
            "work": work,
            "calls_after": {
                "baseline_108_short": short_after,
                "prototype_113_long": long_after,
            },
            "calls_before": {
                "baseline_108_short": short_before,
                "prototype_113_long": long_before,
            },
            "first_elapsed_ns": first_elapsed_ns,
            "repeat_count": samples.len(),
            "repeat_elapsed_ns": latency_summary(&samples),
            "repeat_samples_ns": samples,
        }));
    }
    let (rss_after_queries_kb, vm_hwm_after_queries_kb) = read_proc_memory_kb();
    let peak_rss_kb = vm_hwm_after_queries_kb
        .or(vm_hwm_after_init_kb)
        .or(vm_hwm_before_open_kb);
    let (short_calls, long_calls) = router.backend_call_counts();
    let build_info = build_info();
    let report = json!({
        "schema_version": 1,
        "kind": "openxref-symbol-substring-offline-router-probe",
        "tool": {
            "source": "crates/xref-index/examples/symbol_substring_offline_router_probe.rs",
            "version": build_info.version,
            "commit": build_info.commit,
            "dirty": build_info.dirty,
            "index_format": build_info.index_format,
        },
        "snapshot_id": snapshot,
        "binding": {
            "snapshot_id": router.snapshot_id(),
            "baseline_snapshot_id": router.baseline_snapshot_id(),
            "prototype_snapshot_id": router.prototype_snapshot_id(),
            "database_path": &binding.database_path,
            "read_only": binding.read_only,
            "symbol_count": binding.symbol_count,
            "symbol_table_fingerprint_algorithm": &binding.symbol_table_fingerprint_algorithm,
            "symbol_table_fingerprint": &binding.symbol_table_fingerprint,
        },
        "init": {
            "outer_init_wall_ns": outer_init_wall_ns,
            "open_baseline_108_ns": init.open_baseline_108_ns,
            "open_prototype_113_ns": init.open_prototype_113_ns,
            "total_init_ns": init.total_init_ns,
            "rss_before_kb": init.rss_before_kb,
            "vm_hwm_before_kb": init.vm_hwm_before_kb,
            "rss_after_baseline_kb": init.rss_after_baseline_kb,
            "vm_hwm_after_baseline_kb": init.vm_hwm_after_baseline_kb,
            "rss_after_prototype_kb": init.rss_after_prototype_kb,
            "vm_hwm_after_prototype_kb": init.vm_hwm_after_prototype_kb,
            "prototype_build": {
                "open_searcher_ns": prototype_build.open_searcher_ns,
                "load_symbols_ns": prototype_build.load_symbols_ns,
                "sort_symbols_ns": prototype_build.sort_symbols_ns,
                "symbol_table_fingerprint_ns": prototype_build.symbol_table_fingerprint_ns,
                "build_postings_ns": prototype_build.build_postings_ns,
                "total_build_ns": prototype_build.total_build_ns,
                "stats": {
                    "symbols_total": prototype_stats.symbols_total,
                    "symbols_skipped_short_than_3_bytes": prototype_stats.symbols_skipped_short_than_3_bytes,
                    "symbols_indexed_with_trigrams": prototype_stats.symbols_indexed_with_trigrams,
                    "raw_trigram_occurrences": prototype_stats.raw_trigram_occurrences,
                    "duplicate_occurrences_removed_within_symbol": prototype_stats.duplicate_occurrences_removed_within_symbol,
                    "distinct_grams": prototype_stats.distinct_grams,
                    "postings_entries": prototype_stats.postings_entries,
                    "min_postings_length": prototype_stats.min_postings_length,
                    "max_postings_length": prototype_stats.max_postings_length,
                    "mean_postings_length": prototype_stats.mean_postings_length,
                },
                "logical_memory": {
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
            },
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
            "measurement": "Linux /proc/self/status VmRSS/VmHWM in this Rust routing probe process; includes both backends, binary, runtime, allocator and open history; separate from logical_memory",
            "rss_before_open_kb": rss_before_open_kb,
            "vm_hwm_before_open_kb": vm_hwm_before_open_kb,
            "rss_after_init_kb": rss_after_init_kb,
            "vm_hwm_after_init_kb": vm_hwm_after_init_kb,
            "rss_after_queries_kb": rss_after_queries_kb,
            "vm_hwm_after_queries_kb": vm_hwm_after_queries_kb,
            "peak_rss_kb": peak_rss_kb,
            "peak_rss_source": if vm_hwm_after_queries_kb.is_some() { "VmHWM" } else { "unavailable" },
        },
        "backend_call_counts": {
            "baseline_108_short": short_calls,
            "prototype_113_long": long_calls,
        },
        "query_count": results.len(),
        "queries": results,
        "total_probe_wall_ns": to_ns(probe_started.elapsed().as_nanos()),
    });
    let text = serde_json::to_string_pretty(&report)? + "\n";
    if let Some(path) = output_target {
        write_report_new(&path, &text)
            .with_context(|| format!("write router probe output {}", path.display()))?;
    } else {
        io::stdout().write_all(text.as_bytes())?;
    }
    Ok(())
}
