//! Offline probe for the accepted #108 literal symbol-name substring query.
//!
//! This example is benchmark tooling, not a product endpoint: it opens an
//! already-built published generation through the offline #108 reader, which
//! runs the exact same bounded cursor query implementation on a truly
//! non-writing immutable read-only SQLite connection (`mode=ro&immutable=1`),
//! so it never creates `index.sqlite-wal`/`-shm` or locks the index tree and
//! never reads CURRENT. It runs each fixed literal query from a JSON file,
//! uses the same validation/order/outcome/work contract as
//! `Searcher::symbol_name_substring_top_k(snapshot, query, Some(K))`, and
//! serializes those exact entries/order/outcome/work counters. It never
//! changes CURRENT, the production scan budget, the server or any persisted
//! schema. `--out` writes only a fresh report outside the read-only index tree
//! through the shared `validate_report_output_path` / `write_report_new`
//! guard (never overwrites, rejects reserved names, index-tree paths and
//! symlink aliases into the tree); omitted `--out` still writes to stdout.
//! The independent full-scan oracle lives in the Python harness
//! (`tools/bench-symbol-substring-recall.py`).
//!
//! Build and run:
//!   cargo build --release -p xref-index --example symbol_substring_probe
//!   target/release/examples/symbol_substring_probe \
//!     --index <index-dir> --snapshot <generation> \
//!     --queries tools/symbol-substring-recall-queries.json --limit 20 --out probe.json

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;

use xref_index::symbol_substring_offline_router::OfflineBaseline108Reader;
use xref_index::symbol_trigram_offline::{validate_report_output_path, write_report_new};
use xref_index::{build_info, SymbolSubstringOutcome};

fn parse_args() -> Result<(PathBuf, String, PathBuf, usize, Option<PathBuf>)> {
    let mut index: Option<PathBuf> = None;
    let mut snapshot: Option<String> = None;
    let mut queries: Option<PathBuf> = None;
    let mut limit = 20usize;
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
            "--limit" => {
                limit = value("--limit")?
                    .parse::<usize>()
                    .context("--limit must be a positive integer")?;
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
    if !(1..=100).contains(&limit) {
        bail!("--limit must be in 1..=100");
    }
    Ok((index, snapshot, queries, limit, out))
}

fn outcome_str(outcome: SymbolSubstringOutcome) -> &'static str {
    match outcome {
        SymbolSubstringOutcome::Complete => "complete",
        SymbolSubstringOutcome::Truncated => "truncated",
        SymbolSubstringOutcome::BudgetExhausted => "budget_exhausted",
    }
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
    let mut seen_ids = std::collections::HashSet::new();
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

fn validate_probe_output(index_dir: &Path, out: Option<&Path>) -> Result<Option<PathBuf>> {
    match out {
        Some(path) => Ok(Some(
            validate_report_output_path(index_dir, path)
                .with_context(|| format!("invalid probe report output path {}", path.display()))?,
        )),
        None => Ok(None),
    }
}

fn write_probe_output(target: Option<&Path>, text: &str) -> Result<()> {
    match target {
        Some(path) => write_report_new(path, text)
            .with_context(|| format!("write probe output {}", path.display())),
        None => {
            io::stdout().write_all(text.as_bytes())?;
            Ok(())
        }
    }
}

fn main() -> Result<()> {
    let (index_dir, snapshot, query_path, limit, out) = parse_args()?;
    // Report output must be outside the read-only index tree and must be a
    // fresh path created without overwriting. Validate before any work.
    let output_target = validate_probe_output(&index_dir, out.as_deref())?;
    let queries = load_queries(&query_path)?;

    // Explicit published-generation reader on a truly non-writing immutable
    // read-only SQLite connection; validates the manifest/meta/format/schema
    // and canonical database path belong to this pinned snapshot. Never reads
    // CURRENT, creates WAL/SHM or modifies the index tree.
    let baseline =
        OfflineBaseline108Reader::open_generation(&index_dir, &snapshot).with_context(|| {
            format!(
                "open pinned generation {snapshot} in {}",
                index_dir.display()
            )
        })?;
    let loaded_snapshot = baseline.snapshot_id().to_string();
    if loaded_snapshot != snapshot {
        bail!("loaded snapshot {loaded_snapshot} does not match pinned {snapshot}");
    }

    let mut results = Vec::with_capacity(queries.len());
    for (id, query) in &queries {
        let started = Instant::now();
        let page = baseline
            .symbol_name_substring_top_k(&snapshot, query, Some(limit))
            .with_context(|| format!("query {id:?} ({query:?}) failed"))?;
        let elapsed_ns = started.elapsed().as_nanos();
        let entries: Vec<serde_json::Value> = page
            .entries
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
            .collect();
        results.push(json!({
            "id": id,
            "query": query,
            "snapshot_id": &page.snapshot_id,
            "substring": &page.substring,
            "limit": page.limit,
            "outcome": outcome_str(page.outcome),
            "entries": entries,
            "work": {
                "algorithm": page.work.algorithm,
                "scan_budget": page.work.scan_budget,
                "scanned_rows": page.work.scanned_rows,
                "matches_seen": page.work.matches_seen,
                "entries_returned": page.work.entries_returned,
                "cursor_probes": page.work.cursor_probes,
                "sqlite_vm_steps": page.work.sqlite_vm_steps,
            },
            "elapsed_ns": elapsed_ns,
        }));
    }

    let build = build_info();
    let report = json!({
        "schema_version": 1,
        "kind": "openxref-symbol-substring-probe",
        "tool": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
        "snapshot_id": snapshot,
        "limit": limit,
        "query_count": results.len(),
        "queries": results,
    });
    let text = serde_json::to_string_pretty(&report)? + "\n";
    write_probe_output(output_target.as_deref(), &text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_index() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let index = temp.path().join("index");
        let generation = index.join("generations/gen-test");
        fs::create_dir_all(&generation).unwrap();
        fs::write(index.join("CURRENT"), "gen-test\n").unwrap();
        fs::write(generation.join("index.sqlite"), "SQLITE_SENTINEL_BYTES").unwrap();
        fs::write(generation.join("manifest.json"), "{\"sentinel\":true}\n").unwrap();
        temp
    }

    #[test]
    fn probe_output_rejects_inside_index_reserved_existing_and_symlink_alias() {
        let temp = fixture_index();
        let index = temp.path().join("index");
        let generation = index.join("generations/gen-test");
        let sentinel_files = [
            index.join("CURRENT"),
            generation.join("index.sqlite"),
            generation.join("manifest.json"),
        ];
        let before: Vec<Vec<u8>> = sentinel_files
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect();

        for inside in [
            index.join("new-report.json"),
            generation.join("nested/new-report.json"),
            index.join("..").join("index").join("report.json"),
        ] {
            let err = validate_probe_output(&index, Some(&inside)).unwrap_err();
            assert!(
                format!("{err:#}").contains("inside the read-only index tree"),
                "{inside:?}: {err:#}"
            );
        }
        for name in ["CURRENT", "index.sqlite", "manifest.json"] {
            let reserved = temp.path().join("other-dir").join(name);
            let err = validate_probe_output(&index, Some(&reserved)).unwrap_err();
            assert!(format!("{err:#}").contains("reserved index file name"));
            assert!(!reserved.exists());
        }
        let existing = temp.path().join("existing-report.json");
        fs::write(&existing, "keep-me\n").unwrap();
        let err = validate_probe_output(&index, Some(&existing)).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"));
        write_probe_output(Some(&existing), "overwrite\n").unwrap_err();
        assert_eq!(fs::read_to_string(&existing).unwrap(), "keep-me\n");

        #[cfg(unix)]
        {
            let link = temp.path().join("link-to-index-db");
            std::os::unix::fs::symlink(generation.join("index.sqlite"), &link).unwrap();
            let err = validate_probe_output(&index, Some(&link)).unwrap_err();
            assert!(format!("{err:#}").contains("inside the read-only index tree"));
            assert_eq!(fs::read(&link).unwrap(), before[1]);
        }

        for (path, expected) in sentinel_files.iter().zip(before.iter()) {
            assert_eq!(&fs::read(path).unwrap(), expected);
        }
        assert!(!index.join("new-report.json").exists());
        assert!(!generation.join("nested").exists());
    }

    #[test]
    fn probe_output_writes_fresh_outside_file_with_exact_text() {
        let temp = fixture_index();
        let index = temp.path().join("index");
        let target = temp.path().join("reports/sub/probe.json");
        let resolved = validate_probe_output(&index, Some(&target))
            .unwrap()
            .unwrap();
        let text = "{\"schema_version\":1,\"kind\":\"sentinel\"}\n";
        write_probe_output(Some(&resolved), text).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), text);
        let err = validate_probe_output(&index, Some(&target)).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"));
        assert!(matches!(
            write_probe_output(Some(&resolved), "changed\n"),
            Err(_)
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), text);
    }
}
