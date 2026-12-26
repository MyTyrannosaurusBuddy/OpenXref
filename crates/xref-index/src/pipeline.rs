//! End-to-end index build: discover → capture → parse → store → resolve →
//! trigram → validate → publish a generation.
//!
//! Every file is read from the working tree exactly once, into the immutable
//! content pack. Hashing, parsing and trigram extraction all read that pack,
//! so a file changing during the build cannot mix versions.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use memmap2::Mmap;
use rayon::prelude::*;
use rusqlite::OptionalExtension;
use xref_core::Language;
use xref_parse::{parse_file, ParsedFile, ParsedSymbol};
use xref_search::TrigramIndex;

use crate::docids::DocIdAllocator;
use crate::facts::{FactsCache, FactsStats};
use crate::resolver::{self, ResolveReport};
use crate::store::{
    query_scip_symbol, query_scip_symbol_by_id, scip_metadata_conflict, FileInsert,
    RelationshipIssues, ScipSymbolMetaRow, Store,
};

/// Optional stage timing: set XREF_TIMING=1 to print per-stage durations and
/// the process working set (real RSS, not a sample of a separate process).
macro_rules! mark {
    ($label:expr, $t:expr) => {
        if std::env::var_os("XREF_TIMING").is_some() {
            let mem = memory_stats::memory_stats()
                .map(|m| format!(" rss={}MB", m.physical_mem / (1024 * 1024)))
                .unwrap_or_default();
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            eprintln!(
                "[timing] {:>10} {:?}{} at={}",
                $label,
                $t.elapsed(),
                mem,
                now_ms
            );
        }
    };
}

/// Bump when the on-disk layout changes; old generations must be rebuilt.
/// Format 22 embeds symbol_relationships UNIQUE + NOT NULL constraints and
/// requires relationship endpoints to carry source documents.
pub const INDEX_FORMAT: u32 = 22;

fn build_info_json() -> serde_json::Value {
    let b = crate::build_info();
    serde_json::json!({
        "version": b.version,
        "commit": b.commit,
        "dirty": b.dirty,
        "index_format": b.index_format,
    })
}

/// Default capture size cap (8 MiB); files larger than this are skipped.
/// Shared with the fixed-snapshot file literal scan budget (#154).
pub const DEFAULT_MAX_FILE_SIZE: u64 = 8 * 1024 * 1024;
/// Existing capture-time binary sniff prefix (NUL bytes in the first 8 KiB).
pub const BINARY_SNIFF_BYTES: usize = 8192;

#[derive(Debug, Clone)]
pub struct IndexOptions {
    pub root: PathBuf,
    pub out_dir: PathBuf,
    /// Files larger than this are skipped (bytes).
    pub max_file_size: u64,
    /// Files parsed and stored per chunk (bounds the working set).
    pub parse_chunk: usize,
    /// References resolved per batch (bounds resolver memory).
    pub ref_batch: usize,
    /// Explicit `.repo` manifest mount subset (#127): normalized
    /// workspace-relative mount paths, never project names. `None` keeps the
    /// existing full-workspace indexing behavior; `Some(vec![])` is rejected.
    pub selected_mounts: Option<Vec<String>>,
}

impl IndexOptions {
    pub fn new(root: impl Into<PathBuf>, out_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            out_dir: out_dir.into(),
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            parse_chunk: 256,
            ref_batch: 100_000,
            selected_mounts: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct IndexReport {
    /// True when inputs and semantic versions matched the parent exactly:
    /// no generation was created or published.
    pub noop: bool,
    pub generation: String,
    pub files: usize,
    pub parsed_files: usize,
    pub skipped_files: usize,
    pub symbols: u64,
    pub refs: u64,
    pub includes: usize,
    pub resolve: ResolveReport,
    pub facts: FactsStats,
    pub elapsed_ms: u128,
    pub trigram_bytes: u64,
    /// Bounded discovery/capture/skip diagnostics (no full path listing).
    pub diagnostics: IndexDiagnostics,
    /// Explicit manifest mount subset metadata when selected; `None` means the
    /// existing full-workspace scope.
    pub selection: Option<serde_json::Value>,
}

/// Number of example paths retained per skip reason in bounded diagnostics.
pub const SKIP_EXAMPLES_LIMIT: usize = 3;

#[derive(Debug, Clone, Default)]
pub struct IndexSkipBreakdown {
    pub size: usize,
    pub nul: usize,
    pub encoding: usize,
    pub other: usize,
}

impl IndexSkipBreakdown {
    pub fn total(&self) -> usize {
        self.size + self.nul + self.encoding + self.other
    }
}

#[derive(Debug, Clone, Default)]
pub struct IndexSkipExamples {
    pub size: Vec<String>,
    pub nul: Vec<String>,
    pub encoding: Vec<String>,
    pub other: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipReason {
    Size,
    Nul,
    Encoding,
    Other,
}

#[derive(Debug, Clone, Default)]
struct CaptureSkipStats {
    by_reason: IndexSkipBreakdown,
    examples: IndexSkipExamples,
}

impl CaptureSkipStats {
    fn record(&mut self, reason: SkipReason, root: &Path, abs: &Path) {
        let bucket = match reason {
            SkipReason::Size => &mut self.examples.size,
            SkipReason::Nul => &mut self.examples.nul,
            SkipReason::Encoding => &mut self.examples.encoding,
            SkipReason::Other => &mut self.examples.other,
        };
        match reason {
            SkipReason::Size => self.by_reason.size += 1,
            SkipReason::Nul => self.by_reason.nul += 1,
            SkipReason::Encoding => self.by_reason.encoding += 1,
            SkipReason::Other => self.by_reason.other += 1,
        }
        if bucket.len() < SKIP_EXAMPLES_LIMIT {
            let sample = xref_core::path::normalize_path(root, abs).unwrap_or_else(|| {
                abs.strip_prefix(root)
                    .unwrap_or(abs)
                    .to_string_lossy()
                    .replace('\\', "/")
            });
            bucket.push(sample);
        }
    }
}

impl IndexReport {
    /// Machine-readable summary for `xref index --json`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-index-summary",
            "generation": &self.generation,
            "noop": self.noop,
            "files": self.files,
            "parsed_files": self.parsed_files,
            "skipped_files": self.skipped_files,
            "symbols": self.symbols,
            "refs": self.refs,
            "resolve": {
                "refs": self.resolve.refs,
                "resolved": self.resolve.resolved,
                "unresolved": self.resolve.unresolved,
                "ambiguous": self.resolve.ambiguous,
                "merged": self.resolve.merged,
                "syntax_unsupported": self.resolve.syntax_unsupported,
            },
            "includes": self.includes,
            "facts": {
                "hits": self.facts.hits,
                "misses": self.facts.misses,
            },
            "elapsed_ms": self.elapsed_ms as u64,
            "trigram_bytes": self.trigram_bytes,
            "diagnostics": self.diagnostics.to_json(),
            "selection": self.selection,
        })
    }
}

#[derive(Debug, Clone)]
pub struct IndexDiagnostics {
    /// Denominator: regular files yielded by the walker after pre-exclusions.
    /// Includes over-size files (they are classified as a skip reason below).
    pub discovered_files: usize,
    pub captured_files: usize,
    /// Full skip total: size + nul + encoding + other.
    pub skipped_files_total: usize,
    /// Pre-change `IndexReport.skipped_files` basis: nul + encoding + other.
    /// Over-size files were previously filtered out during discovery.
    pub legacy_skipped_files: usize,
    pub parsed_files: usize,
    /// Captured files with no L1 parser (L0-indexed, NOT skipped).
    pub captured_l0_only_files: usize,
    /// Captured files with an L1 parser (`captured_files - captured_l0_only_files`).
    pub captured_l1_files: usize,
    /// L1 parse outcome for files parsed in this run (priority order):
    /// hard parser failure, recoverable-error degradation, legal zero symbols,
    /// or clean extraction with symbols.
    pub parse_failed_files: usize,
    pub parse_degraded_files: usize,
    pub parse_zero_symbols_files: usize,
    pub parse_with_symbols_files: usize,
    pub skip_by_reason: IndexSkipBreakdown,
    pub skip_examples: IndexSkipExamples,
    pub skip_examples_limit: usize,
    pub walker_pre_excluded_counted: bool,
}

impl IndexDiagnostics {
    pub fn to_json(&self) -> serde_json::Value {
        let total_skip = self.skip_by_reason.total();
        let parse_total = self.parse_failed_files
            + self.parse_degraded_files
            + self.parse_zero_symbols_files
            + self.parse_with_symbols_files;
        serde_json::json!({
            "schema_version": 1,
            "denominator": "walker_yielded_regular_files_after_pre_exclusions",
            "discovered_files": self.discovered_files,
            "captured_files": self.captured_files,
            "skipped_files_total": self.skipped_files_total,
            "legacy_skipped_files": self.legacy_skipped_files,
            "parsed_files": self.parsed_files,
            "captured_l0_only_files": self.captured_l0_only_files,
            "captured_l1_files": self.captured_l1_files,
            "parse_failed_files": self.parse_failed_files,
            "parse_degraded_files": self.parse_degraded_files,
            "parse_zero_symbols_files": self.parse_zero_symbols_files,
            "parse_with_symbols_files": self.parse_with_symbols_files,
            "parse_outcome": {
                "scope": "non_noop_build_l1_facts_including_cache_reuse",
                "denominator": "parsed_files (L1 facts classified in this non-noop build, including facts-cache hits; 0 on no-op); captured_l1_files = captured_files - captured_l0_only_files",
                "priority": ["parse_failed", "parse_degraded", "zero_symbols", "with_symbols"],
                "parse_failed": self.parse_failed_files,
                "parse_degraded": self.parse_degraded_files,
                "zero_symbols": self.parse_zero_symbols_files,
                "with_symbols": self.parse_with_symbols_files,
                "total": parse_total,
                "counts_consistent": parse_total == self.parsed_files,
                "notes": {
                    "parse_failed": "parser returned no tree/extraction signal (lang absent); never inferred from tree-sitter syntax errors",
                    "parse_degraded": "tree-sitter reported a recoverable ERROR (errors > 0); extraction still ran and this is NOT whole-file parse failure",
                    "zero_symbols": "parser succeeded without errors and extracted zero symbols (legal e.g. empty or comment-only file)",
                    "with_symbols": "parser succeeded without errors and extracted at least one symbol",
                    "cache_reuse": "non-noop builds classify the L1 facts for all captured L1 files, including facts-cache hits; these counts are not a claim that the parser ran for every file",
                    "noop": "no-op runs no analysis: parsed_files and all four parse outcome counts are 0; captured_l0_only_files/captured_l1_files remain captured-file denominators",
                    "paths": "counts only; no file paths are exposed for parse outcomes",
                },
            },
            "skip_by_reason": {
                "size": self.skip_by_reason.size,
                "nul": self.skip_by_reason.nul,
                "encoding": self.skip_by_reason.encoding,
                "other": self.skip_by_reason.other,
            },
            "skip_priority": ["size", "nul", "encoding", "other"],
            "skip_examples_limit": self.skip_examples_limit,
            "skip_examples": {
                "size": self.skip_examples.size,
                "nul": self.skip_examples.nul,
                "encoding": self.skip_examples.encoding,
                "other": self.skip_examples.other,
            },
            "walker_pre_excluded": {
                "counted": self.walker_pre_excluded_counted,
                "rules": "hidden/gitignored paths and directories .git/.repo/out/node_modules/target/.gradle/.idea/.vscode are filtered during discovery and are not in discovered_files or skip buckets; with --mount, unselected/unowned mount subtrees are pruned before directory entry and are likewise not in discovered_files or skip buckets",
            },
            "counts_consistent": self.captured_files + self.skipped_files_total == self.discovered_files
                && self.skipped_files_total == total_skip
                && self.captured_l0_only_files + self.captured_l1_files == self.captured_files
                && parse_total == self.parsed_files,
            "legacy_skipped_explanation": "IndexReport.skipped_files keeps the pre-existing field meaning (nul + encoding + other after the old discovery size filter); over-size files were previously omitted from discovery. Use skipped_files_total with discovered_files = captured_files + skipped_files_total.",
            "captured_l0_only_note": "Captured files without an L1 parser remain L0-searchable and are counted in captured_files; they are not in any skip bucket.",
            "other_reason": "vanished/non-regular/unnormalizable race files only; normal captures do not use it",
        })
    }
}

/// A captured file: metadata plus its range in the content pack.
#[derive(Debug, Clone)]
struct FileInput {
    rel: String,
    doc_id: u32,
    repo: Option<String>,
    lang: Language,
    size: u64,
    mtime: i64,
    is_ascii: bool,
    hash: String,
    /// Git blob object id of the same captured bytes (provenance only).
    git_blob_sha1: String,
    content_pack: String,
    content_offset: u64,
    content_length: u64,
}

/// Per-file analysis derived from the pack bytes.
struct FileWork {
    hash: String,
    parsed: ParsedFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseOutcome {
    Failed,
    Degraded,
    ZeroSymbols,
    WithSymbols,
}

/// Mutually exclusive L1 outcome priority:
/// parse_failed > parse_degraded > zero_symbols > with_symbols.
/// A tree-sitter recoverable ERROR (`errors > 0`) is degraded, never failed;
/// failure is a missing parser/extraction signal (`lang` absent).
fn classify_parse_outcome(expected_lang: Language, parsed: &ParsedFile) -> ParseOutcome {
    if parsed.lang != Some(expected_lang) {
        ParseOutcome::Failed
    } else if parsed.errors > 0 {
        ParseOutcome::Degraded
    } else if parsed.symbols.is_empty() {
        ParseOutcome::ZeroSymbols
    } else {
        ParseOutcome::WithSymbols
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ParseOutcomeCounts {
    parsed_files: usize,
    failed: usize,
    degraded: usize,
    zero_symbols: usize,
    with_symbols: usize,
}

impl ParseOutcomeCounts {
    fn record(&mut self, expected_lang: Language, parsed: &ParsedFile) {
        self.parsed_files += 1;
        match classify_parse_outcome(expected_lang, parsed) {
            ParseOutcome::Failed => self.failed += 1,
            ParseOutcome::Degraded => self.degraded += 1,
            ParseOutcome::ZeroSymbols => self.zero_symbols += 1,
            ParseOutcome::WithSymbols => self.with_symbols += 1,
        }
    }
}

/// A captured tree: the content pack is written and immutable from here on.
/// Splitting capture from analysis lets tests (and future incremental builds)
/// mutate the working tree without affecting the build.
pub(crate) struct CapturedTree {
    root: PathBuf,
    out_dir: PathBuf,
    gen_dir: PathBuf,
    gen_id: String,
    content_name: &'static str,
    inputs: Vec<FileInput>,
    written_bytes: u64,
    parse_chunk: usize,
    ref_batch: usize,
    parent: Option<ParentState>,
    /// Capture-time source provenance stored in this generation's manifest.
    source_revision: serde_json::Value,
    /// Capture-time per-mount repository provenance from `.repo` mappings.
    /// `None` when there is no valid mapped mount (single-repo/non-.repo root).
    workspace_repositories: Option<serde_json::Value>,
    /// Explicit `.repo` manifest mount subset metadata when selected; `None`
    /// for the existing full-workspace scope.
    manifest_selection: Option<serde_json::Value>,
    /// Capture-time diagnostics for this run (bounded path examples only).
    discovered_files: usize,
    skip_by_reason: IndexSkipBreakdown,
    skip_examples: IndexSkipExamples,
    captured_l0_only_files: usize,
    started: Instant,
}

/// State inherited from the previous generation.
struct ParentState {
    /// Previous generation id (for audit fields).
    generation: String,
    /// Previous generation SQLite database (read-only for L2 inheritance).
    sqlite_path: PathBuf,
    /// Previous manifest `import` block, when the parent had SCIP facts.
    import: Option<serde_json::Value>,
    /// Semantic versions recorded by the parent build.
    extractor_version: Option<u64>,
    facts_schema_version: Option<u64>,
    /// False for a same-format generation produced before occurrence postings
    /// (or explicit-origin postings) were materialized. Such a parent is not a
    /// no-op: one unchanged rebuild must materialize both keysets before
    /// unchanged builds can fast-path again.
    postings_materialized: bool,
    segments: Vec<serde_json::Value>,
    doc_states: HashMap<u32, crate::segments::DocState>,
    /// path -> previous file facts (hash, id, content location)
    files: HashMap<String, ParentFile>,
    /// Raw content pack entries of the previous manifest.
    content_packs: Vec<serde_json::Value>,
    /// Capture-time source provenance recorded by the previous manifest.
    /// `None` for legacy generations that pre-date the block.
    source_revision: Option<serde_json::Value>,
    /// Versioned per-mount repository provenance from `.repo` mappings.
    workspace_repositories: Option<serde_json::Value>,
}

/// A file as recorded by the previous generation.
struct ParentFile {
    hash: String,
    doc_id: u32,
    lang: String,
    repo: Option<String>,
    pack: String,
    offset: u64,
    length: u64,
}

/// Read one discovered file. A file that vanished between discovery and the
/// read is a deletion (skip it); any other I/O failure aborts the build
/// instead of silently dropping the file from the snapshot.
enum CapturedBytes {
    Captured(fs::Metadata, Vec<u8>),
    Skipped(SkipReason),
}

fn read_discovered(abs: &Path, max_size: u64) -> Result<CapturedBytes> {
    let meta = match fs::metadata(abs) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CapturedBytes::Skipped(SkipReason::Other));
        }
        Err(e) => return Err(e).with_context(|| format!("stat {}", abs.display())),
    };
    if !meta.is_file() {
        return Ok(CapturedBytes::Skipped(SkipReason::Other));
    }
    if meta.len() > max_size {
        return Ok(CapturedBytes::Skipped(SkipReason::Size));
    }
    match fs::read(abs) {
        Ok(bytes) => Ok(CapturedBytes::Captured(meta, bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(CapturedBytes::Skipped(SkipReason::Other))
        }
        Err(e) => Err(e).with_context(|| format!("read {}", abs.display())),
    }
}

/// Relative prefix of `out_dir` inside `base`, if the index lives inside the
/// observed worktree. Used to ignore `.xref` output from git status.
fn output_ignore_prefix(base: &Path, out_dir: &Path) -> Option<String> {
    let base_c = base.canonicalize().ok();
    let out_c = out_dir.canonicalize().ok();
    match (base_c, out_c) {
        (Some(base_c), Some(out_c)) if out_c != base_c => out_c
            .strip_prefix(&base_c)
            .ok()
            .map(|p| {
                p.to_string_lossy()
                    .replace('\\', "/")
                    .trim_matches('/')
                    .to_string()
            })
            .filter(|p| !p.is_empty()),
        _ => None,
    }
}

/// Phase 1: read every file exactly once into the content pack.
pub(crate) fn capture_tree(opts: &IndexOptions) -> Result<CapturedTree> {
    let started = Instant::now();
    let root = opts.root.canonicalize().context("canonicalize root")?;
    if !root.is_dir() {
        anyhow::bail!("root is not a directory: {}", root.display());
    }

    // Load the complete `.repo` manifest first and validate any explicit mount
    // selection before discovery, parent reuse or staging creation. Ownership
    // is always computed against the complete manifest map; only after that
    // ownership decision is the file list filtered to selected mount owners
    // (#127).
    let repo_workspace = crate::repo::load_workspace_projects(&root)?;
    let projects = &repo_workspace.projects;
    let selected_mounts: Option<Vec<String>> = match opts.selected_mounts.as_deref() {
        Some(raw) => Some(crate::repo::resolve_manifest_mount_selection(
            projects, raw,
        )?),
        None => None,
    };
    let selected_mount_set: Option<HashSet<String>> = selected_mounts
        .as_ref()
        .map(|mounts| mounts.iter().cloned().collect());

    // 1. Discover files. The denominator is every regular file yielded by the
    //    walker after pre-exclusions (including files above max_file_size, which
    //    capture classifies as `size` below). With an explicit mount subset,
    //    the denominator is scoped to files whose longest manifest mount owner
    //    is selected; unselected/unowned files are excluded before parent
    //    consistency, diagnostics and capture, never counted as skips/errors.
    let t_discover = Instant::now();
    let discovered_all = discover_files(
        &root,
        selected_mount_set
            .as_ref()
            .map(|selected| (projects, selected)),
    )?;
    mark!("discover", t_discover);
    let discovered: Vec<PathBuf> = match &selected_mount_set {
        Some(selected) => discovered_all
            .into_iter()
            .filter(|abs| {
                xref_core::path::normalize_path(&root, abs)
                    .and_then(|rel| {
                        crate::repo::project_entry_for(projects, &rel)
                            .map(|(mount, _)| selected.contains(mount))
                    })
                    .unwrap_or(false)
            })
            .collect(),
        None => discovered_all,
    };
    let discovered_count = discovered.len();

    // Everything the next generation inherits: old segments, doc states and
    // the previous path -> hash mapping.
    let mut parent = load_parent(&opts.out_dir)?;
    // Validate the parent's doc ids against the allocator BEFORE any content
    // range is reused: if docids.sqlite is missing or disagrees, old postings
    // would point at different files. Discard the parent entirely then.
    if let Some(p) = &parent {
        let alloc = DocIdAllocator::open(&opts.out_dir)?;
        let present: HashSet<String> = discovered
            .iter()
            .filter_map(|abs| xref_core::path::normalize_path(&root, abs))
            .collect();
        let mut consistent = true;
        for (path, pf) in &p.files {
            if present.contains(path) && alloc.get(path)? != Some(pf.doc_id) {
                consistent = false;
                break;
            }
        }
        if !consistent {
            if std::env::var_os("XREF_TIMING").is_some() {
                eprintln!(
                    "[timing]   parent discarded: doc id mapping does not match the allocator"
                );
            }
            parent = None;
        }
    }

    // A content pack referenced by the parent must exist before any range is
    // reused; otherwise capture would point at missing bytes and finish would
    // fail. Drop the parent and rebuild everything instead.
    if let Some(p) = &parent {
        if !parent_content_packs_exist(&opts.out_dir, p) {
            if std::env::var_os("XREF_TIMING").is_some() {
                eprintln!("[timing]   parent discarded: referenced content pack is missing");
            }
            parent = None;
        }
    }

    // `.repo` mappings and supported local revision overrides were validated
    // above before creating the staging generation; illegal overrides and
    // invalid selectors fail closed and leave CURRENT/old generations untouched.
    let (gen_id, gen_dir) = create_generation_dir(&opts.out_dir)?;

    // 2. Capture each file exactly once into the immutable content pack.
    //    Observe Git state around the capture; the output directory is
    //    ignored when it lives inside the source root (e.g. `.xref`).
    let content_name = "content.bin";
    let ignore_prefix = output_ignore_prefix(&root, &opts.out_dir);
    let mut mount_specs: Vec<(String, String, PathBuf, Option<String>)> = projects
        .iter()
        .filter(|(mount, _)| {
            selected_mount_set
                .as_ref()
                .is_none_or(|selected| selected.contains(mount.as_str()))
        })
        .map(|(mount, name)| {
            let abs = root.join(mount);
            let ignore = output_ignore_prefix(&abs, &opts.out_dir);
            (mount.clone(), name.clone(), abs, ignore)
        })
        .collect();
    mount_specs.sort_by(|a, b| a.0.cmp(&b.0));
    let mount_present_before: Vec<bool> = mount_specs
        .iter()
        .map(|(_, _, abs, _)| abs.is_dir())
        .collect();
    let mount_before: Vec<crate::source::GitObservation> = mount_specs
        .iter()
        .enumerate()
        .map(|(i, (_, _, abs, ignore))| {
            if mount_present_before[i] {
                crate::source::observe(abs, true, ignore.as_deref())
            } else {
                crate::source::GitObservation::default()
            }
        })
        .collect();
    let source_before = crate::source::observe(&root, true, ignore_prefix.as_deref());
    let t_capture = Instant::now();
    let (inputs, written_bytes, skips) = capture_files(
        &root,
        &discovered,
        opts.max_file_size,
        &gen_dir.join(content_name),
        &opts.out_dir,
        &gen_id,
        parent.as_ref(),
        projects,
    )?;
    mark!("capture", t_capture);
    if inputs.is_empty() {
        anyhow::bail!("no indexable files under {}", root.display());
    }
    let captured_l0_only_files = inputs.iter().filter(|i| !i.lang.is_parsed()).count();
    let mount_present_after: Vec<bool> = mount_specs
        .iter()
        .map(|(_, _, abs, _)| abs.is_dir())
        .collect();
    let mount_after: Vec<crate::source::GitObservation> = mount_specs
        .iter()
        .enumerate()
        .map(|(i, (_, _, abs, ignore))| {
            if mount_present_after[i] {
                crate::source::observe(abs, false, ignore.as_deref())
            } else {
                crate::source::GitObservation::default()
            }
        })
        .collect();
    let source_after = crate::source::observe(&root, false, ignore_prefix.as_deref());
    let source_files: Vec<crate::source::CapturedSourceFile> = inputs
        .iter()
        .map(|input| crate::source::CapturedSourceFile {
            path: input.rel.clone(),
            blake3: input.hash.clone(),
            git_blob_sha1: input.git_blob_sha1.clone(),
        })
        .collect();
    let source_revision =
        crate::source::build_source_revision(&source_before, &source_after, &source_files);

    // Group captured files by their `.repo` mount. Paths inside each mount's
    // provenance block stay mount-relative; no host absolute paths or remote
    // URLs are recorded.
    let mut files_by_mount: HashMap<String, Vec<crate::source::CapturedSourceFile>> =
        HashMap::new();
    for input in &inputs {
        if let Some((mount, _name)) = crate::repo::project_entry_for(projects, &input.rel) {
            let rel_in_mount = input
                .rel
                .strip_prefix(mount)
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(&input.rel)
                .to_string();
            files_by_mount.entry(mount.to_string()).or_default().push(
                crate::source::CapturedSourceFile {
                    path: rel_in_mount,
                    blake3: input.hash.clone(),
                    git_blob_sha1: input.git_blob_sha1.clone(),
                },
            );
        }
    }
    let manifest_selection = selected_mounts.as_ref().map(|mounts| {
        serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": mounts,
            "captured_files": inputs.len(),
        })
    });
    let workspace_repositories = if mount_specs.is_empty() {
        None
    } else {
        let mut repositories = Vec::with_capacity(mount_specs.len());
        for (idx, (mount, project, _abs, _ignore)) in mount_specs.iter().enumerate() {
            let files = files_by_mount.remove(mount).unwrap_or_default();
            let files_count = files.len();
            let provenance = if !mount_present_before[idx] || !mount_present_after[idx] {
                crate::source::unverified_repository_provenance(
                    &format!(
                        "mapped mount '{mount}' is missing or not a directory; repository revision cannot be verified"
                    ),
                    &files,
                )
            } else if files.is_empty() {
                crate::source::unverified_repository_provenance(
                    &format!(
                        "mapped mount '{mount}' has no captured indexed files; repository revision cannot be verified"
                    ),
                    &files,
                )
            } else if mount_before[idx].error.is_some() || mount_after[idx].error.is_some() {
                // Never copy a raw git/probe error into the manifest: it may
                // contain host absolute paths.
                crate::source::unverified_repository_provenance(
                    &format!(
                        "mapped mount '{mount}' could not be verified as a Git work tree root"
                    ),
                    &files,
                )
            } else {
                crate::source::build_source_revision(&mount_before[idx], &mount_after[idx], &files)
            };
            let revision_override = repo_workspace
                .revision_overrides
                .get(project)
                .map(|declared_revision| {
                    serde_json::json!({
                        "source": "local_manifest",
                        "form": "extend_project",
                        "declared_revision": declared_revision,
                    })
                })
                .unwrap_or(serde_json::Value::Null);
            repositories.push(serde_json::json!({
                "name": project,
                "mount": mount,
                "files": files_count,
                "revision_override": revision_override,
                "source_revision": provenance,
            }));
        }
        let mut block = serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-workspace-repositories",
            "mode": "repo_manifest_mounts",
            "repositories": repositories,
        });
        if let Some(selection) = &manifest_selection {
            block["selection"] = selection.clone();
        }
        Some(block)
    };
    Ok(CapturedTree {
        root,
        out_dir: opts.out_dir.clone(),
        gen_dir,
        gen_id,
        content_name,
        inputs,
        written_bytes,
        parse_chunk: opts.parse_chunk,
        ref_batch: opts.ref_batch,
        parent,
        source_revision,
        workspace_repositories,
        manifest_selection,
        discovered_files: discovered_count,
        skip_by_reason: skips.by_reason,
        skip_examples: skips.examples,
        captured_l0_only_files,
        started,
    })
}

/// Phase 2: analyze the captured bytes, store, resolve and publish.
pub(crate) fn finish_index(tree: CapturedTree) -> Result<IndexReport> {
    let CapturedTree {
        root,
        out_dir,
        gen_dir,
        gen_id,
        content_name,
        inputs,
        written_bytes,
        parse_chunk,
        ref_batch,
        parent,
        source_revision,
        workspace_repositories,
        manifest_selection,
        discovered_files,
        skip_by_reason,
        skip_examples,
        captured_l0_only_files,
        started,
    } = tree;
    // Pre-change `skipped_files` excluded over-size files because discovery
    // omitted them. Keep that field compatible; full totals live in diagnostics.
    let legacy_skipped_files = skip_by_reason.nul + skip_by_reason.encoding + skip_by_reason.other;
    let captured_l1_files = inputs.len().saturating_sub(captured_l0_only_files);
    let diagnostics_for = |parse_outcomes: ParseOutcomeCounts| IndexDiagnostics {
        discovered_files,
        captured_files: inputs.len(),
        skipped_files_total: skip_by_reason.total(),
        legacy_skipped_files,
        parsed_files: parse_outcomes.parsed_files,
        captured_l0_only_files,
        captured_l1_files,
        parse_failed_files: parse_outcomes.failed,
        parse_degraded_files: parse_outcomes.degraded,
        parse_zero_symbols_files: parse_outcomes.zero_symbols,
        parse_with_symbols_files: parse_outcomes.with_symbols,
        skip_by_reason: skip_by_reason.clone(),
        skip_examples: skip_examples.clone(),
        skip_examples_limit: SKIP_EXAMPLES_LIMIT,
        walker_pre_excluded_counted: false,
    };
    // True no-op: identical inputs and semantic versions. Nothing is parsed,
    // stored or published; the staging directory just created by capture is
    // removed before any file in it is opened. L2 facts stay valid because
    // CURRENT does not move.
    if let Some(p) = &parent {
        if is_noop(
            &out_dir,
            p,
            &inputs,
            &source_revision,
            workspace_repositories.as_ref(),
        ) {
            let _ = fs::remove_dir_all(&gen_dir);
            return Ok(IndexReport {
                noop: true,
                generation: p.generation.clone(),
                files: inputs.len(),
                parsed_files: 0,
                skipped_files: legacy_skipped_files,
                symbols: 0,
                refs: 0,
                includes: 0,
                resolve: resolver::ResolveReport::default(),
                facts: FactsStats::default(),
                elapsed_ms: started.elapsed().as_millis(),
                trigram_bytes: 0,
                diagnostics: diagnostics_for(ParseOutcomeCounts::default()),
                selection: manifest_selection.clone(),
            });
        }
    }
    let content_path = gen_dir.join(content_name);
    let content_file = fs::File::open(&content_path)?;
    let content_bytes = content_file.metadata()?.len();
    let t = Instant::now();
    // Logical pack id -> bytes. The local pack may be empty when every file
    // is unchanged; parent packs are opened read-only from their generation.
    let mut pack_maps: HashMap<String, Mmap> = HashMap::new();
    if content_bytes > 0 {
        pack_maps.insert(gen_id.clone(), unsafe { Mmap::map(&content_file)? });
    }
    if let Some(p) = &parent {
        for inp in &inputs {
            if inp.content_length == 0 || pack_maps.contains_key(&inp.content_pack) {
                continue;
            }
            let entry = p
                .content_packs
                .iter()
                .find(|v| v["id"].as_str() == Some(inp.content_pack.as_str()))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "missing parent content pack {} (available: {:?})",
                        inp.content_pack,
                        p.content_packs
                            .iter()
                            .filter_map(|v| v["id"].as_str())
                            .collect::<Vec<_>>()
                    )
                })?;
            let gen = entry["generation"].as_str().unwrap_or_default();
            let file = entry["file"].as_str().unwrap_or_default();
            anyhow::ensure!(
                crate::segments::is_safe_component(gen) && crate::segments::is_safe_component(file),
                "unsafe content pack reference"
            );
            let f = fs::File::open(out_dir.join("generations").join(gen).join(file))?;
            pack_maps.insert(inp.content_pack.clone(), unsafe { Mmap::map(&f)? });
        }
    }

    // Validate every range before use: a corrupt parent DB must be a build
    // error, not a panic in pack_range.
    for inp in &inputs {
        if inp.content_length == 0 {
            continue;
        }
        let pack = pack_maps.get(&inp.content_pack).ok_or_else(|| {
            anyhow::anyhow!("missing content pack {} for {}", inp.content_pack, inp.rel)
        })?;
        let end = inp
            .content_offset
            .checked_add(inp.content_length)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "content range overflow for {} (pack {})",
                    inp.rel,
                    inp.content_pack
                )
            })?;
        anyhow::ensure!(
            end <= pack.len() as u64,
            "content range out of bounds for {} in pack {}: {}..{} > {}",
            inp.rel,
            inp.content_pack,
            inp.content_offset,
            end,
            pack.len()
        );
    }

    // 3. Hash + parse from the pack (single source of bytes). Parse facts are
    //    cached by content hash + language + schema/extractor versions, so
    //    unchanged files are not re-parsed.
    let cache = FactsCache::new(&out_dir);
    let fact_hits = std::sync::atomic::AtomicUsize::new(0);
    let fact_misses = std::sync::atomic::AtomicUsize::new(0);

    // 4. Parse and store in bounded chunks: at most PARSE_CHUNK parsed files
    //    exist at once, and writes happen in input order (a chunk is a natural
    //    reorder barrier). A failed chunk aborts the build before publishing.
    let chunk_size = parse_chunk.max(1);
    let db_path = gen_dir.join("index.sqlite");
    let mut store = Store::create(&db_path)?;
    store.set_meta("format", &INDEX_FORMAT.to_string())?;
    store.set_meta("root", &root.display().to_string())?;
    store.set_meta("generation", &gen_id)?;
    store.begin()?;
    // Stage timing is opt-in: no clock or env lookup per row by default.
    let timing = std::env::var_os("XREF_TIMING").is_some();
    let mut acc = [std::time::Duration::ZERO; 5];
    let mut parse_outcomes = ParseOutcomeCounts::default();
    let mut include_count = 0usize;
    let mut max_single_file = 0usize;
    let mut chunks = 0usize;
    let mut parse_total = std::time::Duration::ZERO;
    for chunk in inputs.chunks(chunk_size) {
        chunks += 1;
        let t_parse_chunk = timing.then(std::time::Instant::now);
        let works: Vec<FileWork> = chunk
            .par_iter()
            .map(|inp| {
                use std::sync::atomic::Ordering;
                let bytes = pack_range(pack_maps.get(&inp.content_pack), inp);
                // The hash was computed from the same captured bytes.
                let hash = inp.hash.clone();
                debug_assert_eq!(hash, blake3::hash(bytes).to_hex().to_string());
                let parsed = if inp.lang.is_parsed() {
                    let key = FactsCache::key(inp.lang, &hash);
                    match cache.get(&key) {
                        Some(facts) => {
                            fact_hits.fetch_add(1, Ordering::Relaxed);
                            facts
                        }
                        None => {
                            fact_misses.fetch_add(1, Ordering::Relaxed);
                            let facts = parse_file(inp.lang, bytes);
                            // A failed cache write must not fail the build; the
                            // next run simply re-parses.
                            if let Err(e) = cache.put(&key, &facts) {
                                eprintln!("xref: facts cache write failed: {e}");
                            }
                            facts
                        }
                    }
                } else {
                    ParsedFile {
                        lang: Some(inp.lang),
                        ..Default::default()
                    }
                };
                FileWork { hash, parsed }
            })
            .collect();
        if let Some(t) = t_parse_chunk {
            parse_total += t.elapsed();
        }
        // The works are dropped at the end of this iteration: the peak is
        // chunk_size parsed files plus the largest single file.
        for (inp, work) in chunk.iter().zip(&works) {
            if inp.lang.is_parsed() {
                parse_outcomes.record(inp.lang, &work.parsed);
            }
            include_count += work.parsed.includes.len();
            max_single_file = max_single_file.max(
                work.parsed.symbols.len() + work.parsed.refs.len() + work.parsed.includes.len(),
            );
            let t_file = timing.then(std::time::Instant::now);
            let fid = store.insert_file(&FileInsert {
                doc_id: inp.doc_id,
                path: &inp.rel,
                repo: inp.repo.as_deref(),
                lang: inp.lang.name(),
                size: inp.size,
                mtime: inp.mtime,
                hash: &work.hash,
                is_ascii: inp.is_ascii,
                content_pack: &inp.content_pack,
                content_offset: inp.content_offset,
                content_length: inp.content_length,
            })?;
            if let Some(t) = t_file {
                acc[0] += t.elapsed();
            }
            let t_sym = timing.then(std::time::Instant::now);
            if !work.parsed.symbols.is_empty() {
                // Bounded multi-row symbol upsert (13 params per row).
                for chunk in work.parsed.symbols.chunks(100) {
                    let mut sql = String::from(
                        "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,
                                         signature,params,scope,is_local,internal_linkage,origin) VALUES ",
                    );
                    let mut vals: Vec<rusqlite::types::Value> =
                        Vec::with_capacity(chunk.len() * 13);
                    for (i, sym) in chunk.iter().enumerate() {
                        if i > 0 {
                            sql.push(',');
                        }
                        let b = i * 13;
                        sql.push_str(&format!(
                            "(?{},?{},?{},?{},?{},?{},?{},?{},?{},?{},?{},?{},?{})",
                            b + 1,
                            b + 2,
                            b + 3,
                            b + 4,
                            b + 5,
                            b + 6,
                            b + 7,
                            b + 8,
                            b + 9,
                            b + 10,
                            b + 11,
                            b + 12,
                            b + 13
                        ));
                        use rusqlite::types::Value;
                        vals.push(Value::Text("l1".into()));
                        vals.push(Value::Text(make_key(inp.lang, &inp.rel, sym)));
                        vals.push(Value::Null);
                        vals.push(Value::Text(inp.lang.name().into()));
                        vals.push(Value::Text(sym.name.clone()));
                        vals.push(Value::Text(sym.kind.as_str().into()));
                        vals.push(opt_text(sym.container.clone()));
                        vals.push(opt_text(sym.signature.clone()));
                        vals.push(opt_text(sym.params.clone()));
                        vals.push(Value::Text(xref_parse::parsed::encode_scope(&sym.scope)));
                        vals.push(Value::Integer(sym.is_local as i64));
                        vals.push(Value::Integer(sym.internal_linkage as i64));
                        vals.push(Value::Text("tree-sitter".into()));
                    }
                    sql.push_str(
                        " ON CONFLICT(scheme,key) DO UPDATE SET
                        container=COALESCE(symbols.container, excluded.container),
                        signature=COALESCE(symbols.signature, excluded.signature),
                        params=COALESCE(symbols.params, excluded.params),
                        scope=COALESCE(symbols.scope, excluded.scope),
                        is_local=excluded.is_local,
                        internal_linkage=excluded.internal_linkage",
                    );
                    store
                        .conn()
                        .execute(&sql, rusqlite::params_from_iter(vals.iter()))?;
                }

                // One id lookup per key chunk instead of per symbol.
                let mut ids: HashMap<String, i64> = HashMap::new();
                let keys: Vec<String> = work
                    .parsed
                    .symbols
                    .iter()
                    .map(|s| make_key(inp.lang, &inp.rel, s))
                    .collect();
                for chunk in keys.chunks(500) {
                    let placeholders = (1..=chunk.len())
                        .map(|i| format!("?{i}"))
                        .collect::<Vec<_>>()
                        .join(",");
                    let sql = format!(
                        "SELECT id, key FROM symbols WHERE scheme='l1' AND key IN ({placeholders})"
                    );
                    let mut stmt = store.conn().prepare(&sql)?;
                    let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })?;
                    for row in rows {
                        let (id, key) = row?;
                        ids.insert(key, id);
                    }
                }

                // Bounded multi-row locations (9 params per row).
                for chunk in work.parsed.symbols.chunks(200) {
                    let mut sql = String::from(
                    "INSERT INTO symbol_locations
                     (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role) VALUES ",
                );
                    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() * 9);
                    for (i, sym) in chunk.iter().enumerate() {
                        if i > 0 {
                            sql.push(',');
                        }
                        let b = i * 9;
                        sql.push_str(&format!(
                            "(?{},?{},?{},?{},?{},?{},?{},?{},?{})",
                            b + 1,
                            b + 2,
                            b + 3,
                            b + 4,
                            b + 5,
                            b + 6,
                            b + 7,
                            b + 8,
                            b + 9
                        ));
                        use rusqlite::types::Value;
                        vals.push(Value::Integer(ids[&make_key(inp.lang, &inp.rel, sym)]));
                        vals.push(Value::Integer(fid));
                        vals.push(Value::Integer(sym.pos.start_byte as i64));
                        vals.push(Value::Integer(sym.pos.end_byte as i64));
                        vals.push(Value::Integer(sym.pos.line as i64));
                        vals.push(Value::Integer(sym.pos.col as i64));
                        vals.push(Value::Integer(sym.pos.end_line as i64));
                        vals.push(Value::Integer(sym.pos.end_col as i64));
                        vals.push(Value::Text(
                            if sym.declaration {
                                "declaration"
                            } else {
                                "definition"
                            }
                            .into(),
                        ));
                    }
                    store
                        .conn()
                        .execute(&sql, rusqlite::params_from_iter(vals.iter()))?;
                }
            }
            if let Some(t) = t_sym {
                acc[1] += t.elapsed();
            }
            let t_ref = timing.then(std::time::Instant::now);
            for chunk in work.parsed.refs.chunks(200) {
                // Bounded multi-row insert: 11 params per row, 200 rows per chunk.
                let mut sql = String::from(
                    "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,enclosing_key) VALUES ",
                );
                let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() * 11);
                for (i, r) in chunk.iter().enumerate() {
                    if i > 0 {
                        sql.push(',');
                    }
                    let b = i * 11;
                    sql.push_str(&format!(
                        "(?{},?{},?{},?{},?{},?{},?{},?{},?{},?{},?{})",
                        b + 1,
                        b + 2,
                        b + 3,
                        b + 4,
                        b + 5,
                        b + 6,
                        b + 7,
                        b + 8,
                        b + 9,
                        b + 10,
                        b + 11
                    ));
                    use rusqlite::types::Value;
                    vals.push(Value::Integer(fid));
                    vals.push(Value::Integer(r.pos.start_byte as i64));
                    vals.push(Value::Integer(r.pos.end_byte as i64));
                    vals.push(Value::Integer(r.pos.line as i64));
                    vals.push(Value::Integer(r.pos.col as i64));
                    vals.push(Value::Integer(r.pos.end_line as i64));
                    vals.push(Value::Integer(r.pos.end_col as i64));
                    vals.push(Value::Text(r.name.clone()));
                    vals.push(Value::Text(r.kind.as_str().to_string()));
                    vals.push(Value::Text(
                        if r.unsupported {
                            crate::store::STATUS_UNSUPPORTED
                        } else {
                            crate::store::STATUS_UNRESOLVED
                        }
                        .to_string(),
                    ));
                    vals.push(match &r.enclosing_key {
                        Some(k) => Value::Text(k.clone()),
                        None => Value::Null,
                    });
                }
                store
                    .conn()
                    .execute(&sql, rusqlite::params_from_iter(vals.iter()))?;
            }
            if let Some(t) = t_ref {
                acc[2] += t.elapsed();
            }
            let t_inc = timing.then(std::time::Instant::now);
            for inc in &work.parsed.includes {
                store.insert_include(
                    fid,
                    &inc.target,
                    inc.quoted,
                    inc.kind.as_str(),
                    inc.target_line,
                    inc.target_col,
                )?;
            }
            if let Some(t) = t_inc {
                acc[3] += t.elapsed();
            }
        }
    }
    let facts = FactsStats {
        hits: fact_hits.load(std::sync::atomic::Ordering::Relaxed),
        misses: fact_misses.load(std::sync::atomic::Ordering::Relaxed),
    };
    if timing {
        eprintln!(
            "[timing]   streamed chunks={chunks} chunk_size={chunk_size} max_single_file_items={max_single_file}"
        );
    }
    let t_commit = timing.then(std::time::Instant::now);
    store.commit()?;
    if let Some(t) = t_commit {
        acc[4] += t.elapsed();
    }
    if timing {
        eprintln!(
            "[timing]   store.file {:?} symbols {:?} refs {:?} includes {:?} commit {:?} sum {:?}",
            acc[0],
            acc[1],
            acc[2],
            acc[3],
            acc[4],
            acc.iter().sum::<std::time::Duration>()
        );
        // (symbol breakdown removed: is_local is folded into the upsert)
    }
    mark!("stream", t);
    if timing {
        eprintln!("[timing]   parse_total {parse_total:?} (write_total above)");
    }

    // 5. Name resolution (L1).
    let t = Instant::now();
    let resolve = resolver::resolve_with_batch(&mut store, ref_batch)?;
    mark!("resolve", t);

    // 5b. Carry SCIP facts forward for unchanged documents whose targets all
    //     still live in the inherited set. Runs after the L1 resolver, so L2
    //     refs never feed back into L1 parsing.
    let t_inherit = Instant::now();
    let inherited_l2 = match &parent {
        Some(p) => inherit_l2(&mut store, p, &inputs)?,
        None => None,
    };
    mark!("inherit_l2", t_inherit);
    store.rebuild_ref_occurrence_keys()?;

    // 6. Trigram segments: append a delta for changed docs, or compact to one
    //    base holding the full current content.
    let t = Instant::now();
    let new_seq = parent
        .as_ref()
        .map(|p| {
            p.segments
                .iter()
                .filter_map(|s| s["seq"].as_u64())
                .max()
                .unwrap_or(0) as u32
                + 1
        })
        .unwrap_or(0);
    let changed: HashSet<u32> = match &parent {
        None => inputs.iter().map(|i| i.doc_id).collect(),
        Some(p) => inputs
            .iter()
            .filter(|i| {
                p.files
                    .get(&i.rel)
                    .map(|pf| pf.hash != i.hash)
                    .unwrap_or(true)
            })
            .map(|i| i.doc_id)
            .collect(),
    };
    let deleted: Vec<u32> = match &parent {
        None => Vec::new(),
        Some(p) => {
            let current_paths: HashSet<&str> = inputs.iter().map(|i| i.rel.as_str()).collect();
            p.files
                .iter()
                .filter(|(path, _)| !current_paths.contains(path.as_str()))
                .map(|(_, pf)| pf.doc_id)
                .collect()
        }
    };
    // Nothing changed at all: never append a segment nor compact, however
    // many segments the parent already has.
    let no_changes = parent.is_some() && changed.is_empty() && deleted.is_empty();
    let compact = !no_changes
        && match &parent {
            Some(p) => p.segments.len() + 1 > crate::segments::MAX_SEGMENTS,
            None => true,
        };

    // A changed or deleted doc leaves a state for this generation; unchanged
    // docs keep none and stay served by older segments.
    let mut doc_states = parent
        .as_ref()
        .map(|p| p.doc_states.clone())
        .unwrap_or_default();
    if compact {
        doc_states.clear();
    } else {
        for d in &changed {
            doc_states.insert(
                *d,
                crate::segments::DocState {
                    doc_id: *d,
                    replaced_below_seq: new_seq,
                    deleted: false,
                },
            );
        }
        for d in &deleted {
            doc_states.insert(
                *d,
                crate::segments::DocState {
                    doc_id: *d,
                    replaced_below_seq: new_seq,
                    deleted: true,
                },
            );
        }
    }

    // Truly bounded: postings spill during add_doc, so the full corpus is
    // never resident. A generation with nothing changed or deleted has
    // nothing to append: an empty delta would waste a segment slot.
    let mut docs_in_segment = 0usize;
    let mut trigram_bytes = 0u64;
    let mut new_segment: Option<PathBuf> = None;
    let mut segment_list: Vec<serde_json::Value> = if compact {
        Vec::new()
    } else {
        parent
            .as_ref()
            .map(|p| p.segments.clone())
            .unwrap_or_default()
    };
    if !no_changes {
        let run_tmp = gen_dir.join("trigram-tmp");
        let mut builder = xref_search::trigram::BoundedIndexBuilder::new(
            &run_tmp,
            xref_search::trigram::BuildConfig::default(),
        )?;
        for inp in &inputs {
            if compact || changed.contains(&inp.doc_id) {
                let bytes = pack_range(pack_maps.get(&inp.content_pack), inp);
                let text = std::str::from_utf8(bytes).unwrap_or("");
                builder.add_doc(inp.doc_id, text)?;
                docs_in_segment += 1;
            }
        }
        // Bounded, disk-backed build: runs spill under the staging dir and are
        // merged; the segment is streamed to disk, never held as one buffer.
        let seg_name = format!("seg-{new_seq}.xtg");
        let seg_path = gen_dir.join(&seg_name);
        trigram_bytes = builder
            .finish_to(&seg_path)
            .context("bounded trigram build")?
            .bytes;
        segment_list.push(serde_json::json!({
            "name": seg_name,
            "seq": new_seq,
            "generation": &gen_id,
            "docs": docs_in_segment,
        }));
        new_segment = Some(seg_path);
    }

    let (files, symbols, refs) = store.counts()?;
    mark!("trigram", t);
    let t = Instant::now();

    // 7. Validate and publish: checkpoint/close SQLite, self-check every
    //    artifact, then atomically swap CURRENT.
    store
        .conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    drop(store);
    drop(pack_maps);

    anyhow::ensure!(content_bytes == written_bytes, "content pack size mismatch");
    if let Some(path) = &new_segment {
        let f = fs::File::open(path)?;
        // SAFETY: the freshly written segment is immutable for the rest of
        // this build; nothing writes to it.
        let mmap = unsafe { memmap2::Mmap::map(&f) }?;
        // Full open + validate from the file (not just the writer's counts):
        // a malformed segment must fail before publication.
        TrigramIndex::open(&mmap)
            .context("trigram segment self-check")?
            .validate()
            .context("trigram segment self-check")?;
    }

    // Content packs referenced by this generation: the local pack for
    // changed/new files plus any parent pack still referenced by unchanged
    // ones. Packs are immutable, so old entries are copied verbatim.
    let mut packs: Vec<serde_json::Value> = Vec::new();
    let mut seen_packs: HashSet<String> = HashSet::new();
    for inp in &inputs {
        if inp.content_length == 0 {
            // Nothing to read: no pack needs to exist for it.
            continue;
        }
        if !seen_packs.insert(inp.content_pack.clone()) {
            continue;
        }
        if inp.content_pack == gen_id {
            packs.push(serde_json::json!({
                "id": &inp.content_pack,
                "file": content_name,
                "generation": &gen_id,
                "bytes": content_bytes,
            }));
        } else {
            let entry = parent.as_ref().and_then(|p| {
                p.content_packs
                    .iter()
                    .find(|v| v["id"].as_str() == Some(inp.content_pack.as_str()))
            });
            match entry {
                Some(v) => packs.push(v.clone()),
                None => anyhow::bail!(
                    "missing parent content pack {} (available: {:?})",
                    inp.content_pack,
                    parent
                        .as_ref()
                        .map(|p| p
                            .content_packs
                            .iter()
                            .filter_map(|v| v["id"].as_str())
                            .collect::<Vec<_>>())
                        .unwrap_or_default()
                ),
            }
        }
    }

    let mut manifest = serde_json::json!({
        "format": INDEX_FORMAT,
        "builder": build_info_json(),
        "generation": &gen_id,
        "created_ms": now_ms(),
        "extractor_version": crate::facts::EXTRACTOR_VERSION,
        "facts_schema_version": crate::facts::FACTS_SCHEMA_VERSION,
        "root": root.display().to_string(),
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "source_revision": source_revision,
        "segments": segment_list,
        "doc_states": doc_states.values().collect::<Vec<_>>(),
        "content": {
            "default": content_name,
            "packs": packs,
        },
    });
    if let Some(l2) = &inherited_l2 {
        manifest["import"] = l2.import.clone();
    }
    if let Some(repositories) = &workspace_repositories {
        manifest["workspace_repositories"] = repositories.clone();
    }
    let manifest_path = gen_dir.join("manifest.json");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    let readback: serde_json::Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    anyhow::ensure!(
        readback["generation"].as_str() == Some(gen_id.as_str()),
        "manifest self-check failed"
    );

    let tmp = out_dir.join("CURRENT.tmp");
    fs::write(&tmp, &gen_id)?;
    fs::rename(&tmp, out_dir.join("CURRENT")).context("publish CURRENT (atomic rename)")?;

    let elapsed_ms = started.elapsed().as_millis();
    mark!("publish", t);
    Ok(IndexReport {
        noop: false,
        generation: gen_id,
        files: inputs.len(),
        parsed_files: parse_outcomes.parsed_files,
        skipped_files: legacy_skipped_files,
        symbols,
        refs,
        includes: include_count,
        resolve,
        facts,
        elapsed_ms,
        trigram_bytes,
        diagnostics: diagnostics_for(parse_outcomes),
        selection: manifest_selection,
    })
}

/// Read each file once. Unchanged files reuse the parent generation's content
/// pack range; changed or new files are appended to this generation's pack.
/// Returns the inputs, bytes written to this pack, and bounded skip diagnostics.
/// Skip priority is size -> NUL -> encoding -> other, so a file matching two
/// reasons is counted exactly once under the first matching reason.
#[allow(clippy::too_many_arguments)]
fn capture_files(
    root: &Path,
    discovered: &[PathBuf],
    max_size: u64,
    pack_path: &Path,
    index_root: &Path,
    gen_id: &str,
    parent: Option<&ParentState>,
    projects: &HashMap<String, String>,
) -> Result<(Vec<FileInput>, u64, CaptureSkipStats)> {
    use std::io::Write;
    let mut writer = std::io::BufWriter::new(fs::File::create(pack_path)?);
    let mut inputs = Vec::new();
    let mut written: u64 = 0;
    let mut skips = CaptureSkipStats::default();
    // Stable doc ids across generations; the allocator is its own SQLite
    // database, so unpublished allocations are harmless holes.
    let mut docids = DocIdAllocator::open(index_root)?;
    for abs in discovered {
        // A vanished file is a deletion; any other I/O failure aborts the
        // build instead of silently dropping the file.
        let (meta, bytes) = match read_discovered(abs, max_size)? {
            CapturedBytes::Captured(meta, bytes) => (meta, bytes),
            CapturedBytes::Skipped(reason) => {
                skips.record(reason, root, abs);
                continue;
            }
        };
        // Binary sniff: NUL byte in the first 8 KiB.
        if bytes.iter().take(BINARY_SNIFF_BYTES).any(|b| *b == 0) {
            skips.record(SkipReason::Nul, root, abs);
            continue;
        }
        // M1 indexes valid UTF-8 only (frozen review decision).
        if std::str::from_utf8(&bytes).is_err() {
            skips.record(SkipReason::Encoding, root, abs);
            continue;
        }
        let Some(rel) = xref_core::path::normalize_path(root, abs) else {
            skips.record(SkipReason::Other, root, abs);
            continue;
        };
        let hash = blake3::hash(&bytes).to_hex().to_string();
        // Reuse the parent range when the content is byte-identical.
        let (content_pack, content_offset, content_length) =
            match parent.and_then(|p| p.files.get(&rel)) {
                Some(pf) if pf.hash == hash => (pf.pack.clone(), pf.offset, pf.length),
                _ => {
                    writer.write_all(&bytes)?;
                    let off = written;
                    written += bytes.len() as u64;
                    (gen_id.to_string(), off, bytes.len() as u64)
                }
            };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let git_blob_sha1 = crate::source::git_blob_sha1(&bytes);
        inputs.push(FileInput {
            lang: xref_core::language::detect_with_content(Path::new(&rel), &bytes),
            repo: crate::repo::project_for(projects, &rel).map(|s| s.to_string()),
            doc_id: docids.allocate(&rel)?,
            hash,
            rel,
            // Actual captured length, not meta.len(): the file may change
            // between metadata() and read().
            size: bytes.len() as u64,
            mtime,
            is_ascii: bytes.is_ascii(),
            git_blob_sha1,
            content_pack,
            content_offset,
            content_length,
        });
    }
    writer.flush()?;
    let f = writer
        .into_inner()
        .map_err(|e| anyhow::anyhow!("flush content pack: {e}"))?;
    f.sync_all()?;
    Ok((inputs, written, skips))
}

/// Read the previous generation's segments, doc states and file hashes.
fn load_parent(out_dir: &Path) -> Result<Option<ParentState>> {
    let current = match fs::read_to_string(out_dir.join("CURRENT")) {
        Ok(s) => s.trim().to_string(),
        Err(_) => return Ok(None),
    };
    let gen_dir = out_dir.join("generations").join(&current);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json"))?)?;
    // Different on-disk format: do not reuse the parent at all. Build a fresh
    // generation and keep the old one untouched (no in-place migration).
    if manifest["format"].as_u64() != Some(INDEX_FORMAT as u64) {
        return Ok(None);
    }
    // Any referenced segment from an older trigram version also forces a
    // fresh full build instead of appending v2 next to v1.
    for s in manifest["segments"].as_array().into_iter().flatten() {
        let gen = s["generation"].as_str().unwrap_or(&current);
        let name = s["name"].as_str().unwrap_or_default();
        let mut head = [0u8; 8];
        use std::io::Read as _;
        let ok = fs::File::open(out_dir.join("generations").join(gen).join(name))
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok();
        if !ok || u32::from_le_bytes(head[4..8].try_into().unwrap()) != 2 {
            return Ok(None);
        }
    }
    let store = Store::open(&gen_dir.join("index.sqlite"))?;
    let postings_materialized = store
        .get_meta("ref_occurrence_keys")?
        .is_some_and(|v| v == "1")
        && store
            .get_meta("ref_origin_occurrence_keys")?
            .is_some_and(|v| v == "1");
    let mut files: HashMap<String, ParentFile> = HashMap::new();
    let mut stmt = store.conn().prepare(
        "SELECT path, hash, doc_id, content_pack, content_offset, content_length, lang, repo FROM files",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            ParentFile {
                hash: r.get(1)?,
                doc_id: r.get(2)?,
                pack: r.get(3)?,
                offset: r.get::<_, i64>(4)? as u64,
                length: r.get::<_, i64>(5)? as u64,
                lang: r.get(6)?,
                repo: r.get(7)?,
            },
        ))
    })?;
    for row in rows {
        let (path, v) = row?;
        files.insert(path, v);
    }
    let segments = manifest["segments"].as_array().cloned().unwrap_or_default();
    // Same validation as Searcher: unsafe references or duplicate states
    // must fail the build instead of being copied forward.
    crate::segments::segment_refs(&manifest, &current)?;
    let doc_states = crate::segments::doc_states(&manifest)?;
    let content_packs = manifest["content"]["packs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok(Some(ParentState {
        generation: current.clone(),
        sqlite_path: gen_dir.join("index.sqlite"),
        import: manifest.get("import").cloned(),
        extractor_version: manifest.get("extractor_version").and_then(|v| v.as_u64()),
        facts_schema_version: manifest
            .get("facts_schema_version")
            .and_then(|v| v.as_u64()),
        postings_materialized,
        segments,
        doc_states,
        files,
        content_packs,
        source_revision: manifest
            .get("source_revision")
            .cloned()
            .filter(|v| !v.is_null()),
        workspace_repositories: manifest
            .get("workspace_repositories")
            .cloned()
            .filter(|v| !v.is_null()),
    }))
}

/// L2 facts carried from the parent generation.
struct InheritedL2 {
    /// Synthesized manifest `import` block (origins/sources are audit data).
    import: serde_json::Value,
}

/// Carry SCIP facts forward for documents whose path and content hash did not
/// change, but only when every symbol they resolve to still lives entirely in
/// the inherited document set. A changed definition invalidates every document
/// that references it, transitively, so cross-document `exact` never goes stale.
fn inherit_l2(
    store: &mut Store,
    parent: &ParentState,
    inputs: &[FileInput],
) -> Result<Option<InheritedL2>> {
    let parent_db = rusqlite::Connection::open_with_flags(
        &parent.sqlite_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .with_context(|| format!("open parent {}", parent.sqlite_path.display()))?;

    // Parent path -> (file id, hash).
    let mut parent_files: HashMap<String, (i64, String)> = HashMap::new();
    {
        let mut stmt = parent_db.prepare("SELECT id, path, hash FROM files")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, path, hash) = row?;
            parent_files.insert(path, (id, hash));
        }
    }
    let parent_paths: HashMap<i64, String> = parent_files
        .iter()
        .map(|(path, (id, _))| (*id, path.clone()))
        .collect();

    // New path -> file id.
    let mut new_files: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = store.conn().prepare("SELECT id, path FROM files")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, path) = row?;
            new_files.insert(path, id);
        }
    }

    // Documents covered by some import in the parent, indexed once by file
    // so inheritance is O(inputs + covered origins), not O(inputs × coverage).
    let mut covered_by_file: HashMap<i64, Vec<String>> = HashMap::new();
    {
        let mut stmt = parent_db.prepare("SELECT file_id, origin FROM document_coverage")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (file_id, origin) = row?;
            covered_by_file.entry(file_id).or_default().push(origin);
        }
    }

    // Candidates are (file, origin) pairs: only same-path, same-hash ones
    // can be inherited. A changed document invalidates every origin of that
    // document, but never another document's origins.
    let mut inherited: HashMap<(i64, String), i64> = HashMap::new();
    let mut candidates = 0usize;
    let mut candidate_files: HashSet<i64> = HashSet::new();
    for inp in inputs {
        let Some((old_id, old_hash)) = parent_files.get(&inp.rel) else {
            continue;
        };
        let Some(new_id) = new_files.get(&inp.rel) else {
            continue;
        };
        if let Some(origins) = covered_by_file.get(old_id) {
            for origin in origins {
                candidates += 1;
                candidate_files.insert(*old_id);
                if old_hash == &inp.hash {
                    inherited.insert((*old_id, origin.clone()), *new_id);
                }
            }
        }
    }
    // Covered (file, origin) pairs that disappeared (deleted or renamed).
    let current_paths: HashSet<&str> = inputs.iter().map(|i| i.rel.as_str()).collect();
    for (path, (old_id, _)) in &parent_files {
        if !current_paths.contains(path.as_str()) {
            let n = covered_by_file.get(old_id).map_or(0, Vec::len);
            if n > 0 {
                candidate_files.insert(*old_id);
                candidates += n;
            }
        }
    }
    if candidates == 0 {
        return Ok(None);
    }

    // Parent SCIP locations per (symbol, origin), and the symbols each
    // (file, origin) reference resolves to.
    let mut sym_locs: HashMap<(i64, String), Vec<i64>> = HashMap::new();
    {
        let mut stmt = parent_db.prepare(
            "SELECT l.symbol_id, l.origin, l.file_id FROM symbol_locations l
             JOIN symbols s ON s.id=l.symbol_id WHERE s.scheme='scip'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (sym, origin, file) = row?;
            sym_locs.entry((sym, origin)).or_default().push(file);
        }
    }
    let mut doc_targets: HashMap<(i64, String), HashSet<i64>> = HashMap::new();
    let mut force_invalid: HashSet<(i64, String)> = HashSet::new();
    {
        let mut stmt = parent_db.prepare(
            "SELECT r.file_id, r.origin, t.symbol_id, s.scheme FROM refs r
             JOIN ref_targets t ON t.ref_id=r.id
             JOIN symbols s ON s.id=t.symbol_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (file, origin, sym, scheme) = row?;
            let key = (file, origin);
            if !inherited.contains_key(&key) {
                continue;
            }
            if scheme != "scip" {
                force_invalid.insert(key);
            } else {
                doc_targets.entry(key).or_default().insert(sym);
            }
        }
    }

    // Persisted SCIP relationship rows carried from the parent. They belong
    // to their source document's (file, origin) fact set, so a changed/deleted
    // document drops its old edges just like its refs/locations. External
    // endpoints have no local locations and remain valid constraints-free
    // endpoints.
    #[derive(Clone)]
    struct ParentRelationship {
        id: i64,
        origin: String,
        source_symbol_id: i64,
        target_symbol_id: i64,
        source_raw_symbol: String,
        target_raw_symbol: String,
        source_file_id: i64,
        is_reference: bool,
        is_implementation: bool,
        is_type_definition: bool,
        is_definition: bool,
    }
    let mut parent_relationships: Vec<ParentRelationship> = Vec::new();
    let mut parent_symbol_keys: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = parent_db.prepare("SELECT id, key FROM symbols WHERE scheme='scip'")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, key) = row?;
            parent_symbol_keys.insert(id, key);
        }
    }
    // Relationship endpoints participate in the same location-inheritance
    // fixed point as ref targets, but are kept separate from `doc_targets` so
    // relationship-only placeholders are rebuilt by canonical key instead of
    // being copied blindly by old symbol id.
    let mut relation_targets: HashMap<(i64, String), HashSet<i64>> = HashMap::new();
    let has_relationship_table = parent_db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='symbol_relationships')",
        [],
        |r| r.get::<_, i64>(0),
    )? != 0;
    anyhow::ensure!(
        has_relationship_table,
        "parent generation '{}' has no symbol_relationships table; rebuild with `xref index`",
        parent.generation
    );
    {
        let mut stmt = parent_db.prepare(
            "SELECT id, origin, source_symbol_id, target_symbol_id,
                    source_raw_symbol, target_raw_symbol, source_file_id,
                    is_reference, is_implementation, is_type_definition, is_definition
             FROM symbol_relationships ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, i64>(7)? != 0,
                r.get::<_, i64>(8)? != 0,
                r.get::<_, i64>(9)? != 0,
                r.get::<_, i64>(10)? != 0,
            ))
        })?;
        let mut relationship_issues = RelationshipIssues::default();
        for row in rows {
            let (
                id,
                origin,
                source_symbol_id,
                target_symbol_id,
                source_raw_symbol,
                target_raw_symbol,
                source_file_id,
                is_reference,
                is_implementation,
                is_type_definition,
                is_definition,
            ) = row?;
            let Some(old_file) = source_file_id else {
                relationship_issues.record(&origin, id, "missing_source_document");
                continue;
            };
            if !parent_paths.contains_key(&old_file) {
                relationship_issues.record(&origin, id, "missing_source_document");
                continue;
            }
            if inherited.contains_key(&(old_file, origin.clone())) {
                relation_targets
                    .entry((old_file, origin.clone()))
                    .or_default()
                    .insert(source_symbol_id);
                relation_targets
                    .entry((old_file, origin.clone()))
                    .or_default()
                    .insert(target_symbol_id);
                parent_relationships.push(ParentRelationship {
                    id,
                    origin,
                    source_symbol_id,
                    target_symbol_id,
                    source_raw_symbol,
                    target_raw_symbol,
                    source_file_id: old_file,
                    is_reference,
                    is_implementation,
                    is_type_definition,
                    is_definition,
                });
            }
        }
        relationship_issues.fail_if_any(
            "cannot inherit SCIP relationships (rebuild with `xref index` or re-import each affected origin)",
        )?;
    }

    // Fixed point per (file, origin): only locations from the same origin
    // participate, so a broken origin never invalidates another one.
    loop {
        let mut removed = false;
        let current: Vec<(i64, String)> = inherited.keys().cloned().collect();
        for key in current {
            let (_, origin) = key.clone();
            let mut bad = force_invalid.contains(&key);
            if !bad {
                for sym in doc_targets
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .chain(relation_targets.get(&key).into_iter().flatten())
                {
                    if let Some(locs) = sym_locs.get(&(*sym, origin.clone())) {
                        if locs
                            .iter()
                            .any(|f| !inherited.contains_key(&(*f, origin.clone())))
                        {
                            bad = true;
                            break;
                        }
                    }
                }
            }
            if bad {
                inherited.remove(&key);
                removed = true;
            }
        }
        if !removed {
            break;
        }
    }
    let inherited_relationships: Vec<&ParentRelationship> = parent_relationships
        .iter()
        .filter(|rel| inherited.contains_key(&(rel.source_file_id, rel.origin.clone())))
        .collect();

    // Canonical endpoint keys rebuilt from each relationship's own
    // origin + source document + raw symbol. This repairs legacy generations
    // whose relationship-only local endpoints used one path-only shared key
    // across origins, without rewriting the retained old snapshot.
    #[derive(Debug, Clone)]
    struct CanonicalEndpoint {
        raw: String,
        origin: String,
        fallback_old_id: i64,
        relationship_id: i64,
    }
    let mut canonical_endpoints: HashMap<String, CanonicalEndpoint> = HashMap::new();
    let mut relationship_endpoints_repaired = 0usize;
    let mut canonical_issues = RelationshipIssues::default();
    for rel in &inherited_relationships {
        let Some(doc_path) = parent_paths.get(&rel.source_file_id) else {
            canonical_issues.record(&rel.origin, rel.id, "missing_source_document");
            continue;
        };
        let mut changed = false;
        for (raw, old_id) in [
            (&rel.source_raw_symbol, rel.source_symbol_id),
            (&rel.target_raw_symbol, rel.target_symbol_id),
        ] {
            let key = xref_scip::symbol_key_scoped(raw, doc_path, &rel.origin);
            if parent_symbol_keys.get(&old_id).map(String::as_str) != Some(key.as_str()) {
                changed = true;
            }
            canonical_endpoints
                .entry(key)
                .or_insert_with(|| CanonicalEndpoint {
                    raw: raw.clone(),
                    origin: rel.origin.clone(),
                    fallback_old_id: old_id,
                    relationship_id: rel.id,
                });
        }
        if changed {
            relationship_endpoints_repaired += 1;
        }
    }
    canonical_issues.fail_if_any(
        "cannot inherit SCIP relationships (rebuild with `xref index` or re-import each affected origin)",
    )?;
    let canonical_keys: HashSet<&str> = canonical_endpoints.keys().map(String::as_str).collect();

    // Documents are counted once; contexts separately.
    let inherited_files: HashSet<i64> = inherited.keys().map(|(f, _)| *f).collect();
    let invalidated_documents = candidate_files.len().saturating_sub(inherited_files.len());
    let invalidated_contexts = candidates.saturating_sub(inherited.len());

    // Symbols to carry: every SCIP symbol with an inherited location, plus
    // external placeholders referenced by kept refs, plus any parent symbol
    // already stored under a canonical relationship endpoint key.
    let mut needed: HashSet<i64> = HashSet::new();
    for ((sym, origin), locs) in &sym_locs {
        if locs
            .iter()
            .any(|f| inherited.contains_key(&(*f, origin.clone())))
        {
            needed.insert(*sym);
        }
    }
    for key in inherited.keys() {
        for sym in doc_targets.get(key).into_iter().flatten() {
            needed.insert(*sym);
        }
    }

    let tx = store.conn().unchecked_transaction()?;

    // 1. Upsert symbols and map old ids to new ids.
    let mut sym_map: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = parent_db.prepare(
            "SELECT id, key, raw_symbol, lang, name, kind, container, signature, params,
                    scope, origin, confidence FROM symbols WHERE scheme='scip'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, String>(11)?,
            ))
        })?;
        for row in rows {
            let (
                old_id,
                key,
                raw,
                lang,
                name,
                kind,
                container,
                signature,
                params,
                scope,
                origin,
                _confidence,
            ) = row?;
            if !needed.contains(&old_id) && !canonical_keys.contains(key.as_str()) {
                continue;
            }
            tx.execute(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,
                                     signature,params,scope,origin,confidence,is_local,internal_linkage)
                 VALUES('scip',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,0,0)
                 ON CONFLICT(scheme,key) DO UPDATE SET
                   raw_symbol=COALESCE(symbols.raw_symbol, excluded.raw_symbol),
                   container=COALESCE(symbols.container, excluded.container),
                   signature=COALESCE(symbols.signature, excluded.signature),
                   params=COALESCE(symbols.params, excluded.params),
                   scope=COALESCE(symbols.scope, excluded.scope),
                   confidence=CASE WHEN symbols.confidence='exact' OR excluded.confidence='exact'
                                   THEN 'exact' ELSE 'heuristic' END",
                // Inherited facts came from the parent snapshot's build. They
                // are useful for navigation, but are not current-snapshot
                // exact evidence unless build inputs are revalidated.
                rusqlite::params![key, raw, lang, name, kind, container, signature, params, scope, origin, "heuristic"],
            )?;
            let new_id: i64 = tx.query_row(
                "SELECT id FROM symbols WHERE scheme='scip' AND key=?1",
                rusqlite::params![key],
                |r| r.get(0),
            )?;
            sym_map.insert(old_id, new_id);
        }
        for new_id in sym_map.values() {
            tx.execute(
                "UPDATE symbols SET confidence='heuristic' WHERE id=?1 AND scheme='scip'",
                rusqlite::params![new_id],
            )?;
        }
    }

    // 1b. Ensure every canonical relationship endpoint exists in the new
    // snapshot. Missing canonical symbols are materialized per origin/document
    // (preserving any parent endpoint descriptor metadata when available).
    // Conflicting metadata fails closed with total + bounded origin/id samples.
    {
        let mut endpoint_issues = RelationshipIssues::default();
        let mut keys: Vec<&String> = canonical_endpoints.keys().collect();
        keys.sort();
        for key in keys {
            let endpoint = &canonical_endpoints[key];
            let fallback = query_scip_symbol_by_id(&parent_db, endpoint.fallback_old_id)?;
            let mut incoming = fallback.unwrap_or_else(|| ScipSymbolMetaRow {
                id: 0,
                raw_symbol: Some(endpoint.raw.clone()),
                lang: String::new(),
                name: endpoint.raw.clone(),
                kind: "external".to_string(),
                container: None,
                signature: None,
                params: None,
                scope: None,
                confidence: "heuristic".to_string(),
                is_local: 0,
                internal_linkage: 0,
            });
            if incoming.raw_symbol.is_none() {
                incoming.raw_symbol = Some(endpoint.raw.clone());
            }
            if let Some(existing) = query_scip_symbol(&tx, key)? {
                if scip_metadata_conflict(existing.view(), incoming.view()) {
                    endpoint_issues.record(
                        &endpoint.origin,
                        endpoint.relationship_id,
                        "endpoint_metadata_conflict",
                    );
                    continue;
                }
                if existing.kind == "external" && incoming.kind != "external" {
                    tx.execute(
                        "UPDATE symbols SET raw_symbol=?1, lang=?2, name=?3, kind=?4, container=?5,
                                signature=?6, params=?7, scope=?8, origin=?9, confidence=?10,
                                is_local=?11, internal_linkage=?12
                         WHERE id=?13",
                        rusqlite::params![
                            incoming.raw_symbol,
                            incoming.lang,
                            incoming.name,
                            incoming.kind,
                            incoming.container,
                            incoming.signature,
                            incoming.params,
                            incoming.scope,
                            endpoint.origin,
                            "heuristic",
                            incoming.is_local,
                            incoming.internal_linkage,
                            existing.id
                        ],
                    )?;
                }
                continue;
            }
            tx.execute(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,
                                     signature,params,scope,origin,confidence,is_local,internal_linkage)
                 VALUES('scip',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                rusqlite::params![
                    key,
                    incoming.raw_symbol,
                    incoming.lang,
                    incoming.name,
                    incoming.kind,
                    incoming.container,
                    incoming.signature,
                    incoming.params,
                    incoming.scope,
                    endpoint.origin,
                    "heuristic",
                    incoming.is_local,
                    incoming.internal_linkage
                ],
            )?;
        }
        endpoint_issues.fail_if_any(
            "cannot inherit SCIP relationships (rebuild with `xref index` or re-import each affected origin)",
        )?;
    }

    // 2. Carry inherited SCIP refs without deleting L1 facts. Coverage-aware
    // queries choose L2 for covered views and leave L1 as fallback evidence.
    let mut ref_map: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = parent_db.prepare(
            "SELECT id, file_id, start_byte, end_byte, line, col, end_line, end_col,
                    name, kind, enclosing_key, enclosing_symbol_id, resolution_status,
                    candidate_count, candidates_truncated, origin
             FROM refs",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<i64>>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, Option<i64>>(13)?,
                r.get::<_, i64>(14)?,
                r.get::<_, String>(15)?,
            ))
        })?;
        for row in rows {
            let (
                old_ref,
                old_file,
                start_byte,
                end_byte,
                line,
                col,
                end_line,
                end_col,
                name,
                kind,
                enclosing_key,
                enclosing_symbol,
                status,
                candidate_count,
                truncated,
                origin,
            ) = row?;
            let Some(new_file) = inherited.get(&(old_file, origin.clone())) else {
                continue;
            };
            let enclosing = enclosing_symbol.and_then(|s| sym_map.get(&s).copied());
            tx.execute(
                "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,enclosing_key,enclosing_symbol_id,
                                  resolution_status,candidate_count,candidates_truncated,origin)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                rusqlite::params![
                    new_file,
                    start_byte,
                    end_byte,
                    line,
                    col,
                    end_line,
                    end_col,
                    name,
                    kind,
                    enclosing_key,
                    enclosing,
                    status,
                    candidate_count,
                    truncated,
                    origin
                ],
            )?;
            ref_map.insert(old_ref, tx.last_insert_rowid());
        }
    }

    // 3. Targets and locations.
    {
        let mut stmt = parent_db.prepare(
            "SELECT r.file_id, r.origin, t.ref_id, t.symbol_id, t.rank, t.origin, t.confidence
             FROM ref_targets t JOIN refs r ON r.id=t.ref_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        for row in rows {
            let (old_file, ref_origin, old_ref, old_sym, rank, origin, _confidence) = row?;
            if !inherited.contains_key(&(old_file, ref_origin)) {
                continue;
            }
            let (Some(new_ref), Some(new_sym)) = (ref_map.get(&old_ref), sym_map.get(&old_sym))
            else {
                // A carried ref whose target could not be mapped cannot be
                // trusted; the parent DB is inconsistent for this document.
                anyhow::bail!("parent L2 target is not mappable for ref {old_ref}");
            };
            tx.execute(
                "INSERT OR REPLACE INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![new_ref, new_sym, rank, origin, "heuristic"],
            )?;
        }
    }
    {
        let mut stmt = parent_db.prepare(
            "SELECT l.symbol_id, l.file_id, l.start_byte, l.end_byte, l.line, l.col,
                    l.end_line, l.end_col, l.role, l.origin, l.confidence
             FROM symbol_locations l JOIN symbols s ON s.id=l.symbol_id
             WHERE s.scheme='scip'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
            ))
        })?;
        for row in rows {
            let (
                old_sym,
                old_file,
                start_byte,
                end_byte,
                line,
                col,
                end_line,
                end_col,
                role,
                origin,
                _confidence,
            ) = row?;
            let Some(new_file) = inherited.get(&(old_file, origin.clone())) else {
                continue;
            };
            let Some(new_sym) = sym_map.get(&old_sym) else {
                continue;
            };
            tx.execute(
                "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,
                                              end_line,end_col,role,origin,confidence)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                rusqlite::params![
                    new_sym,
                    new_file,
                    start_byte,
                    end_byte,
                    line,
                    col,
                    end_line,
                    end_col,
                    role,
                    origin,
                    "heuristic"
                ],
            )?;
        }
    }

    // 4. Coverage history, per (file, origin).
    {
        let mut stmt = parent_db.prepare("SELECT file_id, origin, state FROM document_coverage")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (old_file, origin, state) = row?;
            let Some(new_file) = inherited.get(&(old_file, origin.clone())) else {
                continue;
            };
            tx.execute(
                "INSERT OR REPLACE INTO document_coverage(file_id,origin,state) VALUES(?1,?2,?3)",
                rusqlite::params![new_file, origin, state],
            )?;
        }
    }

    // 5. Raw SCIP relationship rows for inherited source documents, resolving
    // both endpoints by their canonical origin+document+raw keys in the new
    // snapshot. No edge is inferred beyond what the parent stored. Missing
    // source documents / unmappable endpoints fail closed with affected count
    // and bounded origin/id samples instead of silently dropping rows.
    {
        struct InheritedEdge {
            origin: String,
            new_file: i64,
            new_source: i64,
            new_target: i64,
            source_raw: String,
            target_raw: String,
            is_reference: i64,
            is_implementation: i64,
            is_type_definition: i64,
            is_definition: i64,
        }
        let mut relationship_issues = RelationshipIssues::default();
        let mut edges = Vec::new();
        for rel in &inherited_relationships {
            let Some(new_file) = inherited.get(&(rel.source_file_id, rel.origin.clone())) else {
                relationship_issues.record(&rel.origin, rel.id, "missing_source_document");
                continue;
            };
            let Some(doc_path) = parent_paths.get(&rel.source_file_id) else {
                relationship_issues.record(&rel.origin, rel.id, "missing_source_document");
                continue;
            };
            let source_key =
                xref_scip::symbol_key_scoped(&rel.source_raw_symbol, doc_path, &rel.origin);
            let target_key =
                xref_scip::symbol_key_scoped(&rel.target_raw_symbol, doc_path, &rel.origin);
            let new_source: Option<i64> = tx
                .query_row(
                    "SELECT id FROM symbols WHERE scheme='scip' AND key=?1",
                    rusqlite::params![source_key],
                    |r| r.get(0),
                )
                .optional()?;
            let new_target: Option<i64> = tx
                .query_row(
                    "SELECT id FROM symbols WHERE scheme='scip' AND key=?1",
                    rusqlite::params![target_key],
                    |r| r.get(0),
                )
                .optional()?;
            let (Some(new_source), Some(new_target)) = (new_source, new_target) else {
                let reason = match (new_source.is_some(), new_target.is_some()) {
                    (false, false) => "endpoints_not_mappable",
                    (false, true) => "source_endpoint_not_mappable",
                    (true, false) => "target_endpoint_not_mappable",
                    (true, true) => unreachable!(),
                };
                relationship_issues.record(&rel.origin, rel.id, reason);
                continue;
            };
            edges.push(InheritedEdge {
                origin: rel.origin.clone(),
                new_file: *new_file,
                new_source,
                new_target,
                source_raw: rel.source_raw_symbol.clone(),
                target_raw: rel.target_raw_symbol.clone(),
                is_reference: rel.is_reference as i64,
                is_implementation: rel.is_implementation as i64,
                is_type_definition: rel.is_type_definition as i64,
                is_definition: rel.is_definition as i64,
            });
        }
        relationship_issues.fail_if_any(
            "cannot inherit SCIP relationships (rebuild with `xref index` or re-import each affected origin)",
        )?;
        let mut ins = tx.prepare(
            "INSERT INTO symbol_relationships(
               origin, source_symbol_id, target_symbol_id,
               source_raw_symbol, target_raw_symbol, source_file_id,
               is_reference, is_implementation, is_type_definition, is_definition)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(origin, source_raw_symbol, target_raw_symbol,
                         is_reference, is_implementation, is_type_definition, is_definition)
             DO UPDATE SET
               source_symbol_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                       THEN excluded.source_symbol_id ELSE symbol_relationships.source_symbol_id END,
               target_symbol_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                       THEN excluded.target_symbol_id ELSE symbol_relationships.target_symbol_id END,
               source_file_id = CASE WHEN excluded.source_file_id < symbol_relationships.source_file_id
                                     THEN excluded.source_file_id ELSE symbol_relationships.source_file_id END",
        )?;
        for edge in edges {
            ins.execute(rusqlite::params![
                edge.origin,
                edge.new_source,
                edge.new_target,
                edge.source_raw,
                edge.target_raw,
                edge.new_file,
                edge.is_reference,
                edge.is_implementation,
                edge.is_type_definition,
                edge.is_definition
            ])?;
        }
    }
    tx.commit()?;

    // Audit block: never invent origins/sources the parent cannot prove.
    let import = parent.import.clone().unwrap_or_default();
    let mut origins: Vec<String> = inherited.keys().map(|(_, o)| o.clone()).collect();
    origins.sort();
    origins.dedup();
    let origin = origins
        .first()
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());

    // The first import block carries manifest_source/revision at the top
    // level; preserve it as one source record (existing `sources` wins).
    let mut sources: Vec<serde_json::Value> = import
        .get("sources")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let has_source_fields =
        import.get("manifest_source").is_some() || import.get("manifest_revision").is_some();
    if has_source_fields {
        let candidate = serde_json::json!({
            "origin": origin,
            "manifest_source": import.get("manifest_source").cloned().unwrap_or(serde_json::Value::Null),
            "manifest_revision": import.get("manifest_revision").cloned().unwrap_or(serde_json::Value::Null),
        });
        let duplicate = sources.iter().any(|s| {
            s.get("origin").and_then(|v| v.as_str())
                == candidate.get("origin").and_then(|v| v.as_str())
                && s.get("manifest_source") == candidate.get("manifest_source")
                && s.get("manifest_revision") == candidate.get("manifest_revision")
        });
        if !duplicate {
            sources.push(candidate);
        }
    }

    // Per-origin audit contexts: keep a parent context when present, else
    // synthesize only from fields that exist (never invent sources).
    let parent_contexts: Vec<serde_json::Value> = import
        .get("contexts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let contexts: Vec<serde_json::Value> = origins
        .iter()
        .map(|o| {
            if let Some(ctx) = parent_contexts
                .iter()
                .find(|c| c.get("origin").and_then(|v| v.as_str()) == Some(o.as_str()))
            {
                return ctx.clone();
            }
            let ctx_sources: Vec<serde_json::Value> = sources
                .iter()
                .filter(|s| s.get("origin").and_then(|v| v.as_str()) == Some(o.as_str()))
                .cloned()
                .collect();
            serde_json::json!({
                "origin": o,
                "sources": ctx_sources,
                "manifest_source": if o == &origin {
                    import.get("manifest_source").cloned().unwrap_or(serde_json::Value::Null)
                } else {
                    serde_json::Value::Null
                },
                "manifest_revision": if o == &origin {
                    import.get("manifest_revision").cloned().unwrap_or(serde_json::Value::Null)
                } else {
                    serde_json::Value::Null
                },
            })
        })
        .collect();
    let inherited_documents = inherited
        .keys()
        .map(|(f, _)| *f)
        .collect::<HashSet<_>>()
        .len();

    Ok(Some(InheritedL2 {
        import: serde_json::json!({
            "origin": origin,
            "origins": origins,
            "contexts": contexts,
            "inherited_from": parent.generation,
            "inherited_documents": inherited_documents,
            "inherited_contexts": inherited.len(),
            "invalidated_documents": invalidated_documents,
            "invalidated_contexts": invalidated_contexts,
            "relationship_endpoints_repaired": relationship_endpoints_repaired,
            "relationship_endpoints": inherited_relationships.len(),
            "sources": sources,
        }),
    }))
}

/// Cleanup owner for an unpublished staging generation created by
/// `import_scip`. On any error before the CURRENT rename the directory is
/// removed; publication disarms it so a published generation is never deleted.
struct StagingGenerationGuard {
    dir: PathBuf,
    active: bool,
}

impl StagingGenerationGuard {
    fn new(dir: PathBuf) -> Self {
        Self { dir, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for StagingGenerationGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Create a brand-new generation directory. The name is unique: on a
/// millisecond collision a suffix is appended. Because `create_dir` succeeds
/// only when this process created the directory, the caller may safely remove
/// it later (staging ownership).
fn create_generation_dir(out_dir: &Path) -> Result<(String, PathBuf)> {
    let generations = out_dir.join("generations");
    fs::create_dir_all(&generations)
        .with_context(|| format!("create {}", generations.display()))?;
    for attempt in 0..1000u32 {
        let stamp = now_ms();
        let id = if attempt == 0 {
            format!("gen-{stamp}")
        } else {
            format!("gen-{stamp}-{attempt}")
        };
        let dir = generations.join(&id);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", dir.display())),
        }
    }
    anyhow::bail!("could not allocate a unique generation directory")
}

/// Every content pack referenced by the parent still exists on disk.
fn parent_content_packs_exist(out_dir: &Path, parent: &ParentState) -> bool {
    parent.content_packs.iter().all(|p| {
        let gen = p["generation"].as_str().unwrap_or_default();
        let file = p["file"].as_str().unwrap_or_default();
        crate::segments::is_safe_component(gen)
            && crate::segments::is_safe_component(file)
            && out_dir.join("generations").join(gen).join(file).is_file()
    })
}

/// Every parent file range fits inside its content pack, so a no-op does not
/// bless a truncated or corrupted pack.
fn parent_ranges_valid(out_dir: &Path, parent: &ParentState) -> bool {
    let mut pack_paths: HashMap<&str, PathBuf> = HashMap::new();
    for p in &parent.content_packs {
        let (Some(id), Some(gen), Some(file)) = (
            p["id"].as_str(),
            p["generation"].as_str(),
            p["file"].as_str(),
        ) else {
            return false;
        };
        if !crate::segments::is_safe_component(gen) || !crate::segments::is_safe_component(file) {
            return false;
        }
        pack_paths.insert(id, out_dir.join("generations").join(gen).join(file));
    }
    for pf in parent.files.values() {
        if pf.length == 0 {
            continue;
        }
        let Some(path) = pack_paths.get(pf.pack.as_str()) else {
            return false;
        };
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        if pf.offset.saturating_add(pf.length) > meta.len() {
            return false;
        }
    }
    true
}

/// True when the captured inputs are exactly the parent's files (path, hash,
/// language and repo), the semantic versions agree, and the parent's content
/// ranges are structurally sound. DocID consistency is validated earlier in
/// capture.
fn is_noop(
    out_dir: &Path,
    parent: &ParentState,
    inputs: &[FileInput],
    source_revision: &serde_json::Value,
    workspace_repositories: Option<&serde_json::Value>,
) -> bool {
    if parent.extractor_version != Some(crate::facts::EXTRACTOR_VERSION as u64)
        || parent.facts_schema_version != Some(crate::facts::FACTS_SCHEMA_VERSION as u64)
        || !parent.postings_materialized
        || parent.files.len() != inputs.len()
        || !parent_ranges_valid(out_dir, parent)
    {
        return false;
    }
    // Same source bytes but a changed effective provenance (different HEAD,
    // dirty state, or legacy missing block -> captured block) must publish a
    // new generation instead of keeping the old manifest. Identical inputs
    // and provenance still fast-path to no-op.
    if parent.source_revision.as_ref() != Some(source_revision) {
        return false;
    }
    if parent.workspace_repositories.as_ref() != workspace_repositories {
        return false;
    }
    inputs.iter().all(|i| {
        parent
            .files
            .get(&i.rel)
            .is_some_and(|pf| pf.hash == i.hash && pf.lang == i.lang.name() && pf.repo == i.repo)
    })
}

fn opt_text(v: Option<String>) -> rusqlite::types::Value {
    match v {
        Some(s) => rusqlite::types::Value::Text(s),
        None => rusqlite::types::Value::Null,
    }
}

fn pack_range<'a>(pack: Option<&'a Mmap>, inp: &FileInput) -> &'a [u8] {
    // Empty files have no bytes to read and may reference no mapped pack.
    if inp.content_length == 0 {
        return &[];
    }
    // Ranges are validated in finish_index before any use.
    let pack = pack.expect("range validated before use");
    let start = inp.content_offset as usize;
    let end = start + inp.content_length as usize;
    &pack[start..end]
}

/// With an explicit `.repo` mount subset, decide before descending whether a
/// directory is in scope. The complete manifest map still drives ownership:
/// keep selected mounts, necessary ancestors leading to selected mounts, and
/// ordinary subdirectories owned by selected mounts. Unselected nested mounts
/// are pruned unless a selected descendant requires passing through them.
/// File-level ownership filtering is retained after the walk.
fn mount_scope_allows_dir(
    root: &Path,
    dir: &Path,
    projects: &HashMap<String, String>,
    selected_mounts: &HashSet<String>,
) -> bool {
    let Some(rel) = xref_core::path::normalize_path(root, dir) else {
        // Let the walker fail/validate unusual path entries normally.
        return true;
    };
    if rel.is_empty() {
        return true;
    }
    if selected_mounts.iter().any(|mount| {
        mount == &rel
            || mount
                .strip_prefix(&rel)
                .is_some_and(|rest| rest.starts_with('/'))
    }) {
        // Selected mount itself or a necessary ancestor path (possibly an
        // unselected mount that contains a selected descendant mount).
        return true;
    }
    crate::repo::project_entry_for(projects, &rel)
        .is_some_and(|(mount, _)| selected_mounts.contains(mount))
}

/// Walk the tree honoring .gitignore and skipping heavy/generated directories.
/// Returns every regular file yielded by the walker; size/language filtering
/// happens during capture so each reason can be reported with its own count.
/// With an explicit mount subset, directory entries are pruned before entering
/// so unselected/unowned trees are neither enumerated nor allowed to block the
/// selected scope with unrelated permission errors; necessary ancestors and
/// selected ranges still fail closed on real walk errors.
fn discover_files(
    root: &Path,
    mount_scope: Option<(&HashMap<String, String>, &HashSet<String>)>,
) -> Result<Vec<PathBuf>> {
    // WalkBuilder's filter_entry requires an owned/'static closure; keep the
    // complete manifest ownership map and sorted selected set for pruning.
    let root_owned = root.to_path_buf();
    let owned_scope = mount_scope.map(|(projects, selected)| (projects.clone(), selected.clone()));
    let mut wb = WalkBuilder::new(root);
    wb.hidden(true)
        .parents(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .threads(1);
    wb.filter_entry(move |e| {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let name = e.file_name().to_string_lossy();
            if matches!(
                name.as_ref(),
                ".git"
                    | ".repo"
                    | "out"
                    | "node_modules"
                    | "target"
                    | ".gradle"
                    | ".idea"
                    | ".vscode"
            ) {
                return false;
            }
            if let Some((projects, selected_mounts)) = &owned_scope {
                return mount_scope_allows_dir(&root_owned, e.path(), projects, selected_mounts);
            }
        }
        true
    });
    let mut out = Vec::new();
    for entry in wb.build() {
        let entry = match entry {
            Ok(e) => e,
            // A directory that vanished mid-walk is a real change, not an
            // error; anything else (permissions, sharing) must abort rather
            // than silently shrink the snapshot.
            Err(e)
                if e.io_error()
                    .map(|io| io.kind() == std::io::ErrorKind::NotFound)
                    .unwrap_or(false) =>
            {
                continue
            }
            Err(e) => {
                return Err(anyhow::Error::new(e).context(format!("walk {}", root.display())));
            }
        };
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            out.push(entry.into_path());
        }
    }
    out.sort();
    Ok(out)
}

/// L1 symbol identity key (scheme `l1`).
///
/// C/C++ file-level symbols may have internal linkage (`static`), so they are
/// file-scoped: identical names in different files stay distinct. Class and
/// namespace members are project-level and merge by language evidence.
fn make_key(lang: Language, rel_path: &str, sym: &ParsedSymbol) -> String {
    let scope = sym.scope.join("::");
    // Every location is independent by default. Declaration/definition pairs
    // are merged later, only with evidence (same file or include/import
    // reachability), so unrelated same-named symbols stay separate candidates.
    // Parameter lists disambiguate overloads in every language. If a
    // declaration and definition differ textually, they stay separate
    // (conservative: never merge on a guess).
    let sig = sym
        .params
        .as_deref()
        .map(|p| format!("#{p}"))
        .unwrap_or_default();
    format!(
        "{}|{}|{}|{}|{}{}",
        lang.name(),
        rel_path,
        scope,
        sym.kind.as_str(),
        sym.name,
        sig
    )
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// One-shot helper: capture then analyze.
/// Cross-process writer lock: one build or import per index at a time.
///
/// Backed by an SQLite exclusive transaction on a dedicated lock file, so
/// the OS releases it when the process dies: no stale lock to clean up.
pub(crate) struct BuildLock {
    conn: rusqlite::Connection,
}

impl BuildLock {
    pub(crate) fn acquire(index_dir: &Path) -> Result<Self> {
        fs::create_dir_all(index_dir)?;
        let path = index_dir.join(".lock.sqlite");
        let conn = rusqlite::Connection::open(&path)
            .with_context(|| format!("open lock {}", path.display()))?;
        // Fail fast: a concurrent writer should be reported, not waited on.
        conn.busy_timeout(std::time::Duration::ZERO)?;
        // SQLite `BEGIN EXCLUSIVE` can livelock when two processes start at
        // the same instant: both may acquire a SHARED lock before one upgrades
        // to RESERVED and the other attempts EXCLUSIVE, with zero timeout
        // returning BUSY to both (no winner). Retry a small bounded number of
        // times to greatly reduce that zero-winner probability; callers such
        // as activate still enforce their own atomic expected check (at most
        // one publish), and a persistently held lock still fails quickly with
        // the same message. Bounded retries do not guarantee progress under
        // every possible scheduler.
        const MAX_ACQUIRE_ATTEMPTS: u32 = 16;
        for attempt in 0..MAX_ACQUIRE_ATTEMPTS {
            match conn.execute_batch("BEGIN EXCLUSIVE") {
                Ok(()) => return Ok(Self { conn }),
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::DatabaseBusy
                        || e.code == rusqlite::ErrorCode::DatabaseLocked =>
                {
                    if attempt + 1 < MAX_ACQUIRE_ATTEMPTS {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(anyhow::anyhow!(
            "another build, import, or activation is running on this index ({}); retry when it finishes",
            index_dir.display()
        ))
    }
}

impl Drop for BuildLock {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}

pub fn build_index(opts: &IndexOptions) -> Result<IndexReport> {
    // One writer per index: concurrent builds would both read the same
    // parent and the last CURRENT rename would silently drop the other.
    let _lock = BuildLock::acquire(&opts.out_dir)?;
    finish_index(capture_tree(opts)?)
}

// ---------------------------------------------------------------------------
// SCIP import (M5)
// ---------------------------------------------------------------------------

pub struct ScipImportOptions {
    pub index_dir: PathBuf,
    pub scip_path: PathBuf,
    pub origin: String,
    pub strict: bool,
    /// Explicitly trust this indexer. `exact` additionally requires a source
    /// manifest fingerprint that matches the current snapshot bytes; without
    /// evidence the facts stay `heuristic`.
    pub trusted: bool,
    /// Source manifest path. `None` selects `<scip>.source.json` when it
    /// exists; an explicit path must exist and be valid.
    pub source_manifest: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ScipImportReport {
    pub generation: String,
    pub documents: usize,
    pub covered: usize,
    /// Documents not present in the snapshot.
    pub skipped: usize,
    /// Documents whose manifest fingerprint matched.
    pub matched: usize,
    /// Documents whose manifest fingerprint did not match (not imported;
    /// strict imports fail instead).
    pub mismatched: usize,
    /// Documents not covered by the manifest (imported as heuristic unless
    /// strict).
    pub unverified: usize,
    /// `"none"`, `"default"` or `"explicit"`.
    pub manifest_source: String,
    /// Audit-only revision from the manifest; never a confidence input.
    pub revision: Option<String>,
    pub external_symbols: usize,
    /// Remaining origins' relationship endpoints repaired during staging
    /// canonicalization (never discarded silently).
    pub relationship_endpoints_repaired: usize,
}

/// Import a SCIP index into a staged generation and publish it atomically.
///
/// The parent SQLite is copied to a new generation directory; segments and
/// content packs stay referenced from the parent. Any document/range error
/// aborts before `CURRENT` changes, so a failed import publishes nothing.
/// SCIP `local N` is only unique inside an analysis context. Include the
/// origin and the mapped workspace document in the persistent key so two
/// conditional-compilation contexts cannot collapse local 0 into one symbol.
fn qualify_scip_local_facts(facts: &mut xref_scip::ScipDocumentFacts, origin: &str) {
    for sym in &mut facts.symbols {
        if sym.kind == "local" {
            if let Some(document) = &sym.document {
                sym.key = xref_scip::symbol_key_scoped(&sym.raw_symbol, document, origin);
            }
        }
    }
    for occ in &mut facts.occurrences {
        if occ.raw_symbol.starts_with("local ") {
            occ.symbol_key = xref_scip::symbol_key_scoped(&occ.raw_symbol, &facts.path, origin);
        }
    }
}

/// Drop SCIP descriptors that no longer have current evidence. Replace
/// deletes one origin's locations/refs first: a descriptor that was only
/// supported by that origin must disappear before the new stream is checked,
/// otherwise its stale metadata can reject a legitimate re-import.
fn cleanup_orphan_scip_symbols(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM symbols
         WHERE scheme='scip'
           AND NOT EXISTS (SELECT 1 FROM symbol_locations l
                            WHERE l.symbol_id=symbols.id)
           AND NOT EXISTS (SELECT 1 FROM ref_targets t
                            WHERE t.symbol_id=symbols.id)
           AND NOT EXISTS (SELECT 1 FROM symbol_relationships r
                            WHERE r.source_symbol_id=symbols.id
                               OR r.target_symbol_id=symbols.id)",
        [],
    )?;
    Ok(())
}

pub fn import_scip(opts: &ScipImportOptions) -> Result<ScipImportReport> {
    use std::cell::RefCell;

    // `l1` is the internal tree-sitter origin. An import must identify a
    // real analysis context, and an empty origin cannot be audited.
    let origin = opts.origin.as_str();
    if origin.trim() != origin {
        anyhow::bail!("SCIP origin must not have leading or trailing whitespace");
    }
    if origin.is_empty() || origin == "l1" {
        anyhow::bail!("SCIP origin must be non-empty and must not be reserved name `l1`");
    }

    // Same writer lock as a build: the import reads CURRENT, copies the
    // parent generation and republishes, so it must not race a build.
    let _lock = BuildLock::acquire(&opts.index_dir)?;
    // Source binding: an explicit manifest must exist; the default one is
    // only consulted when present. Any selected manifest that cannot be
    // read or parsed fails the import before anything is published.
    let default_manifest = PathBuf::from(format!("{}.source.json", opts.scip_path.display()));
    let (manifest_source, source_manifest) = match &opts.source_manifest {
        Some(p) => (
            "explicit",
            Some(xref_scip::source_manifest::load_source_manifest(p)?),
        ),
        None => match fs::metadata(&default_manifest) {
            Ok(_) => (
                "default",
                Some(xref_scip::source_manifest::load_source_manifest(
                    &default_manifest,
                )?),
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ("none", None),
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("stat source manifest {}", default_manifest.display())
                })
            }
        },
    };
    let revision = source_manifest.as_ref().and_then(|m| m.revision.clone());
    let current_path = opts.index_dir.join("CURRENT");
    let current = fs::read_to_string(&current_path)
        .context("no index to import into; run `xref index` first")?
        .trim()
        .to_string();
    let parent_dir = opts.index_dir.join("generations").join(&current);
    let parent_manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(parent_dir.join("manifest.json"))?)?;
    let parent_format = parent_manifest.get("format").and_then(|v| v.as_u64());
    anyhow::ensure!(
        parent_format == Some(INDEX_FORMAT as u64),
        "generation '{current}' has unsupported index format {} (expected {INDEX_FORMAT}); \
         rebuild with `xref index` before importing SCIP",
        parent_format
            .map(|v| v.to_string())
            .unwrap_or_else(|| "missing".to_string())
    );

    let (gen_id, gen_dir) = create_generation_dir(&opts.index_dir)?;
    let mut staging = StagingGenerationGuard::new(gen_dir.clone());
    // Copy the parent DB; segments/content remain owned by the parent.
    fs::copy(
        parent_dir.join("index.sqlite"),
        gen_dir.join("index.sqlite"),
    )?;
    let store = Store::open_rw(&gen_dir.join("index.sqlite"))?;
    let expected_format = INDEX_FORMAT.to_string();
    let db_format = store.get_meta("format")?;
    anyhow::ensure!(
        db_format.as_deref() == Some(expected_format.as_str()),
        "copied parent index format {} is not supported (expected {INDEX_FORMAT}); \
         rebuild with `xref index` before importing SCIP",
        db_format.as_deref().unwrap_or("missing")
    );
    crate::store::verify_relationship_schema(store.conn())?;
    let store = RefCell::new(store);

    // Read-only view of the parent snapshot for paths and content bytes.
    let searcher = crate::search::Searcher::open(Path::new(""), &opts.index_dir)?;
    let files: HashMap<String, crate::store::FileMeta> = searcher
        .store()
        .all_files()?
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect();

    // Replace semantics for one origin: the SCIP document set is the source
    // of truth for this analysis context. Documents absent from the new
    // index must not keep stale coverage or facts. Other origins and L1 are
    // untouched.
    let relationship_endpoints_repaired = {
        let mut s = store.borrow_mut();
        s.conn().execute(
            "DELETE FROM document_coverage WHERE origin=?1",
            rusqlite::params![opts.origin],
        )?;
        s.conn().execute(
            "DELETE FROM refs WHERE origin=?1",
            rusqlite::params![opts.origin],
        )?;
        s.conn().execute(
            "DELETE FROM symbol_locations WHERE origin=?1 AND symbol_id IN
             (SELECT id FROM symbols WHERE scheme='scip')",
            rusqlite::params![opts.origin],
        )?;
        s.conn().execute(
            "DELETE FROM symbol_relationships WHERE origin=?1",
            rusqlite::params![opts.origin],
        )?;
        // Legacy snapshots may still contain relationship-only local endpoints
        // keyed only by path. Repair every remaining origin's endpoints in the
        // staged copy before publication so a direct import-scip from an old
        // generation cannot silently carry a bad shared local id forward. The
        // repaired row count is recorded in manifest/report, never discarded.
        let repaired = s.canonicalize_relationship_endpoints()?;
        // The old descriptor set is gone with this origin's facts. Remove
        // descriptors that no other origin/l1 evidence still supports before
        // the new stream performs its metadata conflict check.
        cleanup_orphan_scip_symbols(s.conn())?;
        repaired
    };

    let mut covered = 0usize;
    let mut skipped = 0usize;
    let mut matched = 0usize;
    let mut mismatched = 0usize;
    let mut unverified = 0usize;
    let file = fs::File::open(&opts.scip_path)
        .with_context(|| format!("open {}", opts.scip_path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let limits = xref_scip::StreamLimits::default();
    let source_root = PathBuf::from(
        parent_manifest["root"]
            .as_str()
            .context("parent manifest has no source root")?,
    );
    let root_prefix: RefCell<Option<String>> = RefCell::new(None);
    // One SCIP document per path: duplicates are an indexer error, not a
    // silent last-wins.
    let mut seen_docs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let result = xref_scip::read_index(
        &mut reader,
        &limits,
        |md| {
            // Runs before any document callback.
            *root_prefix.borrow_mut() = Some(project_prefix(&md.project_root, &source_root)?);
            Ok(())
        },
        |doc| {
            let prefix = root_prefix.borrow();
            let prefix = prefix
                .as_ref()
                .context("SCIP metadata missing before documents")?;
            let joined = if prefix.is_empty() {
                doc.relative_path.clone()
            } else {
                format!("{prefix}/{}", doc.relative_path)
            };
            let path = normalize_scip_path(&joined)?;
            anyhow::ensure!(
                seen_docs.insert(path.clone()),
                "duplicate SCIP document for {path}"
            );
            let Some(meta) = files.get(&path) else {
                if opts.strict {
                    anyhow::bail!("SCIP document is not in the snapshot: {path}");
                }
                skipped += 1;
                return Ok(());
            };
            // Confidence is evidence-driven: `trusted` alone never grants
            // `exact`, and a mismatching fingerprint is not imported at all.
            let confidence = match &source_manifest {
                None => {
                    // No evidence at all: every document is unverified, and a
                    // strict import refuses to publish anything.
                    unverified += 1;
                    anyhow::ensure!(
                        !opts.strict,
                        "source manifest missing: strict import requires source fingerprints for {path}"
                    );
                    "heuristic"
                }
                Some(m) => match m.document_hash(&path) {
                    Some(expected) if expected.eq_ignore_ascii_case(&meta.hash) => {
                        matched += 1;
                        if opts.trusted && m.build_inputs.is_some() {
                            "exact"
                        } else {
                            // Document hashes prove bytes, not macros,
                            // generated inputs or compiler flags.
                            "heuristic"
                        }
                    }
                    Some(_) => {
                        mismatched += 1;
                        anyhow::ensure!(
                            !opts.strict,
                            "source manifest fingerprint mismatch for {path}: the SCIP index was built from different bytes"
                        );
                        return Ok(());
                    }
                    None => {
                        unverified += 1;
                        anyhow::ensure!(
                            !opts.strict,
                            "source manifest has no fingerprint for {path}"
                        );
                        "heuristic"
                    }
                },
            };
            let content = searcher.read_file(&path)?;
            let text = String::from_utf8_lossy(&content);
            let mut facts = xref_scip::document_facts(&doc, &text, &path)?;
            qualify_scip_local_facts(&mut facts, origin);
            let mut s = store.borrow_mut();
            s.apply_scip_document(meta.id, &opts.origin, confidence, &facts)?;
            covered += 1;
            Ok(())
        },
        |sym| {
            let mut s = store.borrow_mut();
            s.upsert_external_symbol(&opts.origin, &sym.symbol)?;
            Ok(())
        },
    );
    // On error the staged generation is simply never referenced.
    let meta = result?;

    // Replace may have removed the last evidence for a symbol. External
    // placeholders are current-reference roots, not audit history: if no
    // ref_target points at one after this import, it is stale too.
    {
        let s = store.borrow_mut();
        cleanup_orphan_scip_symbols(s.conn())?;
        s.conn().execute(
            "UPDATE symbols SET confidence = CASE
               WHEN EXISTS (SELECT 1 FROM symbol_locations l
                            WHERE l.symbol_id=symbols.id AND l.confidence='exact')
                 OR EXISTS (SELECT 1 FROM ref_targets t
                            WHERE t.symbol_id=symbols.id AND t.confidence='exact')
               THEN 'exact' ELSE 'heuristic' END
             WHERE scheme='scip'",
            [],
        )?;
    }

    // Publish: same segments/content/doc states, new generation + import info.
    let mut manifest = parent_manifest;
    manifest["generation"] = serde_json::json!(&gen_id);
    manifest["created_ms"] = serde_json::json!(now_ms());
    manifest["format"] = serde_json::json!(INDEX_FORMAT);
    manifest["builder"] = build_info_json();

    // Multiple origins coexist: keep the parent's contexts and add/replace
    // only this import's context.
    let previous = manifest.get("import").cloned().unwrap_or_default();
    let mut origins: Vec<String> = previous
        .get("origins")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| {
            previous
                .get("origin")
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default()
        });
    if !origins.iter().any(|o| o == &opts.origin) {
        origins.push(opts.origin.clone());
    }
    origins.sort();
    origins.dedup();
    let ctx_sources: Vec<serde_json::Value> = if let Some(m) = &source_manifest {
        vec![serde_json::json!({
            "origin": opts.origin,
            "manifest_source": manifest_source,
            "manifest_revision": m.revision,
        })]
    } else {
        Vec::new()
    };
    let mut sources: Vec<serde_json::Value> = previous
        .get("sources")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for s in &ctx_sources {
        if !sources.contains(s) {
            sources.push(s.clone());
        }
    }
    let mut contexts: Vec<serde_json::Value> = previous
        .get("contexts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    contexts.retain(|c| c.get("origin").and_then(|v| v.as_str()) != Some(opts.origin.as_str()));
    contexts.push(serde_json::json!({
        "origin": opts.origin,
        "manifest_source": manifest_source,
        "manifest_revision": revision,
        "sources": ctx_sources,
    }));
    manifest["import"] = serde_json::json!({
        "origin": opts.origin,
        "origins": origins,
        "contexts": contexts,
        "scip": opts.scip_path.display().to_string(),
        "documents": meta.documents,
        "covered": covered,
        "skipped": skipped,
        "external_symbols": meta.external_symbols,
        // Trust in the indexer is not the same as proven precision: keep it
        // separate from the source-evidence counters.
        "trusted_indexer": opts.trusted,
        "manifest_source": manifest_source,
        "manifest_revision": revision,
        "matched": matched,
        "mismatched": mismatched,
        "unverified": unverified,
        // Only documents with trusted fingerprints and explicit build-input
        // evidence may claim exact.
        "exact_documents": if opts.trusted
            && source_manifest
                .as_ref()
                .and_then(|m| m.build_inputs.as_ref())
                .is_some()
        {
            matched
        } else {
            0
        },
        "build_inputs": source_manifest
            .as_ref()
            .and_then(|m| m.build_inputs.as_deref()),
        "relationship_endpoints_repaired": relationship_endpoints_repaired,
        "sources": sources,
    });

    {
        let mut s = store.into_inner();
        // The staged DB was copied from the parent: point it at the new
        // generation and report the real counts in the manifest.
        s.set_meta("generation", &gen_id)?;
        s.rebuild_ref_occurrence_keys()?;
        let (files, symbols, refs) = s.counts()?;
        manifest["files"] = serde_json::json!(files);
        manifest["symbols"] = serde_json::json!(symbols);
        manifest["refs"] = serde_json::json!(refs);
        s.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    }
    let manifest_path = gen_dir.join("manifest.json");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    let readback: serde_json::Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    anyhow::ensure!(
        readback["generation"].as_str() == Some(gen_id.as_str()),
        "manifest self-check failed"
    );
    let tmp = opts.index_dir.join("CURRENT.tmp");
    let publish_result: Result<()> = (|| {
        fs::write(&tmp, &gen_id)?;
        // Concurrency assumption: one import per index at a time. If another
        // build published a newer generation meanwhile, refuse to overwrite it.
        let now_current = fs::read_to_string(&current_path)?.trim().to_string();
        anyhow::ensure!(
            now_current == current,
            "index changed during import (CURRENT is {now_current}, expected {current}); retry"
        );
        fs::rename(&tmp, &current_path).context("publish CURRENT")?;
        Ok(())
    })();
    if let Err(error) = publish_result {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    staging.disarm();

    Ok(ScipImportReport {
        generation: gen_id,
        documents: meta.documents,
        covered,
        skipped,
        matched,
        mismatched,
        unverified,
        manifest_source: manifest_source.to_string(),
        revision,
        external_symbols: meta.external_symbols,
        relationship_endpoints_repaired,
    })
}

/// SCIP document paths are relative to the project root.
fn normalize_scip_path(p: &str) -> Result<String> {
    anyhow::ensure!(
        !p.starts_with('/') && !p.starts_with('\\') && !p.contains(':'),
        "absolute SCIP document path: {p}"
    );
    xref_core::path::clean_rel_path(p).with_context(|| format!("invalid SCIP document path: {p}"))
}

/// Map `metadata.project_root` (a URI or path) onto a prefix relative to the
/// indexed source root. The project root must be inside the source root.
fn project_prefix(project_root: &str, source_root: &Path) -> Result<String> {
    anyhow::ensure!(
        !project_root.is_empty(),
        "SCIP metadata has no project_root"
    );
    let p = scip_uri_to_path(project_root)?;
    let root = source_root
        .canonicalize()
        .with_context(|| format!("resolve source root {}", source_root.display()))?;
    let pr = p
        .canonicalize()
        .with_context(|| format!("resolve SCIP project_root {project_root:?}"))?;
    let rel = pr.strip_prefix(&root).map_err(|_| {
        anyhow::anyhow!(
            "SCIP project_root {} is outside the source root {}",
            pr.display(),
            root.display()
        )
    })?;
    Ok(rel
        .to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string())
}

/// Convert a SCIP `project_root` URI to a local path.
///
/// Handles `file:` URIs with an empty or `localhost` authority, Windows drive
/// forms (`file:///C:/x`), UNC authorities, percent-encoding, and plain paths
/// written by older indexers. Non-file schemes are rejected.
fn scip_uri_to_path(uri: &str) -> Result<PathBuf> {
    let Some(rest) = uri.strip_prefix("file:") else {
        anyhow::ensure!(!uri.contains("://"), "unsupported project_root URI: {uri}");
        return Ok(PathBuf::from(uri));
    };
    anyhow::ensure!(
        !rest.contains('?') && !rest.contains('#'),
        "project_root URI has a query or fragment: {uri}"
    );
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    // Split authority from path; a two-character drive prefix is a path, not
    // an authority (non-standard `file://C:/x`).
    let (authority, path) = if rest.len() >= 2
        && rest.as_bytes()[1] == b':'
        && rest.as_bytes()[0].is_ascii_alphabetic()
    {
        ("", rest)
    } else {
        match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        }
    };
    let decoded = percent_decode(path)?;
    // `mut` is only used by the Windows drive-letter fixup below; the Linux
    // build would otherwise warn on an unused mutability.
    #[allow(unused_mut)]
    let mut p = match authority {
        "" | "localhost" => PathBuf::from(&decoded),
        other if cfg!(windows) => {
            // UNC share: \\server\share\...
            PathBuf::from(format!(r"\\{other}{}", decoded.replace('/', "\\")))
        }
        other => PathBuf::from(format!("//{other}{decoded}")),
    };
    // file:///C:/x decodes to /C:/x on Windows: drop the leading slash.
    #[cfg(windows)]
    {
        let s = p.to_string_lossy().into_owned();
        if s.len() >= 3 && s.starts_with('/') && s.as_bytes()[2] == b':' {
            p = PathBuf::from(&s[1..]);
        }
    }
    Ok(p)
}

fn percent_decode(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            anyhow::ensure!(i + 2 < b.len(), "bad percent escape in {s:?}");
            let hex = std::str::from_utf8(&b[i + 1..i + 3])?;
            out.push(u8::from_str_radix(hex, 16)?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(out)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::Searcher;
    use xref_search::parse_query;

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    #[test]
    fn simultaneous_build_lock_contenders_have_exactly_one_winner() {
        use std::sync::{Arc, Barrier};
        for round in 0..32 {
            let dir = tempfile::tempdir().unwrap();
            let start = Arc::new(Barrier::new(2));
            let done = Arc::new(Barrier::new(2));
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let path = dir.path().to_path_buf();
                    let start = Arc::clone(&start);
                    let done = Arc::clone(&done);
                    std::thread::spawn(move || {
                        start.wait();
                        let guard = BuildLock::acquire(&path);
                        let won = guard.is_ok();
                        // Winner holds the lock until the loser has finished
                        // its bounded acquisition attempts.
                        done.wait();
                        drop(guard);
                        won
                    })
                })
                .collect();
            let results: Vec<bool> = handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect();
            assert_eq!(
                results.iter().filter(|&&won| won).count(),
                1,
                "round {round}: simultaneous BuildLock contenders must have one winner: {results:?}"
            );
        }
    }

    #[test]
    fn build_lock_is_exclusive_per_index() {
        let dir = tempfile::tempdir().unwrap();
        let first = BuildLock::acquire(dir.path()).unwrap();
        let err = BuildLock::acquire(dir.path())
            .err()
            .expect("second must fail");
        assert!(
            format!("{err:#}").contains("another build"),
            "clear error, got: {err:#}"
        );
        drop(first);
        let _second = BuildLock::acquire(dir.path()).unwrap();
    }

    #[test]
    fn build_refuses_while_another_writer_holds_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/a.c",
            "int stable_fn(void) { return 0; }\n",
        );
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();

        let lock = BuildLock::acquire(idx.path()).unwrap();
        assert!(build_index(&IndexOptions::new(root.path(), idx.path())).is_err());
        // Nothing was touched while the lock was held.
        assert_eq!(
            fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
            current
        );
        drop(lock);
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    }

    #[test]
    fn posting_rebuild_failpoint_aborts_new_and_staged_builds_without_moving_current() {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/a.c",
            "int stable_fn(void) { return 0; }\n",
        );

        // New index staged build: failure inside posting rebuild leaves no
        // published CURRENT.
        crate::store::arm_test_posting_rebuild_failpoint("after_stmt1");
        let err = build_index(&IndexOptions::new(root.path(), idx.path()))
            .expect_err("injected posting rebuild failure must abort new build");
        assert!(
            format!("{err:#}").contains("injected posting rebuild failure"),
            "{err:#}"
        );
        assert!(
            !idx.path().join("CURRENT").exists(),
            "failed new build must not publish CURRENT"
        );

        // Successful initial generation becomes the readable old generation.
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let current_before = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let old_db = idx
            .path()
            .join("generations")
            .join(&current_before)
            .join("index.sqlite");
        assert!(old_db.is_file());
        let old_searcher = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(
            old_searcher
                .search(&parse_query("stable_fn"), 10)
                .unwrap()
                .hits
                .len(),
            1
        );

        // Staged incremental rebuild over the parent generation: failure in
        // posting rebuild leaves CURRENT and the old generation intact/readable.
        write(
            root.path(),
            "src/a.c",
            "int changed_fn(void) { return 1; }\n",
        );
        write(root.path(), "src/b.c", "int added_fn(void) { return 2; }\n");
        crate::store::arm_test_posting_rebuild_failpoint("after_stmt2");
        let err = build_index(&IndexOptions::new(root.path(), idx.path()))
            .expect_err("injected staged posting rebuild failure must abort build");
        assert!(
            format!("{err:#}").contains("injected posting rebuild failure"),
            "{err:#}"
        );
        assert_eq!(
            fs::read_to_string(idx.path().join("CURRENT"))
                .unwrap()
                .trim(),
            current_before,
            "failed staged build must not move CURRENT"
        );
        assert!(old_db.is_file(), "old generation must remain on disk");
        let old_store = crate::store::Store::open(&old_db).unwrap();
        let old_markers: (i64, i64) = old_store
            .conn()
            .query_row(
                "SELECT
                   (SELECT COUNT(*) FROM meta WHERE key='ref_occurrence_keys' AND value='1'),
                   (SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys' AND value='1')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(old_markers, (1, 1));
        let old_searcher = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(
            old_searcher
                .search(&parse_query("stable_fn"), 10)
                .unwrap()
                .hits
                .len(),
            1
        );
        assert_eq!(
            old_searcher
                .search(&parse_query("changed_fn"), 10)
                .unwrap()
                .hits
                .len(),
            0
        );

        // Retry after the one-shot failpoint succeeds and publishes a new gen.
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let current_after = fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(current_after, current_before);
        let new_searcher = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(
            new_searcher
                .search(&parse_query("changed_fn"), 10)
                .unwrap()
                .hits
                .len(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn discovery_io_error_aborts_instead_of_skipping() {
        use std::os::windows::fs::OpenOptionsExt;
        // Opening a directory handle needs FILE_FLAG_BACKUP_SEMANTICS.
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/a.c",
            "int stable_fn(void) { return 0; }\n",
        );
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();

        let sub = root.path().join("locked_dir");
        write(
            root.path(),
            "locked_dir/b.c",
            "int other_fn(void) { return 0; }\n",
        );
        // An exclusive directory handle makes the walk fail to read it.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(BACKUP_SEMANTICS)
            .open(&sub)
            .unwrap();

        assert!(
            build_index(&IndexOptions::new(root.path(), idx.path())).is_err(),
            "a directory that cannot be walked must abort the build"
        );
        // Nothing was published and the old snapshot is still complete.
        assert_eq!(
            fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
            current
        );
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(
            s.search(&parse_query("stable_fn"), 10).unwrap().hits.len(),
            1
        );

        drop(lock);
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn io_failure_aborts_without_touching_current() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/a.c",
            "int stable_fn(void) { return 0; }\n",
        );
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();

        // A transient I/O failure (exclusive lock) must abort the build, not
        // be treated as a deletion.
        let locked = root.path().join("src/a.c");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();
        let err = build_index(&IndexOptions::new(root.path(), idx.path()));
        assert!(err.is_err(), "an unreadable file must abort the build");

        // Nothing was published: CURRENT is untouched and the old snapshot
        // is still complete and searchable.
        assert_eq!(
            fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
            current
        );
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(
            s.search(&parse_query("stable_fn"), 10).unwrap().hits.len(),
            1
        );

        // Once the lock is gone the same build succeeds.
        drop(lock);
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    }

    #[test]
    fn read_discovered_distinguishes_deletion_from_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        // Vanished between discovery and read: a deletion, not an error.
        assert!(matches!(
            read_discovered(&dir.path().join("gone.c"), u64::MAX).unwrap(),
            CapturedBytes::Skipped(SkipReason::Other)
        ));
        // A directory is skipped, never read as a file.
        assert!(matches!(
            read_discovered(dir.path(), u64::MAX).unwrap(),
            CapturedBytes::Skipped(SkipReason::Other)
        ));
        // A real I/O error must surface instead of silently dropping the file.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let p = dir.path().join("locked.c");
            fs::write(&p, "int x;").unwrap();
            let _lock = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&p)
                .unwrap();
            assert!(read_discovered(&p, u64::MAX).is_err());
        }
    }

    #[test]
    fn generation_dirs_are_unique_and_new() {
        let dir = tempfile::tempdir().unwrap();
        let mut ids = std::collections::HashSet::new();
        for _ in 0..50 {
            let (id, path) = create_generation_dir(dir.path()).unwrap();
            assert!(ids.insert(id.clone()), "duplicate generation id {id}");
            assert!(path.is_dir(), "generation dir must be created new");
        }
    }

    #[test]
    fn scip_import_rejects_reserved_origin_before_staging() {
        let dir = tempfile::tempdir().unwrap();
        let opts = ScipImportOptions {
            index_dir: dir.path().to_path_buf(),
            scip_path: dir.path().join("missing.scip"),
            origin: "l1".into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        };
        let err = import_scip(&opts).unwrap_err().to_string();
        assert!(err.contains("reserved name"), "unexpected error: {err}");

        let opts = ScipImportOptions {
            origin: " ctx-a ".into(),
            ..opts
        };
        let err = import_scip(&opts).unwrap_err().to_string();
        assert!(err.contains("whitespace"), "unexpected error: {err}");
    }

    #[test]
    fn coverage_map_beats_the_naive_scan_oracle() {
        use std::hint::black_box;
        use std::time::Instant;

        let files = 2_000i64;
        let origins = ["ctx-a", "ctx-b", "ctx-c", "ctx-d"];
        let covered: Vec<(i64, String)> = (0..files)
            .flat_map(|file| {
                origins
                    .iter()
                    .map(move |origin| (file, (*origin).to_string()))
            })
            .collect();

        // The old shape: every input rescans the whole coverage set.
        let t0 = Instant::now();
        let mut naive_total = 0usize;
        for file in 0..files {
            naive_total += covered.iter().filter(|(f, _)| *f == file).count();
        }
        black_box(naive_total);
        let naive = t0.elapsed();

        // The current shape: index once, then O(origins per file).
        let t1 = Instant::now();
        let mut by_file: HashMap<i64, Vec<String>> = HashMap::new();
        for (file, origin) in &covered {
            by_file.entry(*file).or_default().push(origin.clone());
        }
        let mut map_total = 0usize;
        for file in 0..files {
            map_total += by_file.get(&file).map_or(0, Vec::len);
        }
        // Deleted/renamed files are represented by an absent file id.
        map_total += by_file.get(&(files + 1)).map_or(0, Vec::len);
        black_box(map_total);
        let indexed = t1.elapsed();

        eprintln!(
            "coverage benchmark files={files} origins={} naive={naive:?} indexed={indexed:?}",
            origins.len()
        );
        assert_eq!(naive_total, map_total);
        assert!(
            indexed < naive,
            "indexed coverage lookup should beat the naive scan: {indexed:?} vs {naive:?}"
        );
    }

    #[test]
    fn scip_local_keys_include_the_analysis_origin() {
        let make = || xref_scip::ScipDocumentFacts {
            path: "a.c".into(),
            encoding: xref_scip::Encoding::Utf8,
            encoding_defaulted: false,
            occurrences: vec![xref_scip::ScipOccurrenceFacts {
                symbol_key: "scip|a.c|local 0".into(),
                raw_symbol: "local 0".into(),
                start_byte: 0,
                end_byte: 1,
                line: 1,
                col: 1,
                end_line: 1,
                end_col: 2,
                role: xref_scip::OccurrenceRole::Reference,
            }],
            symbols: vec![xref_scip::ScipSymbolFacts {
                key: "scip|a.c|local 0".into(),
                raw_symbol: "local 0".into(),
                name: "local 0".into(),
                kind: "local".into(),
                container: None,
                document: Some("a.c".into()),
            }],
            relationships: vec![],
        };
        let mut a = make();
        let mut b = make();
        qualify_scip_local_facts(&mut a, "ctx-a");
        qualify_scip_local_facts(&mut b, "ctx-b");
        assert_ne!(a.symbols[0].key, b.symbols[0].key);
        assert_eq!(a.occurrences[0].symbol_key, a.symbols[0].key);
        assert_eq!(b.occurrences[0].symbol_key, b.symbols[0].key);
        // Global symbols are not qualified.
        let mut global = make();
        global.symbols[0].kind = "function".into();
        global.symbols[0].key = "cxx global#".into();
        global.occurrences[0].raw_symbol = "cxx global#".into();
        qualify_scip_local_facts(&mut global, "ctx-a");
        assert_eq!(global.symbols[0].key, "cxx global#");
    }

    #[test]
    fn scip_uris_map_to_local_paths() {
        let norm = |p: PathBuf| p.to_string_lossy().replace('\\', "/");
        // Standard forms: Windows drive and Unix absolute paths.
        assert!(norm(scip_uri_to_path("file:///tmp/abc").unwrap()).ends_with("tmp/abc"));
        assert!(norm(scip_uri_to_path("file://localhost/tmp/abc").unwrap()).ends_with("tmp/abc"));
        if cfg!(windows) {
            assert!(norm(scip_uri_to_path("file:///C:/x/y").unwrap()).ends_with("C:/x/y"));
            assert!(norm(scip_uri_to_path("file://localhost/C:/x").unwrap()).ends_with("C:/x"));
            // Non-standard form written by some indexers.
            assert!(norm(scip_uri_to_path("file://C:/x").unwrap()).ends_with("C:/x"));
            // UNC authority.
            assert!(norm(scip_uri_to_path("file://server/share/x").unwrap())
                .starts_with("//server/share"));
        }
        // Percent-encoded spaces and UTF-8.
        let p = scip_uri_to_path("file:///a/sp%20ace/%E4%B8%AD").unwrap();
        assert!(p.to_string_lossy().contains("sp ace"));
        assert!(p.to_string_lossy().contains('中'));
        // Plain paths stay supported; non-file schemes and queries are not.
        assert_eq!(
            scip_uri_to_path("rel/dir").unwrap(),
            PathBuf::from("rel/dir")
        );
        assert!(scip_uri_to_path("https://example.com/x").is_err());
        assert!(scip_uri_to_path("file:///x?y").is_err());
        assert!(scip_uri_to_path("file:///bad%zz").is_err());
    }

    #[test]
    fn captured_bytes_are_the_only_source() {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/a.c",
            "int original_fn(void) { return 0; }\n",
        );

        let opts = IndexOptions::new(root.path(), idx.path());
        let captured = capture_tree(&opts).unwrap();

        // Mutate, delete and add files after capture, before analysis.
        write(
            root.path(),
            "src/a.c",
            "int changed_fn(void) { return 1; }\n",
        );
        write(root.path(), "src/b.c", "int added_fn(void) { return 2; }\n");

        let report = finish_index(captured).unwrap();
        assert_eq!(report.files, 1, "only captured files are indexed");

        let s = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(
            s.search(&parse_query("original_fn"), 10)
                .unwrap()
                .hits
                .len(),
            1,
            "parse and trigram must use the captured bytes"
        );
        assert!(s
            .search(&parse_query("changed_fn"), 10)
            .unwrap()
            .hits
            .is_empty());
        assert!(s
            .search(&parse_query("added_fn"), 10)
            .unwrap()
            .hits
            .is_empty());

        // DB hash and size match the pack range.
        let content = s.read_file("src/a.c").unwrap();
        let (hash, size): (String, i64) = s
            .store()
            .conn()
            .query_row(
                "SELECT hash, size FROM files WHERE path='src/a.c'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(hash, blake3::hash(&content).to_hex().to_string());
        assert_eq!(size as u64, content.len() as u64);
    }

    #[test]
    fn parse_outcome_classification_is_priority_ordered() {
        use xref_core::SymbolKind;
        use xref_parse::{ParsedFile, ParsedSymbol, Pos};

        let c = Language::C;
        let symbol = || ParsedSymbol {
            name: "f".into(),
            kind: SymbolKind::Function,
            pos: Pos::default(),
            container: None,
            scope: Vec::new(),
            signature: None,
            params: None,
            internal_linkage: false,
            is_local: false,
            declaration: false,
        };
        let failed = ParsedFile {
            lang: None,
            ..Default::default()
        };
        let wrong_lang = ParsedFile {
            lang: Some(Language::Python),
            ..Default::default()
        };
        let degraded_zero = ParsedFile {
            lang: Some(c),
            errors: 1,
            ..Default::default()
        };
        let degraded_with_symbol = ParsedFile {
            lang: Some(c),
            errors: 1,
            symbols: vec![symbol()],
            ..Default::default()
        };
        let zero_symbols = ParsedFile {
            lang: Some(c),
            ..Default::default()
        };
        let with_symbols = ParsedFile {
            lang: Some(c),
            symbols: vec![symbol()],
            ..Default::default()
        };

        assert_eq!(classify_parse_outcome(c, &failed), ParseOutcome::Failed);
        assert_eq!(classify_parse_outcome(c, &wrong_lang), ParseOutcome::Failed);
        assert_eq!(
            classify_parse_outcome(c, &degraded_zero),
            ParseOutcome::Degraded,
            "recoverable tree-sitter ERROR must not become whole-file failure"
        );
        assert_eq!(
            classify_parse_outcome(c, &degraded_with_symbol),
            ParseOutcome::Degraded,
            "degraded takes priority over with_symbols"
        );
        assert_eq!(
            classify_parse_outcome(c, &zero_symbols),
            ParseOutcome::ZeroSymbols
        );
        assert_eq!(
            classify_parse_outcome(c, &with_symbols),
            ParseOutcome::WithSymbols
        );

        let mut counts = ParseOutcomeCounts::default();
        for parsed in [
            &failed,
            &wrong_lang,
            &degraded_zero,
            &degraded_with_symbol,
            &zero_symbols,
            &with_symbols,
        ] {
            counts.record(c, parsed);
        }
        assert_eq!(counts.parsed_files, 6);
        assert_eq!(counts.failed, 2);
        assert_eq!(counts.degraded, 2);
        assert_eq!(counts.zero_symbols, 1);
        assert_eq!(counts.with_symbols, 1);
        assert_eq!(
            counts.failed + counts.degraded + counts.zero_symbols + counts.with_symbols,
            counts.parsed_files
        );
    }
}
