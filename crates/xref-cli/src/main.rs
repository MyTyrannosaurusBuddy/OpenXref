//! `xref` command line: index, search, xref and serve.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::Value;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;
use xref_search::parse_query;

mod mcp;

/// Refs must use the explicit primary identity. Ambiguous views have no
/// single primary and therefore no reference list.
fn refs_symbol_id(x: &xref_index::store::XrefResult) -> Option<i64> {
    if x.status == "resolved" {
        x.primary_symbol_id
    } else {
        None
    }
}

/// Refs use the same current-semantics contract as targets: raw import-time
/// `exact` is never printed without its scope.
fn ref_confidence_suffix(confidence: Option<&str>) -> String {
    match confidence {
        Some(c) => format!(
            ", {}, scope {}",
            xref_server::current_confidence(c),
            xref_server::confidence_scope(c)
        ),
        None => String::new(),
    }
}

#[derive(Parser)]
#[command(
    name = "xref",
    version,
    about = "OpenXref: code search and cross-reference engine"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print build provenance (source commit, dirty state, index format).
    BuildInfo,
    /// Build a full index snapshot for a source tree.
    Index {
        /// Source tree to index.
        root: PathBuf,
        /// Index output directory.
        #[arg(short, long, default_value = ".xref")]
        out: PathBuf,
        /// Files parsed/stored per chunk (bounds the working set).
        #[arg(long, default_value_t = 256)]
        parse_chunk: usize,
        /// References resolved per batch (bounds resolver memory).
        #[arg(long, default_value_t = 100_000)]
        ref_batch: usize,
        /// Emit a bounded machine-readable index summary (counts + skip diagnostics).
        #[arg(long)]
        json: bool,
        /// Restrict capture to one or more `.repo` manifest project mounts
        /// (repeatable; normalized workspace-relative mount path, not project
        /// name). Omit for the existing full-workspace index behavior.
        #[arg(long = "mount", value_name = "MOUNT")]
        mount: Vec<String>,
    },
    /// Run a text query against an index.
    Search {
        /// Query: words, "phrases", /regexes/, file:..., lang:..., -path:...
        query: Vec<String>,
        #[arg(short, long, default_value = ".xref")]
        index: PathBuf,
        #[arg(short, long)]
        root: Option<PathBuf>,
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
        /// Emit the same JSON hit shape as GET /api/v1/search.
        #[arg(long)]
        json: bool,
        /// Require this snapshot/generation (reject a different CURRENT).
        #[arg(long)]
        snapshot: Option<String>,
        /// Page offset for JSON output; default 0.
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Show cross-references at a file position.
    /// Legacy text mode uses 1-based LINE and COL.
    Xref {
        file: String,
        /// Legacy text mode: 1-based line (omit when using --json).
        line: Option<u32>,
        /// Legacy text mode: 1-based column (omit when using --json).
        col: Option<u32>,
        #[arg(short, long, default_value = ".xref")]
        index: PathBuf,
        #[arg(short, long)]
        root: Option<PathBuf>,
        /// Emit machine JSON equal to GET /api/v1/xref.
        /// Requires --snapshot, --line-0 and --character-utf16.
        #[arg(long)]
        json: bool,
        /// Require this snapshot/generation (required with --json).
        #[arg(long)]
        snapshot: Option<String>,
        /// Machine mode: 0-based line number (same unit as HTTP `line`).
        #[arg(long = "line-0")]
        line_zero: Option<u32>,
        /// Machine mode: 0-based UTF-16 character offset (same as HTTP `character`).
        #[arg(long = "character-utf16")]
        character_utf16: Option<u32>,
        /// Machine mode: optional import origin filter (same as HTTP `origin`).
        #[arg(long)]
        origin: Option<String>,
    },
    /// Diagnose retained-generation dependencies and disk use without deleting anything.
    GcPlan {
        #[arg(short, long, default_value = ".xref")]
        index: PathBuf,
        /// Explicit retained generation root to protect (repeatable).
        #[arg(long = "retain")]
        retain: Vec<String>,
        /// Emit machine-readable diagnostic JSON (never an executable cleanup list).
        #[arg(long)]
        json: bool,
    },
    /// Atomically activate an existing retained generation with a CURRENT compare-and-swap.
    /// Requires explicit --apply; does not build, import, delete, or hot-reload running servers.
    Activate {
        #[arg(short, long, default_value = ".xref")]
        index: PathBuf,
        /// Exact expected current generation id (required; compared byte-exactly inside the builder lock).
        #[arg(long = "expected-current")]
        expected_current: String,
        /// Existing retained generation to activate (required safe single component).
        #[arg(long)]
        generation: String,
        /// Explicitly replace CURRENT with the target generation; without this flag nothing is modified.
        #[arg(long)]
        apply: bool,
        /// Emit machine-readable activation result JSON.
        #[arg(long)]
        json: bool,
    },
    /// Import a SCIP index into an existing index (M5).
    ImportScip {
        /// SCIP index file produced by an indexer (e.g. scip-java, scip-clang).
        scip: PathBuf,
        #[arg(short, long, default_value = ".xref")]
        index: PathBuf,
        /// Origin recorded for the imported facts.
        #[arg(long, default_value = "scip")]
        origin: String,
        /// Fail on documents that are not in the snapshot, or that the source
        /// manifest cannot vouch for.
        #[arg(long)]
        strict: bool,
        /// Explicitly trust this indexer. `exact` also requires a matching
        /// source fingerprint; without evidence facts stay `heuristic`.
        #[arg(long)]
        trusted_indexer: bool,
        /// Source manifest (per-document BLAKE3). Defaults to
        /// `<scip>.source.json` when that file exists.
        #[arg(long)]
        source_manifest: Option<PathBuf>,
    },
    /// Serve the JSON API and the web UI.
    Serve {
        #[arg(short, long, default_value = ".xref")]
        index: PathBuf,
        /// Fixed source root; for /api/v1/file/history it is the authorized local repo root.
        #[arg(short, long)]
        root: Option<PathBuf>,
        #[arg(short, long, default_value_t = 7890)]
        port: u16,
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// Load this retained generation read-only instead of CURRENT.
        /// Fails if it is missing or incompatible; CURRENT is never modified.
        #[arg(long)]
        snapshot: Option<String>,
        /// Enable GET /api/v1/file/diff by fixing this retained generation as
        /// the old snapshot; the serving snapshot (CURRENT, or --snapshot if
        /// given) is new. Missing/incompatible old generations fail startup.
        #[arg(long = "file-diff-old-snapshot")]
        file_diff_old_snapshot: Option<String>,
        /// Explicitly enable the loopback-only paged history route
        /// GET /api/v1/file/history/pages; requires a loopback --bind address.
        #[arg(long = "file-history-pages")]
        file_history_pages: bool,
        /// Explicitly enable the loopback-only paged directory history route
        /// GET /api/v1/directory/history/pages; requires a loopback --bind address.
        #[arg(long = "directory-history-pages")]
        directory_history_pages: bool,
        /// Explicitly enable the loopback-only bounded symbol-name substring
        /// route GET /api/v1/symbols/name-substring; requires a loopback --bind address.
        #[arg(long = "symbol-name-substring")]
        symbol_name_substring: bool,
        /// Explicitly enable the loopback-only bounded qualified symbol exact
        /// route GET /api/v1/symbols/name-qualified; requires a loopback --bind address.
        #[arg(long = "symbol-name-qualified")]
        symbol_name_qualified: bool,
        /// Explicitly enable the loopback-only recursive descendant directory
        /// route GET /api/v1/tree/descendants; requires a loopback --bind address.
        #[arg(long = "tree-descendants")]
        tree_descendants: bool,
        /// Explicitly enable loopback-only HTTP/2 prior-knowledge (h2c) mode
        /// with per-stream RST_STREAM(CANCEL) cancellation for GET /api/v1/search;
        /// requires a loopback --bind address. Default HTTP/1 serving is unchanged.
        #[arg(long = "h2c-search-cancel")]
        h2c_search_cancel: bool,
        /// Directory with the built web UI (index.html).
        #[arg(long)]
        static_dir: Option<PathBuf>,
        /// Exact origin(s) allowed for CORS, e.g. http://localhost:5173.
        /// Repeatable; omitted means CORS is disabled.
        #[arg(long = "cors-origin")]
        cors_origin: Vec<String>,
    },
    /// Run the minimal read-only MCP stdio adapter over a fixed loopback backend.
    Mcp {
        /// Operator-configured loopback backend URL (http:// only, no path).
        #[arg(long, default_value = "http://127.0.0.1:7890")]
        backend: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::BuildInfo => {
            let b = xref_index::build_info();
            println!("version: {}", b.version);
            println!("commit: {}", b.commit);
            println!("dirty: {}", b.dirty);
            println!("index_format: {}", b.index_format);
        }
        Cmd::Index {
            root,
            out,
            parse_chunk,
            ref_batch,
            json,
            mount,
        } => {
            let mut opts = IndexOptions::new(&root, &out);
            opts.parse_chunk = parse_chunk;
            opts.ref_batch = ref_batch;
            if !mount.is_empty() {
                opts.selected_mounts = Some(mount);
            }
            let r = build_index(&opts)?;
            if json {
                println!("{}", r.to_json());
                return Ok(());
            }
            if let Some(selected) = r
                .selection
                .as_ref()
                .and_then(|selection| selection["selected_mounts"].as_array())
            {
                let mounts = selected
                    .iter()
                    .filter_map(|mount| mount.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("selection:  {mounts}");
            }
            if r.noop {
                println!("generation: {} (noop, not published)", r.generation);
                println!("noop:       true (inputs and semantic versions unchanged)");
                println!("elapsed:    {} ms", r.elapsed_ms);
            } else {
                println!("generation: {}", r.generation);
                println!(
                    "files:      {} ({} parsed, {} skipped)",
                    r.files, r.parsed_files, r.skipped_files
                );
                println!("symbols:    {}", r.symbols);
                println!(
                    "refs:       {} ({} resolved, {} ambiguous, {} unresolved)",
                    r.refs, r.resolve.resolved, r.resolve.ambiguous, r.resolve.unresolved
                );
                println!("includes:   {}", r.includes);
                println!(
                    "facts:      {} hits, {} misses",
                    r.facts.hits, r.facts.misses
                );
                println!("trigram:    {:.1} MB", r.trigram_bytes as f64 / 1e6);
                println!("elapsed:    {} ms", r.elapsed_ms);
            }
        }
        Cmd::Search {
            query,
            index,
            root,
            limit,
            json,
            snapshot,
            offset,
        } => {
            let root = resolve_root(root, &index);
            let s = Searcher::open(&root, &index)?;
            if let Some(expected) = snapshot {
                if expected != s.snapshot_id() {
                    anyhow::bail!(
                        "snapshot mismatch: expected {}, loaded {}",
                        expected,
                        s.snapshot_id()
                    );
                }
            }
            if json {
                println!(
                    "{}",
                    xref_server::full_search_json(&s, &query.join(" "), limit, offset)?
                );
                return Ok(());
            }
            if offset != 0 {
                anyhow::bail!("--offset is only supported with --json; text output is not paged");
            }
            let q = parse_query(&query.join(" "));
            let out = s.search(&q, limit)?;
            for h in &out.hits {
                println!("{}:{}:{}: {}", h.path, h.line, h.col, h.text.trim());
            }
            eprintln!(
                "-- {} hits in {} files ({} candidates, {} scanned{}), generation {}",
                out.hits.len(),
                out.files_matched,
                out.candidate_files,
                out.scanned_files,
                if out.full_scan { ", full scan" } else { "" },
                s.generation()
            );
        }
        Cmd::Xref {
            file,
            line,
            col,
            index,
            root,
            json,
            snapshot,
            line_zero,
            character_utf16,
            origin,
        } => {
            if json {
                let Some(expected) = snapshot.as_deref() else {
                    anyhow::bail!(
                        "--json requires --snapshot <generation>; point xref cannot use an implicit snapshot"
                    );
                };
                if line.is_some() || col.is_some() {
                    anyhow::bail!(
                        "--json uses explicit 0-based --line-0 and --character-utf16; positional LINE/COL are legacy 1-based text mode only"
                    );
                }
                let Some(line0) = line_zero else {
                    anyhow::bail!("--json requires --line-0 <line> (0-based line)");
                };
                let Some(character0) = character_utf16 else {
                    anyhow::bail!(
                        "--json requires --character-utf16 <character> (0-based UTF-16 offset)"
                    );
                };
                let root = resolve_root_for(root, &index, Some(expected));
                let s = Searcher::open(&root, &index)?;
                if expected != s.snapshot_id() {
                    anyhow::bail!(
                        "snapshot mismatch: expected {}, loaded {}",
                        expected,
                        s.snapshot_id()
                    );
                }
                let value =
                    xref_server::point_xref_json(&s, &file, line0, character0, origin.as_deref())
                        .map_err(|error| anyhow::anyhow!("{error}"))?;
                println!("{value}");
                return Ok(());
            }
            if line_zero.is_some() || character_utf16.is_some() || origin.is_some() {
                anyhow::bail!(
                    "--line-0, --character-utf16 and --origin are machine-mode options and require --json"
                );
            }
            let Some(line) = line else {
                anyhow::bail!("missing LINE (legacy text mode is 1-based; machine mode uses --json --line-0 --character-utf16)");
            };
            let Some(col) = col else {
                anyhow::bail!("missing COL (legacy text mode is 1-based)");
            };
            let root = resolve_root(root, &index);
            let s = Searcher::open(&root, &index)?;
            if let Some(expected) = snapshot.as_deref() {
                if expected != s.snapshot_id() {
                    anyhow::bail!(
                        "snapshot mismatch: expected {}, loaded {}",
                        expected,
                        s.snapshot_id()
                    );
                }
            }
            let meta = s
                .store()
                .file_by_path(&file)?
                .ok_or_else(|| anyhow::anyhow!("file not found: {file}"))?;
            let x = s.store().xref_at(meta.id, line, col)?;
            println!("status: {}", x.status);
            for t in &x.targets {
                match &t.location {
                    Some(l) => println!(
                        "target: {} {} at {}:{}:{} (rank {}, {}, scope {})",
                        t.kind,
                        t.name,
                        l.path,
                        l.line,
                        l.col,
                        t.rank,
                        xref_server::current_confidence(&t.confidence),
                        xref_server::confidence_scope(&t.confidence)
                    ),
                    None => println!(
                        "target: {} {} [{}:{}] (external, no location) (rank {}, {}, scope {})",
                        t.kind,
                        t.name,
                        t.scheme,
                        t.raw_symbol,
                        t.rank,
                        xref_server::current_confidence(&t.confidence),
                        xref_server::confidence_scope(&t.confidence)
                    ),
                }
            }
            if let Some(primary) = refs_symbol_id(&x) {
                // Refs belong to the explicit primary, never targets[0]:
                // target order is display order, not semantic order.
                let page = s.store().refs_for_symbol_page(primary, 51, 0)?;
                println!("primary: {primary}");
                let more = page.len() > 50 || page.budget_reached;
                let evidence_partial = page
                    .locations
                    .iter()
                    .any(|location| location.evidence_partial);
                let shown: Vec<_> = page.locations.into_iter().take(50).collect();
                println!(
                    "references: {}{}",
                    shown.len(),
                    if more { " (more available)" } else { "" }
                );
                if page.budget_reached {
                    println!(
                        "  [request budget reached: {}; use the paginated API for the rest]",
                        page.budget_reason.as_deref().unwrap_or("bounded page")
                    );
                }
                if evidence_partial {
                    println!("  [some occurrence evidence is partial; see partial_reason]");
                }
                for r in shown {
                    println!(
                        "  {}:{}:{} ({}{})",
                        r.path,
                        r.line,
                        r.col,
                        r.kind,
                        ref_confidence_suffix(r.confidence.as_deref())
                    );
                }
            } else {
                println!(
                    "references: not shown (status {}); pick a target and query refs",
                    x.status
                );
            }
        }
        Cmd::GcPlan {
            index,
            retain,
            json,
        } => {
            // Compute everything before writing anything: on any fail-closed
            // error stdout stays empty and the process exits non-zero. Hold
            // the final SHARED validation lock through output so a concurrent
            // writer cannot publish between verification and printing.
            let (plan, guard) = xref_index::retention::diagnostic_plan_guarded(&index, &retain)?;
            if json {
                println!("{plan}");
                drop(guard);
                return Ok(());
            }
            let bool_field = |key: &str| plan[key].as_bool().unwrap_or(false);
            println!("diagnostic_only: {}", bool_field("diagnostic_only"));
            println!("safe_to_delete: {}", bool_field("safe_to_delete"));
            println!(
                "actionable_cleanup_list: {}",
                bool_field("actionable_cleanup_list")
            );
            println!(
                "current_generation: {}",
                plan["current_generation"].as_str().unwrap_or("-")
            );
            let roots: Vec<&str> = plan["retained_roots"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            println!(
                "retained_roots: {}",
                if roots.is_empty() {
                    "(none)".to_string()
                } else {
                    roots.join(", ")
                }
            );
            println!("protected_generations:");
            for entry in plan["protected_generations"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let reasons: Vec<&str> = entry["reasons"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                println!(
                    "  {} (bytes={}, reasons={})",
                    entry["generation"].as_str().unwrap_or("-"),
                    entry["bytes"].as_u64().unwrap_or(0),
                    reasons.join(",")
                );
            }
            let mut dependencies: Vec<String> = Vec::new();
            for kind in ["segments", "content_packs"] {
                for entry in plan["dependencies"][kind].as_array().into_iter().flatten() {
                    let by: Vec<&str> = entry["referenced_by"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    dependencies.push(format!(
                        "  {} {}:{} (bytes={}, referenced_by={})",
                        entry["kind"].as_str().unwrap_or("-"),
                        entry["generation"].as_str().unwrap_or("-"),
                        entry["file"].as_str().unwrap_or("-"),
                        entry["bytes"].as_u64().unwrap_or(0),
                        by.join(",")
                    ));
                }
            }
            println!("dependencies:");
            for line in dependencies {
                println!("{line}");
            }
            println!("orphan_candidates (diagnostic only; not a cleanup list):");
            let orphans = plan["orphan_candidates"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if orphans.is_empty() {
                println!("  (none)");
            } else {
                for entry in orphans {
                    println!(
                        "  {} (bytes={})",
                        entry["generation"].as_str().unwrap_or("-"),
                        entry["bytes"].as_u64().unwrap_or(0)
                    );
                }
            }
            let disk = &plan["disk_estimate"];
            println!(
                "disk_estimate: total_generation_bytes={} protected_bytes={} orphan_candidate_bytes={}",
                disk["total_generation_bytes"].as_u64().unwrap_or(0),
                disk["protected_bytes"].as_u64().unwrap_or(0),
                disk["orphan_candidate_bytes"].as_u64().unwrap_or(0)
            );
            let info = &plan["active_reader_information"];
            if info["available"].as_bool() == Some(true) {
                let readers: Vec<String> = info["readers"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|reader| {
                                format!(
                                    "{}@pid{}:{}",
                                    reader["generation"].as_str().unwrap_or("-"),
                                    reader["pid"].as_u64().unwrap_or(0),
                                    reader["lease_id"].as_str().unwrap_or("-")
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                println!(
                    "active_reader_information: available (registry_scan=available, coverage=incomplete, unregistered_readers_possible=true, active={}, stale_ignored={}, readers=[{}])",
                    info["active_readers"].as_u64().unwrap_or(0),
                    info["stale_leases_ignored"].as_u64().unwrap_or(0),
                    readers.join(", ")
                );
            } else {
                println!(
                    "active_reader_information: unavailable (coverage=incomplete, unregistered_readers_possible=true, {})",
                    info["reason"].as_str().unwrap_or("missing")
                );
            }
            println!("note: {}", plan["note"].as_str().unwrap_or(""));
            drop(guard);
        }
        Cmd::Activate {
            index,
            expected_current,
            generation,
            apply,
            json,
        } => {
            let report = xref_index::activate_generation(&xref_index::ActivationOptions {
                index_dir: index,
                expected_current,
                generation,
                apply,
            })?;
            if json {
                println!("{}", report.to_json());
            } else {
                println!("previous_generation: {}", report.previous_generation);
                println!("new_generation: {}", report.new_generation);
                println!("noop: {}", report.noop);
                println!("pointer_updated: {}", report.pointer_updated);
                println!(
                    "running_readers_hot_reloaded: {}",
                    report.running_readers_hot_reloaded
                );
                println!(
                    "newly_started_readers_only: {}",
                    report.newly_started_readers_only
                );
                println!("atomic_visibility_only: {}", report.atomic_visibility_only);
                println!(
                    "durable_across_power_loss: {}",
                    report.durable_across_power_loss
                );
                println!("note: {}", report.note);
            }
        }
        Cmd::ImportScip {
            scip,
            index,
            origin,
            strict,
            trusted_indexer,
            source_manifest,
        } => {
            let r = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
                index_dir: index,
                scip_path: scip,
                origin,
                strict,
                trusted: trusted_indexer,
                source_manifest,
            })?;
            println!("generation: {}", r.generation);
            println!(
                "documents:  {} (covered {}, skipped {})",
                r.documents, r.covered, r.skipped
            );
            println!(
                "source:     {} (manifest {}, matched {}, mismatched {}, unverified {})",
                r.revision.as_deref().unwrap_or("-"),
                r.manifest_source,
                r.matched,
                r.mismatched,
                r.unverified
            );
            println!("external:   {}", r.external_symbols);
        }
        Cmd::Serve {
            index,
            root,
            port,
            bind,
            snapshot,
            file_diff_old_snapshot,
            file_history_pages,
            directory_history_pages,
            symbol_name_substring,
            symbol_name_qualified,
            tree_descendants,
            h2c_search_cancel,
            static_dir,
            cors_origin,
        } => {
            // Pass only the explicit operator --root here. Never pre-read the
            // generation manifest in the CLI: serve() loads the snapshot from
            // one CURRENT read and the server falls back to that same loaded
            // generation's non-empty manifest root, avoiding a CURRENT
            // A->B TOCTOU and fail-closed 409 when both are absent (no Git).
            xref_server::serve(&xref_server::ServerOptions {
                root,
                index_dir: index,
                static_dir,
                port,
                bind,
                workers: std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4),
                snapshot,
                file_diff_old_snapshot,
                file_history_pages,
                directory_history_pages,
                symbol_name_substring,
                symbol_name_qualified,
                tree_descendants,
                h2c_search_cancel,
                cors_origins: cors_origin,
            })?;
        }
        Cmd::Mcp { backend } => {
            mcp::serve_stdio(&backend)?;
        }
    }
    Ok(())
}

fn resolve_root(root: Option<PathBuf>, index: &Path) -> PathBuf {
    root.or_else(|| xref_server::manifest_root(index))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_root_for(root: Option<PathBuf>, index: &Path, snapshot: Option<&str>) -> PathBuf {
    root.or_else(|| xref_server::manifest_root_for(index, snapshot))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::{ref_confidence_suffix, refs_symbol_id};
    use xref_index::store::{XrefResult, XrefTarget};

    fn target(id: i64) -> XrefTarget {
        XrefTarget {
            symbol_id: id,
            rank: 0,
            confidence: "heuristic".into(),
            name: format!("t{id}"),
            kind: "function".into(),
            scheme: "l1".into(),
            raw_symbol: format!("t{id}"),
            location: None,
            role: "definition".into(),
            via: None,
            origins: vec!["l1".into()],
        }
    }

    #[test]
    fn refs_follow_primary_not_target_order() {
        let x = XrefResult {
            status: "resolved".into(),
            primary_symbol_id: Some(2),
            targets: vec![target(1), target(2)],
            via_ref: true,
            candidate_count: Some(2),
            candidate_count_raw: Some(2),
            candidates_truncated: false,
        };
        assert_eq!(refs_symbol_id(&x), Some(2));

        let ambiguous = XrefResult {
            status: "ambiguous".into(),
            primary_symbol_id: None,
            targets: vec![target(1), target(2)],
            via_ref: true,
            candidate_count: Some(2),
            candidate_count_raw: Some(2),
            candidates_truncated: false,
        };
        assert_eq!(refs_symbol_id(&ambiguous), None);
    }

    #[test]
    fn ref_confidence_is_import_scoped() {
        assert_eq!(
            ref_confidence_suffix(Some("exact")),
            ", heuristic, scope import"
        );
        assert_eq!(
            ref_confidence_suffix(Some("heuristic")),
            ", heuristic, scope current"
        );
        assert_eq!(ref_confidence_suffix(None), "");
    }
}
