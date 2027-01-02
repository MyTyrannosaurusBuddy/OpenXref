//! Query execution: trigram candidates → file filters → regex verification.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use memmap2::Mmap;
use regex::{Regex, RegexBuilder};
use xref_search::{
    candidate::{self, Constraint},
    query::{Pattern, Query},
    query_ast::{Expr, QueryAst},
    query_eval::{validate_query_ast, EvalError},
    trigram::{Header, TrigramIndex},
};

pub use crate::file_literal::{
    FileLiteralMatch, FileLiteralOutcome, FileLiteralPage, FileLiteralQueryError, FileLiteralWork,
    DEFAULT_FILE_LITERAL_LIMIT, FILE_LITERAL_BINARY_SNIFF_BYTES, MAX_FILE_LITERAL_LIMIT,
    MAX_FILE_LITERAL_NEEDLE_BYTES, MAX_FILE_LITERAL_SCAN_BYTES,
};
pub use crate::literal_search::{
    LiteralPatternKind, LiteralSearchBudget, LiteralSearchBudgetKind, LiteralSearchError,
    LiteralSearchOutcome, LiteralSearchPage, LiteralSearchRequest, LiteralSearchWork,
    DEFAULT_LITERAL_SEARCH_BUDGET, DEFAULT_LITERAL_SEARCH_LIMIT, LITERAL_SEARCH_ALGORITHM,
    LITERAL_SEARCH_CURSOR_VERSION, MAX_LITERAL_SEARCH_CURSOR_BYTES, MAX_LITERAL_SEARCH_LIMIT,
    MAX_LITERAL_SEARCH_QUERY_BYTES,
};
use crate::relationship_neighborhood::{
    RelationshipNeighborhood, RelationshipNeighborhoodError, RelationshipNeighborhoodOptions,
};
use crate::store::{
    FileMeta, RelationshipDirection, RelationshipPage, RelationshipQueryError, Store,
    DEFAULT_RELATIONSHIP_LIMIT, MAX_RELATIONSHIP_LIMIT,
};
use crate::symbol_details::{SymbolDetails, SymbolDetailsOptions, SymbolDetailsQueryError};
pub use crate::symbol_location::{
    SymbolIdentity, SymbolLocation, SymbolLocationQueryError, SymbolLocationResolution,
    SymbolLocationWork, MAX_SYMBOL_LOCATION_ROWS,
};
pub use crate::symbol_prefix::{
    SymbolPrefixEntry, SymbolPrefixQueryError, SymbolPrefixTopKPage, SymbolPrefixTopKWork,
    DEFAULT_SYMBOL_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_BYTES, MAX_SYMBOL_PREFIX_LIMIT,
};
pub use crate::symbol_prefix_page::{
    SymbolPrefixPage, SymbolPrefixPageError, SymbolPrefixPageOutcome, SymbolPrefixPageRequest,
    SymbolPrefixPageWork, MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES, SYMBOL_PREFIX_PAGE_ALGORITHM,
    SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
};
pub use crate::symbol_qualified::{
    SymbolQualifiedEntry, SymbolQualifiedOutcome, SymbolQualifiedQueryError,
    SymbolQualifiedTopKPage, SymbolQualifiedTopKWork, DEFAULT_SYMBOL_QUALIFIED_LIMIT,
    MAX_SYMBOL_QUALIFIED_BYTES, MAX_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
};
pub use crate::symbol_substring::{
    SymbolSubstringEntry, SymbolSubstringOutcome, SymbolSubstringQueryError,
    SymbolSubstringTopKPage, SymbolSubstringTopKWork, DEFAULT_SYMBOL_SUBSTRING_LIMIT,
    MAX_SYMBOL_SUBSTRING_BYTES, MAX_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
};
pub use crate::tree_index::{
    BasenameEntry, BasenameMountQueryError, BasenameMountTopKPage, BasenameMountTopKWork,
    BasenamePrefixQueryError, BasenamePrefixTopKPage, BasenamePrefixTopKWork, BasenameTopKPage,
    BasenameTopKWork, DirectoryDescendantEntry, DirectoryDescendantQueryError,
    DirectoryDescendantTopKPage, DirectoryDescendantTopKWork, DirectoryIndexStats,
    PathDirectoryIndex, PathPrefixEntry, PathPrefixPage, PathPrefixWork, TreeEntry, TreePageCursor,
    TreeQueryWork, DEFAULT_BASENAME_LIMIT, DEFAULT_DIRECTORY_DESCENDANT_LIMIT,
    DEFAULT_PATH_PREFIX_LIMIT, MAX_BASENAME_BYTES, MAX_BASENAME_LIMIT,
    MAX_DIRECTORY_DESCENDANT_LIMIT, MAX_DIRECTORY_DESCENDANT_PATH_BYTES, MAX_PATH_PREFIX_LIMIT,
};
use thiserror::Error;

/// Hard cap on matches considered per file (protects against pathological regexes).
const PER_FILE_MATCH_CAP: usize = 500;

/// A user-facing query error (invalid regex, bad filter, ...). Maps to 400.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError(pub String);

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "query error: {}", self.0)
    }
}

impl std::error::Error for QueryError {}

/// Validate the structural query errors of full-text search without planning,
/// posting evaluation or file scanning. Used by a cancellable HTTP boundary to
/// preserve its existing 400 error precedence before an early cooperative
/// cancellation check; the error text/kind matches
/// `Searcher::search_with_checkpoint_and_budget` for those structural checks.
pub fn validate_full_text_query(q: &Query) -> Result<(), QueryError> {
    if q.symbols().next().is_some() {
        return Err(QueryError(
            "sym: is not supported by full-text search; use the symbol endpoint".into(),
        ));
    }
    if q.patterns().next().is_none() {
        return Err(QueryError(
            "full-text search requires at least one text pattern; file:/lang:/path: alone is not a text query".into(),
        ));
    }
    for p in q.patterns() {
        let expr = match p {
            Pattern::Substring(s) | Pattern::Phrase(s) => regex::escape(s),
            Pattern::Regex(r) => r.clone(),
        };
        RegexBuilder::new(&expr)
            .case_insensitive(!q.case_sensitive)
            .multi_line(true)
            .size_limit(10 * 1024 * 1024)
            .build()
            .map_err(|e| QueryError(format!("unsupported regex: {e}")))?;
    }
    let mut parts: Vec<Constraint> = Vec::new();
    for p in q.patterns() {
        match p {
            Pattern::Substring(s) | Pattern::Phrase(s) => {
                if !q.case_sensitive && !s.is_ascii() {
                    parts.push(Constraint::All);
                } else {
                    parts.push(candidate::literal(s.as_bytes()));
                }
            }
            Pattern::Regex(r) => {
                parts.push(
                    candidate::for_regex_case(r, q.case_sensitive)
                        .map_err(|e| QueryError(format!("unsupported regex: {e}")))?,
                );
            }
        }
    }
    let _ = Constraint::and(parts);
    for filter in q.file_filters().chain(q.neg_paths()) {
        RegexBuilder::new(filter)
            .case_insensitive(true)
            .build()
            .map_err(|e| QueryError(format!("invalid path filter regex {filter:?}: {e}")))?;
    }
    Ok(())
}

/// One loaded trigram segment and its generation sequence.
pub struct LoadedSegment {
    pub seq: u32,
    pub mmap: Mmap,
    /// Header parsed and fully validated once at load; queries wrap the same
    /// bytes with `TrigramIndex::from_validated` (O(1)).
    pub header: Header,
}

/// One content pack file recorded at snapshot load time for readiness checks.
#[derive(Debug, Clone)]
pub struct ContentPackFile {
    pub id: String,
    pub path: std::path::PathBuf,
    pub len: u64,
}

/// On-disk files belonging to a loaded snapshot. Readiness checks stat/open
/// and length-match these paths instead of trusting the live memory maps.
#[derive(Debug, Clone)]
pub struct SnapshotReadinessFiles {
    pub sqlite_path: std::path::PathBuf,
    pub sqlite_len: u64,
    pub content_packs: Vec<ContentPackFile>,
}

/// Immutable per-snapshot data, shared by all read workers.
pub struct SnapshotData {
    segments: Vec<LoadedSegment>,
    doc_states: HashMap<u32, crate::segments::DocState>,
    content: HashMap<String, Mmap>,
    files: HashMap<i64, FileMeta>,
    /// All file ids in deterministic `(path, id)` order, built once at load
    /// so full-scan callers can page metadata without re-sorting or running a
    /// full-table SQL query per request. Full-text full scans iterate this
    /// slice directly; finite candidate sets sort by `doc_order_rank` instead
    /// of looking up/re-comparing paths per query (#168).
    file_scan_order: Vec<i64>,
    /// Shared immutable directory index built once from `files`.
    tree_index: PathDirectoryIndex,
    /// `doc_id` -> index in `file_scan_order` (the fixed `(path, id)` rank),
    /// built once from the same sorted snapshot metadata. Storing the rank
    /// (rather than a separate file id) also replaces the old doc->file map:
    /// `file_scan_order[rank]` is the file id. Finite candidate queries sort
    /// only these precomputed `u32` ranks in O(C log C) integer comparisons
    /// with zero path lookups or comparisons; sparse/empty candidates never
    /// scan all files.
    doc_order_rank: HashMap<u32, u32>,
    /// One-time precompute diagnostics for the fixed candidate order (#168):
    /// entry counts, estimated heap bytes and load-time sort/rank-map costs.
    candidate_order_stats: CandidateOrderStats,
    /// Precomputed non-ASCII file doc ids, built once at snapshot load.
    /// Used by the case-insensitive superset (and its opt-in metrics) without
    /// an O(F) per-query sweep of all snapshot files.
    non_ascii_doc_ids: Vec<u32>,
    generation: String,
    sqlite_path: std::path::PathBuf,
    /// Source root recorded in the immutable generation manifest.
    source_root: Option<PathBuf>,
    readiness: SnapshotReadinessFiles,
    import: Option<serde_json::Value>,
    /// Immutable capture-time source revision provenance from the manifest.
    source_revision: Option<serde_json::Value>,
    /// Immutable per-mount repository provenance from `.repo` mappings.
    workspace_repositories: Option<serde_json::Value>,
    /// Precomputed fixed-snapshot file counts owned by each manifest mount
    /// (longest normalized mount prefix wins, matching capture ownership).
    /// Built once at load from immutable file metadata; never a per-request
    /// scan of the tree.
    workspace_mount_file_counts: HashMap<String, u64>,
    /// Validated immutable workspace mount catalog for explicit mount-owned
    /// full-text search (#272). Invalid/legacy metadata is retained as a typed
    /// state so snapshot loading and default search stay unchanged and only
    /// mount-selector queries fail closed.
    workspace_mount_catalog: WorkspaceMountCatalogState,
}

#[derive(Debug, Clone)]
struct WorkspaceMountCatalog {
    /// Sorted literal normalized mount identities from the manifest catalog.
    mounts: Vec<String>,
    /// Validated captured file counts per mount (longest segment-boundary
    /// ownership matching capture).
    mount_file_counts: HashMap<String, u64>,
    /// Explicit capture selection, when present and valid.
    selected_mounts: Option<Vec<String>>,
}

impl WorkspaceMountCatalog {
    fn file_count(&self, mount: &str) -> usize {
        usize::try_from(self.mount_file_counts.get(mount).copied().unwrap_or(0))
            .unwrap_or(usize::MAX)
    }
}

#[derive(Debug, Clone)]
enum WorkspaceMountCatalogState {
    Available(WorkspaceMountCatalog),
    Unavailable { reason: String },
    Unsupported { reason: String },
}

pub(crate) fn workspace_mount_owner<'a>(path: &str, mounts: &'a [String]) -> Option<&'a str> {
    if path.is_empty() {
        return None;
    }
    let mut end = path.len();
    loop {
        let candidate = &path[..end];
        if let Ok(index) = mounts.binary_search_by(|mount| mount.as_str().cmp(candidate)) {
            return Some(mounts[index].as_str());
        }
        let Some(slash) = candidate.rfind('/') else {
            break;
        };
        if slash == 0 {
            break;
        }
        end = slash;
    }
    None
}

/// Exact membership probe over one already strictly sorted mount identity
/// slice. Returns whether `target` is present and the actual number of mount
/// identity comparisons performed (one comparison per binary-search probe).
/// Both `catalog.mounts` and validated `selected_mounts` are strictly sorted
/// at snapshot load, so selector validation and #278 work accounting share
/// this deterministic O(log M) probe count.
fn binary_search_mount_identity_probes(sorted: &[String], target: &str) -> (Option<usize>, usize) {
    let mut lo = 0usize;
    let mut hi = sorted.len();
    let mut probes = 0usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probes += 1;
        match sorted[mid].as_str().cmp(target) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return (Some(mid), probes),
        }
    }
    (None, probes)
}

fn parse_workspace_selection(
    selection: &serde_json::Value,
    parsed_mounts: &[(String, u64)],
    snapshot_file_count: usize,
) -> std::result::Result<Vec<String>, String> {
    if !crate::history::ws_value_has_exact_keys(
        selection,
        &crate::history::WORKSPACE_SELECTION_KEYS,
    ) {
        return Err("selection block has an unsupported field set".to_string());
    }
    let Some(object) = selection.as_object() else {
        return Err("selection block is not an object".to_string());
    };
    if object
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        != Some(1)
        || object.get("kind").and_then(serde_json::Value::as_str)
            != Some("openxref-manifest-mount-subset")
        || object.get("mode").and_then(serde_json::Value::as_str) != Some("explicit_mounts")
    {
        return Err("selection block has unsupported schema/kind/mode".to_string());
    }
    let Some(raw_mounts) = object
        .get("selected_mounts")
        .and_then(serde_json::Value::as_array)
    else {
        return Err("selection block selected_mounts is not an array".to_string());
    };
    if raw_mounts.is_empty() {
        return Err("selection block selected_mounts must not be empty".to_string());
    }
    let mut selected_mounts = Vec::with_capacity(raw_mounts.len());
    for raw_mount in raw_mounts {
        let Some(mount) = raw_mount.as_str() else {
            return Err("selection block contains a non-string mount".to_string());
        };
        if let Some(reason) = crate::history::ws_workspace_mount_path_error(mount) {
            return Err(format!(
                "selection block contains invalid mount {mount:?}: {reason}"
            ));
        }
        selected_mounts.push(mount.to_string());
    }
    if !selected_mounts.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err("selection block selected_mounts is not strictly sorted".to_string());
    }
    let Some(captured_files) = object
        .get("captured_files")
        .and_then(serde_json::Value::as_u64)
    else {
        return Err("selection block captured_files is not an unsigned integer".to_string());
    };
    let repo_mounts: Vec<&str> = parsed_mounts
        .iter()
        .map(|(mount, _)| mount.as_str())
        .collect();
    if repo_mounts
        != selected_mounts
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    {
        return Err(
            "selection block selected_mounts does not match repositories order".to_string(),
        );
    }
    let mut summed_files: u64 = 0;
    for (_, files) in parsed_mounts {
        let Some(next) = summed_files.checked_add(*files) else {
            return Err("selection block file count overflow".to_string());
        };
        summed_files = next;
    }
    if captured_files != summed_files || captured_files != snapshot_file_count as u64 {
        return Err(
            "selection block captured_files does not match repository/snapshot file counts"
                .to_string(),
        );
    }
    Ok(selected_mounts)
}

fn parse_workspace_mount_catalog(
    block: &serde_json::Value,
    mount_counts: &HashMap<String, u64>,
    snapshot_file_count: usize,
) -> std::result::Result<WorkspaceMountCatalog, String> {
    let Some(object) = block.as_object() else {
        return Err("workspace_repositories block is not an object".to_string());
    };
    for required in ["schema_version", "kind", "mode", "repositories"] {
        if !object.contains_key(required) {
            return Err(format!(
                "workspace_repositories block is missing {required}"
            ));
        }
    }
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "schema_version" | "kind" | "mode" | "repositories" | "selection"
        ) {
            return Err(format!(
                "workspace_repositories block has unsupported field {key:?}"
            ));
        }
    }
    if object
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        != Some(1)
        || object.get("kind").and_then(serde_json::Value::as_str)
            != Some("openxref-workspace-repositories")
        || object.get("mode").and_then(serde_json::Value::as_str) != Some("repo_manifest_mounts")
    {
        return Err(
            "workspace_repositories block has unsupported schema_version/kind/mode".to_string(),
        );
    }
    let Some(raw_entries) = object
        .get("repositories")
        .and_then(serde_json::Value::as_array)
    else {
        return Err("workspace_repositories.repositories is not an array".to_string());
    };
    if raw_entries.is_empty() {
        return Err("workspace_repositories.repositories must not be empty".to_string());
    }
    let mut seen_mounts: HashSet<String> = HashSet::with_capacity(raw_entries.len());
    let mut parsed: Vec<(String, u64)> = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let Some(entry_object) = entry.as_object() else {
            return Err("workspace_repositories entry is not an object".to_string());
        };
        for required in ["name", "mount", "files", "source_revision"] {
            if !entry_object.contains_key(required) {
                return Err(format!(
                    "workspace_repositories entry is missing {required}"
                ));
            }
        }
        for key in entry_object.keys() {
            if !matches!(
                key.as_str(),
                "name" | "mount" | "files" | "revision_override" | "source_revision"
            ) {
                return Err(format!(
                    "workspace_repositories entry has unsupported field {key:?}"
                ));
            }
        }
        let Some(name) = entry_object.get("name").and_then(serde_json::Value::as_str) else {
            return Err("workspace_repositories entry name is not a string".to_string());
        };
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(
                "workspace_repositories entry name is empty or contains control characters"
                    .to_string(),
            );
        }
        let Some(mount) = entry_object
            .get("mount")
            .and_then(serde_json::Value::as_str)
        else {
            return Err("workspace_repositories entry mount is not a string".to_string());
        };
        if let Some(reason) = crate::history::ws_workspace_mount_path_error(mount) {
            return Err(format!(
                "workspace_repositories entry has invalid mount {mount:?}: {reason}"
            ));
        }
        if !seen_mounts.insert(mount.to_string()) {
            return Err(format!(
                "workspace_repositories contains duplicate mount {mount:?}"
            ));
        }
        let Some(files) = entry_object
            .get("files")
            .and_then(serde_json::Value::as_u64)
        else {
            return Err(format!(
                "workspace_repositories entry {mount:?} files is not an unsigned integer"
            ));
        };
        if let Some(revision_override) = entry_object.get("revision_override") {
            if !revision_override.is_null()
                && !crate::history::ws_valid_revision_override(revision_override)
            {
                return Err(format!(
                    "workspace_repositories entry {mount:?} revision_override is invalid"
                ));
            }
        }
        let Some(source_revision) = entry_object.get("source_revision") else {
            return Err(format!(
                "workspace_repositories entry {mount:?} has no source_revision provenance"
            ));
        };
        if !crate::history::ws_valid_source_revision(source_revision, files) {
            return Err(format!(
                "workspace_repositories entry {mount:?} source_revision is malformed or partial; refusing unverified capture provenance"
            ));
        }
        let actual_files = mount_counts.get(mount).copied().unwrap_or(0);
        if files != actual_files {
            return Err(format!(
                "workspace_repositories entry {mount:?} files={files} does not match fixed snapshot mount file count {actual_files}"
            ));
        }
        parsed.push((mount.to_string(), files));
    }
    let selected_mounts = match object.get("selection") {
        Some(selection) if !selection.is_null() => Some(parse_workspace_selection(
            selection,
            &parsed,
            snapshot_file_count,
        )?),
        _ => None,
    };
    let mut mounts: Vec<String> = parsed.iter().map(|(mount, _)| mount.clone()).collect();
    mounts.sort();
    let mount_file_counts: HashMap<String, u64> = parsed.iter().cloned().collect();
    Ok(WorkspaceMountCatalog {
        mounts,
        mount_file_counts,
        selected_mounts,
    })
}

fn build_workspace_mount_catalog(
    block: Option<&serde_json::Value>,
    mount_counts: &HashMap<String, u64>,
    snapshot_file_count: usize,
) -> WorkspaceMountCatalogState {
    let Some(block) = block else {
        return WorkspaceMountCatalogState::Unavailable {
            reason: "generation manifest has no workspace_repositories provenance (legacy/single-repo/unknown workspace mount catalog)".to_string(),
        };
    };
    match parse_workspace_mount_catalog(block, mount_counts, snapshot_file_count) {
        Ok(catalog) => WorkspaceMountCatalogState::Available(catalog),
        Err(reason) => WorkspaceMountCatalogState::Unsupported { reason },
    }
}

fn workspace_mount_file_counts_from_manifest(
    manifest: &serde_json::Value,
    files: &HashMap<i64, FileMeta>,
) -> HashMap<String, u64> {
    let mounts: HashSet<&str> = manifest
        .get("workspace_repositories")
        .and_then(|meta| meta.get("repositories"))
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("mount").and_then(serde_json::Value::as_str))
                .filter(|mount| !mount.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut counts: HashMap<String, u64> = HashMap::new();
    if mounts.is_empty() {
        return counts;
    }
    for meta in files.values() {
        let path = meta.path.as_str();
        if path.is_empty() {
            continue;
        }
        let mut end = path.len();
        loop {
            let candidate = &path[..end];
            if mounts.contains(candidate) {
                *counts.entry(candidate.to_string()).or_default() += 1;
                break;
            }
            let Some(slash) = candidate.rfind('/') else {
                break;
            };
            if slash == 0 {
                break;
            }
            end = slash;
        }
    }
    counts
}

/// Precompute diagnostics for the fixed-snapshot candidate order reuse (#168).
/// Counts/bytes describe the immutable snapshot-shared structures built once
/// at load; `estimated_*` are in-memory capacity estimates, not RSS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CandidateOrderStats {
    pub files: usize,
    pub file_scan_order_entries: usize,
    pub file_scan_order_estimated_heap_bytes: usize,
    pub doc_order_rank_entries: usize,
    pub doc_order_rank_estimated_heap_bytes: usize,
    pub estimated_heap_bytes: usize,
    /// One-time load cost of sorting snapshot metadata into fixed `(path, id)`
    /// order (the reused `file_scan_order`).
    pub order_sort_ns: u64,
    /// One-time load cost of building the new `doc_id -> order rank` map.
    pub rank_map_build_ns: u64,
    pub precompute_ns: u64,
}

impl SnapshotData {
    /// Map a doc id to its immutable file id via the precomputed fixed-order
    /// rank (`file_scan_order[rank]`). Used by the AST candidate planner.
    fn file_id_for_doc(&self, doc_id: u32) -> Option<i64> {
        let rank = *self.doc_order_rank.get(&doc_id)?;
        self.file_scan_order.get(rank as usize).copied()
    }

    fn meta_for_doc(&self, doc_id: u32) -> Option<&FileMeta> {
        let file_id = self.file_id_for_doc(doc_id)?;
        self.files.get(&file_id)
    }

    fn doc_owned_by_mount(&self, doc_id: u32, scope: &MountSearchScope<'_>) -> bool {
        self.meta_for_doc(doc_id).is_some_and(|meta| {
            workspace_mount_owner(&meta.path, &scope.catalog.mounts) == Some(scope.mount.as_str())
        })
    }
}

struct MountSearchScope<'a> {
    mount: String,
    catalog: &'a WorkspaceMountCatalog,
}

/// Candidate file id source in deterministic `(path, id)` order: either the
/// snapshot's immutable ordered slice (full scan, zero allocation/sort) or
/// finite candidate ranks sorted by the precomputed fixed-order rank.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MountScopeSelectorError {
    Empty,
    Invalid {
        mount: String,
        reason: String,
    },
    CatalogUnavailable {
        reason: String,
    },
    CatalogUnsupported {
        reason: String,
    },
    Unknown {
        mount: String,
        selector_validation_probes: usize,
    },
    NotInCapturedSelection {
        mount: String,
        selector_validation_probes: usize,
    },
}

impl From<MountScopeSelectorError> for MountOwnedSearchError {
    fn from(error: MountScopeSelectorError) -> Self {
        match error {
            MountScopeSelectorError::Empty => Self::EmptyMountSelector,
            MountScopeSelectorError::Invalid { mount, reason } => {
                Self::InvalidMountSelector { mount, reason }
            }
            MountScopeSelectorError::CatalogUnavailable { reason } => {
                Self::WorkspaceMountCatalogUnavailable { reason }
            }
            MountScopeSelectorError::CatalogUnsupported { reason } => {
                Self::UnsupportedWorkspaceMountCatalog { reason }
            }
            MountScopeSelectorError::Unknown { mount, .. } => Self::UnknownMount { mount },
            MountScopeSelectorError::NotInCapturedSelection { mount, .. } => {
                Self::MountNotInCapturedSelection { mount }
            }
        }
    }
}

impl From<MountScopeSelectorError> for BasenameMountQueryError {
    fn from(error: MountScopeSelectorError) -> Self {
        match error {
            MountScopeSelectorError::Empty => Self::EmptyMountSelector,
            MountScopeSelectorError::Invalid { mount, reason } => {
                Self::InvalidMountSelector { mount, reason }
            }
            MountScopeSelectorError::CatalogUnavailable { reason } => {
                Self::WorkspaceMountCatalogUnavailable { reason }
            }
            MountScopeSelectorError::CatalogUnsupported { reason } => {
                Self::UnsupportedWorkspaceMountCatalog { reason }
            }
            MountScopeSelectorError::Unknown {
                mount,
                selector_validation_probes,
            } => Self::UnknownMount {
                mount,
                selector_validation_probes,
            },
            MountScopeSelectorError::NotInCapturedSelection {
                mount,
                selector_validation_probes,
            } => Self::MountNotInCapturedSelection {
                mount,
                selector_validation_probes,
            },
        }
    }
}

enum CandidateFileOrder<'a> {
    FullScan(std::slice::Iter<'a, i64>),
    ScopedFullScan {
        iter: std::slice::Iter<'a, i64>,
        files: &'a HashMap<i64, FileMeta>,
        mounts: &'a [String],
        mount: &'a str,
    },
    Ranked {
        ranks: std::vec::IntoIter<u32>,
        file_scan_order: &'a [i64],
    },
}

impl Iterator for CandidateFileOrder<'_> {
    type Item = i64;

    fn next(&mut self) -> Option<i64> {
        match self {
            Self::FullScan(iter) => iter.next().copied(),
            Self::ScopedFullScan {
                iter,
                files,
                mounts,
                mount,
            } => {
                for id in iter.by_ref() {
                    if let Some(meta) = files.get(id) {
                        if workspace_mount_owner(&meta.path, mounts) == Some(*mount) {
                            return Some(*id);
                        }
                    }
                }
                None
            }
            Self::Ranked {
                ranks,
                file_scan_order,
            } => {
                let rank = ranks.next()?;
                file_scan_order.get(rank as usize).copied()
            }
        }
    }
}

pub struct Searcher {
    snapshot: Arc<SnapshotData>,
    store: Store,
}

/// Typed rejection for an invalid `Searcher::from_snapshot` binding.
///
/// The loaded `SnapshotData` and SQLite `Store` must point at the same
/// canonical SQLite database file (a generation name is only unique inside
/// one index directory), and the store's `meta.generation` must also agree
/// with the snapshot generation. Every public `Searcher` constructor and the
/// pool constructor validate this binding before serving any query, so a
/// snapshot/store mispair can never return an identity or coordinate under the
/// wrong pin.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SearcherBindingError {
    #[error(
        "store database file {store_path:?} does not match snapshot database file {snapshot_path:?}"
    )]
    StorePathMismatch {
        snapshot_path: String,
        store_path: String,
    },
    #[error("store generation {store_generation:?} does not match snapshot {snapshot_id:?}")]
    SnapshotMismatch {
        snapshot_id: String,
        store_generation: String,
    },
    #[error("store has no generation binding (expected snapshot {snapshot_id:?})")]
    MissingStoreGeneration { snapshot_id: String },
    #[error("failed to read store generation binding: {message}")]
    Storage { message: String },
}

fn same_canonical_file_path(snapshot_path: &Path, store_path: &Path) -> bool {
    #[cfg(windows)]
    {
        snapshot_path.to_string_lossy().to_lowercase()
            == store_path.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        snapshot_path == store_path
    }
}

/// Validate that `store` is actually bound to the snapshot's loaded SQLite
/// database file (canonical file identity, not just a generation name that is
/// only unique inside one index directory), and additionally that the store's
/// `meta.generation` agrees with the snapshot generation. Target file
/// metadata/content hashes are never used as a substitute for snapshot
/// identity.
fn validate_store_snapshot_binding(
    snapshot: &SnapshotData,
    store: &Store,
) -> Result<(), SearcherBindingError> {
    let snapshot_path =
        fs::canonicalize(&snapshot.sqlite_path).map_err(|error| SearcherBindingError::Storage {
            message: format!(
                "canonicalize snapshot database path {}: {error}",
                snapshot.sqlite_path.display()
            ),
        })?;
    let store_path =
        fs::canonicalize(store.database_path()).map_err(|error| SearcherBindingError::Storage {
            message: format!(
                "canonicalize store database path {}: {error}",
                store.database_path().display()
            ),
        })?;
    if !same_canonical_file_path(&snapshot_path, &store_path) {
        return Err(SearcherBindingError::StorePathMismatch {
            snapshot_path: snapshot_path.display().to_string(),
            store_path: store_path.display().to_string(),
        });
    }
    match store.get_meta("generation") {
        Ok(Some(store_generation)) if store_generation == snapshot.generation => Ok(()),
        Ok(Some(store_generation)) => Err(SearcherBindingError::SnapshotMismatch {
            snapshot_id: snapshot.generation.clone(),
            store_generation,
        }),
        Ok(None) => Err(SearcherBindingError::MissingStoreGeneration {
            snapshot_id: snapshot.generation.clone(),
        }),
        Err(error) => Err(SearcherBindingError::Storage {
            message: error.to_string(),
        }),
    }
}

/// Pool of read-only SQLite connections over one immutable snapshot.
/// Taking a connection locks only the idle list, never the work itself.
pub struct SearcherPool {
    snapshot: Arc<SnapshotData>,
    idle: std::sync::Mutex<Vec<Store>>,
    /// Advisory read-only lease held while this explicit retained pool lives.
    _reader_lease: Option<crate::retention::ReaderLease>,
}

impl SearcherPool {
    pub fn open(index_dir: &Path, workers: usize) -> Result<Arc<Self>> {
        let snapshot = load_snapshot(index_dir)?;
        Self::from_snapshot(snapshot, workers)
    }

    /// Open one explicitly selected retained generation read-only. A local
    /// advisory reader lease is held for the pool lifetime when it can be
    /// created; lease creation failure (for example a read-only index) degrades
    /// to serving without a lease instead of blocking the read path. Never
    /// reads or writes CURRENT; missing/incompatible generations fail here.
    pub fn open_generation(
        index_dir: &Path,
        generation: &str,
        workers: usize,
    ) -> Result<Arc<Self>> {
        let snapshot = load_generation(index_dir, generation)?;
        let lease = crate::retention::ReaderLease::acquire(index_dir, generation).ok();
        Self::from_snapshot_with_lease(snapshot, workers, lease)
    }

    /// Load one explicit retained generation read-only and require its
    /// advisory local reader lease. Unlike [`Self::open_generation`], lease
    /// acquisition failure is fail-closed instead of degrading to unleased
    /// serving. Used by the fixed file-diff HTTP pair so both ends are always
    /// leased while the server lives. Never reads or writes CURRENT.
    pub fn open_generation_with_required_lease(
        index_dir: &Path,
        generation: &str,
        workers: usize,
    ) -> Result<Arc<Self>> {
        let snapshot = load_generation(index_dir, generation)?;
        let lease = crate::retention::ReaderLease::acquire(index_dir, generation)
            .with_context(|| format!("acquire reader lease for generation '{generation}'"))?;
        Self::from_snapshot_with_lease(snapshot, workers, Some(lease))
    }

    /// Resolve CURRENT exactly once to its generation id, then load that
    /// actual generation with a required reader lease. Never re-reads CURRENT
    /// after loading and never degrades to an unleased serving pool.
    pub fn open_current_with_required_lease(index_dir: &Path, workers: usize) -> Result<Arc<Self>> {
        let current = fs::read_to_string(index_dir.join("CURRENT"))
            .context("read CURRENT (is the index built?)")?;
        let generation = current.trim().to_string();
        if generation.is_empty() {
            anyhow::bail!("CURRENT is empty; rebuild with `xref index`");
        }
        Self::open_generation_with_required_lease(index_dir, &generation, workers)
            .map_err(|error| anyhow::anyhow!("load CURRENT generation '{generation}': {error:#}"))
    }

    fn from_snapshot(snapshot: Arc<SnapshotData>, workers: usize) -> Result<Arc<Self>> {
        Self::from_snapshot_with_lease(snapshot, workers, None)
    }

    fn from_snapshot_with_lease(
        snapshot: Arc<SnapshotData>,
        workers: usize,
        lease: Option<crate::retention::ReaderLease>,
    ) -> Result<Arc<Self>> {
        let mut idle = Vec::with_capacity(workers.max(1));
        for _ in 0..workers.max(1) {
            let store = Store::open(&snapshot.sqlite_path)?;
            validate_store_snapshot_binding(&snapshot, &store)?;
            idle.push(store);
        }
        Ok(Arc::new(Self {
            snapshot,
            idle: std::sync::Mutex::new(idle),
            _reader_lease: lease,
        }))
    }

    pub fn workers(&self) -> usize {
        self.idle.lock().unwrap().len()
    }

    /// Whether this explicit retained pool currently holds its #57 reader
    /// lease (required constructors fail closed; advisory open can degrade).
    pub fn has_reader_lease(&self) -> bool {
        self._reader_lease.is_some()
    }

    /// Number of idle connections currently available in the pool.
    pub fn available_connections(&self) -> usize {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Snapshot files recorded at load time for readiness verification.
    pub fn readiness_files(&self) -> &SnapshotReadinessFiles {
        &self.snapshot.readiness
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot.generation
    }

    /// Capture-time source root recorded in this pool's immutable snapshot
    /// manifest, readable without acquiring a SQLite connection.
    pub fn source_root(&self) -> Option<&Path> {
        self.snapshot.source_root.as_deref()
    }

    /// Capture-time source revision provenance from this pool's immutable
    /// snapshot manifest, readable without acquiring a SQLite connection.
    pub fn source_revision_metadata(&self) -> Option<&serde_json::Value> {
        self.snapshot.source_revision.as_ref()
    }

    /// Capture-time workspace repository provenance from this pool's immutable
    /// snapshot manifest, readable without acquiring a SQLite connection.
    pub fn workspace_repositories_metadata(&self) -> Option<&serde_json::Value> {
        self.snapshot.workspace_repositories.as_ref()
    }

    /// Take a connection for the duration of a blocking task.
    /// `None` only if the pool was emptied by a bug; callers should treat it
    /// as an internal error.
    pub fn acquire(self: &Arc<Self>) -> Option<PooledSearcher> {
        let store = self.idle.lock().unwrap().pop()?;
        Some(PooledSearcher {
            pool: Arc::clone(self),
            searcher: Some(Searcher {
                snapshot: Arc::clone(&self.snapshot),
                store,
            }),
        })
    }
}

pub struct PooledSearcher {
    pool: Arc<SearcherPool>,
    searcher: Option<Searcher>,
}

impl std::ops::Deref for PooledSearcher {
    type Target = Searcher;
    fn deref(&self) -> &Searcher {
        self.searcher.as_ref().unwrap()
    }
}

impl Drop for PooledSearcher {
    fn drop(&mut self) {
        if let Some(s) = self.searcher.take() {
            self.pool.idle.lock().unwrap().push(s.into_store());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub path: String,
    /// 1-based line (display).
    pub line: u32,
    /// 1-based byte column in the line (display).
    pub col: u32,
    /// Absolute byte range in the file.
    pub start_byte: u32,
    pub end_byte: u32,
    pub text: String,
    pub kind: String,
    /// UTF-16 half-open range inside `text`, if the actual match is visible.
    pub highlight_start: Option<u32>,
    pub highlight_end: Option<u32>,
}

/// Convert a byte offset to an LSP-style position: 0-based line and
/// 0-based UTF-16 code-unit character. Offsets on a char boundary are
/// expected; others are rounded down.
pub fn byte_to_utf16_position(text: &str, byte: usize) -> (u32, u32) {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    let before = &text[..byte];
    let line = before.bytes().filter(|b| *b == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let character = text[line_start..byte].encode_utf16().count() as u32;
    (line, character)
}

/// Convert a 0-based UTF-16 character in `line` to a 1-based byte column.
/// A position inside a surrogate pair rounds down to the character start.
pub fn utf16_to_byte_col(line: &str, character: u32) -> u32 {
    let mut units = 0u32;
    for (i, ch) in line.char_indices() {
        let next = units + ch.len_utf16() as u32;
        if character < next {
            return i as u32 + 1;
        }
        units = next;
    }
    line.len() as u32 + 1
}

/// Caller-adjustable hard work budget for the library-only AST candidate
/// planner. Exceeding any budget degrades conservatively to an all-files plan
/// marker instead of returning a truncated candidate subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AstPlannerBudget {
    /// Maximum indexed files for which the planner will build a universe or
    /// inspect file paths at all.
    pub max_universe_files: usize,
    /// Maximum cumulative `Expr::File` path-regex scans
    /// (`snapshot_files × File_pattern_nodes`).
    pub max_file_regex_scans: usize,
    /// Maximum `Expr::Or` nodes accepted during planning.
    pub max_or_terms: usize,
    /// Maximum repeated leaf terms accepted during planning.
    pub max_duplicate_terms: usize,
    /// Maximum cumulative candidate-set entries inserted/combined.
    pub max_set_entries: usize,
}

pub const DEFAULT_AST_PLANNER_BUDGET: AstPlannerBudget = AstPlannerBudget {
    max_universe_files: 100_000,
    max_file_regex_scans: 1_000_000,
    max_or_terms: 256,
    max_duplicate_terms: 64,
    max_set_entries: 200_000,
};

impl Default for AstPlannerBudget {
    fn default() -> Self {
        DEFAULT_AST_PLANNER_BUDGET
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AstPlanBudgetKind {
    UniverseFiles,
    FileRegexScans,
    OrTerms,
    DuplicateTerms,
    SetEntries,
}

impl AstPlanBudgetKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UniverseFiles => "universe_files",
            Self::FileRegexScans => "file_regex_scans",
            Self::OrTerms => "or_terms",
            Self::DuplicateTerms => "duplicate_terms",
            Self::SetEntries => "set_entries",
        }
    }
}

impl std::fmt::Display for AstPlanBudgetKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AstPlanDegradedReason {
    pub kind: AstPlanBudgetKind,
    pub limit: usize,
    pub used: usize,
}

/// Typed cooperative execution-deadline error for full-text search. Returned
/// instead of a partial `SearchOutcome`; the worker stops at a file or match
/// checkpoint (a single regex invocation is not preemptible).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "full-text search execution deadline exceeded after scanning {scanned_files} of {candidate_files} candidate files"
)]
pub struct SearchDeadlineExceeded {
    pub scanned_files: usize,
    pub candidate_files: usize,
}

/// Typed admission/accounting failure returned by [`SearchReadBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SearchReadBudgetError {
    #[error("full-text search source read work budget exceeded (used {used})")]
    WorkLimit { used: u64 },
    #[error("full-text search source read deadline exceeded")]
    DeadlineExceeded,
}

/// Typed fail-closed errors for fixed-snapshot, explicit mount-owned full-text
/// search (#272). Mount selector/catalog failures are distinguished from query,
/// deadline and shared read-budget failures; none of them silently fall back
/// to whole-snapshot search or CURRENT.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MountOwnedSearchError {
    #[error("full-text mount selector must not be empty")]
    EmptyMountSelector,
    #[error("invalid full-text mount selector {mount:?}: {reason}")]
    InvalidMountSelector { mount: String, reason: String },
    #[error(
        "snapshot has no explicit workspace mount catalog (legacy/unknown/single-repo): {reason}"
    )]
    WorkspaceMountCatalogUnavailable { reason: String },
    #[error("snapshot workspace mount catalog is unsupported or ambiguous: {reason}")]
    UnsupportedWorkspaceMountCatalog { reason: String },
    #[error("mount {mount:?} is not in this snapshot's workspace mount catalog")]
    UnknownMount { mount: String },
    #[error("mount {mount:?} is not in this snapshot's captured mount selection")]
    MountNotInCapturedSelection { mount: String },
    #[error(transparent)]
    Query(#[from] QueryError),
    #[error(transparent)]
    DeadlineExceeded(#[from] SearchDeadlineExceeded),
    #[error(transparent)]
    ReadBudget(#[from] SearchReadBudgetError),
    #[error("mount-scoped full-text search failed: {message}")]
    Search { message: String },
}

fn map_mount_search_error(error: anyhow::Error) -> MountOwnedSearchError {
    if let Some(error) = error.downcast_ref::<QueryError>() {
        return MountOwnedSearchError::Query(error.clone());
    }
    if let Some(error) = error.downcast_ref::<SearchDeadlineExceeded>() {
        return MountOwnedSearchError::DeadlineExceeded(error.clone());
    }
    if let Some(error) = error.downcast_ref::<SearchReadBudgetError>() {
        return MountOwnedSearchError::ReadBudget(*error);
    }
    MountOwnedSearchError::Search {
        message: format!("{error:#}"),
    }
}

/// Optional cooperative budget hook for the content-pack reads performed by a
/// full-text search. `before_content_read` is invoked before any candidate
/// content bytes are touched and must make the admission/deadline decision;
/// `after_content_read` is invoked after the actual read and charges the real
/// byte count. Returning an error stops the search with a typed error and no
/// partial outcome. Callers with no shared budget pass `None`; the default
/// search methods are unchanged.
pub trait SearchReadBudget {
    fn before_content_read(&mut self, content_length: u64) -> Result<(), SearchReadBudgetError>;
    fn after_content_read(&mut self, actual_bytes: u64) -> Result<(), SearchReadBudgetError>;
    /// Optional cooperative deadline check between candidate rows/items that
    /// do not otherwise perform a content read. The default is a no-op for
    /// hooks that have no deadline; shared batch budgets override it.
    fn check_budget_deadline(&mut self) -> Result<(), SearchReadBudgetError> {
        Ok(())
    }
}

impl std::fmt::Display for AstPlanDegradedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} budget exceeded: used {} > limit {}",
            self.kind, self.used, self.limit
        )
    }
}

/// Conservative file-candidate plan for an opt-in `QueryAst` v1.
///
/// `files: Some(paths)` is a finite sorted/deduplicated superset of matching
/// paths (possibly empty when a real constraint proves no file matches).
/// `files: None` means every indexed file is a candidate without materializing
/// the path list. `budget_hit`/`degraded_reason` distinguish a budget-driven
/// all-files fallback from a normal full scan (`full_scan=true`, `budget_hit=false`).
/// Candidates are never treated as final results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AstCandidatePlan {
    pub files: Option<Vec<String>>,
    pub full_scan: bool,
    pub budget_hit: bool,
    pub degraded_reason: Option<AstPlanDegradedReason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    pub files_matched: usize,
    pub candidate_files: usize,
    pub scanned_files: usize,
    pub truncated: bool,
    /// True when no trigram constraint was available and every file was scanned.
    pub full_scan: bool,
    /// True when the query could not be fully evaluated (e.g. unsupported regex).
    pub degraded: bool,
}

/// Opt-in diagnostic phase accounting for one in-process full-text search.
/// Not emitted by HTTP/CLI and not used by the default search path. Phases are
/// sequential non-overlapping elapsed-time buckets around existing work; sum
/// may differ from outer search wall time due to checkpoint/observer overhead.
///
/// `regex_compile_ns` times only query regex compilation.
/// `candidate_trigram_eval_ns` times constraint construction and trigram
/// candidate evaluation. `non_ascii_superset_ns` times ONLY the actual
/// case-insensitive non-ASCII superset extension of a constrained
/// (`candidate.is_some()`) candidate set when non-ASCII metadata exists; it is
/// zero for case-sensitive, full-scan, or all-ASCII queries. The snapshot
/// non-ASCII count/list is precomputed once at snapshot load and is never
/// scanned or fabricated inside a timed phase.
///
/// Counters are semantic work counts, not times:
/// `candidate_files >= scanned_files >= content_read_files`, where path/lang
/// filters run between candidate and scanned, and content availability is
/// checked between scanned and content-read. `content_read_bytes` is the sum
/// of logical captured content-pack bytes read for `content_read_files` (mmap
/// bytes, not filesystem/disk I/O bytes). `non_ascii_superset_applied` records
/// whether the non-ASCII superset extension actually ran (case-insensitive,
/// constrained candidate set, and at least one non-ASCII source file).
/// `files_matched` counts files whose full query verified, and `hits_returned`
/// is the number of hits in the returned outcome.
///
/// `line_table_builds` counts actual line-table constructions performed for
/// hit collection (#175): at most one per verified file that enters
/// collection, zero for no-hit candidates and for lookahead candidates probed
/// after the global limit was reached. It is populated only on this opt-in
/// instrumented path; the default search path never updates it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchPhaseMetrics {
    pub regex_compile_ns: u64,
    pub candidate_trigram_eval_ns: u64,
    pub non_ascii_superset_ns: u64,
    pub candidate_order_ns: u64,
    /// True when this query was an unconstrained full scan and iterated the
    /// fixed snapshot `file_scan_order` directly (no id collection/sort).
    pub candidate_order_full_scan_direct: bool,
    /// Number of finite-candidate `doc_id -> fixed order rank` lookups done
    /// during candidate ordering. Zero for full scans and empty candidates;
    /// equals `candidate_files` for finite candidate sets (one O(1) lookup
    /// per candidate, never an O(F) snapshot scan).
    pub candidate_order_rank_lookups: usize,
    /// Number of finite candidate file ids sorted by precomputed fixed-order
    /// rank. Zero for full scans (direct ordered iteration) and empty sets;
    /// sparse candidates sort only their own count, dense candidates sort C
    /// keys with O(C log C) integer comparisons and no path hashing.
    pub candidate_order_sorted_files: usize,
    pub candidate_filter_ns: u64,
    pub content_read_ns: u64,
    pub verify_match_ns: u64,
    pub hit_collect_ns: u64,
    pub final_sort_ns: u64,
    pub candidate_files: usize,
    pub scanned_files: usize,
    pub content_read_files: usize,
    pub content_read_bytes: usize,
    pub line_table_builds: usize,
    pub files_matched: usize,
    pub hits_returned: usize,
    pub non_ascii_files: usize,
    pub non_ascii_superset_applied: bool,
    pub full_scan: bool,
    pub truncated: bool,
}

impl Searcher {
    /// Single-connection searcher (CLI, tests).
    pub fn open(_root: &Path, index_dir: &Path) -> Result<Self> {
        let snapshot = load_snapshot(index_dir)?;
        let store = Store::open(&snapshot.sqlite_path)?;
        Self::from_snapshot(snapshot, store).map_err(Into::into)
    }

    /// Single-connection searcher over an explicitly selected retained
    /// generation. Never consults or changes CURRENT.
    pub fn open_generation(_root: &Path, index_dir: &Path, generation: &str) -> Result<Self> {
        let snapshot = load_generation(index_dir, generation)?;
        let store = Store::open(&snapshot.sqlite_path)?;
        Self::from_snapshot(snapshot, store).map_err(Into::into)
    }

    /// Opt-in diagnostic searcher over one explicitly pinned generation using
    /// a truly non-writing immutable read-only SQLite connection
    /// (`mode=ro&immutable=1`). Opening and querying never create WAL/SHM
    /// sidecars in the index tree, never read or change CURRENT, and never
    /// alter default production `open_generation` behavior.
    pub fn open_generation_immutable(index_dir: &Path, generation: &str) -> Result<Self> {
        let snapshot = load_generation_with_store(index_dir, generation, true)?;
        let store = Store::open_immutable(&snapshot.sqlite_path)?;
        Self::from_snapshot(snapshot, store).map_err(Into::into)
    }

    /// Construct a single-connection searcher from already-loaded snapshot
    /// metadata and a SQLite store, validating that the store points at the
    /// snapshot's canonical SQLite database file and that both belong to the
    /// same generation via the store's `meta.generation` binding. Mismatched
    /// file identity, mismatched/unbound generation or unreadable bindings
    /// fail closed with a typed [`SearcherBindingError`], never returning a
    /// Searcher that could serve identity/location data under the wrong
    /// snapshot pin.
    pub fn from_snapshot(
        snapshot: Arc<SnapshotData>,
        store: Store,
    ) -> std::result::Result<Self, SearcherBindingError> {
        validate_store_snapshot_binding(&snapshot, &store)?;
        Ok(Self { snapshot, store })
    }

    pub fn into_store(self) -> Store {
        self.store
    }
}

/// Validate a requested generation id as one safe relative path component.
pub fn validate_generation_id(generation: &str) -> Result<()> {
    anyhow::ensure!(
        crate::segments::is_safe_component(generation),
        "invalid generation id {generation:?}: expected a single safe component"
    );
    Ok(())
}

/// Load and validate the generation named by CURRENT.
pub fn load_snapshot(index_dir: &Path) -> Result<Arc<SnapshotData>> {
    let current = fs::read_to_string(index_dir.join("CURRENT"))
        .context("read CURRENT (is the index built?)")?;
    let generation = current.trim().to_string();
    if generation.is_empty() {
        anyhow::bail!("CURRENT is empty; rebuild with `xref index`");
    }
    load_generation(index_dir, &generation)
        .map_err(|error| anyhow::anyhow!("load CURRENT generation '{generation}': {error:#}"))
}

/// Load and validate one explicit retained generation. Never reads or writes
/// CURRENT; missing, corrupt or incompatible generations fail explicitly so a
/// caller can never silently fall back to another generation.
pub fn load_generation(index_dir: &Path, generation: &str) -> Result<Arc<SnapshotData>> {
    load_generation_with_store(index_dir, generation, false)
}

fn load_generation_with_store(
    index_dir: &Path,
    generation: &str,
    immutable_store: bool,
) -> Result<Arc<SnapshotData>> {
    validate_generation_id(generation)?;
    let gen_dir = index_dir.join("generations").join(generation);
    let manifest_path = gen_dir.join("manifest.json");
    if !manifest_path.is_file() {
        anyhow::bail!(
            "requested generation '{generation}' is not available (missing generations/{generation}/manifest.json)"
        );
    }
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(&manifest_path)
            .with_context(|| format!("read generation '{generation}' manifest"))?,
    )
    .with_context(|| format!("parse generation '{generation}' manifest"))?;
    let manifest_generation = manifest["generation"].as_str();
    if manifest_generation != Some(generation) {
        anyhow::bail!(
            "generation '{generation}' manifest mismatch: manifest declares {:?}",
            manifest_generation
        );
    }
    let manifest_format = manifest["format"].as_u64().ok_or_else(|| {
        anyhow::anyhow!("generation '{generation}' manifest is missing numeric format")
    })?;
    if manifest_format != crate::pipeline::INDEX_FORMAT as u64 {
        anyhow::bail!(
            "generation '{generation}' has incompatible index format {manifest_format} (expected {}); rebuild with `xref index`",
            crate::pipeline::INDEX_FORMAT
        );
    }
    let mut segments: Vec<LoadedSegment> = Vec::new();
    for seg in crate::segments::segment_refs(&manifest, generation)? {
        let seg_dir = index_dir.join("generations").join(&seg.generation);
        let f = fs::File::open(seg_dir.join(&seg.name))
            .with_context(|| format!("segment {}/{}", seg.generation, seg.name))?;
        let mmap = unsafe { Mmap::map(&f)? };
        // Fully decode and verify every posting once at load. Any malformed
        // payload aborts the snapshot: queries must never see bad data.
        let header = {
            let idx = TrigramIndex::open(&mmap[..])
                .with_context(|| format!("segment {}/{}", seg.generation, seg.name))?;
            idx.validate().with_context(|| {
                format!(
                    "segment {}/{} is corrupt; rebuild the index",
                    seg.generation, seg.name
                )
            })?;
            idx.header()
        };
        segments.push(LoadedSegment {
            seq: seg.seq,
            mmap,
            header,
        });
    }
    let doc_states = crate::segments::doc_states(&manifest)?;
    let mut content: HashMap<String, Mmap> = HashMap::new();
    let mut content_pack_files: Vec<ContentPackFile> = Vec::new();
    if let Some(packs) = manifest["content"]["packs"].as_array() {
        for p in packs {
            let id = p["id"].as_str().context("content pack id")?;
            let file = p["file"].as_str().context("content pack file")?;
            let pack_gen = p["generation"].as_str().unwrap_or(generation);
            anyhow::ensure!(
                crate::segments::is_safe_component(pack_gen)
                    && crate::segments::is_safe_component(file),
                "unsafe content pack reference"
            );
            let pack_dir = index_dir.join("generations").join(pack_gen);
            let pack_path = pack_dir.join(file);
            let f = fs::File::open(&pack_path)
                .with_context(|| format!("content pack {pack_gen}/{file}"))?;
            let mmap = unsafe { Mmap::map(&f)? };
            content_pack_files.push(ContentPackFile {
                id: id.to_string(),
                path: pack_path,
                len: mmap.len() as u64,
            });
            content.insert(id.to_string(), mmap);
        }
    }
    let sqlite_path_raw = gen_dir.join("index.sqlite");
    let sqlite_len = fs::metadata(&sqlite_path_raw)
        .with_context(|| format!("stat generation '{generation}' index.sqlite"))?
        .len();
    // Capture the absolute canonical database path while loading; a later CWD
    // change must never make this snapshot point at another index directory.
    let sqlite_path = fs::canonicalize(&sqlite_path_raw)
        .with_context(|| format!("canonicalize generation '{generation}' index.sqlite"))?;
    let store = if immutable_store {
        Store::open_immutable(&sqlite_path)?
    } else {
        Store::open(&sqlite_path)?
    };
    let fmt: u32 = store
        .get_meta("format")?
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if fmt != crate::pipeline::INDEX_FORMAT {
        anyhow::bail!(
            "index format {fmt} is not supported (expected {}); rebuild with `xref index`",
            crate::pipeline::INDEX_FORMAT
        );
    }
    crate::store::verify_relationship_schema(store.conn())?;
    let mut metas = store.all_files()?;
    // Deterministic fixed snapshot order independent of `limit`: file path,
    // then immutable file id. Built once here; full scans iterate it directly
    // and finite candidates reuse its ranks (#168).
    let order_sort_started = Instant::now();
    metas.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    let file_scan_order: Vec<i64> = metas.iter().map(|meta| meta.id).collect();
    let order_sort_ns = order_sort_started
        .elapsed()
        .as_nanos()
        .min(u64::MAX as u128) as u64;
    let rank_map_started = Instant::now();
    let mut doc_order_rank: HashMap<u32, u32> = HashMap::with_capacity(metas.len());
    for (rank, meta) in metas.iter().enumerate() {
        let rank = u32::try_from(rank)
            .context("snapshot has more files than fit the candidate order rank")?;
        doc_order_rank.insert(meta.doc_id, rank);
    }
    let rank_map_build_ns = rank_map_started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
    let candidate_order_stats = CandidateOrderStats {
        files: metas.len(),
        file_scan_order_entries: file_scan_order.len(),
        file_scan_order_estimated_heap_bytes: file_scan_order.capacity()
            * std::mem::size_of::<i64>(),
        doc_order_rank_entries: doc_order_rank.len(),
        doc_order_rank_estimated_heap_bytes: doc_order_rank.capacity()
            * (std::mem::size_of::<u32>() + std::mem::size_of::<u32>() + 1),
        estimated_heap_bytes: file_scan_order.capacity() * std::mem::size_of::<i64>()
            + doc_order_rank.capacity()
                * (std::mem::size_of::<u32>() + std::mem::size_of::<u32>() + 1),
        order_sort_ns,
        rank_map_build_ns,
        precompute_ns: order_sort_ns.saturating_add(rank_map_build_ns),
    };
    let files: HashMap<i64, FileMeta> = metas.into_iter().map(|f| (f.id, f)).collect();
    for meta in files.values() {
        if meta.content_length == 0 {
            continue; // empty file: no bytes to validate
        }
        let pack = content.get(&meta.content_pack).with_context(|| {
            format!(
                "missing content pack '{}' for {}",
                meta.content_pack, meta.path
            )
        })?;
        let end = meta
            .content_offset
            .checked_add(meta.content_length)
            .with_context(|| {
                format!(
                    "content range overflow for {} (pack '{}')",
                    meta.path, meta.content_pack
                )
            })?;
        if end > pack.len() as u64 {
            anyhow::bail!(
                "content range out of bounds for {} in pack '{}': {}..{} > {}",
                meta.path,
                meta.content_pack,
                meta.content_offset,
                end,
                pack.len()
            );
        }
        if meta.size != meta.content_length {
            anyhow::bail!(
                "content length mismatch for {} in pack '{}': size {} != range {}",
                meta.path,
                meta.content_pack,
                meta.size,
                meta.content_length
            );
        }
    }
    let mut non_ascii_doc_ids: Vec<u32> = files
        .values()
        .filter(|meta| !meta.is_ascii)
        .map(|meta| meta.doc_id)
        .collect();
    non_ascii_doc_ids.sort_unstable();
    let workspace_mount_file_counts = workspace_mount_file_counts_from_manifest(&manifest, &files);
    let workspace_mount_catalog = build_workspace_mount_catalog(
        manifest
            .get("workspace_repositories")
            .filter(|value| !value.is_null()),
        &workspace_mount_file_counts,
        files.len(),
    );
    let tree_index = match &workspace_mount_catalog {
        WorkspaceMountCatalogState::Available(catalog) => {
            PathDirectoryIndex::from_files_with_mounts(&files, &catalog.mounts)
        }
        WorkspaceMountCatalogState::Unavailable { .. }
        | WorkspaceMountCatalogState::Unsupported { .. } => PathDirectoryIndex::from_files(&files),
    };
    Ok(Arc::new(SnapshotData {
        segments,
        doc_states,
        content,
        files,
        file_scan_order,
        tree_index,
        doc_order_rank,
        candidate_order_stats,
        non_ascii_doc_ids,
        generation: generation.to_string(),
        sqlite_path: sqlite_path.clone(),
        source_root: manifest
            .get("root")
            .and_then(serde_json::Value::as_str)
            .filter(|root| !root.is_empty())
            .map(PathBuf::from),
        readiness: SnapshotReadinessFiles {
            sqlite_path,
            sqlite_len,
            content_packs: content_pack_files,
        },
        import: manifest.get("import").cloned().filter(|v| !v.is_null()),
        source_revision: manifest
            .get("source_revision")
            .cloned()
            .filter(|v| !v.is_null()),
        workspace_repositories: manifest
            .get("workspace_repositories")
            .cloned()
            .filter(|v| !v.is_null()),
        workspace_mount_file_counts,
        workspace_mount_catalog,
    }))
}

impl Searcher {
    pub fn generation(&self) -> &str {
        &self.snapshot.generation
    }

    /// Stable identifier of the loaded snapshot.
    pub fn snapshot_id(&self) -> &str {
        &self.snapshot.generation
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Cached count of non-ASCII source files in the loaded snapshot,
    /// precomputed once at snapshot load (never a per-query sweep).
    pub fn non_ascii_file_count(&self) -> usize {
        self.snapshot.non_ascii_doc_ids.len()
    }

    /// Fixed candidate-order precompute stats (#168): entry counts, estimated
    /// heap bytes and one-time snapshot load sort/rank-map costs. Diagnostic
    /// accessor only; it performs no per-query scan.
    pub fn candidate_order_stats(&self) -> CandidateOrderStats {
        self.snapshot.candidate_order_stats
    }

    /// Bounded one-hop SCIP relationship query over an already-loaded
    /// `Searcher` handle. `snapshot_id` is a required explicit pin and must
    /// equal this handle's loaded snapshot; `symbol_id` must be an existing
    /// handle in that snapshot. `origin` optionally filters to one stored
    /// origin. `limit` defaults to [`DEFAULT_RELATIONSHIP_LIMIT`] and is
    /// strictly capped at [`MAX_RELATIONSHIP_LIMIT`]. The query is directional
    /// (`Incoming` or `Outgoing`), bounded in SQL before truncation, ordered
    /// deterministically by relationship row id, and reports truncation. It
    /// returns only stored evidence fields (origin, endpoints, source file,
    /// four flags); no span/location is fabricated.
    pub fn relationships_one_hop(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        direction: RelationshipDirection,
        origin: Option<&str>,
        limit: Option<usize>,
    ) -> std::result::Result<RelationshipPage, RelationshipQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(RelationshipQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_RELATIONSHIP_LIMIT);
        if !(1..=MAX_RELATIONSHIP_LIMIT).contains(&limit) {
            return Err(RelationshipQueryError::InvalidLimit {
                limit,
                max: MAX_RELATIONSHIP_LIMIT,
            });
        }
        if !self
            .store
            .symbol_exists(symbol_id)
            .map_err(RelationshipQueryError::Store)?
        {
            return Err(RelationshipQueryError::UnknownSymbol {
                snapshot_id: self.snapshot_id().to_string(),
                symbol_id,
            });
        }
        if origin.is_some() {
            let index = match direction {
                RelationshipDirection::Outgoing => "idx_relationships_source_origin",
                RelationshipDirection::Incoming => "idx_relationships_target_origin",
            };
            if !self
                .store
                .has_index(index)
                .map_err(RelationshipQueryError::Store)?
            {
                return Err(RelationshipQueryError::MissingOriginIndex { index });
            }
        }
        let (edges, truncated) = self
            .store
            .relationships_one_hop_for_symbol(symbol_id, direction, origin, limit)
            .map_err(RelationshipQueryError::Store)?;
        Ok(RelationshipPage {
            snapshot_id: self.snapshot_id().to_string(),
            symbol_id,
            direction,
            origin: origin.map(str::to_string),
            limit,
            edges,
            truncated,
        })
    }

    /// Bounded fixed-snapshot raw SCIP relationship neighborhood (#282).
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`RelationshipNeighborhoodError::SnapshotMismatch`] before validating
    /// other inputs and never falls back to another generation or CURRENT.
    /// `symbol_id` must be an existing handle in that snapshot. `origin` is
    /// an explicit non-empty origin and is never mixed with another origin.
    /// `direction` is fixed for the whole query (`Incoming` edges keep their
    /// real stored `source -> target` orientation). `options` carries the
    /// depth (default 1, allowed 1..=2) and explicit node/edge/output-byte
    /// budgets; larger-than-hard-cap values are rejected, never clamped.
    ///
    /// The deterministic BFS expands discovered nodes in order up to the
    /// requested depth, reading each node's adjacency through the existing
    /// #63 indexed origin+endpoint+row-id `LIMIT remaining+1` helper (no
    /// unbounded adjacency reader, no full scan). Nodes are unique by this
    /// snapshot's `symbol_id` at minimum discovery depth; edges are unique by
    /// raw `relationship_id` and preserve real parallel evidence, cycles and
    /// self-loops. Every emitted edge's endpoints are present in `nodes`; no
    /// endpoint location/span or inferred call edge is fabricated. Insufficient
    /// budgets return `partial` with the reason and expanded/unexpanded counts
    /// rather than treating unread rows as zero. The result reports measured
    /// adjacency queries, rows read/evaluated and SQLite VM steps. There is no
    /// cursor, session or automatic pagination.
    pub fn relationship_neighborhood(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        origin: &str,
        direction: RelationshipDirection,
        options: RelationshipNeighborhoodOptions,
    ) -> std::result::Result<RelationshipNeighborhood, RelationshipNeighborhoodError> {
        if snapshot_id != self.snapshot_id() {
            return Err(RelationshipNeighborhoodError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        crate::relationship_neighborhood::query_relationship_neighborhood(
            self,
            snapshot_id,
            symbol_id,
            origin,
            direction,
            options,
        )
    }

    /// Manifest import metadata (origin, documents, skipped, trusted_exact).
    pub fn import_metadata(&self) -> Option<&serde_json::Value> {
        self.snapshot.import.as_ref()
    }

    /// Capture-time source revision provenance recorded in this generation's
    /// immutable manifest. Legacy manifests return `None`.
    pub fn source_revision_metadata(&self) -> Option<&serde_json::Value> {
        self.snapshot.source_revision.as_ref()
    }

    /// Source root explicitly recorded (non-empty `root`) in this
    /// generation's immutable manifest. `None` when absent/empty; callers must
    /// not infer cwd or another writable path.
    pub fn source_root(&self) -> Option<&Path> {
        self.snapshot.source_root.as_deref()
    }

    /// Capture-time per-mount repository provenance recorded in this
    /// generation's immutable manifest. Legacy manifests return `None`.
    pub fn workspace_repositories_metadata(&self) -> Option<&serde_json::Value> {
        self.snapshot.workspace_repositories.as_ref()
    }

    /// Fixed-snapshot file counts owned by each manifest mount, precomputed
    /// once at snapshot load from immutable file metadata and the manifest
    /// mount map (longest mount prefix ownership). No per-request tree scan.
    pub fn workspace_mount_file_counts(&self) -> &HashMap<String, u64> {
        &self.snapshot.workspace_mount_file_counts
    }

    pub fn file_count(&self) -> usize {
        self.snapshot.files.len()
    }

    /// Index root (`<index>/generations/<gen>/index.sqlite`).
    pub fn index_dir(&self) -> Option<&Path> {
        self.snapshot
            .sqlite_path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
    }

    /// Execute a query, returning up to `limit` hits.
    pub fn search(&self, q: &Query, limit: usize) -> Result<SearchOutcome> {
        self.search_with_deadline(q, limit, None)
    }

    /// Execute a query with an optional cooperative execution deadline.
    /// Deadline checks occur before each candidate file and between regex
    /// match iterations; a single regex invocation and candidate-posting
    /// evaluation are not preemptible. On expiry this returns typed
    /// [`SearchDeadlineExceeded`], never a partial outcome.
    pub fn search_with_deadline(
        &self,
        q: &Query,
        limit: usize,
        deadline: Option<Instant>,
    ) -> Result<SearchOutcome> {
        self.search_with_checkpoint(q, limit, &mut || {
            deadline.is_some_and(|deadline| Instant::now() >= deadline)
        })
    }

    /// Execute a query with a caller-supplied cooperative checkpoint predicate
    /// (true means stop now). Used by `search_with_deadline` and deterministic
    /// controlled-cancellation tests; returns typed [`SearchDeadlineExceeded`].
    pub fn search_with_checkpoint(
        &self,
        q: &Query,
        limit: usize,
        check_deadline: &mut dyn FnMut() -> bool,
    ) -> Result<SearchOutcome> {
        self.search_with_checkpoint_metrics_and_budget(q, limit, check_deadline, None, None, None)
    }

    /// Execute a query with a cooperative checkpoint predicate and an optional
    /// shared content-read budget hook. The hook is consulted before any
    /// candidate content bytes are read and after the actual read; errors are
    /// returned as typed [`SearchReadBudgetError`] with no partial outcome.
    /// Without a hook this is identical to [`Self::search_with_checkpoint`].
    pub fn search_with_checkpoint_and_budget(
        &self,
        q: &Query,
        limit: usize,
        check_deadline: &mut dyn FnMut() -> bool,
        budget: Option<&mut dyn SearchReadBudget>,
    ) -> Result<SearchOutcome> {
        self.search_with_checkpoint_metrics_and_budget(q, limit, check_deadline, None, budget, None)
    }

    /// Opt-in diagnostic variant returning phase durations/counters without
    /// changing search semantics, ordering, limits or default/HTTP behavior.
    pub fn search_with_phase_metrics(
        &self,
        q: &Query,
        limit: usize,
    ) -> Result<(SearchOutcome, SearchPhaseMetrics)> {
        let mut metrics = SearchPhaseMetrics::default();
        let mut check_deadline = || false;
        let outcome = self.search_with_checkpoint_metrics_and_budget(
            q,
            limit,
            &mut check_deadline,
            Some(&mut metrics),
            None,
            None,
        )?;
        Ok((outcome, metrics))
    }

    /// Opt-in fixed-snapshot resumable single-literal full-text search (#314).
    ///
    /// Accepts exactly one non-empty legacy `Pattern::Substring` or
    /// `Pattern::Phrase` (regex, multiple patterns, file/lang/sym/neg-path
    /// filters, AST and mount selectors are typed rejected). The query literal
    /// is compiled with the identical escaped-regex / Unicode simple
    /// case-fold semantics as legacy full-text search, but the ordered
    /// traversal is resumable through a bounded self-contained cursor token
    /// and is not blocked by the legacy `PER_FILE_MATCH_CAP=500` or HTTP
    /// `offset<=10000` limits. All legacy `search*` methods and their caps
    /// remain unchanged. No HTTP/CLI/Web/MCP integration is provided here.
    ///
    /// An `Exhausted` page with empty hits is a global no-match only when
    /// `request.cursor` was `None` (first page); an empty `Exhausted`
    /// continuation tail only proves there are no remaining hits after that
    /// page's recovery position (earlier pages may already have returned hits).
    pub fn search_literal_fulltext_page(
        &self,
        snapshot_id: &str,
        q: &Query,
        request: LiteralSearchRequest,
    ) -> std::result::Result<LiteralSearchPage, LiteralSearchError> {
        self.search_literal_fulltext_page_with_checkpoint(snapshot_id, q, request, &mut || false)
    }

    /// Deadline-aware wrapper for [`Self::search_literal_fulltext_page`].
    /// Expiry returns typed [`LiteralSearchError::DeadlineExceeded`], never a
    /// partial page or empty no-match result.
    pub fn search_literal_fulltext_page_with_deadline(
        &self,
        snapshot_id: &str,
        q: &Query,
        request: LiteralSearchRequest,
        deadline: Option<Instant>,
    ) -> std::result::Result<LiteralSearchPage, LiteralSearchError> {
        self.search_literal_fulltext_page_with_checkpoint(snapshot_id, q, request, &mut || {
            deadline.is_some_and(|deadline| Instant::now() >= deadline)
        })
    }

    /// Cooperative-checkpoint wrapper for [`Self::search_literal_fulltext_page`].
    /// `check_deadline` returning true stops at a file/metadata/match/position
    /// boundary with typed [`LiteralSearchError::DeadlineExceeded`].
    pub fn search_literal_fulltext_page_with_checkpoint(
        &self,
        snapshot_id: &str,
        q: &Query,
        request: LiteralSearchRequest,
        check_deadline: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<LiteralSearchPage, LiteralSearchError> {
        use crate::literal_search::{
            decode_literal_cursor, encode_literal_cursor, extract_single_literal,
            validate_literal_limit,
        };

        if snapshot_id != self.snapshot_id() {
            return Err(LiteralSearchError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        validate_literal_limit(request.limit)?;
        let (pattern_kind, literal, case_sensitive) = extract_single_literal(q)?;
        let escaped = regex::escape(&literal);
        let regex = RegexBuilder::new(&escaped)
            .case_insensitive(!case_sensitive)
            .multi_line(true)
            .size_limit(10 * 1024 * 1024)
            .build()
            .map_err(|error| LiteralSearchError::InvalidQueryLiteral {
                message: format!("unsupported literal regex compilation: {error}"),
            })?;

        let file_count = self.snapshot.file_scan_order.len();
        let cursor = match &request.cursor {
            Some(token) => Some(decode_literal_cursor(
                token,
                snapshot_id,
                &literal,
                pattern_kind,
                case_sensitive,
                file_count,
            )?),
            None => None,
        };
        let has_cursor = cursor.is_some();
        if let Some(cursor) = &cursor {
            for (label, rank, offset) in [
                ("from", cursor.from_file_rank, cursor.from_byte_offset),
                ("next", cursor.next_file_rank, cursor.next_byte_offset),
            ] {
                let Some(file_id) = self.snapshot.file_scan_order.get(rank).copied() else {
                    return Err(LiteralSearchError::CursorPositionInvalid {
                        reason: format!("cursor {label} file rank {rank} is outside snapshot"),
                    });
                };
                let Some(meta) = self.snapshot.files.get(&file_id) else {
                    return Err(LiteralSearchError::CursorPositionInvalid {
                        reason: format!("cursor {label} file rank {rank} has no snapshot metadata"),
                    });
                };
                if offset > meta.content_length as usize {
                    return Err(LiteralSearchError::CursorPositionInvalid {
                        reason: format!(
                            "cursor {label} byte offset {offset} exceeds snapshot file length {} at rank {rank}",
                            meta.content_length
                        ),
                    });
                }
            }
        }
        let (resume_rank, resume_offset) = match cursor {
            Some(cursor) => (cursor.next_file_rank, cursor.next_byte_offset),
            None => (0, 0),
        };
        // Preserve pin/query/cursor error priority above, then check the
        // cooperative predicate before any planner work. This also covers an
        // expired deadline for a legal request with an empty candidate set.
        if check_deadline() {
            return Err(LiteralSearchError::DeadlineExceeded {
                scanned_files: 0,
                candidate_files: 0,
            });
        }

        // Rebuild the conservative candidate superset for this page using the
        // exact legacy single-pattern trigram rules (including the non-ASCII
        // superset for Unicode simple case folding). This planner work is
        // per-page and explicitly counted in `work`.
        let constraint = if !case_sensitive && !literal.is_ascii() {
            Constraint::All
        } else {
            candidate::literal(literal.as_bytes())
        };
        let mut candidate_set =
            self.eval_constraint(&constraint)
                .map_err(|error| LiteralSearchError::Search {
                    message: format!("{error:#}"),
                })?;
        let non_ascii_superset_applied = !case_sensitive
            && candidate_set.is_some()
            && !self.snapshot.non_ascii_doc_ids.is_empty();
        if non_ascii_superset_applied {
            if let Some(set) = candidate_set.as_mut() {
                set.extend(self.snapshot.non_ascii_doc_ids.iter().copied());
            }
        }
        let (full_scan, candidate_files, rank_lookups, sorted_files, candidate_ranks) =
            match candidate_set {
                Some(set) => {
                    let candidate_files = set.len();
                    let rank_lookups = set.len();
                    let mut ranks = Vec::with_capacity(rank_lookups);
                    for doc_id in set {
                        if let Some(rank) = self.snapshot.doc_order_rank.get(&doc_id) {
                            ranks.push(*rank as usize);
                        }
                    }
                    ranks.sort_unstable();
                    let sorted_files = ranks.len();
                    (
                        false,
                        candidate_files,
                        rank_lookups,
                        sorted_files,
                        Some(ranks),
                    )
                }
                None => (true, self.snapshot.files.len(), 0, 0, None),
            };
        let mut work = LiteralSearchWork {
            algorithm: LITERAL_SEARCH_ALGORITHM,
            cursor_version: LITERAL_SEARCH_CURSOR_VERSION,
            limit: request.limit,
            full_scan,
            non_ascii_superset_applied,
            candidate_planner_runs: 1,
            candidate_files,
            candidate_order_rank_lookups: rank_lookups,
            candidate_order_sorted_files: sorted_files,
            ..LiteralSearchWork::default()
        };
        if check_deadline() {
            return Err(LiteralSearchError::DeadlineExceeded {
                scanned_files: 0,
                candidate_files: work.candidate_files,
            });
        }

        let budget = request.budget;
        let mut hits: Vec<SearchHit> = Vec::with_capacity(request.limit);
        let mut has_more = false;
        let mut budget_hit: Option<LiteralSearchBudgetKind> = None;
        let mut last_hit_position: Option<(usize, usize)> = None;

        let mut finite_index = match &candidate_ranks {
            Some(ranks) => {
                if has_cursor {
                    match ranks.binary_search(&resume_rank) {
                        Ok(index) => index,
                        Err(_) => {
                            return Err(LiteralSearchError::CursorPositionInvalid {
                                reason: format!(
                                    "cursor file rank {resume_rank} is not a candidate for this query"
                                ),
                            });
                        }
                    }
                } else {
                    0
                }
            }
            None => resume_rank,
        };
        let mut full_rank = resume_rank;

        'files: loop {
            let rank = match &candidate_ranks {
                Some(ranks) => {
                    if finite_index >= ranks.len() {
                        break;
                    }
                    let rank = ranks[finite_index];
                    finite_index += 1;
                    rank
                }
                None => {
                    if full_rank >= file_count {
                        break;
                    }
                    let rank = full_rank;
                    full_rank += 1;
                    rank
                }
            };
            if check_deadline() {
                return Err(LiteralSearchError::DeadlineExceeded {
                    scanned_files: work.scanned_files,
                    candidate_files: work.candidate_files,
                });
            }
            let Some(file_id) = self.snapshot.file_scan_order.get(rank).copied() else {
                continue;
            };
            let Some(meta) = self.snapshot.files.get(&file_id) else {
                continue;
            };
            if work.candidate_metadata_files >= budget.max_candidate_metadata_files {
                budget_hit = Some(LiteralSearchBudgetKind::CandidateMetadataFiles);
                break 'files;
            }
            let path_bytes = meta.path.len() as u64;
            if work.candidate_metadata_bytes.saturating_add(path_bytes)
                > budget.max_candidate_metadata_bytes
            {
                budget_hit = Some(LiteralSearchBudgetKind::CandidateMetadataBytes);
                break 'files;
            }
            work.candidate_metadata_files += 1;
            work.candidate_metadata_bytes =
                work.candidate_metadata_bytes.saturating_add(path_bytes);

            let start_offset = if rank == resume_rank {
                resume_offset
            } else {
                0
            };
            if work.content_read_bytes.saturating_add(meta.content_length)
                > budget.max_content_read_bytes
            {
                budget_hit = Some(LiteralSearchBudgetKind::ContentReadBytes);
                break 'files;
            }
            if check_deadline() {
                return Err(LiteralSearchError::DeadlineExceeded {
                    scanned_files: work.scanned_files,
                    candidate_files: work.candidate_files,
                });
            }
            let Some(bytes) = self.content_bytes(meta) else {
                return Err(LiteralSearchError::ContentMissing {
                    path: meta.path.clone(),
                });
            };
            work.scanned_files += 1;
            work.content_read_files += 1;
            work.content_read_bytes = work.content_read_bytes.saturating_add(bytes.len() as u64);
            work.content_decoded_bytes = work
                .content_decoded_bytes
                .saturating_add(bytes.len() as u64);
            let text = String::from_utf8_lossy(bytes);
            let text_ref: &str = &text;
            if start_offset > text_ref.len() || !text_ref.is_char_boundary(start_offset) {
                return Err(LiteralSearchError::CursorPositionInvalid {
                    reason: format!(
                        "cursor byte offset {start_offset} is out of range or not a UTF-8 boundary for snapshot file rank {rank}"
                    ),
                });
            }
            let slice = &text_ref[start_offset..];
            if work
                .regex_evaluated_bytes
                .saturating_add(slice.len() as u64)
                > budget.max_regex_evaluated_bytes
            {
                budget_hit = Some(LiteralSearchBudgetKind::RegexEvaluatedBytes);
                break 'files;
            }
            work.regex_evaluated_bytes = work
                .regex_evaluated_bytes
                .saturating_add(slice.len() as u64);

            let mut line_table: Option<Vec<usize>> = None;
            let mut matches = regex.find_iter(slice);
            loop {
                if check_deadline() {
                    return Err(LiteralSearchError::DeadlineExceeded {
                        scanned_files: work.scanned_files,
                        candidate_files: work.candidate_files,
                    });
                }
                if work.matches_generated >= budget.max_matches_generated {
                    budget_hit = Some(LiteralSearchBudgetKind::MatchesGenerated);
                    break 'files;
                }
                let Some(matched) = matches.next() else {
                    break;
                };
                work.matches_generated += 1;
                let abs_start = start_offset + matched.start();
                let abs_end = start_offset + matched.end();
                if hits.len() >= request.limit {
                    has_more = true;
                    break 'files;
                }
                if work.position_conversions >= budget.max_position_conversions {
                    budget_hit = Some(LiteralSearchBudgetKind::PositionConversions);
                    break 'files;
                }
                if line_table.is_none() {
                    if work.line_table_bytes.saturating_add(text_ref.len() as u64)
                        > budget.max_line_table_bytes
                    {
                        budget_hit = Some(LiteralSearchBudgetKind::LineTableBytes);
                        break 'files;
                    }
                    let starts = line_starts(text_ref.as_bytes());
                    work.line_table_builds += 1;
                    work.line_table_bytes =
                        work.line_table_bytes.saturating_add(text_ref.len() as u64);
                    line_table = Some(starts);
                }
                let hit = make_search_hit(
                    &meta.path,
                    text_ref,
                    line_table.as_ref().expect("line table built above"),
                    abs_start,
                    abs_end,
                );
                work.position_conversions += 1;
                last_hit_position = Some((rank, abs_end));
                hits.push(hit);
            }
        }

        let outcome = if let Some(kind) = budget_hit {
            work.budget_exhausted_kind = Some(kind);
            LiteralSearchOutcome::BudgetExhausted
        } else if has_more {
            LiteralSearchOutcome::HasMore
        } else {
            LiteralSearchOutcome::Exhausted
        };
        work.entries_returned = hits.len();
        let next_cursor = match outcome {
            LiteralSearchOutcome::Exhausted => None,
            LiteralSearchOutcome::HasMore | LiteralSearchOutcome::BudgetExhausted => {
                if hits.is_empty() {
                    None
                } else {
                    let (next_rank, next_offset) =
                        last_hit_position.expect("non-empty hits have a last hit position");
                    if next_rank < resume_rank
                        || (next_rank == resume_rank && next_offset <= resume_offset)
                    {
                        return Err(LiteralSearchError::NonAdvancingCursor);
                    }
                    Some(encode_literal_cursor(
                        snapshot_id,
                        &literal,
                        pattern_kind,
                        case_sensitive,
                        (resume_rank, resume_offset),
                        (next_rank, next_offset),
                    )?)
                }
            }
        };
        // Final cooperative gate before committing any successful page
        // (Exhausted empty/non-empty, HasMore, or BudgetExhausted).
        if check_deadline() {
            return Err(LiteralSearchError::DeadlineExceeded {
                scanned_files: work.scanned_files,
                candidate_files: work.candidate_files,
            });
        }
        Ok(LiteralSearchPage {
            snapshot_id: snapshot_id.to_string(),
            literal,
            pattern_kind,
            case_sensitive,
            limit: request.limit,
            hits,
            outcome,
            next_cursor,
            work,
        })
    }

    fn resolve_mount_scope_selector_with_probes<'a>(
        &'a self,
        mount: &str,
    ) -> std::result::Result<(MountSearchScope<'a>, usize), MountScopeSelectorError> {
        if mount.is_empty() {
            return Err(MountScopeSelectorError::Empty);
        }
        if let Some(reason) = crate::history::ws_workspace_mount_path_error(mount) {
            return Err(MountScopeSelectorError::Invalid {
                mount: mount.to_string(),
                reason: reason.to_string(),
            });
        }
        let catalog = match &self.snapshot.workspace_mount_catalog {
            WorkspaceMountCatalogState::Available(catalog) => catalog,
            WorkspaceMountCatalogState::Unavailable { reason } => {
                return Err(MountScopeSelectorError::CatalogUnavailable {
                    reason: reason.clone(),
                });
            }
            WorkspaceMountCatalogState::Unsupported { reason } => {
                return Err(MountScopeSelectorError::CatalogUnsupported {
                    reason: reason.clone(),
                });
            }
        };
        let mut selector_validation_probes = 0usize;
        if let Some(selected) = &catalog.selected_mounts {
            let (found, probes) = binary_search_mount_identity_probes(selected, mount);
            selector_validation_probes += probes;
            if found.is_none() {
                return Err(MountScopeSelectorError::NotInCapturedSelection {
                    mount: mount.to_string(),
                    selector_validation_probes,
                });
            }
        }
        let (found, probes) = binary_search_mount_identity_probes(&catalog.mounts, mount);
        selector_validation_probes += probes;
        let Some(found_index) = found else {
            return Err(MountScopeSelectorError::Unknown {
                mount: mount.to_string(),
                selector_validation_probes,
            });
        };
        // The resolved scope always carries the exact canonical mount literal
        // from the validated catalog slot selected by the binary search, never
        // a separately echoed request string.
        let canonical_mount = catalog.mounts[found_index].clone();
        Ok((
            MountSearchScope {
                mount: canonical_mount,
                catalog,
            },
            selector_validation_probes,
        ))
    }

    fn resolve_mount_scope_selector<'a>(
        &'a self,
        mount: &str,
    ) -> std::result::Result<MountSearchScope<'a>, MountScopeSelectorError> {
        self.resolve_mount_scope_selector_with_probes(mount)
            .map(|(scope, _)| scope)
    }

    fn resolve_mount_search_scope<'a>(
        &'a self,
        mount: &str,
    ) -> std::result::Result<MountSearchScope<'a>, MountOwnedSearchError> {
        self.resolve_mount_scope_selector(mount).map_err(Into::into)
    }

    /// Validate an explicit mount selector against this fixed snapshot's
    /// captured workspace mount catalog without reading candidate contents
    /// (#273). Returns the same typed fail-closed errors as the search entry
    /// points; used by HTTP pre-admission/pre-start validation so empty,
    /// malformed, unavailable or unknown selectors keep their typed errors
    /// before cooperative cancellation/deadline work.
    pub fn validate_mount_search_selector(
        &self,
        mount: &str,
    ) -> std::result::Result<(), MountOwnedSearchError> {
        self.resolve_mount_search_scope(mount).map(|_| ())
    }

    /// Execute a full-text query restricted to the captured files owned by one
    /// exact literal normalized workspace-relative mount identity (#272).
    /// Validation and ownership restriction fail closed before any content
    /// read, matching, work/cap/top-K collection or truncation. Existing
    /// regex/literal/case/lang/path semantics, ordering and outcome counters
    /// apply only to the selected mount's candidate universe. The default
    /// no-selector [`Self::search`] API is unchanged.
    pub fn search_in_mount(
        &self,
        mount: &str,
        q: &Query,
        limit: usize,
    ) -> std::result::Result<SearchOutcome, MountOwnedSearchError> {
        let scope = self.resolve_mount_search_scope(mount)?;
        let mut check_deadline = || false;
        self.search_with_checkpoint_metrics_and_budget(
            q,
            limit,
            &mut check_deadline,
            None,
            None,
            Some(&scope),
        )
        .map_err(map_mount_search_error)
    }

    /// Mount-scoped variant of [`Self::search_with_deadline`].
    pub fn search_in_mount_with_deadline(
        &self,
        mount: &str,
        q: &Query,
        limit: usize,
        deadline: Option<Instant>,
    ) -> std::result::Result<SearchOutcome, MountOwnedSearchError> {
        let scope = self.resolve_mount_search_scope(mount)?;
        let mut check_deadline = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        self.search_with_checkpoint_metrics_and_budget(
            q,
            limit,
            &mut check_deadline,
            None,
            None,
            Some(&scope),
        )
        .map_err(map_mount_search_error)
    }

    /// Mount-scoped variant of [`Self::search_with_checkpoint`].
    pub fn search_in_mount_with_checkpoint(
        &self,
        mount: &str,
        q: &Query,
        limit: usize,
        check_deadline: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<SearchOutcome, MountOwnedSearchError> {
        let scope = self.resolve_mount_search_scope(mount)?;
        self.search_with_checkpoint_metrics_and_budget(
            q,
            limit,
            check_deadline,
            None,
            None,
            Some(&scope),
        )
        .map_err(map_mount_search_error)
    }

    /// Mount-scoped variant of
    /// [`Self::search_with_checkpoint_and_budget`]. Content-read budget hooks
    /// observe only mount-owned candidate files.
    pub fn search_in_mount_with_checkpoint_and_budget(
        &self,
        mount: &str,
        q: &Query,
        limit: usize,
        check_deadline: &mut dyn FnMut() -> bool,
        budget: Option<&mut dyn SearchReadBudget>,
    ) -> std::result::Result<SearchOutcome, MountOwnedSearchError> {
        self.search_in_mount_with_checkpoint_and_budget_and_scope(
            mount,
            q,
            limit,
            check_deadline,
            budget,
        )
        .map(|(outcome, _)| outcome)
    }

    /// Mount-scoped search variant returning both the unchanged
    /// [`SearchOutcome`] and the exact canonical mount literal from the
    /// evaluator-resolved [`MountSearchScope`] (the validated catalog entry
    /// selected by the binary search), never a separately echoed request
    /// value (#309). No extra lookup, scan, post-filter or content read is
    /// performed; the search execution is identical to
    /// [`Self::search_in_mount_with_checkpoint_and_budget`].
    pub fn search_in_mount_with_checkpoint_and_budget_and_scope(
        &self,
        mount: &str,
        q: &Query,
        limit: usize,
        check_deadline: &mut dyn FnMut() -> bool,
        budget: Option<&mut dyn SearchReadBudget>,
    ) -> std::result::Result<(SearchOutcome, String), MountOwnedSearchError> {
        let scope = self.resolve_mount_search_scope(mount)?;
        let resolved_mount = scope.mount.clone();
        let outcome = self
            .search_with_checkpoint_metrics_and_budget(
                q,
                limit,
                check_deadline,
                None,
                budget,
                Some(&scope),
            )
            .map_err(map_mount_search_error)?;
        Ok((outcome, resolved_mount))
    }

    /// Mount-scoped variant of [`Self::search_with_phase_metrics`].
    pub fn search_in_mount_with_phase_metrics(
        &self,
        mount: &str,
        q: &Query,
        limit: usize,
    ) -> std::result::Result<(SearchOutcome, SearchPhaseMetrics), MountOwnedSearchError> {
        let scope = self.resolve_mount_search_scope(mount)?;
        let mut metrics = SearchPhaseMetrics::default();
        let mut check_deadline = || false;
        let outcome = self
            .search_with_checkpoint_metrics_and_budget(
                q,
                limit,
                &mut check_deadline,
                Some(&mut metrics),
                None,
                Some(&scope),
            )
            .map_err(map_mount_search_error)?;
        Ok((outcome, metrics))
    }

    fn search_with_checkpoint_metrics_and_budget(
        &self,
        q: &Query,
        limit: usize,
        check_deadline: &mut dyn FnMut() -> bool,
        mut metrics: Option<&mut SearchPhaseMetrics>,
        mut budget: Option<&mut dyn SearchReadBudget>,
        mount_scope: Option<&MountSearchScope<'_>>,
    ) -> Result<SearchOutcome> {
        macro_rules! add_phase_ns {
            ($field:ident, $start:expr) => {
                if let (Some(start), Some(m)) = ($start, metrics.as_deref_mut()) {
                    m.$field = m
                        .$field
                        .saturating_add(start.elapsed().as_nanos().min(u64::MAX as u128) as u64);
                }
            };
        }
        if q.symbols().next().is_some() {
            return Err(QueryError(
                "sym: is not supported by full-text search; use the symbol endpoint".into(),
            )
            .into());
        }
        if q.patterns().next().is_none() {
            return Err(QueryError(
                "full-text search requires at least one text pattern; file:/lang:/path: alone is not a text query".into(),
            )
            .into());
        }
        let compile_start = metrics.as_ref().map(|_| Instant::now());
        // 1. Compile patterns. Unsupported regex dialects are an error: we
        //    never silently change the query's semantics.
        let mut compiled: Vec<Regex> = Vec::new();
        for p in q.patterns() {
            let expr = match p {
                Pattern::Substring(s) | Pattern::Phrase(s) => regex::escape(s),
                Pattern::Regex(r) => r.clone(),
            };
            let re = RegexBuilder::new(&expr)
                .case_insensitive(!q.case_sensitive)
                .multi_line(true)
                .size_limit(10 * 1024 * 1024)
                .build()
                .map_err(|e| QueryError(format!("unsupported regex: {e}")))?;
            compiled.push(re);
        }
        if compiled.is_empty() {
            add_phase_ns!(regex_compile_ns, compile_start);
            return Ok(SearchOutcome::default());
        }
        add_phase_ns!(regex_compile_ns, compile_start);
        let trigram_eval_start = metrics.as_ref().map(|_| Instant::now());

        // 2. Conservative trigram constraint from the HIR of every pattern.
        let mut parts: Vec<Constraint> = Vec::new();
        for p in q.patterns() {
            match p {
                Pattern::Substring(s) | Pattern::Phrase(s) => {
                    if !q.case_sensitive && !s.is_ascii() {
                        // Unicode case folding cannot be guaranteed by the
                        // ASCII-folded byte index.
                        parts.push(Constraint::All);
                    } else {
                        parts.push(candidate::literal(s.as_bytes()));
                    }
                }
                Pattern::Regex(r) => {
                    parts.push(
                        candidate::for_regex_case(r, q.case_sensitive)
                            .map_err(|e| QueryError(format!("unsupported regex: {e}")))?,
                    );
                }
            }
        }
        let constraint = Constraint::and(parts);
        let mut candidate = self.eval_constraint(&constraint)?;
        add_phase_ns!(candidate_trigram_eval_ns, trigram_eval_start);

        // Unicode simple case folding can match non-ASCII source characters
        // (e.g. the Kelvin sign against a query "k"). The byte index folds
        // ASCII only, so a constrained case-insensitive candidate set is
        // extended with the precomputed non-ASCII file list. This is a
        // provable superset, not a heuristic; no per-query O(F) scan is done.
        let should_extend_superset =
            !q.case_sensitive && candidate.is_some() && !self.snapshot.non_ascii_doc_ids.is_empty();
        let superset_start = if should_extend_superset {
            let start = metrics.as_ref().map(|_| Instant::now());
            if let Some(set) = candidate.as_mut() {
                set.extend(self.snapshot.non_ascii_doc_ids.iter().copied());
            }
            start
        } else {
            None
        };
        let non_ascii_superset_applied = should_extend_superset;
        add_phase_ns!(non_ascii_superset_ns, superset_start);
        // Restrict candidates to the explicitly selected mount's captured
        // ownership before any ordering/filter/content read/match/limit work.
        if let Some(scope) = mount_scope {
            if let Some(set) = candidate.as_mut() {
                set.retain(|doc_id| self.snapshot.doc_owned_by_mount(*doc_id, scope));
            }
        }
        let full_scan = candidate.is_none();
        let candidate_files = match (&candidate, mount_scope) {
            (Some(set), _) => set.len(),
            (None, Some(scope)) => scope.catalog.file_count(&scope.mount),
            (None, None) => self.snapshot.files.len(),
        };
        if let Some(m) = metrics.as_deref_mut() {
            m.non_ascii_files = self.snapshot.non_ascii_doc_ids.len();
            m.non_ascii_superset_applied = non_ascii_superset_applied;
            m.candidate_files = candidate_files;
            m.full_scan = full_scan;
        }
        // Also checkpoint after candidate planning: a query with an empty
        // candidate set must not return a successful empty result after the
        // deadline has expired.
        if check_deadline() {
            return Err(SearchDeadlineExceeded {
                scanned_files: 0,
                candidate_files,
            }
            .into());
        }

        let order_start = metrics.as_ref().map(|_| Instant::now());
        // 3. File-level filters.
        let file_res: Vec<Regex> = q
            .file_filters()
            .map(compile_filter)
            .collect::<Result<_>>()?;
        let neg_res: Vec<Regex> = q.neg_paths().map(compile_filter).collect::<Result<_>>()?;
        let langs: Vec<String> = q.langs().map(|s| s.to_lowercase()).collect();

        // Deterministic order independent of `limit`: file path, then id.
        // Full scans iterate the already-sorted fixed snapshot slice directly
        // (no allocation/sort), while finite candidate sets map doc ids to
        // precomputed fixed-order ranks and sort only those u32 keys. This is
        // exact parity with the former per-comparison path lookup sort without
        // any per-query O(F) metadata sweep.
        let (ordered, rank_lookups, sorted_files) = match candidate {
            Some(set) => {
                let rank_lookups = set.len();
                let mut ranks: Vec<u32> = Vec::with_capacity(rank_lookups);
                for doc_id in set {
                    if let Some(rank) = self.snapshot.doc_order_rank.get(&doc_id) {
                        ranks.push(*rank);
                    }
                }
                ranks.sort_unstable();
                let sorted_files = ranks.len();
                (
                    CandidateFileOrder::Ranked {
                        ranks: ranks.into_iter(),
                        file_scan_order: &self.snapshot.file_scan_order,
                    },
                    rank_lookups,
                    sorted_files,
                )
            }
            None => match mount_scope {
                Some(scope) => (
                    CandidateFileOrder::ScopedFullScan {
                        iter: self.snapshot.file_scan_order.iter(),
                        files: &self.snapshot.files,
                        mounts: &scope.catalog.mounts,
                        mount: scope.mount.as_str(),
                    },
                    0,
                    0,
                ),
                None => (
                    CandidateFileOrder::FullScan(self.snapshot.file_scan_order.iter()),
                    0,
                    0,
                ),
            },
        };

        add_phase_ns!(candidate_order_ns, order_start);
        if let Some(m) = metrics.as_deref_mut() {
            m.candidate_order_full_scan_direct = full_scan;
            m.candidate_order_rank_lookups = rank_lookups;
            m.candidate_order_sorted_files = sorted_files;
        }
        // 4. Exact evaluation: a file must match the complete query (every
        //    pattern) before any hit is collected.
        let mut hits: Vec<SearchHit> = Vec::new();
        let mut files_matched: HashSet<i64> = HashSet::new();
        let mut scanned = 0usize;
        let mut truncated = false;
        let mut seen: HashSet<(String, u32, u32)> = HashSet::new();

        'files: for id in ordered {
            if check_deadline() {
                return Err(SearchDeadlineExceeded {
                    scanned_files: scanned,
                    candidate_files,
                }
                .into());
            }
            let filter_start = metrics.as_ref().map(|_| Instant::now());
            let Some(meta) = self.snapshot.files.get(&id) else {
                add_phase_ns!(candidate_filter_ns, filter_start);
                continue;
            };
            if !file_res.is_empty() && !file_res.iter().all(|re| re.is_match(&meta.path)) {
                add_phase_ns!(candidate_filter_ns, filter_start);
                continue;
            }
            if !langs.is_empty()
                && !langs
                    .iter()
                    .any(|filter| lang_filter_matches(filter, &meta.lang))
            {
                add_phase_ns!(candidate_filter_ns, filter_start);
                continue;
            }
            if neg_res.iter().any(|re| re.is_match(&meta.path)) {
                add_phase_ns!(candidate_filter_ns, filter_start);
                continue;
            }
            add_phase_ns!(candidate_filter_ns, filter_start);
            scanned += 1;
            let content_start = metrics.as_ref().map(|_| Instant::now());
            if let Some(budget) = budget.as_deref_mut() {
                budget
                    .before_content_read(meta.content_length)
                    .map_err(anyhow::Error::new)?;
            }
            let Some(bytes) = self.content_bytes(meta) else {
                add_phase_ns!(content_read_ns, content_start);
                continue;
            };
            if let Some(budget) = budget.as_deref_mut() {
                budget
                    .after_content_read(bytes.len() as u64)
                    .map_err(anyhow::Error::new)?;
            }
            let text = String::from_utf8_lossy(bytes);
            if let Some(m) = metrics.as_deref_mut() {
                m.content_read_files += 1;
                m.content_read_bytes = m.content_read_bytes.saturating_add(bytes.len());
            }
            add_phase_ns!(content_read_ns, content_start);

            // Already at the limit: probe one more candidate to distinguish
            // "exactly limit" from "more matches were dropped".
            if hits.len() >= limit {
                let verify_start = metrics.as_ref().map(|_| Instant::now());
                let matched = compiled.iter().all(|re| re.is_match(&text));
                add_phase_ns!(verify_match_ns, verify_start);
                if matched {
                    truncated = true;
                    break 'files;
                }
                continue;
            }

            // Verify the full query first (implicit AND over all patterns).
            let verify_start = metrics.as_ref().map(|_| Instant::now());
            let verified = compiled.iter().all(|re| re.is_match(&text));
            add_phase_ns!(verify_match_ns, verify_start);
            if !verified {
                continue;
            }
            let collect_start = metrics.as_ref().map(|_| Instant::now());
            // Only verified files that actually enter hit collection need
            // line starts; no-hit files and post-limit lookahead probes build
            // no line table at all (#175). This work is now accounted in
            // `hit_collect_ns` rather than `content_read_ns`.
            let line_starts = line_starts(bytes);
            if let Some(m) = metrics.as_deref_mut() {
                m.line_table_builds += 1;
            }
            files_matched.insert(id);

            // Collect and sort all hits of this file before applying the
            // global limit, so search(N) is always a prefix of search(N+M).
            let mut file_hits: Vec<SearchHit> = Vec::new();
            let mut file_truncated = false;
            for re in &compiled {
                let mut count = 0usize;
                for m in re.find_iter(&text) {
                    if check_deadline() {
                        return Err(SearchDeadlineExceeded {
                            scanned_files: scanned,
                            candidate_files,
                        }
                        .into());
                    }
                    // Probe one past the cap: only a real extra match marks
                    // this file as truncated.
                    if count >= PER_FILE_MATCH_CAP {
                        file_truncated = true;
                        break;
                    }
                    let start = m.start();
                    let line_idx = match line_starts.binary_search(&start) {
                        Ok(i) => i,
                        Err(i) => i.saturating_sub(1),
                    };
                    let line_no = line_idx as u32 + 1;
                    let line_start = line_starts[line_idx];
                    let line_end = line_starts.get(line_idx + 1).copied().unwrap_or(text.len());
                    let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
                    let col = (start - line_start) as u32 + 1;
                    if !seen.insert((meta.path.clone(), line_no, col)) {
                        count += 1;
                        continue;
                    }
                    let match_end_in_line = m
                        .end()
                        .min(line_end)
                        .saturating_sub(line_start)
                        .min(line_text.len());
                    let (snippet_text, highlight) =
                        snippet(line_text, start - line_start, match_end_in_line, 200);
                    file_hits.push(SearchHit {
                        path: meta.path.clone(),
                        line: line_no,
                        col,
                        start_byte: start as u32,
                        end_byte: m.end() as u32,
                        text: snippet_text,
                        kind: "match".to_string(),
                        highlight_start: highlight.map(|(s, _)| s as u32),
                        highlight_end: highlight.map(|(_, e)| e as u32),
                    });
                    count += 1;
                }
            }
            if file_truncated {
                truncated = true;
            }
            file_hits.sort_by(|a, b| a.line.cmp(&b.line).then(a.col.cmp(&b.col)));
            let mut hit_limit_hit = false;
            for h in file_hits {
                if hits.len() >= limit {
                    truncated = true;
                    hit_limit_hit = true;
                    break;
                }
                hits.push(h);
            }
            add_phase_ns!(hit_collect_ns, collect_start);
            if hit_limit_hit {
                break 'files;
            }
        }

        // Group deterministically: path, then line.
        let sort_start = metrics.as_ref().map(|_| Instant::now());
        hits.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then(a.line.cmp(&b.line))
                .then(a.col.cmp(&b.col))
        });
        add_phase_ns!(final_sort_ns, sort_start);
        if check_deadline() {
            return Err(SearchDeadlineExceeded {
                scanned_files: scanned,
                candidate_files,
            }
            .into());
        }

        let outcome = SearchOutcome {
            hits,
            files_matched: files_matched.len(),
            candidate_files,
            scanned_files: scanned,
            truncated,
            full_scan,
            degraded: false,
        };
        if let Some(m) = metrics {
            m.candidate_files = outcome.candidate_files;
            m.scanned_files = outcome.scanned_files;
            m.files_matched = outcome.files_matched;
            m.hits_returned = outcome.hits.len();
            m.truncated = outcome.truncated;
            m.full_scan = outcome.full_scan;
        }
        Ok(outcome)
    }

    /// Plan conservative file candidates for an opt-in `QueryAst` v1 using
    /// the existing immutable trigram postings (and exact path predicates for
    /// path-only branches). The returned files are a superset of true matches;
    /// unprovable branches (short text, negated text/mixed branches, etc.)
    /// make the whole plan a full scan instead of returning an unsafe empty
    /// candidate set. This is library-only: no HTTP/CLI wiring, no query
    /// fields, and no postings format change.
    pub fn plan_query_ast_candidates(
        &self,
        query: &QueryAst,
    ) -> std::result::Result<AstCandidatePlan, EvalError> {
        self.plan_query_ast_candidates_with_budget(query, DEFAULT_AST_PLANNER_BUDGET)
    }

    /// Plan candidates with explicit work budgets. Budget exhaustion returns
    /// `Ok(AstCandidatePlan { files: None, full_scan: true, budget_hit: true,
    /// degraded_reason: Some(..) })`; it never returns a truncated subset.
    pub fn plan_query_ast_candidates_with_budget(
        &self,
        query: &QueryAst,
        budget: AstPlannerBudget,
    ) -> std::result::Result<AstCandidatePlan, EvalError> {
        validate_query_ast(query)?;
        let file_count = self.snapshot.files.len();
        if file_count > budget.max_universe_files {
            return Ok(degraded_plan(AstPlanDegradedReason {
                kind: AstPlanBudgetKind::UniverseFiles,
                limit: budget.max_universe_files,
                used: file_count,
            }));
        }
        let universe: HashSet<i64> = self.snapshot.files.keys().copied().collect();
        let mut state = PlannerBudgetState::new(&budget);
        let abstract_candidates = match self.eval_ast_candidates(&query.root, &universe, &mut state)
        {
            Ok(value) => value,
            Err(PlanFailure::Budget(reason)) => return Ok(degraded_plan(reason)),
            Err(PlanFailure::Error(error)) => return Err(error),
        };
        match abstract_candidates {
            // A normal (non-budget) full scan uses the all-files marker too:
            // callers must not require the planner to materialize every path.
            AbstractCandidates::All => Ok(AstCandidatePlan {
                files: None,
                full_scan: true,
                budget_hit: false,
                degraded_reason: None,
            }),
            AbstractCandidates::Exact(ids) | AbstractCandidates::Superset(ids) => {
                let files = materialize_candidate_paths(&self.snapshot.files, &ids)?;
                Ok(AstCandidatePlan {
                    files: Some(files),
                    full_scan: false,
                    budget_hit: false,
                    degraded_reason: None,
                })
            }
        }
    }

    fn eval_ast_candidates(
        &self,
        root: &Expr,
        universe: &HashSet<i64>,
        state: &mut PlannerBudgetState<'_>,
    ) -> std::result::Result<AbstractCandidates, PlanFailure> {
        enum Frame<'a> {
            Eval(&'a Expr),
            And,
            Or,
            Not,
        }
        let mut frames = vec![Frame::Eval(root)];
        let mut values: Vec<AbstractCandidates> = Vec::new();
        while let Some(frame) = frames.pop() {
            match frame {
                Frame::Eval(Expr::Text { value, .. }) => {
                    state.note_leaf(format!("text:{value}"))?;
                    let constraint = candidate::literal(value.as_bytes());
                    let abstract_value = match constraint {
                        Constraint::All => AbstractCandidates::All,
                        // Not currently reachable from candidate::literal on
                        // AST v1; keep the conservative empty-proving case.
                        Constraint::None => AbstractCandidates::Superset(HashSet::new()),
                        other => {
                            let docs = self.eval_constraint(&other).map_err(|error| {
                                PlanFailure::Error(EvalError::CandidatePlanStorage {
                                    message: format!("{error:#}"),
                                })
                            })?;
                            match docs {
                                Some(docs) => {
                                    let mut file_ids = HashSet::new();
                                    for doc_id in docs {
                                        if let Some(file_id) = self.snapshot.file_id_for_doc(doc_id)
                                        {
                                            if file_ids.insert(file_id) {
                                                state.note_set_entry()?;
                                            }
                                        }
                                    }
                                    AbstractCandidates::Superset(file_ids)
                                }
                                None => {
                                    // Non-All constraint unexpectedly
                                    // unconstrained: stay conservative.
                                    AbstractCandidates::All
                                }
                            }
                        }
                    };
                    values.push(abstract_value);
                }
                Frame::Eval(Expr::File { value, .. }) => {
                    state.note_leaf(format!("file:{value}"))?;
                    let re = RegexBuilder::new(value)
                        .case_insensitive(true)
                        .build()
                        .map_err(|error| EvalError::InvalidPathPattern {
                            value: value.clone(),
                            message: error.to_string(),
                        })?;
                    state.charge_file_regex_scans(self.snapshot.files.len())?;
                    let mut file_ids = HashSet::new();
                    for (file_id, meta) in &self.snapshot.files {
                        if re.is_match(&meta.path) && file_ids.insert(*file_id) {
                            state.note_set_entry()?;
                        }
                    }
                    values.push(AbstractCandidates::Exact(file_ids));
                }
                Frame::Eval(Expr::Not { inner }) => {
                    frames.push(Frame::Not);
                    frames.push(Frame::Eval(inner));
                }
                Frame::Eval(Expr::And { left, right }) => {
                    frames.push(Frame::And);
                    frames.push(Frame::Eval(right));
                    frames.push(Frame::Eval(left));
                }
                Frame::Eval(Expr::Or { left, right }) => {
                    state.note_or_term()?;
                    frames.push(Frame::Or);
                    frames.push(Frame::Eval(right));
                    frames.push(Frame::Eval(left));
                }
                Frame::Not => {
                    let inner = pop_candidate_value(&mut values, "candidate plan Not operand")?;
                    let value = match inner {
                        AbstractCandidates::Exact(ids) => {
                            let out: HashSet<i64> = universe.difference(&ids).copied().collect();
                            state.note_set_entries(out.len())?;
                            AbstractCandidates::Exact(out)
                        }
                        // Complement of a superset is not a superset of the
                        // true complement; only full scan is safe.
                        AbstractCandidates::Superset(_) | AbstractCandidates::All => {
                            AbstractCandidates::All
                        }
                    };
                    values.push(value);
                }
                Frame::And => {
                    let right =
                        pop_candidate_value(&mut values, "candidate plan And right operand")?;
                    let left = pop_candidate_value(&mut values, "candidate plan And left operand")?;
                    let value = and_candidates(left, right);
                    state.note_candidate_set(&value)?;
                    values.push(value);
                }
                Frame::Or => {
                    let right =
                        pop_candidate_value(&mut values, "candidate plan Or right operand")?;
                    let left = pop_candidate_value(&mut values, "candidate plan Or left operand")?;
                    let value = or_candidates(left, right);
                    state.note_candidate_set(&value)?;
                    values.push(value);
                }
            }
        }
        let value = finish_candidate_result(&mut values)?;
        Ok(value)
    }

    /// Evaluate a trigram constraint across all segments.
    /// `None` means unconstrained (every file is a candidate).
    fn eval_constraint(&self, c: &Constraint) -> Result<Option<HashSet<u32>>> {
        match c {
            Constraint::All => Ok(None),
            _ => {
                let mut union: HashSet<u32> = HashSet::new();
                for seg in &self.snapshot.segments {
                    // Load-time validation already covered these bytes: do not
                    // re-walk the gram table on every query.
                    let idx = TrigramIndex::from_validated(&seg.mmap[..], seg.header);
                    let mut hits = eval_in_segment(&idx, c)?;
                    // Hide postings superseded by a newer generation, then
                    // still verify against content.bin before reporting.
                    hits.retain(|d| doc_is_current(&self.snapshot.doc_states, *d, seg.seq));
                    union.extend(hits);
                }
                Ok(Some(union))
            }
        }
    }

    /// File contents from the immutable content pack. Paths not in the
    /// snapshot are an error (404 at the API).
    pub fn read_file(&self, rel: &str) -> Result<Vec<u8>> {
        let meta = self
            .store
            .file_by_path(rel)?
            .with_context(|| format!("file not found: {rel}"))?;
        self.read_file_meta(&meta)
    }

    /// Read content bytes for an already-resolved snapshot `FileMeta` without
    /// another SQLite lookup.
    pub fn read_file_meta(&self, meta: &FileMeta) -> Result<Vec<u8>> {
        let bytes = self
            .content_bytes(meta)
            .with_context(|| format!("content missing for {}", meta.path))?;
        Ok(bytes.to_vec())
    }

    /// A bounded page of `FileMeta` in deterministic `(path, id)` order from
    /// the already-loaded immutable snapshot. Clones at most `limit` metadata
    /// rows; no full-table SQL query or per-request full sort is performed.
    pub fn file_metas_in_order_page(&self, start: usize, limit: usize) -> Vec<FileMeta> {
        if limit == 0 || start >= self.snapshot.file_scan_order.len() {
            return Vec::new();
        }
        let end = start
            .saturating_add(limit)
            .min(self.snapshot.file_scan_order.len());
        self.snapshot.file_scan_order[start..end]
            .iter()
            .filter_map(|id| self.snapshot.files.get(id).cloned())
            .collect()
    }

    /// Binary-search the already-loaded `(path, id)` scan order for a stable
    /// cursor resume position: first path `>= path` when `inclusive`, else
    /// first path `> path`. O(log F) in-memory path comparisons, no SQL scan.
    pub fn file_scan_resume_index(&self, path: &str, inclusive: bool) -> usize {
        let order = &self.snapshot.file_scan_order;
        let mut lo = 0usize;
        let mut hi = order.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_path = self
                .snapshot
                .files
                .get(&order[mid])
                .map(|meta| meta.path.as_str())
                .unwrap_or("");
            let before = if inclusive {
                mid_path < path
            } else {
                mid_path <= path
            };
            if before {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn content_bytes(&self, meta: &FileMeta) -> Option<&[u8]> {
        if meta.content_length == 0 {
            return Some(&[]);
        }
        let pack = self.snapshot.content.get(&meta.content_pack)?;
        let start = meta.content_offset as usize;
        let end = start.checked_add(meta.content_length as usize)?;
        pack.get(start..end)
    }

    /// Loaded-snapshot file metadata for ownership validation (#104). This is
    /// crate-private so external callers cannot mix a Store with another
    /// snapshot's metadata through the location helper.
    pub(crate) fn loaded_file_meta(&self, file_id: i64) -> Option<&FileMeta> {
        self.snapshot.files.get(&file_id)
    }

    /// Loaded-snapshot immutable file bytes for ownership validation (#104).
    pub(crate) fn loaded_file_bytes(&self, meta: &FileMeta) -> Option<&[u8]> {
        self.content_bytes(meta)
    }

    /// Directory listing derived from the immutable snapshot directory index.
    pub fn tree(&self, prefix: &str, depth: usize) -> Vec<TreeEntry> {
        self.tree_with_work(prefix, depth).0
    }

    /// Same as `tree`, with bounded work counters for diagnostics/benchmarks.
    pub fn tree_with_work(&self, prefix: &str, depth: usize) -> (Vec<TreeEntry>, TreeQueryWork) {
        self.snapshot
            .tree_index
            .query(prefix, depth, &self.snapshot.files)
    }

    /// Bounded direct-children page (`depth == 1` only) of the immutable
    /// directory index. Returns `(entries, has_more, work)`; no full child
    /// scan or sort is performed for a page.
    pub fn tree_page(
        &self,
        prefix: &str,
        limit: usize,
        after: Option<&TreePageCursor>,
    ) -> (Vec<TreeEntry>, bool, TreeQueryWork) {
        self.snapshot
            .tree_index
            .query_page(prefix, limit, after, &self.snapshot.files)
    }

    /// Bounded recursive descendant-directory Top-K over the immutable
    /// snapshot directory index (#120).
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`DirectoryDescendantQueryError::SnapshotMismatch`] and never falls
    /// back to CURRENT. `directory` is normalized with the shared canonical
    /// relative-path rules (`""`/`.`/leading/trailing/duplicate separators
    /// and `.`/`..` resolve to the same canonical directory; escaping `..` or
    /// NUL/>4096 bytes is a typed `InvalidDirectory`). Only descendant
    /// directories are returned: the queried directory itself and all files
    /// are excluded, and `"a/b"` matches `"a/b/..."` but never `"a/bc/..."`
    /// (segment-boundary prefix). Entries are canonical normalized paths
    /// ordered by UTF-8 bytes ascending; a single `K + 1` lookahead proves
    /// `truncated` (never a total count). `limit` defaults to
    /// [`DEFAULT_DIRECTORY_DESCENDANT_LIMIT`] and must be
    /// `1..=MAX_DIRECTORY_DESCENDANT_LIMIT`; invalid input is never clamped.
    /// Query work is one lower-bound binary search plus at most K+1
    /// sequential path checks over the snapshot-shared sorted directory list;
    /// the one-time build of that list is preprocessing accounted separately
    /// in [`DirectoryIndexStats`], not query work. `work.paths_accessed` is
    /// the actual query-time directory-path access count (unrelated paths
    /// are not touched). Old `tree`/`tree_page`/path-prefix behavior is
    /// unchanged.
    pub fn directory_descendant_top_k(
        &self,
        snapshot_id: &str,
        directory: &str,
        limit: Option<usize>,
    ) -> std::result::Result<DirectoryDescendantTopKPage, DirectoryDescendantQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(DirectoryDescendantQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_DIRECTORY_DESCENDANT_LIMIT);
        let (canonical, entries, truncated, work) = self
            .snapshot
            .tree_index
            .query_descendant_directories_top_k(directory, limit)?;
        Ok(DirectoryDescendantTopKPage {
            snapshot_id: self.snapshot_id().to_string(),
            directory: canonical,
            limit,
            entries,
            truncated,
            work,
        })
    }

    /// Build-time memory/count summary of the shared directory index.
    pub fn directory_index_stats(&self) -> DirectoryIndexStats {
        self.snapshot.tree_index.stats()
    }

    /// Bounded path-prefix Quick Open Top-K over the immutable path index.
    ///
    /// Matches normalized workspace file paths with a raw, non-segment
    /// case-sensitive byte prefix (`a` also matches `ab`; no
    /// basename-only/substring/symbol/directory semantics), ranks by path
    /// ascending, returns at most `limit` entries (default
    /// [`DEFAULT_PATH_PREFIX_LIMIT`], hard cap [`MAX_PATH_PREFIX_LIMIT`]) and
    /// reports bounded access work: at most `ceil(log2(F + 1))` binary-search
    /// probes plus at most `limit + 1` sequential path checks, without
    /// scanning or sorting unrelated paths.
    pub fn file_path_prefix_top_k(
        &self,
        prefix: &str,
        limit: Option<usize>,
    ) -> Result<PathPrefixPage> {
        self.file_path_prefix_page(prefix, limit, None)
    }

    /// Raw path-prefix page with an optional keyset continuation `after` path
    /// (exclusive). Reuses the immutable sorted path index and reports
    /// O(log F + limit) path-access work; no full match collection or SQL
    /// metadata query is performed.
    pub fn file_path_prefix_page(
        &self,
        prefix: &str,
        limit: Option<usize>,
        after: Option<&str>,
    ) -> Result<PathPrefixPage> {
        let limit = limit.unwrap_or(DEFAULT_PATH_PREFIX_LIMIT);
        if !(1..=MAX_PATH_PREFIX_LIMIT).contains(&limit) {
            anyhow::bail!(
                "path prefix limit {limit} must be between 1 and {MAX_PATH_PREFIX_LIMIT}"
            );
        }
        if prefix.len() > 4096 {
            anyhow::bail!("path prefix exceeds 4096 bytes");
        }
        let (entries, truncated, work) = self.snapshot.tree_index.query_path_prefix_after(
            prefix,
            after,
            limit,
            &self.snapshot.files,
        );
        Ok(PathPrefixPage {
            prefix: prefix.to_string(),
            limit,
            entries,
            truncated,
            work,
        })
    }

    /// Bounded exact-basename Top-K over the immutable snapshot path table
    /// (#86). Only the exact final path segment is matched as a literal
    /// value: case-sensitive, no Unicode normalization, and `%`/`_`/`*` are
    /// ordinary characters. Empty queries, path separators (`/` or `\`), NUL
    /// bytes, or queries longer than [`MAX_BASENAME_BYTES`] are rejected.
    /// `limit` defaults to [`DEFAULT_BASENAME_LIMIT`] and must be
    /// `1..=MAX_BASENAME_LIMIT`; malformed values are errors, never clamped.
    /// The returned page contains no total count and no continuation cursor;
    /// ranking is full normalized path ascending and `truncated` is decided by
    /// a single `K + 1` lookahead. The sorted basename bucket is built once per
    /// immutable snapshot (shared across readers), so query work is one bucket
    /// lookup plus at most `limit + 1` candidate reads, independent of the
    /// number of same-name files beyond that lookahead and of unrelated files.
    pub fn file_basename_top_k(
        &self,
        basename: &str,
        limit: Option<usize>,
    ) -> Result<BasenameTopKPage> {
        let limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
        let (entries, truncated, work) =
            self.snapshot
                .tree_index
                .query_basename_top_k(basename, limit, &self.snapshot.files)?;
        Ok(BasenameTopKPage {
            basename: basename.to_string(),
            limit,
            entries,
            truncated,
            work,
        })
    }

    /// Opt-in fixed-snapshot, explicit-pin, exact-mount exact-basename Top-K
    /// library query (#278).
    ///
    /// `snapshot_id` must exactly equal this loaded searcher's snapshot id
    /// (no CURRENT fallback, trim or normalization); mismatches return typed
    /// [`BasenameMountQueryError::SnapshotMismatch`]. `mount` must be exactly
    /// one canonical literal mount identity present in this snapshot's
    /// validated #272 workspace mount catalog and captured selection; empty,
    /// non-normalized, unknown, unselected or unavailable/unsupported catalog
    /// states return typed errors and never fall back to unfiltered results.
    /// Matching is the original exact literal basename semantics (case
    /// sensitive, no Unicode normalization, `%`/`_`/`*` ordinary, no path
    /// separators/trim), ordered by full normalized path UTF-8 bytes ascending
    /// with the same default/limit bounds and single `K + 1` scoped lookahead.
    /// Only files whose longest segment-boundary owner is `mount` are
    /// candidates; other mounts/newer CURRENT/worktree/Git state are never
    /// read. Query work is accounted separately: selector validation performs
    /// an `O(len(mount))` path check plus real binary-search mount identity
    /// probes over the already sorted catalog (and, on explicit-capture
    /// snapshots, over strictly sorted `selected_mounts`), reported in
    /// `BasenameMountTopKWork::selector_validation_probes` (or carried by
    /// applicable typed errors; early pin/empty/invalid/catalog errors report
    /// 0 identity probes); the scoped index then performs one mount-scope
    /// lookup, one scoped bucket lookup and at most `limit + 1` scoped row
    /// reads with zero query-time ownership or path comparisons. Load-time
    /// memory/build cost is reported by `directory_index_stats()` and normal
    /// unscoped [`Self::file_basename_top_k`] is unchanged.
    pub fn file_basename_top_k_in_mount(
        &self,
        snapshot_id: &str,
        mount: &str,
        basename: &str,
        limit: Option<usize>,
    ) -> std::result::Result<BasenameMountTopKPage, BasenameMountQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(BasenameMountQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let (_, selector_validation_probes) = self
            .resolve_mount_scope_selector_with_probes(mount)
            .map_err(BasenameMountQueryError::from)?;
        let limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
        let (entries, truncated, work) = self.snapshot.tree_index.query_basename_top_k_in_mount(
            mount,
            basename,
            limit,
            &self.snapshot.files,
            selector_validation_probes,
        )?;
        Ok(BasenameMountTopKPage {
            snapshot_id: self.snapshot_id().to_string(),
            mount: mount.to_string(),
            basename: basename.to_string(),
            limit,
            entries,
            truncated,
            work,
        })
    }

    /// Bounded literal basename-prefix Top-K over the immutable snapshot
    /// (#89). `snapshot_id` is a required explicit pin and must equal this
    /// loaded searcher's snapshot; a mismatch returns typed
    /// [`BasenamePrefixQueryError::SnapshotMismatch`] and never falls back to
    /// CURRENT or another generation. The prefix matches only the final path
    /// segment bytes: case-sensitive, no trim, no Unicode normalization and
    /// `%`, `_`, `*` are ordinary characters; parent directory names never
    /// match. Results are ordered by basename UTF-8 bytes ascending, then by
    /// full normalized path ascending, with a single `K + 1` row lookahead for
    /// `truncated`. `limit` defaults to [`DEFAULT_BASENAME_LIMIT`] and must be
    /// `1..=MAX_BASENAME_LIMIT`; invalid input returns typed errors and is
    /// never clamped. No total count or continuation cursor is returned.
    pub fn file_basename_prefix_top_k(
        &self,
        snapshot_id: &str,
        prefix: &str,
        limit: Option<usize>,
    ) -> std::result::Result<BasenamePrefixTopKPage, BasenamePrefixQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(BasenamePrefixQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
        let (entries, truncated, work) = self.snapshot.tree_index.query_basename_prefix_top_k(
            prefix,
            limit,
            &self.snapshot.files,
        )?;
        Ok(BasenamePrefixTopKPage {
            snapshot_id: self.snapshot_id().to_string(),
            prefix: prefix.to_string(),
            limit,
            entries,
            truncated,
            work,
        })
    }

    /// Bounded fixed-snapshot symbol-name prefix Top-K candidate identity
    /// query (#102). `snapshot_id` is a required explicit pin and must equal
    /// this loaded searcher's snapshot; a mismatch returns typed
    /// [`SymbolPrefixQueryError::SnapshotMismatch`] and never switches to
    /// CURRENT or consults the worktree. The prefix is matched literally and
    /// case-sensitively as UTF-8 bytes against `symbols.name` (no trim, no
    /// Unicode normalization, `%`/`_`/`*` ordinary characters), using the
    /// existing `idx_symbols_name` index range predicate and no query-time
    /// sort/full scan. Results are ordered by `name` bytes ascending then
    /// stable `symbols.id` ascending; equal names with different identities
    /// are never merged. Only identity fields (`symbol_id`, `name`, `scheme`,
    /// `kind`, `lang`, `container`) are returned; no location is fabricated
    /// or used to filter candidates. `limit` defaults to
    /// [`DEFAULT_SYMBOL_PREFIX_LIMIT`] and must be `1..=MAX_SYMBOL_PREFIX_LIMIT`;
    /// invalid input is a typed error and is never clamped. A single K+1
    /// lookahead row decides `truncated`; no total count or continuation
    /// cursor is returned.
    pub fn symbol_name_prefix_top_k(
        &self,
        snapshot_id: &str,
        prefix: &str,
        limit: Option<usize>,
    ) -> std::result::Result<SymbolPrefixTopKPage, SymbolPrefixQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(SymbolPrefixQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
        let (entries, truncated, work) =
            crate::symbol_prefix::query_symbol_name_prefix_top_k(self.store.conn(), prefix, limit)?;
        Ok(SymbolPrefixTopKPage {
            snapshot_id: self.snapshot_id().to_string(),
            prefix: prefix.to_string(),
            limit,
            entries,
            truncated,
            work,
        })
    }

    /// Bounded fixed-snapshot resumable literal symbol-name prefix pages
    /// (#318). This explicit library entry is separate from the #102
    /// [`Self::symbol_name_prefix_top_k`] Top-K query and the legacy
    /// `/symbols` offset/substring/qualified APIs; it does not change HTTP,
    /// CLI, MCP, Web, context, retention/default serving, or the index
    /// format/schema.
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`SymbolPrefixPageError::SnapshotMismatch`] before any limit, prefix or
    /// cursor validation and never switches to CURRENT or consults the
    /// worktree. `prefix` has the same literal UTF-8 byte semantics and input
    /// bounds as #102: non-empty, <=4096 bytes, no NUL, no trim/case-folding/
    /// Unicode normalization, and `%`, `_`, `*` are ordinary characters.
    /// `request.limit` defaults to 20 via [`SymbolPrefixPageRequest::default`]
    /// and must be `1..=100`; invalid input is a typed error and is never
    /// clamped.
    ///
    /// Results are keyset pages ordered by `name` UTF-8 bytes ascending and
    /// `symbol_id` ascending, with equal names and distinct ids never
    /// merged. Only stored identity fields are returned; no location is joined
    /// or used to filter, and all existing symbol ids are preserved. A single
    /// `limit + 1` lookahead decides `Truncated` vs `Exhausted`; there is no
    /// total/exact count.
    ///
    /// Continuation is stateless: `next_cursor` is a bounded self-contained
    /// opaque ASCII token bound to the cursor version, exact snapshot pin,
    /// exact prefix, fixed sort descriptor and last `(name, symbol_id)` key.
    /// It carries no server session/global cache and decodes its key through
    /// one primary-key lookup in the pinned immutable snapshot, verifying both
    /// the key name hash and prefix range. Corrupt/tampered, cross-pin,
    /// cross-prefix and invalid-key tokens are typed errors and never silently
    /// restart or re-pin. Replaying a legal token (same or changed valid page
    /// size) continues strictly after the same key; page size is not bound in
    /// the token and no automatic skipping occurs. First-page `Exhausted` with
    /// no entries is a proven no-match for the fixed snapshot/prefix; an empty
    /// continuation `Exhausted` tail only proves no remaining entries after
    /// that key.
    ///
    /// Continuation uses two bounded `idx_symbols_name` seeks: first
    /// `name = last_name AND id > last_id`, then only if needed
    /// `name > last_name AND name < upper`, with independent hard caps whose
    /// combined candidate rows never exceed `limit + 1`, no `OFFSET`/`LIKE`/
    /// temporary sort/full scan, and real SQLite VM-step/row work reported
    /// per segment in [`SymbolPrefixPageWork`].
    pub fn symbol_name_prefix_page(
        &self,
        snapshot_id: &str,
        prefix: &str,
        request: SymbolPrefixPageRequest,
    ) -> std::result::Result<SymbolPrefixPage, SymbolPrefixPageError> {
        if snapshot_id != self.snapshot_id() {
            return Err(SymbolPrefixPageError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        crate::symbol_prefix_page::query_symbol_name_prefix_page(
            self.store.conn(),
            self.snapshot_id(),
            prefix,
            request.limit,
            request.cursor.as_deref(),
        )
    }

    /// Bounded fixed-snapshot literal symbol-name substring Top-K candidate
    /// identity query (#108).
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`SymbolSubstringQueryError::SnapshotMismatch`] before any limit or
    /// substring validation and never switches to CURRENT or consults the
    /// worktree. `substring` is matched literally and case-sensitively against
    /// the original UTF-8 `symbols.name` string with no trim, case folding or
    /// Unicode normalization; `%`, `_`, `+`, `*` are ordinary characters.
    /// Same-name identities are never merged; results are in `(name UTF-8
    /// bytes ascending, symbol_id ascending)` order and contain only identity
    /// fields (no location lookup/join/filter).
    ///
    /// The query streams one bounded ordered cursor over the existing
    /// `idx_symbols_name` order (no re-seek/keyset loop) and applies an
    /// independent hard scan budget
    /// [`MAX_SYMBOL_SUBSTRING_SCAN_ROWS`]; it never uses `LIKE`, `OFFSET`,
    /// `COUNT(*)`, an unbounded scan or a temporary sort. The explicit
    /// `outcome` separates [`SymbolSubstringOutcome::Complete`] (cursor
    /// exhausted; no more matches), [`SymbolSubstringOutcome::Truncated`]
    /// (K+1th match observed; more match provably exists) and
    /// [`SymbolSubstringOutcome::BudgetExhausted`] (fixed scan budget reached
    /// first; whether more matches exist is unknown and must not be treated as
    /// "no such symbol"). `limit` defaults to
    /// [`DEFAULT_SYMBOL_SUBSTRING_LIMIT`] and must be
    /// `1..=MAX_SYMBOL_SUBSTRING_LIMIT`; invalid input returns typed errors and
    /// is never clamped. `work` reports scanned rows, matched rows, returned
    /// entries, cursor probes and SQLite VM steps separately.
    pub fn symbol_name_substring_top_k(
        &self,
        snapshot_id: &str,
        substring: &str,
        limit: Option<usize>,
    ) -> std::result::Result<SymbolSubstringTopKPage, SymbolSubstringQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(SymbolSubstringQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_SYMBOL_SUBSTRING_LIMIT);
        let (entries, outcome, work) = crate::symbol_substring::query_symbol_name_substring_top_k(
            self.store.conn(),
            substring,
            limit,
        )?;
        Ok(SymbolSubstringTopKPage {
            snapshot_id: self.snapshot_id().to_string(),
            substring: substring.to_string(),
            limit,
            entries,
            outcome,
            work,
        })
    }

    /// Bounded fixed-snapshot qualified symbol exact Top-K query (#118).
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`SymbolQualifiedQueryError::SnapshotMismatch`] before validating other
    /// inputs and never switches to CURRENT or consults the worktree.
    /// `container` and `name` are two independent literal inputs: no `::`/`.`.
    /// text splitting, classification guessing, trimming, case folding or
    /// Unicode normalization is performed, and an empty/missing container is
    /// rejected (never a name-only full-repository fallback). Only rows whose
    /// stored `container` and `name` both equal the inputs are returned; rows
    /// whose stored container metadata is NULL/empty are never matched or
    /// guessed, and are reported explicitly (outcome
    /// [`SymbolQualifiedOutcome::MissingQualificationMetadata`] when no exact
    /// match exists, or `work.unqualified_container_rows` when matches do).
    /// Results are ordered by stable `symbols.id` ascending and equal-name/
    /// equal-container identities are never merged.
    ///
    /// The query streams one bounded ordered cursor over the existing
    /// `idx_symbols_name` equality lookup for the exact name, filters by exact
    /// stored container, and hard-caps inspected same-name rows at
    /// [`MAX_SYMBOL_QUALIFIED_SCAN_ROWS`]; unrelated names are never scanned.
    /// The explicit outcome distinguishes
    /// [`Complete`](SymbolQualifiedOutcome::Complete),
    /// [`Truncated`](SymbolQualifiedOutcome::Truncated) (K+1th match observed),
    /// [`BudgetExhausted`](SymbolQualifiedOutcome::BudgetExhausted) (fixed
    /// scan budget reached first; unknown whether more matches exist) and
    /// [`MissingQualificationMetadata`](SymbolQualifiedOutcome::MissingQualificationMetadata).
    /// `limit` defaults to [`DEFAULT_SYMBOL_QUALIFIED_LIMIT`] and must be
    /// `1..=MAX_SYMBOL_QUALIFIED_LIMIT`; invalid input is a typed error and is
    /// never clamped. Only identity fields are returned; no location is
    /// fabricated or used to filter candidates.
    pub fn symbol_name_qualified_top_k(
        &self,
        snapshot_id: &str,
        container: &str,
        name: &str,
        limit: Option<usize>,
    ) -> std::result::Result<SymbolQualifiedTopKPage, SymbolQualifiedQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(SymbolQualifiedQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_SYMBOL_QUALIFIED_LIMIT);
        let (entries, outcome, work) = crate::symbol_qualified::query_symbol_name_qualified_top_k(
            self.store.conn(),
            container,
            name,
            limit,
        )?;
        Ok(SymbolQualifiedTopKPage {
            snapshot_id: self.snapshot_id().to_string(),
            container: container.to_string(),
            name: name.to_string(),
            limit,
            entries,
            outcome,
            work,
        })
    }

    /// Bounded fixed-snapshot whole-file single-line literal search (#154).
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`FileLiteralQueryError::SnapshotMismatch`] before validating other
    /// inputs and never switches to CURRENT, `HEAD` or the worktree.
    /// `path` is an exact literal normalized index-relative path (non-empty
    /// `<= 4096` UTF-8 bytes, `/`-separated, no NUL/control/backslash/colon,
    /// absolute, traversal or empty components; Unicode, spaces, literal `%`
    /// and `+` and NFC/NFD stay ordinary characters and no trim/case folding/
    /// normalization/percent decoding is performed). `needle` is a non-empty
    /// case-sensitive single-line UTF-8 literal `<= 4096` bytes without NUL,
    /// CR or LF; no glob/regex/search expression is interpreted. `limit`
    /// defaults to [`DEFAULT_FILE_LITERAL_LIMIT`] and must be
    /// `1..=MAX_FILE_LITERAL_LIMIT`; invalid inputs are typed errors and are
    /// never clamped.
    ///
    /// Only the one requested file's already-loaded immutable content pack
    /// range is read; unrelated files are never opened or scanned and the
    /// worktree/`HEAD`/`CURRENT`/other snapshots are never consulted. A file
    /// absent from this snapshot (including files skipped at capture time) is
    /// typed [`FileLiteralQueryError::FileNotFound`]; a metadata row whose
    /// content range is unavailable is typed
    /// [`FileLiteralQueryError::ContentMissing`]. Content that is not valid
    /// UTF-8 (or would exceed the byte budget with an invalid prefix) is
    /// typed [`FileLiteralQueryError::UnsupportedEncoding`], and content with
    /// a NUL byte in the first 8 KiB (the existing capture binary sniff) is
    /// typed [`FileLiteralQueryError::BinaryContent`]; lossy text coordinates
    /// are never produced.
    ///
    /// Matches are every 0-based raw byte start whose bytes equal `needle`
    /// exactly, reported ascending with overlapping same-line matches kept.
    /// Coordinates are 0-based half-open UTF-16 line/character using the
    /// existing EOL contract (only `\n` starts a line; CRLF `\r` stays on the
    /// previous line; a bare `\r` is an ordinary character) plus raw
    /// `byte_start`/`byte_end`; no line text is returned. The single pass is
    /// bounded by [`MAX_FILE_LITERAL_SCAN_BYTES`] (8 MiB, matching the default
    /// capture `max_file_size`) and observes at most K+1 matches:
    /// [`Complete`](FileLiteralOutcome::Complete) proves EOF with at most K
    /// matches, [`Truncated`](FileLiteralOutcome::Truncated) proves more
    /// matches via the K+1th lookahead without a total, and
    /// [`BudgetExhausted`](FileLiteralOutcome::BudgetExhausted) says the scan
    /// stopped at the byte budget before EOF/K+1 (empty entries there are not
    /// a proven no-match). No cursor, pagination, HTTP or UI is provided.
    pub fn file_literal_find(
        &self,
        snapshot_id: &str,
        path: &str,
        needle: &str,
        limit: Option<usize>,
    ) -> std::result::Result<FileLiteralPage, FileLiteralQueryError> {
        use crate::file_literal::{
            find_file_literal, validate_file_literal_limit, validate_file_literal_needle,
            validate_file_literal_path,
        };
        if snapshot_id != self.snapshot_id() {
            return Err(FileLiteralQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_FILE_LITERAL_LIMIT);
        validate_file_literal_limit(limit)?;
        validate_file_literal_path(path)?;
        validate_file_literal_needle(needle)?;
        let meta = self
            .store
            .file_by_path(path)
            .map_err(|error| FileLiteralQueryError::Storage {
                message: error.to_string(),
            })?
            .ok_or_else(|| FileLiteralQueryError::FileNotFound {
                path: path.to_string(),
            })?;
        if meta.path != path {
            return Err(FileLiteralQueryError::FileNotFound {
                path: path.to_string(),
            });
        }
        let Some(content) = self.content_bytes(&meta) else {
            return Err(FileLiteralQueryError::ContentMissing {
                path: path.to_string(),
            });
        };
        find_file_literal(content, snapshot_id, path, needle, limit)
    }

    /// Bounded fixed-snapshot single-identity location lookup (#104).
    ///
    /// `snapshot_id` is a required explicit pin and must equal this loaded
    /// searcher's snapshot; a mismatch returns typed
    /// [`SymbolLocationQueryError::SnapshotMismatch`] and never switches to
    /// CURRENT, consults the worktree, or looks up by name/alias in another
    /// snapshot. The lookup is exact by `symbol_id` only: an unknown id is a
    /// separate typed [`SymbolLocationQueryError::UnknownSymbol`], while a
    /// known identity with no readable local location (orphan/external or
    /// only rejected candidate rows) returns
    /// [`SymbolLocationResolution::NoReadableLocation`].
    ///
    /// Candidate rows are restricted to this identity through
    /// `idx_symloc_symbol`, inspected in ascending stable location-id order up
    /// to [`MAX_SYMBOL_LOCATION_ROWS`], and validated against the already-loaded
    /// snapshot (file identity/hash/size/pack, normalized repo-relative path,
    /// manifest-root containment, half-open byte bounds and UTF-8 boundaries).
    /// Selected policy: a valid `definition` wins; otherwise the lowest-id
    /// valid `declaration`, then the lowest-id valid other readable role, is
    /// returned with its raw stored role (never relabeled as definition).
    /// `work` reports the exact identity/location row access counts and SQLite
    /// VM steps; no full candidate list or batch lookup is performed, and no
    /// conversion to 0-based UTF-16 line/character coordinates is done.
    pub fn symbol_location_by_id(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
    ) -> std::result::Result<SymbolLocationResolution, SymbolLocationQueryError> {
        self.symbol_location_by_id_with_budget(snapshot_id, symbol_id, None)
    }

    /// Same as [`Self::symbol_location_by_id`], with an optional cooperative
    /// read budget hook used by the bounded context batch (#270). The hook is
    /// consulted immediately before a new per-file line-start index is built
    /// over the pinned content bytes, and charged with the actual bytes after
    /// that scan; reuse of an already-built index within one lookup is not
    /// charged twice. Cheaply rejected candidates, unknown identities and
    /// identities with no candidate rows perform no content scan and never
    /// call the hook; charging follows actual scans, not the final status, so
    /// an invalid candidate that triggers a scan and later fails validation
    /// (yielding `no_readable_location`) is still charged its actual bytes.
    /// Callers with no shared budget pass `None`, leaving the public GET
    /// contract unchanged.
    pub fn symbol_location_by_id_with_budget(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        budget: Option<&mut dyn SearchReadBudget>,
    ) -> std::result::Result<SymbolLocationResolution, SymbolLocationQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(SymbolLocationQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        crate::symbol_location::query_symbol_location_by_id(self, symbol_id, budget)
    }

    /// Bounded fixed-snapshot selected-symbol details with multi-location
    /// evidence (#284).
    ///
    /// `snapshot_id` is an explicit pin checked before options or symbol
    /// lookup; mismatch never falls back to another generation or CURRENT.
    /// `symbol_id` is selected by the `symbols` primary key only (never by
    /// name/alias or other-snapshot guessing). The returned metadata is the
    /// exact persisted row metadata (row `origin`/`confidence`/linkage fields
    /// are not per-location attribution and absent `signature`/`params`/
    /// `scope` values stay `None`). `locations` lists this symbol's validated
    /// raw `symbol_locations` rows in ascending `location_id` order with raw
    /// role/origin/confidence and raw 1-based byte line/column coordinates;
    /// there is no origin filter. Reads are bounded by explicit
    /// [`SymbolDetailsOptions`] (location rows via SQL `LIMIT K+1`, compact
    /// core JSON output bytes and pinned line-index/source bytes), and rows
    /// are validated against frozen snapshot content with shared per-file
    /// line-index cache reuse. Invalid/unread/budgeted rows are exposed
    /// through typed `partial` and work counts; no cursor/session/auto-pager
    /// is provided.
    pub fn symbol_details(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        options: SymbolDetailsOptions,
    ) -> std::result::Result<SymbolDetails, SymbolDetailsQueryError> {
        self.symbol_details_with_budget(snapshot_id, symbol_id, options, None)
    }

    /// Same as [`Self::symbol_details`], with an optional cooperative shared
    /// [`SearchReadBudget`] hook charged only for actual per-file line-start
    /// index scans over pinned content bytes. Same-file candidate rows reuse
    /// one cached line index and are not charged twice; internal
    /// `max_source_read_bytes` admission happens before the external hook.
    pub fn symbol_details_with_budget(
        &self,
        snapshot_id: &str,
        symbol_id: i64,
        options: SymbolDetailsOptions,
        budget: Option<&mut dyn SearchReadBudget>,
    ) -> std::result::Result<SymbolDetails, SymbolDetailsQueryError> {
        if snapshot_id != self.snapshot_id() {
            return Err(SymbolDetailsQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id().to_string(),
            });
        }
        crate::symbol_details::query_symbol_details(self, snapshot_id, symbol_id, options, budget)
    }
}

enum PlanFailure {
    Error(EvalError),
    Budget(AstPlanDegradedReason),
}

impl From<EvalError> for PlanFailure {
    fn from(error: EvalError) -> Self {
        Self::Error(error)
    }
}

struct PlannerBudgetState<'a> {
    budget: &'a AstPlannerBudget,
    file_regex_scans: usize,
    or_terms: usize,
    duplicate_terms: usize,
    set_entries: usize,
    seen_leaves: HashMap<String, usize>,
}

impl<'a> PlannerBudgetState<'a> {
    fn new(budget: &'a AstPlannerBudget) -> Self {
        Self {
            budget,
            file_regex_scans: 0,
            or_terms: 0,
            duplicate_terms: 0,
            set_entries: 0,
            seen_leaves: HashMap::new(),
        }
    }

    fn exceeded(kind: AstPlanBudgetKind, limit: usize, used: usize) -> PlanFailure {
        PlanFailure::Budget(AstPlanDegradedReason { kind, limit, used })
    }

    fn note_or_term(&mut self) -> std::result::Result<(), PlanFailure> {
        let used = self.or_terms.saturating_add(1);
        if used > self.budget.max_or_terms {
            return Err(Self::exceeded(
                AstPlanBudgetKind::OrTerms,
                self.budget.max_or_terms,
                used,
            ));
        }
        self.or_terms = used;
        Ok(())
    }

    fn note_leaf(&mut self, key: String) -> std::result::Result<(), PlanFailure> {
        let count = self.seen_leaves.entry(key).or_insert(0);
        *count = count.saturating_add(1);
        if *count > 1 {
            self.duplicate_terms = self.duplicate_terms.saturating_add(1);
            if self.duplicate_terms > self.budget.max_duplicate_terms {
                return Err(Self::exceeded(
                    AstPlanBudgetKind::DuplicateTerms,
                    self.budget.max_duplicate_terms,
                    self.duplicate_terms,
                ));
            }
        }
        Ok(())
    }

    fn charge_file_regex_scans(&mut self, scans: usize) -> std::result::Result<(), PlanFailure> {
        let used = self.file_regex_scans.saturating_add(scans);
        if used > self.budget.max_file_regex_scans {
            return Err(Self::exceeded(
                AstPlanBudgetKind::FileRegexScans,
                self.budget.max_file_regex_scans,
                used,
            ));
        }
        self.file_regex_scans = used;
        Ok(())
    }

    fn note_set_entry(&mut self) -> std::result::Result<(), PlanFailure> {
        self.note_set_entries(1)
    }

    fn note_set_entries(&mut self, additional: usize) -> std::result::Result<(), PlanFailure> {
        let used = self.set_entries.saturating_add(additional);
        if used > self.budget.max_set_entries {
            return Err(Self::exceeded(
                AstPlanBudgetKind::SetEntries,
                self.budget.max_set_entries,
                used,
            ));
        }
        self.set_entries = used;
        Ok(())
    }

    fn note_candidate_set(
        &mut self,
        value: &AbstractCandidates,
    ) -> std::result::Result<(), PlanFailure> {
        match value {
            AbstractCandidates::Exact(ids) | AbstractCandidates::Superset(ids) => {
                self.note_set_entries(ids.len())
            }
            AbstractCandidates::All => Ok(()),
        }
    }
}

fn degraded_plan(reason: AstPlanDegradedReason) -> AstCandidatePlan {
    AstCandidatePlan {
        files: None,
        full_scan: true,
        budget_hit: true,
        degraded_reason: Some(reason),
    }
}

fn materialize_candidate_paths(
    files: &HashMap<i64, FileMeta>,
    ids: &HashSet<i64>,
) -> std::result::Result<Vec<String>, EvalError> {
    let mut paths = Vec::with_capacity(ids.len());
    for file_id in ids {
        let meta = files
            .get(file_id)
            .ok_or(EvalError::UnknownFileId { file_id: *file_id })?;
        paths.push(meta.path.clone());
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn pop_candidate_value(
    values: &mut Vec<AbstractCandidates>,
    context: &'static str,
) -> std::result::Result<AbstractCandidates, EvalError> {
    values.pop().ok_or(EvalError::AstInvariant { context })
}

fn finish_candidate_result(
    values: &mut Vec<AbstractCandidates>,
) -> std::result::Result<AbstractCandidates, EvalError> {
    if values.len() != 1 {
        return Err(EvalError::AstInvariant {
            context: "candidate plan result stack must contain exactly one value",
        });
    }
    values.pop().ok_or(EvalError::AstInvariant {
        context: "candidate plan result missing",
    })
}

/// Abstract file-set candidate domain for AST candidate planning:
/// `Exact` tracks an exact path-only truth set, `Superset` tracks a safe
/// superset from trigram postings, and `All` means no safe narrowing.
#[derive(Debug, Clone)]
enum AbstractCandidates {
    All,
    Exact(HashSet<i64>),
    Superset(HashSet<i64>),
}

fn and_candidates(left: AbstractCandidates, right: AbstractCandidates) -> AbstractCandidates {
    use AbstractCandidates::{All, Exact, Superset};
    match (left, right) {
        (All, All) => All,
        // Even an exact path set becomes only a superset when intersected
        // with an unconstrained text/unknown branch (its truth set may shrink).
        (All, Exact(ids)) | (Exact(ids), All) => Superset(ids),
        (All, Superset(ids)) | (Superset(ids), All) => Superset(ids),
        (Exact(a), Exact(b)) => Exact(a.intersection(&b).copied().collect()),
        (Exact(a), Superset(b)) | (Superset(b), Exact(a)) => {
            Superset(a.intersection(&b).copied().collect())
        }
        (Superset(a), Superset(b)) => Superset(a.intersection(&b).copied().collect()),
    }
}

fn or_candidates(left: AbstractCandidates, right: AbstractCandidates) -> AbstractCandidates {
    use AbstractCandidates::{All, Exact, Superset};
    match (left, right) {
        (All, _) | (_, All) => All,
        (Exact(a), Exact(b)) => Exact(a.union(&b).copied().collect()),
        (Exact(a), Superset(b)) | (Superset(b), Exact(a)) => {
            Superset(a.union(&b).copied().collect())
        }
        (Superset(a), Superset(b)) => Superset(a.union(&b).copied().collect()),
    }
}

/// Evaluate a constraint inside one segment's posting lists.
fn eval_in_segment(idx: &TrigramIndex, c: &Constraint) -> anyhow::Result<Vec<u32>> {
    Ok(match c {
        // As a child of And/Or a full range is a safe superset.
        Constraint::All => (0..idx.doc_count()).collect(),
        Constraint::None => Vec::new(),
        Constraint::Gram(g) => idx.postings(*g)?,
        Constraint::And(parts) => {
            let mut acc: Option<Vec<u32>> = None;
            for p in parts {
                if matches!(p, Constraint::All) {
                    continue;
                }
                let s = eval_in_segment(idx, p)?;
                acc = Some(match acc {
                    None => s,
                    Some(prev) => intersect_sorted(&prev, &s),
                });
                if acc.as_ref().map(|v| v.is_empty()).unwrap_or(false) {
                    break;
                }
            }
            acc.unwrap_or_default()
        }
        Constraint::Or(parts) => {
            let mut set = std::collections::BTreeSet::new();
            for p in parts {
                set.extend(eval_in_segment(idx, p)?);
            }
            set.into_iter().collect()
        }
    })
}

/// Whether a posting from `segment_seq` is current for `doc_id`.
fn doc_is_current(
    states: &HashMap<u32, crate::segments::DocState>,
    doc_id: u32,
    segment_seq: u32,
) -> bool {
    match states.get(&doc_id) {
        None => true,
        Some(st) if st.deleted => false,
        Some(st) => segment_seq >= st.replaced_below_seq,
    }
}

fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod line_table_probe {
    use std::cell::Cell;

    thread_local! {
        static ACTUAL_BUILDS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn reset() {
        ACTUAL_BUILDS.with(|count| count.set(0));
    }

    pub(super) fn count() -> usize {
        ACTUAL_BUILDS.with(|count| count.get())
    }

    pub(super) fn record_build() {
        ACTUAL_BUILDS.with(|count| count.set(count.get() + 1));
    }
}

fn line_starts(bytes: &[u8]) -> Vec<usize> {
    #[cfg(test)]
    line_table_probe::record_build();
    let mut v = vec![0usize];
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

/// Language filters are mostly exact, but `typescript` is a family alias kept
/// for pre-TSX queries. `.ts` remains selectable as `plain-ts`.
fn lang_filter_matches(filter: &str, actual: &str) -> bool {
    let actual = actual.to_ascii_lowercase();
    match filter.to_ascii_lowercase().as_str() {
        "typescript" => actual == "typescript" || actual == "tsx",
        "plain-ts" => actual == "typescript",
        other => actual == other,
    }
}

fn compile_filter(s: &str) -> Result<Regex> {
    RegexBuilder::new(s)
        .case_insensitive(true)
        .build()
        .map_err(|e| QueryError(format!("invalid path filter regex {s:?}: {e}")).into())
}

/// Build one legacy `SearchHit` from absolute half-open byte range. Shared by
/// the opt-in resumable literal path so snippets/line/col/highlight fields are
/// byte-for-byte identical to legacy full-text search within the old caps.
fn make_search_hit(
    path: &str,
    text: &str,
    line_starts: &[usize],
    start: usize,
    end: usize,
) -> SearchHit {
    let line_idx = match line_starts.binary_search(&start) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    let line_no = line_idx as u32 + 1;
    let line_start = line_starts[line_idx];
    let line_end = line_starts.get(line_idx + 1).copied().unwrap_or(text.len());
    let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
    let col = (start - line_start) as u32 + 1;
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let (snippet_text, highlight) = snippet(line_text, start - line_start, match_end_in_line, 200);
    SearchHit {
        path: path.to_string(),
        line: line_no,
        col,
        start_byte: start as u32,
        end_byte: end as u32,
        text: snippet_text,
        kind: "match".to_string(),
        highlight_start: highlight.map(|(s, _)| s as u32),
        highlight_end: highlight.map(|(_, e)| e as u32),
    }
}

/// Center a one-line snippet around the match. Returns the snippet and the
/// UTF-16 half-open match range relative to it, when the match is visible.
fn snippet(
    line: &str,
    match_start: usize,
    match_end: usize,
    max: usize,
) -> (String, Option<(usize, usize)>) {
    let line = line.trim_end();
    let match_start = match_start.min(line.len());
    let match_end = match_end.min(line.len());
    if line.len() <= max {
        let text = line.to_string();
        let start = text[..match_start].encode_utf16().count();
        let end = text[..match_end].encode_utf16().count();
        return (text, (start < end).then_some((start, end)));
    }
    let start = match_start.saturating_sub(max / 2);
    // Snap to char boundaries.
    let mut start = start.min(line.len().saturating_sub(1));
    while start > 0 && !line.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + max).min(line.len());
    while end < line.len() && !line.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::new();
    let prefix = if start > 0 { "…".len() } else { 0 };
    if start > 0 {
        out.push('…');
    }
    out.push_str(&line[start..end]);
    if end < line.len() {
        out.push('…');
    }
    let visible_start = match_start.max(start);
    let visible_end = match_end.min(end);
    let highlight = if visible_start < visible_end {
        let rel_start = prefix + (visible_start - start);
        let rel_end = prefix + (visible_end - start);
        let start_utf16 = out[..rel_start].encode_utf16().count();
        let end_utf16 = out[..rel_end].encode_utf16().count();
        (start_utf16 < end_utf16).then_some((start_utf16, end_utf16))
    } else {
        None
    };
    (out, highlight)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_checkpoint_deadline_stops_mid_scan_and_normal_search_is_unchanged() {
        use crate::pipeline::{build_index, IndexOptions};
        use std::time::Duration;

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        for index in 0..5 {
            std::fs::write(
                root.path().join(format!("f{index}.txt")),
                format!("needle {index}\n"),
            )
            .unwrap();
        }
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let query = xref_search::parse_query("needle");
        let baseline: Vec<(String, u32, u32, String)> = searcher
            .search(&query, 10)
            .unwrap()
            .hits
            .iter()
            .map(|h| (h.path.clone(), h.line, h.col, h.text.clone()))
            .collect();
        assert_eq!(baseline.len(), 5);

        // Deterministic controlled checkpoint: check 1 is after candidate
        // planning; stop on check 5, after file0 completed and while scanning
        // file1's matches.
        let mut checks = 0usize;
        let error = searcher
            .search_with_checkpoint(&query, 10, &mut || {
                checks += 1;
                checks == 5
            })
            .expect_err("checkpoint must stop search with a typed deadline error");
        assert_eq!(checks, 5);
        let stopped = error
            .downcast_ref::<SearchDeadlineExceeded>()
            .expect("typed SearchDeadlineExceeded");
        assert_eq!(stopped.scanned_files, 2);
        assert_eq!(stopped.candidate_files, 5);

        // Real expired wall-clock deadline stops at the first checkpoint, and
        // the normal non-deadline path returns the exact unchanged result.
        let expired = Instant::now() - Duration::from_millis(1);
        let error = searcher
            .search_with_deadline(&query, 10, Some(expired))
            .expect_err("expired deadline must stop at checkpoint");
        let stopped = error
            .downcast_ref::<SearchDeadlineExceeded>()
            .expect("typed SearchDeadlineExceeded");
        assert_eq!(stopped.scanned_files, 0);
        let after: Vec<(String, u32, u32, String)> = searcher
            .search(&query, 10)
            .unwrap()
            .hits
            .iter()
            .map(|h| (h.path.clone(), h.line, h.col, h.text.clone()))
            .collect();
        assert_eq!(after, baseline);

        // Empty candidate set: an expired deadline is still a typed deadline
        // error (never a successful empty 200 equivalent), while unexpired
        // searches return the normal empty outcome.
        let empty_query = xref_search::parse_query("zzzz_no_such_candidate_9f3a");
        let empty = searcher
            .search_with_deadline(&empty_query, 10, None)
            .expect("normal empty candidate result");
        assert!(empty.hits.is_empty());
        assert_eq!(empty.candidate_files, 0);
        let future = searcher
            .search_with_deadline(
                &empty_query,
                10,
                Some(Instant::now() + Duration::from_secs(60)),
            )
            .expect("unexpired empty candidate result");
        assert!(future.hits.is_empty());
        assert_eq!(future.candidate_files, 0);
        let error = searcher
            .search_with_deadline(&empty_query, 10, Some(expired))
            .expect_err("expired deadline must fail even with zero candidates");
        let stopped = error
            .downcast_ref::<SearchDeadlineExceeded>()
            .expect("typed SearchDeadlineExceeded");
        assert_eq!(stopped.scanned_files, 0);
        assert_eq!(stopped.candidate_files, 0);
    }

    #[test]
    fn search_read_budget_checks_before_blocks_and_charges_actual_bytes_deterministically() {
        use crate::pipeline::{build_index, IndexOptions};

        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let contents = [
            "needle 0\n",
            "needle 1\n",
            "needle 2\n",
            "needle 3\n",
            "needle 4\n",
        ];
        for (index, content) in contents.iter().enumerate() {
            std::fs::write(root.path().join(format!("f{index}.txt")), content).unwrap();
        }
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let searcher = Searcher::open(root.path(), idx.path()).unwrap();
        let query = xref_search::parse_query("needle");
        let baseline = searcher.search(&query, 10).unwrap();
        assert_eq!(baseline.hits.len(), contents.len());
        assert_eq!(baseline.scanned_files, contents.len());

        #[derive(Default)]
        struct Spy {
            before_lengths: Vec<u64>,
            after_bytes: Vec<u64>,
            reject_before: Option<usize>,
            reject_after: Option<usize>,
        }
        impl SearchReadBudget for Spy {
            fn before_content_read(
                &mut self,
                content_length: u64,
            ) -> Result<(), SearchReadBudgetError> {
                let index = self.before_lengths.len();
                self.before_lengths.push(content_length);
                if self.reject_before == Some(index) {
                    Err(SearchReadBudgetError::WorkLimit {
                        used: self.after_bytes.iter().sum(),
                    })
                } else {
                    Ok(())
                }
            }
            fn after_content_read(
                &mut self,
                actual_bytes: u64,
            ) -> Result<(), SearchReadBudgetError> {
                self.after_bytes.push(actual_bytes);
                if self.reject_after == Some(self.after_bytes.len() - 1) {
                    Err(SearchReadBudgetError::DeadlineExceeded)
                } else {
                    Ok(())
                }
            }
        }

        // Reject before the third candidate read: only the first two files are
        // actually read/charged; the rejected file is never read.
        let mut spy = Spy {
            reject_before: Some(2),
            ..Default::default()
        };
        let err = searcher
            .search_with_checkpoint_and_budget(&query, 10, &mut || false, Some(&mut spy))
            .expect_err("budget rejection must stop with a typed error");
        let rejected = err
            .downcast_ref::<SearchReadBudgetError>()
            .expect("typed SearchReadBudgetError");
        assert_eq!(*rejected, SearchReadBudgetError::WorkLimit { used: 18 });
        assert_eq!(spy.before_lengths, vec![9, 9, 9]);
        assert_eq!(spy.after_bytes, vec![9, 9]);
        assert_eq!(spy.after_bytes.iter().sum::<u64>(), 18);
        assert_eq!(
            spy.after_bytes.len(),
            2,
            "rejected read must not be charged"
        );

        // Reject after the second read: that read was real and is charged, then
        // no further before/after calls occur.
        let mut spy = Spy {
            reject_after: Some(1),
            ..Default::default()
        };
        let err = searcher
            .search_with_checkpoint_and_budget(&query, 10, &mut || false, Some(&mut spy))
            .expect_err("post-read budget rejection must stop with a typed error");
        assert_eq!(
            err.downcast_ref::<SearchReadBudgetError>(),
            Some(&SearchReadBudgetError::DeadlineExceeded)
        );
        assert_eq!(spy.before_lengths, vec![9, 9]);
        assert_eq!(spy.after_bytes, vec![9, 9]);

        // Successful budgeted path charges each actual content read exactly
        // once and returns the same outcome as the normal search path.
        let mut spy = Spy::default();
        let budgeted = searcher
            .search_with_checkpoint_and_budget(&query, 10, &mut || false, Some(&mut spy))
            .unwrap();
        assert_eq!(budgeted, baseline);
        assert_eq!(spy.before_lengths, vec![9, 9, 9, 9, 9]);
        assert_eq!(spy.after_bytes, vec![9, 9, 9, 9, 9]);

        // Empty candidate set performs no content reads and no hook calls.
        let empty_query = xref_search::parse_query("zzzz_no_such_candidate_9f3a");
        let mut spy = Spy {
            reject_before: Some(0),
            ..Default::default()
        };
        let empty = searcher
            .search_with_checkpoint_and_budget(&empty_query, 10, &mut || false, Some(&mut spy))
            .unwrap();
        assert!(empty.hits.is_empty());
        assert!(spy.before_lengths.is_empty());
        assert!(spy.after_bytes.is_empty());
    }

    #[test]
    fn candidate_file_order_iterates_fixed_slice_or_sorted_ranks() {
        let full: Vec<i64> = CandidateFileOrder::FullScan([5i64, 7, 9].iter()).collect();
        assert_eq!(full, vec![5, 7, 9]);

        let file_scan_order = [10i64, 20, 30, 40];
        let mut ranks = vec![3u32, 0, 2];
        ranks.sort_unstable();
        let ranked: Vec<i64> = CandidateFileOrder::Ranked {
            ranks: ranks.into_iter(),
            file_scan_order: &file_scan_order,
        }
        .collect();
        assert_eq!(ranked, vec![10, 30, 40]);
    }

    #[test]
    fn snippet_centers_and_truncates() {
        let line = "a".repeat(300);
        let (s, highlight) = snippet(&line, 150, 151, 100);
        assert!(s.starts_with('…'));
        assert!(s.ends_with('…'));
        assert!(s.chars().count() <= 102);
        assert!(highlight.is_some());
    }

    #[test]
    fn snippet_highlight_is_utf16_relative_to_the_visible_text() {
        let (text, highlight) = snippet("foo bar", 0, 3, 100);
        assert_eq!(text, "foo bar");
        assert_eq!(highlight, Some((0, 3)));

        let (text, highlight) = snippet("😀foo", 4, 7, 100);
        assert_eq!(text, "😀foo");
        assert_eq!(highlight, Some((2, 5)), "emoji is two UTF-16 units");
    }

    #[test]
    fn utf16_positions_match_lsp_semantics() {
        // CJK: 1 UTF-16 unit each; emoji (non-BMP): 2 units; tab: 1.
        let text = "ab\n中x😀\tend\n";
        let line1 = text.find("中").unwrap();
        assert_eq!(byte_to_utf16_position(text, line1), (1, 0));
        let emoji = text.find("😀").unwrap();
        assert_eq!(byte_to_utf16_position(text, emoji), (1, 2));
        let after_emoji = emoji + "😀".len();
        assert_eq!(byte_to_utf16_position(text, after_emoji), (1, 4));
        let tab = text.find('\t').unwrap();
        assert_eq!(byte_to_utf16_position(text, tab), (1, 4));
        // Roundtrip into byte columns (1-based).
        assert_eq!(utf16_to_byte_col("中x😀\tend", 2), 5); // after 中x
        assert_eq!(utf16_to_byte_col("中x😀\tend", 4), 9); // after emoji
    }

    #[test]
    fn utf16_handles_crlf_and_out_of_range() {
        let text = "a\r\nb\r\n";
        let b = text.find('b').unwrap();
        assert_eq!(byte_to_utf16_position(text, b), (1, 0));
        assert_eq!(byte_to_utf16_position(text, text.len() + 5), (2, 0));
        assert_eq!(utf16_to_byte_col("ab", 99), 3);
    }

    #[test]
    fn utf16_to_byte_rounds_down_inside_surrogate_pairs() {
        // "😀x": emoji at byte col 1, x at byte col 5.
        assert_eq!(utf16_to_byte_col("😀x", 0), 1);
        assert_eq!(utf16_to_byte_col("😀x", 1), 1); // middle of the pair
        assert_eq!(utf16_to_byte_col("😀x", 2), 5);
        assert_eq!(utf16_to_byte_col("😀x", 3), 6); // end of line
    }

    #[test]
    fn line_starts_are_correct() {
        let ls = line_starts(b"ab\ncd\n");
        assert_eq!(ls, vec![0, 3, 6]);
    }

    #[test]
    fn line_table_builds_are_deferred_and_count_actual_calls() {
        use crate::pipeline::{build_index, IndexOptions};

        fn build(files: &[(&str, &str)]) -> (tempfile::TempDir, tempfile::TempDir, Searcher) {
            let root = tempfile::tempdir().unwrap();
            let idx = tempfile::tempdir().unwrap();
            for (name, content) in files {
                std::fs::write(root.path().join(name), content).unwrap();
            }
            build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
            let searcher = Searcher::open(root.path(), idx.path()).unwrap();
            (root, idx, searcher)
        }

        // Exact old code placement (pre-#175) as a repeatable negative control:
        // every content-read candidate built a line table immediately, before
        // verification or the post-limit lookahead check.
        fn legacy_unconditional_builds(contents: &[&str]) -> usize {
            line_table_probe::reset();
            for content in contents {
                let _ = line_starts(content.as_bytes());
            }
            line_table_probe::count()
        }

        // No-hit query: all three short-query full-scan candidates are read
        // and verified as misses; zero line tables are built.
        let contents = ["zz\n", "xx\n", "xx\n"];
        let (_root, _idx, searcher) = build(&[
            ("a.txt", contents[0]),
            ("b.txt", contents[1]),
            ("c.txt", contents[2]),
        ]);
        line_table_probe::reset();
        let query = xref_search::parse_query("qq");
        let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 10).unwrap();
        let actual_builds = line_table_probe::count();
        assert!(outcome.hits.is_empty());
        assert!(outcome.full_scan);
        assert_eq!(metrics.scanned_files, 3);
        assert_eq!(metrics.content_read_files, 3);
        assert_eq!(metrics.files_matched, 0);
        assert_eq!(metrics.line_table_builds, 0);
        assert_eq!(
            actual_builds, 0,
            "no-hit candidates must build no line table"
        );
        assert_eq!(legacy_unconditional_builds(&contents), 3);
        assert!(
            metrics.line_table_builds < legacy_unconditional_builds(&contents),
            "legacy negative control must exceed deferred builds"
        );

        // Limit reached with further miss candidates: only the single file
        // entering collection builds a line table; post-limit lookahead
        // candidates do not.
        let limit_contents = ["zz\n", "xx\n", "xx\n"];
        let (_root, _idx, searcher) = build(&[
            ("a.txt", limit_contents[0]),
            ("b.txt", limit_contents[1]),
            ("c.txt", limit_contents[2]),
        ]);
        line_table_probe::reset();
        let query = xref_search::parse_query("zz");
        let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 1).unwrap();
        let actual_builds = line_table_probe::count();
        assert_eq!(outcome.hits.len(), 1);
        assert!(!outcome.truncated);
        assert_eq!(metrics.scanned_files, 3);
        assert_eq!(metrics.content_read_files, 3);
        assert_eq!(metrics.files_matched, 1);
        assert_eq!(metrics.line_table_builds, 1);
        assert_eq!(actual_builds, 1);
        assert_eq!(legacy_unconditional_builds(&limit_contents), 3);

        // Limit reached and the lookahead candidate matches: the probe marks
        // truncation before collection and builds no line table.
        let trunc_contents = ["zz\n", "zz\n", "xx\n"];
        let (_root, _idx, searcher) = build(&[
            ("a.txt", trunc_contents[0]),
            ("b.txt", trunc_contents[1]),
            ("c.txt", trunc_contents[2]),
        ]);
        line_table_probe::reset();
        let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 1).unwrap();
        let actual_builds = line_table_probe::count();
        assert_eq!(outcome.hits.len(), 1);
        assert!(outcome.truncated);
        assert_eq!(metrics.scanned_files, 2);
        assert_eq!(metrics.content_read_files, 2);
        assert_eq!(metrics.files_matched, 1);
        assert_eq!(metrics.line_table_builds, 1);
        assert_eq!(actual_builds, 1);
        // Both content-read files (the collected hit and the matching
        // post-limit lookahead probe) built a table in the old unconditional
        // placement.
        assert_eq!(legacy_unconditional_builds(&trunc_contents[..2]), 2);

        // Dense hits across files: one build per collected file, never more
        // than once even when a single file contributes multiple hits.
        let (_root, _idx, searcher) =
            build(&[("a.txt", "zz\nzz\n"), ("b.txt", "zz\n"), ("c.txt", "xx\n")]);
        line_table_probe::reset();
        let (outcome, metrics) = searcher.search_with_phase_metrics(&query, 10).unwrap();
        let actual_builds = line_table_probe::count();
        assert_eq!(outcome.hits.len(), 3);
        assert_eq!(metrics.files_matched, 2);
        assert_eq!(metrics.line_table_builds, 2);
        assert_eq!(actual_builds, 2);
        let plain = searcher.search(&query, 10).unwrap();
        assert_eq!(plain, outcome);

        // Normal non-instrumented path builds the same tables (actual hook)
        // while not exposing metrics, proving the counter tracks real calls
        // rather than only metrics bookkeeping.
        line_table_probe::reset();
        let normal = searcher.search(&query, 10).unwrap();
        assert_eq!(normal, outcome);
        assert_eq!(line_table_probe::count(), 2);
    }

    #[test]
    fn typescript_language_filter_keeps_the_tsx_family_alias() {
        assert!(lang_filter_matches("typescript", "typescript"));
        assert!(lang_filter_matches("typescript", "tsx"));
        assert!(!lang_filter_matches("plain-ts", "tsx"));
        assert!(lang_filter_matches("plain-ts", "typescript"));
        assert!(lang_filter_matches("tsx", "tsx"));
        assert!(!lang_filter_matches("tsx", "typescript"));
        assert!(lang_filter_matches("c++", "c++"));
    }

    #[test]
    fn invalid_path_filter_is_an_error() {
        assert!(compile_filter("a(b").is_err());
        assert!(compile_filter(r"\.h$").is_ok());
    }

    #[test]
    fn candidate_materialization_rejects_unknown_file_id() {
        let files: HashMap<i64, FileMeta> = HashMap::new();
        let ids: HashSet<i64> = HashSet::from([7i64]);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            materialize_candidate_paths(&files, &ids)
        }));
        let error = result.expect("materialization must not panic").unwrap_err();
        assert!(matches!(error, EvalError::UnknownFileId { file_id: 7 }));
    }

    #[test]
    fn candidate_plan_stack_invariants_return_typed_errors_without_panicking() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        use AbstractCandidates::{All, Superset};

        // The public AST is binary with mandatory Box operands, so a missing
        // operand or an empty And/Or list is not constructible in safe Rust;
        // these defensive stack helpers cover the same invariant violations
        // with typed errors instead of `expect`/`assert!` panics.
        for context in [
            "candidate plan Not operand",
            "candidate plan And right operand",
            "candidate plan And left operand",
            "candidate plan Or right operand",
            "candidate plan Or left operand",
        ] {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let mut empty: Vec<AbstractCandidates> = Vec::new();
                pop_candidate_value(&mut empty, context)
            }));
            assert!(matches!(
                result,
                Ok(Err(EvalError::AstInvariant { context: got })) if got == context
            ));
        }
        let mut single = vec![All];
        let missing_left = catch_unwind(AssertUnwindSafe(|| {
            let _right = pop_candidate_value(&mut single, "and right")?;
            pop_candidate_value(&mut single, "and left")
        }));
        assert!(matches!(
            missing_left,
            Ok(Err(EvalError::AstInvariant {
                context: "and left"
            }))
        ));

        // Result stack must contain exactly one value (empty / extra).
        for mut stack in [
            Vec::<AbstractCandidates>::new(),
            vec![All, Superset(HashSet::new())],
        ] {
            let result = catch_unwind(AssertUnwindSafe(|| finish_candidate_result(&mut stack)));
            assert!(matches!(result, Ok(Err(EvalError::AstInvariant { .. }))));
        }
    }

    #[test]
    fn abstract_candidate_domain_and_or_matrix_is_exhaustive() {
        use AbstractCandidates::{All, Exact, Superset};

        fn set(ids: &[i64]) -> HashSet<i64> {
            ids.iter().copied().collect()
        }
        fn assert_exact(value: AbstractCandidates, expected: &[i64], label: &str) {
            match value {
                Exact(ids) => assert_eq!(ids, set(expected), "{label}"),
                other => panic!("{label}: expected Exact, got {other:?}"),
            }
        }
        fn assert_superset(value: AbstractCandidates, expected: &[i64], label: &str) {
            match value {
                Superset(ids) => assert_eq!(ids, set(expected), "{label}"),
                other => panic!("{label}: expected Superset, got {other:?}"),
            }
        }

        let all = || All;
        let exact = || Exact(set(&[1, 2]));
        let sup = || Superset(set(&[2, 3]));

        // AND matrix (3×3 = 9 arms).
        assert!(matches!(and_candidates(all(), all()), All));
        assert_superset(and_candidates(all(), exact()), &[1, 2], "All ∧ Exact");
        assert_superset(and_candidates(exact(), all()), &[1, 2], "Exact ∧ All");
        assert_superset(and_candidates(all(), sup()), &[2, 3], "All ∧ Superset");
        assert_superset(and_candidates(sup(), all()), &[2, 3], "Superset ∧ All");
        assert_exact(and_candidates(exact(), exact()), &[1, 2], "Exact ∧ Exact");
        assert_superset(and_candidates(exact(), sup()), &[2], "Exact ∧ Superset");
        assert_superset(and_candidates(sup(), exact()), &[2], "Superset ∧ Exact");
        assert_superset(and_candidates(sup(), sup()), &[2, 3], "Superset ∧ Superset");

        // OR matrix (3×3 = 9 arms).
        for (left, right, label) in [
            (all(), all(), "All ∨ All"),
            (all(), exact(), "All ∨ Exact"),
            (exact(), all(), "Exact ∨ All"),
            (all(), sup(), "All ∨ Superset"),
            (sup(), all(), "Superset ∨ All"),
        ] {
            assert!(matches!(or_candidates(left, right), All), "{label}");
        }
        assert_exact(or_candidates(exact(), exact()), &[1, 2], "Exact ∨ Exact");
        assert_superset(
            or_candidates(exact(), sup()),
            &[1, 2, 3],
            "Exact ∨ Superset",
        );
        assert_superset(
            or_candidates(sup(), exact()),
            &[1, 2, 3],
            "Superset ∨ Exact",
        );
        assert_superset(or_candidates(sup(), sup()), &[2, 3], "Superset ∨ Superset");
    }
}
