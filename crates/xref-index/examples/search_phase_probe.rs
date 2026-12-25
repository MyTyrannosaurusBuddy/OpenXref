//! Independent public diagnostic probe for opt-in full-text search phase
//! metrics (#166).
//!
//! This example opens one explicitly pinned, already-built generation through
//! the public read-only immutable `Searcher::open_generation_immutable` path
//! (`mode=ro&immutable=1`; it never consults or modifies CURRENT, never creates
//! WAL/SHM sidecars and never writes to the index tree), runs one query with
//! optional warmups and measured repeats via
//! `Searcher::search_with_phase_metrics`, and prints a JSON report containing
//! per-run wall/phase nanoseconds, semantic work counters, outcome flags and
//! returned hits (including 1-based line/byte-column and 0-based UTF-16
//! line/character coordinates). It is diagnostic tooling only; it is not wired
//! into HTTP/CLI and does not change default search semantics or budgets.
//!
//! Build and run:
//!   cargo build --release -p xref-index --example search_phase_probe
//!   target/release/examples/search_phase_probe \
//!     --index <index-dir> --snapshot <generation> \
//!     --query "needle_common" --limit 20 --repeats 5 --warmup 1

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use xref_index::build_info;
use xref_index::search::{
    byte_to_utf16_position, SearchHit, SearchOutcome, SearchPhaseMetrics, Searcher,
};
use xref_search::parse_query;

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
    "usage: search_phase_probe --index <dir> --snapshot <generation> \
     --query <text> [--limit 1..=1000] [--repeats 1..=100] [--warmup 0..=100]"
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
                    .context("--warmup must be a non-negative integer")?;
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
    if warmup > MAX_WARMUP {
        bail!("--warmup must be in 0..={MAX_WARMUP}");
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
        "compile_ns": metrics.compile_ns,
        "candidate_plan_ns": metrics.candidate_plan_ns,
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

fn main() -> Result<()> {
    let args = parse_args()?;
    let index_meta = std::fs::metadata(&args.index)
        .with_context(|| format!("stat --index {}", args.index.display()))?;
    if !index_meta.is_dir() {
        bail!(
            "--index must be an existing directory: {}",
            args.index.display()
        );
    }
    // Explicit pinned generation, truly immutable read-only; never reads or
    // changes CURRENT and never creates WAL/SHM sidecars in the index tree.
    let searcher =
        Searcher::open_generation_immutable(&args.index, &args.snapshot).with_context(|| {
            format!(
                "open pinned generation {:?} in {}",
                args.snapshot,
                args.index.display()
            )
        })?;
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

    for warmup_index in 0..args.warmup {
        searcher
            .search_with_phase_metrics(&query, args.limit)
            .with_context(|| format!("warmup run {warmup_index} failed"))?;
    }

    let mut runs: Vec<Value> = Vec::with_capacity(args.repeats);
    let mut canonical: Option<SearchOutcome> = None;
    let mut last_outcome: Option<SearchOutcome> = None;
    let mut last_metrics: Option<SearchPhaseMetrics> = None;
    for run_index in 0..args.repeats {
        let started = Instant::now();
        let (outcome, metrics) = searcher
            .search_with_phase_metrics(&query, args.limit)
            .with_context(|| format!("measured run {run_index} failed"))?;
        let wall_ns = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        if let Some(previous) = &canonical {
            if previous != &outcome {
                bail!("non-deterministic search outcome between measured runs");
            }
        } else {
            canonical = Some(outcome.clone());
        }
        runs.push(json!({
            "run": run_index,
            "wall_ns": wall_ns,
            "phase_ns": phase_json(&metrics),
            "counts": counts_json(&metrics),
            "outcome": outcome_json(&outcome),
        }));
        last_outcome = Some(outcome);
        last_metrics = Some(metrics);
    }
    let outcome = last_outcome.ok_or_else(|| anyhow!("no measured runs"))?;
    let metrics = last_metrics.ok_or_else(|| anyhow!("no measured runs"))?;
    let hits = hits_json(&searcher, &outcome.hits)?;
    let build = build_info();
    let report = json!({
        "schema_version": 1,
        "kind": "openxref-search-phase-probe",
        "tool": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
        "snapshot_id": args.snapshot,
        "query": args.query,
        "limit": args.limit,
        "warmup": args.warmup,
        "repeats": args.repeats,
        "runs": runs,
        "outcome": outcome_json(&outcome),
        "counts": counts_json(&metrics),
        "hits": hits,
    });
    let text = serde_json::to_string_pretty(&report)? + "\n";
    io::stdout().write_all(text.as_bytes())?;
    Ok(())
}
