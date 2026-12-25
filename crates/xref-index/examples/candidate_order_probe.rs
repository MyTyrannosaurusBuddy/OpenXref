//! Independent public diagnostic probe for fixed-snapshot candidate order
//! reuse (#168).
//!
//! Opens one explicit pinned generation through the public read-only immutable
//! `Searcher::open_generation_immutable` path, runs one query with warmups and
//! measured repeats through the normal `search` path paired with the opt-in
//! `search_with_phase_metrics` path, and prints an identity-bound JSON report
//! containing per-run wall/phase nanoseconds, candidate-order work counters,
//! semantic counters, outcome flags, full hit digest, returned hits, snapshot
//! load time and one-time candidate-order precompute stats.
//!
//! Diagnostic tooling only: not wired into HTTP/CLI and changes no default
//! search semantics or budgets.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use xref_index::build_info;
use xref_index::search::{
    byte_to_utf16_position, CandidateOrderStats, SearchHit, SearchOutcome, SearchPhaseMetrics,
    Searcher,
};
use xref_search::parse_query;

const PROBE_SCHEMA: &str = "openxref-candidate-order-probe-v1";
const PROBE_SCHEMA_VERSION: u32 = 1;
const MAX_LIMIT: usize = 1000;
const MAX_REPEATS: usize = 100;
const MAX_WARMUP: usize = 100;

#[derive(Debug)]
struct Args {
    index: PathBuf,
    snapshot: String,
    query: String,
    limit: usize,
    repeats: usize,
    warmup: usize,
}

fn usage() -> &'static str {
    "usage: candidate_order_probe --index <dir> --snapshot <generation> \
     --query <text> [--limit 1..=1000] [--repeats 1..=100] [--warmup 1..=100]"
}

fn parse_args() -> Result<Args> {
    let mut index: Option<PathBuf> = None;
    let mut snapshot: Option<String> = None;
    let mut query: Option<String> = None;
    let mut limit = 50usize;
    let mut repeats = 1usize;
    let mut warmup = 1usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| -> Result<String> {
            args.next()
                .ok_or_else(|| anyhow!("missing value for {name} ({})", usage()))
        };
        match arg.as_str() {
            "--index" => {
                if index.is_some() {
                    bail!("duplicate --index");
                }
                index = Some(PathBuf::from(value("--index")?));
            }
            "--snapshot" => {
                if snapshot.is_some() {
                    bail!("duplicate --snapshot");
                }
                snapshot = Some(value("--snapshot")?);
            }
            "--query" => {
                if query.is_some() {
                    bail!("duplicate --query");
                }
                query = Some(value("--query")?);
            }
            "--limit" => {
                limit = value("--limit")?
                    .parse::<usize>()
                    .context("--limit must be a positive integer")?;
            }
            "--repeats" => {
                repeats = value("--repeats")?
                    .parse::<usize>()
                    .context("--repeats must be a positive integer")?;
            }
            "--warmup" => {
                warmup = value("--warmup")?
                    .parse::<usize>()
                    .context("--warmup must be a positive integer")?;
            }
            other => bail!("unknown argument: {other} ({})", usage()),
        }
    }
    let index = index.ok_or_else(|| anyhow!("--index is required ({})", usage()))?;
    let snapshot = snapshot.ok_or_else(|| anyhow!("--snapshot is required ({})", usage()))?;
    let query = query.ok_or_else(|| anyhow!("--query is required ({})", usage()))?;
    if snapshot.is_empty() {
        bail!("--snapshot must be non-empty");
    }
    if query.trim().is_empty() {
        bail!("--query must be non-empty");
    }
    if !(1..=MAX_LIMIT).contains(&limit) {
        bail!("--limit must be in 1..={MAX_LIMIT}");
    }
    if !(1..=MAX_REPEATS).contains(&repeats) {
        bail!("--repeats must be in 1..={MAX_REPEATS}");
    }
    if !(1..=MAX_WARMUP).contains(&warmup) {
        bail!("--warmup must be in 1..={MAX_WARMUP}");
    }
    Ok(Args {
        index,
        snapshot,
        query,
        limit,
        repeats,
        warmup,
    })
}

fn phase_json(metrics: &SearchPhaseMetrics) -> Value {
    json!({
        "regex_compile_ns": metrics.regex_compile_ns,
        "candidate_trigram_eval_ns": metrics.candidate_trigram_eval_ns,
        "non_ascii_superset_ns": metrics.non_ascii_superset_ns,
        "candidate_order_ns": metrics.candidate_order_ns,
        "candidate_filter_ns": metrics.candidate_filter_ns,
        "content_read_ns": metrics.content_read_ns,
        "verify_match_ns": metrics.verify_match_ns,
        "hit_collect_ns": metrics.hit_collect_ns,
        "final_sort_ns": metrics.final_sort_ns,
    })
}

fn counts_json(metrics: &SearchPhaseMetrics) -> Value {
    json!({
        "candidate_files": metrics.candidate_files,
        "scanned_files": metrics.scanned_files,
        "content_read_files": metrics.content_read_files,
        "content_read_bytes": metrics.content_read_bytes,
        "files_matched": metrics.files_matched,
        "hits_returned": metrics.hits_returned,
        "non_ascii_files": metrics.non_ascii_files,
        "non_ascii_superset_applied": metrics.non_ascii_superset_applied,
        "full_scan": metrics.full_scan,
        "truncated": metrics.truncated,
    })
}

fn work_json(metrics: &SearchPhaseMetrics) -> Value {
    json!({
        "full_scan_direct": metrics.candidate_order_full_scan_direct,
        "rank_lookups": metrics.candidate_order_rank_lookups,
        "sorted_files": metrics.candidate_order_sorted_files,
    })
}

fn stats_json(stats: CandidateOrderStats) -> Value {
    json!({
        "files": stats.files,
        "file_scan_order_entries": stats.file_scan_order_entries,
        "file_scan_order_estimated_heap_bytes": stats.file_scan_order_estimated_heap_bytes,
        "doc_order_rank_entries": stats.doc_order_rank_entries,
        "doc_order_rank_estimated_heap_bytes": stats.doc_order_rank_estimated_heap_bytes,
        "estimated_heap_bytes": stats.estimated_heap_bytes,
        "order_sort_ns": stats.order_sort_ns,
        "rank_map_build_ns": stats.rank_map_build_ns,
        "precompute_ns": stats.precompute_ns,
    })
}

fn outcome_json(outcome: &SearchOutcome) -> Value {
    json!({
        "candidate_files": outcome.candidate_files,
        "scanned_files": outcome.scanned_files,
        "files_matched": outcome.files_matched,
        "hits_returned": outcome.hits.len(),
        "full_scan": outcome.full_scan,
        "truncated": outcome.truncated,
        "degraded": outcome.degraded,
    })
}

fn hits_json(searcher: &Searcher, hits: &[SearchHit]) -> Result<Vec<Value>> {
    let mut text_cache: HashMap<String, String> = HashMap::new();
    let mut out = Vec::with_capacity(hits.len());
    for hit in hits {
        if !text_cache.contains_key(&hit.path) {
            let bytes = searcher
                .read_file(&hit.path)
                .with_context(|| format!("read hit file {}", hit.path))?;
            text_cache.insert(
                hit.path.clone(),
                String::from_utf8_lossy(&bytes).into_owned(),
            );
        }
        let text = &text_cache[&hit.path];
        let (start_line, start_character) = byte_to_utf16_position(text, hit.start_byte as usize);
        let (end_line, end_character) = byte_to_utf16_position(text, hit.end_byte as usize);
        out.push(json!({
            "path": &hit.path,
            "line": hit.line,
            "col": hit.col,
            "start_byte": hit.start_byte,
            "end_byte": hit.end_byte,
            "start_line": start_line,
            "start_character": start_character,
            "end_line": end_line,
            "end_character": end_character,
            "text": &hit.text,
            "kind": &hit.kind,
            "highlight_start": hit.highlight_start,
            "highlight_end": hit.highlight_end,
        }));
    }
    Ok(out)
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn probe_binary_sha256() -> Result<String> {
    let exe = std::env::current_exe().context("resolve probe executable path")?;
    let bytes =
        fs::read(&exe).with_context(|| format!("read probe executable {}", exe.display()))?;
    Ok(sha256_hex(&bytes))
}

struct RunRecord {
    run: usize,
    wall_ns: u64,
    normal_wall_ns: u64,
    phase_ns: Value,
    work: Value,
    counts: Value,
    outcome: Value,
    outcome_struct: SearchOutcome,
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let index_meta = fs::metadata(&args.index)
        .with_context(|| format!("stat --index {}", args.index.display()))?;
    if !index_meta.is_dir() {
        bail!(
            "--index must be an existing directory: {}",
            args.index.display()
        );
    }
    let load_started = Instant::now();
    let searcher =
        Searcher::open_generation_immutable(&args.index, &args.snapshot).with_context(|| {
            format!(
                "open pinned generation {:?} in {}",
                args.snapshot,
                args.index.display()
            )
        })?;
    let snapshot_load_ns = load_started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
    if searcher.snapshot_id() != args.snapshot {
        bail!(
            "loaded snapshot {:?} does not match pinned {:?}",
            searcher.snapshot_id(),
            args.snapshot
        );
    }
    let query = parse_query(&args.query);
    if query.patterns().next().is_none() {
        bail!("--query must contain at least one full-text pattern");
    }
    let build = build_info();
    let probe_binary_sha256 = probe_binary_sha256()?;
    let candidate_order_stats = searcher.candidate_order_stats();

    for warmup_index in 0..args.warmup {
        let normal = searcher
            .search(&query, args.limit)
            .with_context(|| format!("normal warmup run {warmup_index} failed"))?;
        let (instrumented, _) = searcher
            .search_with_phase_metrics(&query, args.limit)
            .with_context(|| format!("instrumented warmup run {warmup_index} failed"))?;
        if normal != instrumented {
            bail!("normal/instrumented warmup outcomes differ");
        }
    }

    let mut run_records: Vec<RunRecord> = Vec::with_capacity(args.repeats);
    let mut canonical_outcome: Option<SearchOutcome> = None;
    let mut canonical_metrics: Option<SearchPhaseMetrics> = None;
    for run_index in 0..args.repeats {
        let normal_started = Instant::now();
        let normal_outcome = searcher
            .search(&query, args.limit)
            .with_context(|| format!("normal measured run {run_index} failed"))?;
        let normal_wall_ns = normal_started.elapsed().as_nanos().min(u64::MAX as u128) as u64;

        let started = Instant::now();
        let (outcome, metrics) = searcher
            .search_with_phase_metrics(&query, args.limit)
            .with_context(|| format!("instrumented measured run {run_index} failed"))?;
        let wall_ns = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        if normal_outcome != outcome {
            bail!("normal and instrumented outcomes differ on run {run_index}");
        }
        if let Some(previous) = &canonical_outcome {
            if previous != &outcome {
                bail!("non-deterministic search outcome between measured runs");
            }
        } else {
            canonical_outcome = Some(outcome.clone());
        }
        if let Some(previous) = &canonical_metrics {
            if previous.candidate_order_full_scan_direct != metrics.candidate_order_full_scan_direct
                || previous.candidate_order_rank_lookups != metrics.candidate_order_rank_lookups
                || previous.candidate_order_sorted_files != metrics.candidate_order_sorted_files
            {
                bail!("non-deterministic candidate order work counters");
            }
        } else {
            canonical_metrics = Some(metrics.clone());
        }
        let record = RunRecord {
            run: run_index,
            wall_ns,
            normal_wall_ns,
            phase_ns: phase_json(&metrics),
            work: work_json(&metrics),
            counts: counts_json(&metrics),
            outcome: outcome_json(&outcome),
            outcome_struct: outcome,
        };
        run_records.push(record);
    }
    let last = run_records
        .last()
        .ok_or_else(|| anyhow!("no measured runs"))?;
    let canonical_metrics = canonical_metrics.ok_or_else(|| anyhow!("no measured runs"))?;
    let hits = hits_json(&searcher, &last.outcome_struct.hits)?;
    let hits_sha256 = sha256_hex(&serde_json::to_vec(&hits)?);
    let runs: Vec<Value> = run_records
        .iter()
        .map(|record| {
            json!({
                "run": record.run,
                "wall_ns": record.wall_ns,
                "normal_wall_ns": record.normal_wall_ns,
                "phase_ns": record.phase_ns,
                "candidate_order_work": record.work,
                "counts": record.counts,
                "outcome": record.outcome,
                "hits_sha256": &hits_sha256,
            })
        })
        .collect();
    let report = json!({
        "schema": PROBE_SCHEMA,
        "schema_version": PROBE_SCHEMA_VERSION,
        "kind": "openxref-candidate-order-probe",
        "tool": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
        "probe_binary_sha256": probe_binary_sha256,
        "snapshot_id": args.snapshot,
        "query": args.query,
        "limit": args.limit,
        "warmup": args.warmup,
        "repeats": args.repeats,
        "measurement_order": "normal_then_instrumented",
        "snapshot_load_ns": snapshot_load_ns,
        "candidate_order_stats": stats_json(candidate_order_stats),
        "runs": runs,
        "outcome": outcome_json(&last.outcome_struct),
        "counts": counts_json(&canonical_metrics),
        "candidate_order_work": work_json(&canonical_metrics),
        "hits": hits,
        "hits_sha256": hits_sha256,
    });
    let text = serde_json::to_string_pretty(&report)? + "\n";
    io::stdout().write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::sha256_hex;

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
