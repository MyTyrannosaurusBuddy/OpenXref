//! Immutable directory index for bounded `/api/v1/tree` direct-child queries.
//!
//! The index is built once per immutable snapshot and shared by all read
//! workers through `SnapshotData`. Querying a small non-root directory visits
//! only that directory's direct children; work does not grow with unrelated
//! files elsewhere in the snapshot.

use std::cmp::Ordering;
use std::collections::HashMap;

use thiserror::Error;

use crate::store::FileMeta;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: String,
    pub is_dir: bool,
    pub lang: Option<String>,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

/// Boundary after the last returned direct child for opt-in depth=1 paging.
/// The HTTP cursor also binds snapshot and normalized directory; this struct
/// is only the in-index position inside one immutable directory node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreePageCursor {
    pub after_is_dir: bool,
    pub after_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TreeQueryWork {
    pub algorithm: &'static str,
    pub directories_visited: usize,
    pub child_dirs_scanned: usize,
    pub child_files_scanned: usize,
    pub entries_returned: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryIndexStats {
    pub directory_nodes: usize,
    pub child_dir_links: usize,
    pub file_links: usize,
    /// Total estimated heap capacity of the directory/path-prefix index, the
    /// sorted basename bucket index, the ordered basename key sequence, and
    /// (when a valid mount catalog exists) the mount-owned basename index.
    pub estimated_heap_bytes: usize,
    /// Number of distinct exact basename buckets in the immutable snapshot.
    pub basename_keys: usize,
    /// Total file id links stored across all basename buckets (one per
    /// non-empty-path snapshot file).
    pub basename_file_links: usize,
    /// Estimated heap capacity attributed to the basename bucket index:
    /// HashMap table estimate + basename key strings + id vector capacities.
    pub basename_estimated_heap_bytes: usize,
    /// Estimated heap capacity attributed to the sorted basename key sequence
    /// used by the prefix query: Vec<String> capacity estimate plus cloned key
    /// string capacities. In-memory estimate only, not RSS.
    pub basename_sorted_keys_estimated_heap_bytes: usize,
    /// Estimated heap capacity of the snapshot-shared sorted directory-path
    /// list used by the #120 descendant-directory Top-K query. Part of
    /// `estimated_heap_bytes`; in-memory estimate only, not RSS.
    pub directory_paths_sorted_estimated_heap_bytes: usize,
    /// Number of distinct (mount, exact basename) scoped buckets in the
    /// immutable mount-owned basename index (#278); 0 when no valid workspace
    /// mount catalog was available at snapshot load.
    pub mount_basename_keys: usize,
    /// Total file id links across mount-scoped basename buckets (one per
    /// mount-owned non-empty-path snapshot file); 0 when no mount catalog.
    pub mount_basename_file_links: usize,
    /// Estimated heap capacity of the mount-owned basename index: outer mount
    /// map + inner basename maps + cloned keys + id vector capacities. Part of
    /// `estimated_heap_bytes`; in-memory estimate only, not RSS.
    pub mount_basename_estimated_heap_bytes: usize,
}

/// Default and hard cap for bounded path-prefix Quick Open Top-K.
pub const DEFAULT_PATH_PREFIX_LIMIT: usize = 20;
pub const MAX_PATH_PREFIX_LIMIT: usize = 100;

/// Default and hard cap for bounded recursive descendant-directory Top-K.
pub const DEFAULT_DIRECTORY_DESCENDANT_LIMIT: usize = 20;
pub const MAX_DIRECTORY_DESCENDANT_LIMIT: usize = 100;
/// Maximum accepted input UTF-8 byte length for a descendant-directory query.
pub const MAX_DIRECTORY_DESCENDANT_PATH_BYTES: usize = 4096;

/// Default and hard cap for bounded exact-basename Top-K (#86).
pub const DEFAULT_BASENAME_LIMIT: usize = 20;
pub const MAX_BASENAME_LIMIT: usize = 100;
/// Maximum accepted UTF-8 byte length for an exact basename query.
pub const MAX_BASENAME_BYTES: usize = 4096;

/// One descendant directory returned by bounded recursive Top-K (#120).
/// `path` is a canonical normalized workspace directory path (no leading or
/// trailing slash; excluding the queried directory itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryDescendantEntry {
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryDescendantTopKWork {
    pub algorithm: &'static str,
    /// Directory-path lower-bound binary-search probes over the immutable
    /// sorted directory list (query-time work only, excludes snapshot build).
    pub binary_search_probes: usize,
    /// Candidate directory paths checked sequentially after the lower bound
    /// (at most `limit + 1`, including one truncation lookahead).
    pub sequential_paths_checked: usize,
    /// Total query-time directory path accesses: binary-search probes plus
    /// sequential candidate checks. Build/preprocessing is accounted
    /// separately and is never included in this counter.
    pub paths_accessed: usize,
    pub entries_returned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryDescendantTopKPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Canonical normalized queried directory ("" for the snapshot root).
    pub directory: String,
    pub limit: usize,
    /// Descendant directories ordered by canonical path UTF-8 bytes ascending;
    /// excludes the queried directory itself and all files.
    pub entries: Vec<DirectoryDescendantEntry>,
    /// True when at least one additional descendant directory exists beyond K
    /// (decided by the K+1 lookahead); false for an exact-K or empty result.
    pub truncated: bool,
    pub work: DirectoryDescendantTopKWork,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DirectoryDescendantQueryError {
    #[error(
        "directory descendant query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("directory descendant limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid descendant directory: {message}")]
    InvalidDirectory { message: String },
}

/// One file entry returned by bounded path-prefix Top-K. Ranking is exact
/// normalized workspace path ascending (case-sensitive UTF-8/Unicode order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPrefixEntry {
    pub file_id: i64,
    pub path: String,
    pub lang: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PathPrefixWork {
    pub algorithm: &'static str,
    /// Path comparisons performed by the lower-bound binary search.
    pub binary_search_probes: usize,
    /// Candidate paths checked sequentially after the lower bound (at most
    /// `limit + 1`; includes one lookahead solely to detect truncation).
    pub sequential_paths_checked: usize,
    /// Total path accesses: binary-search probes + sequential candidate checks.
    pub paths_accessed: usize,
    pub entries_returned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPrefixPage {
    pub prefix: String,
    pub limit: usize,
    pub entries: Vec<PathPrefixEntry>,
    /// True when at least one additional file path starts with `prefix`.
    pub truncated: bool,
    pub work: PathPrefixWork,
}

/// One file entry returned by bounded exact-basename Top-K (#86). Ranking is
/// exact full normalized path ascending (case-sensitive UTF-8/byte order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasenameEntry {
    pub file_id: i64,
    pub path: String,
    pub lang: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BasenameTopKWork {
    pub algorithm: &'static str,
    /// Exact basename hash-bucket lookups performed (always 1 per query,
    /// whether or not the bucket exists).
    pub bucket_lookups: usize,
    /// Bucket file-id candidates read, including the single `K + 1`
    /// lookahead used only to decide truncation; always `<= limit + 1`.
    pub candidate_entries_accessed: usize,
    /// Full-path comparisons at query time. The basename bucket is pre-sorted
    /// by full path at snapshot build, so this is 0 for every query.
    pub path_comparisons: usize,
    pub entries_returned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasenameTopKPage {
    pub basename: String,
    pub limit: usize,
    pub entries: Vec<BasenameEntry>,
    /// True when at least one additional file has this exact basename.
    pub truncated: bool,
    pub work: BasenameTopKWork,
}

/// Query-time work accounting for the mount-owned exact basename Top-K
/// library entry (#278). Snapshot load-time build/sort cost is tracked
/// separately in [`DirectoryIndexStats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BasenameMountTopKWork {
    pub algorithm: &'static str,
    /// Actual mount identity comparisons performed by the public entry's
    /// selector validation: `selected_mounts` binary search (when this is an
    /// explicit-capture subset snapshot) plus `catalog.mounts` binary search.
    /// Each comparison is one probe, bounded by `ceil(log2(M + 1))` per
    /// sorted slice; 0-probe empty/invalid-path/catalog cases return errors
    /// before any work is produced. No-hit successful queries report the same
    /// real selector probes as hit queries for the same mount.
    pub selector_validation_probes: usize,
    /// Mount-scope map lookups performed (always 1 for a valid scoped query,
    /// whether or not this mount has owned files).
    pub mount_scope_lookups: usize,
    /// Scoped exact-basename bucket lookups performed (always 1 for a valid
    /// mount query, whether or not the bucket exists).
    pub bucket_lookups: usize,
    /// Ownership/subrange checks performed at query time. Longest
    /// segment-boundary ownership is resolved once when the immutable
    /// mount-owned basename index is built, so queries perform 0 checks.
    pub ownership_checks: usize,
    /// Scoped candidate file-id rows read, including the single `K + 1`
    /// truncation lookahead; always `<= limit + 1`.
    pub candidate_entries_accessed: usize,
    /// Full-path comparisons at query time. Scoped buckets are pre-sorted by
    /// full normalized path at snapshot load, so this is 0 for every query.
    pub path_comparisons: usize,
    pub entries_returned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasenameMountTopKPage {
    /// Actual loaded fixed snapshot id that answered the query.
    pub snapshot_id: String,
    /// Canonical exact mount selector echoed from the query.
    pub mount: String,
    /// Exact literal basename echoed from the query.
    pub basename: String,
    pub limit: usize,
    /// Matching rows ordered by full normalized path ascending (UTF-8/byte
    /// order; file id breaks ties), restricted to the selected mount.
    pub entries: Vec<BasenameEntry>,
    /// True when at least one additional mount-owned file has this exact
    /// basename beyond K (decided by one K+1 scoped lookahead row).
    pub truncated: bool,
    pub work: BasenameMountTopKWork,
}

/// Typed errors for the explicit-pin, exact-mount exact-basename Top-K
/// library query (#278).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BasenameMountQueryError {
    #[error(
        "basename mount query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("basename mount selector must not be empty")]
    EmptyMountSelector,
    #[error("invalid basename mount selector {mount:?}: {reason}")]
    InvalidMountSelector { mount: String, reason: String },
    #[error(
        "snapshot has no explicit workspace mount catalog (legacy/unknown/single-repo): {reason}"
    )]
    WorkspaceMountCatalogUnavailable { reason: String },
    #[error("snapshot workspace mount catalog is unsupported or ambiguous: {reason}")]
    UnsupportedWorkspaceMountCatalog { reason: String },
    #[error("mount {mount:?} is not in this snapshot's workspace mount catalog")]
    UnknownMount {
        mount: String,
        selector_validation_probes: usize,
    },
    #[error("mount {mount:?} is not in this snapshot's captured mount selection")]
    MountNotInCapturedSelection {
        mount: String,
        selector_validation_probes: usize,
    },
    #[error("basename limit {limit} must be between 1 and {max}")]
    InvalidLimit {
        limit: usize,
        max: usize,
        selector_validation_probes: usize,
    },
    #[error("invalid basename: {message}")]
    InvalidBasename {
        message: String,
        selector_validation_probes: usize,
    },
    #[error("snapshot metadata is missing for indexed basename file id {file_id}")]
    MissingMetadata {
        file_id: i64,
        selector_validation_probes: usize,
    },
}

impl BasenameMountQueryError {
    /// Actual mount identity comparison count performed by selector
    /// validation before this error was returned. This is the stored real
    /// binary-search probe count for unknown/unselected and post-selector
    /// limit/basename/metadata errors, and 0 for errors rejected before mount
    /// identity probing (snapshot pin, empty/path-invalid selector, catalog
    /// unavailable/unsupported). Path syntax validation itself scans
    /// `O(len(mount))` bytes and performs no mount identity comparisons.
    pub fn selector_validation_probes(&self) -> usize {
        match self {
            Self::UnknownMount {
                selector_validation_probes,
                ..
            }
            | Self::MountNotInCapturedSelection {
                selector_validation_probes,
                ..
            }
            | Self::InvalidLimit {
                selector_validation_probes,
                ..
            }
            | Self::InvalidBasename {
                selector_validation_probes,
                ..
            }
            | Self::MissingMetadata {
                selector_validation_probes,
                ..
            } => *selector_validation_probes,
            Self::SnapshotMismatch { .. }
            | Self::EmptyMountSelector
            | Self::InvalidMountSelector { .. }
            | Self::WorkspaceMountCatalogUnavailable { .. }
            | Self::UnsupportedWorkspaceMountCatalog { .. } => 0,
        }
    }
}

/// Typed errors for the basename prefix Top-K library query (#89).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BasenamePrefixQueryError {
    #[error(
        "basename prefix query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("basename limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid basename prefix: {message}")]
    InvalidPrefix { message: String },
    #[error("snapshot metadata is missing for indexed basename file id {file_id}")]
    MissingMetadata { file_id: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BasenamePrefixTopKWork {
    pub algorithm: &'static str,
    /// Ordered basename-key lower-bound binary-search probes (key positioning).
    pub key_lower_bound_probes: usize,
    /// Matching basename keys visited sequentially after the lower bound; each
    /// such key has at least one candidate row, so this is <= candidate rows
    /// and <= `limit + 1`.
    pub matching_keys_visited: usize,
    /// Candidate rows read sequentially, including the one `K + 1` row
    /// lookahead used only to decide truncation; always `<= limit + 1`.
    pub candidate_entries_accessed: usize,
    /// Full-path comparisons at query time. Basename buckets are pre-sorted by
    /// full path at snapshot build, so this is 0 for every query.
    pub path_comparisons: usize,
    pub entries_returned: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasenamePrefixTopKPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Echoed literal basename prefix.
    pub prefix: String,
    pub limit: usize,
    /// Matching rows ordered by basename UTF-8 bytes ascending, then full
    /// normalized path ascending.
    pub entries: Vec<BasenameEntry>,
    /// True when at least one additional matching row exists beyond the K
    /// returned rows (decided by the K+1 row lookahead); exact K is false.
    pub truncated: bool,
    pub work: BasenamePrefixTopKWork,
}

fn validate_basename_limit(limit: usize) -> Result<(), String> {
    if !(1..=MAX_BASENAME_LIMIT).contains(&limit) {
        return Err(format!(
            "basename limit {limit} must be between 1 and {MAX_BASENAME_LIMIT}"
        ));
    }
    Ok(())
}

/// Shared #86/#89 basename query validation: non-empty, <= 4096 UTF-8 bytes,
/// no NUL and no `/` or `\` path separator. Matching itself is literal,
/// case-sensitive, no trim and no Unicode normalization.
fn validate_basename_literal(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("basename query must not be empty".to_string());
    }
    if value.len() > MAX_BASENAME_BYTES {
        return Err(format!("basename query exceeds {MAX_BASENAME_BYTES} bytes"));
    }
    if value.contains('\0') {
        return Err("basename query must not contain NUL".to_string());
    }
    if value.contains('/') || value.contains('\\') {
        return Err("basename query must not contain path separators".to_string());
    }
    Ok(())
}

#[derive(Debug, Default)]
struct DirChildren {
    /// Direct child directory segments, sorted and deduplicated.
    dirs: Vec<String>,
    /// Direct child file ids, sorted by full file path.
    files: Vec<i64>,
}

/// Immutable per-snapshot index shared by tree, path-prefix, exact-basename
/// and basename-prefix queries.
///
/// The low-level basename helpers require metadata from the same snapshot and
/// are crate-internal; external callers must use the pinned `Searcher` methods
/// (`file_basename_top_k` / `file_basename_prefix_top_k`). This compile-fail
/// check ensures external code cannot mix snapshot metadata with the index:
///
/// ```compile_fail
/// use std::collections::HashMap;
/// use xref_index::store::FileMeta;
/// use xref_index::tree_index::PathDirectoryIndex;
/// fn mixing(index: &PathDirectoryIndex, files: &HashMap<i64, FileMeta>) {
///     let _ = index.query_basename_top_k("a.c", 20, files);
/// }
/// ```
///
/// ```compile_fail
/// use std::collections::HashMap;
/// use xref_index::store::FileMeta;
/// use xref_index::tree_index::PathDirectoryIndex;
/// fn mixing(index: &PathDirectoryIndex, files: &HashMap<i64, FileMeta>) {
///     let _ = index.query_basename_prefix_top_k("a", 20, files);
/// }
/// ```
///
/// The descendant-directory helper is also crate-internal; external callers
/// must use the pinned `Searcher::directory_descendant_top_k` entry:
///
/// ```compile_fail
/// use xref_index::tree_index::PathDirectoryIndex;
/// fn descendants(index: &PathDirectoryIndex) {
///     let _ = index.query_descendant_directories_top_k("a/b", 20);
/// }
/// ```
#[derive(Debug, Default)]
pub struct PathDirectoryIndex {
    /// Key is the normalized directory path ("" is the workspace root).
    children: HashMap<String, DirChildren>,
    /// All non-empty file ids sorted by full normalized path. This gives
    /// path-prefix Top-K a binary-search lower bound plus a K+1 lookahead
    /// without touching unrelated paths.
    path_order: Vec<i64>,
    /// Exact literal basename -> file ids sorted by full normalized path
    /// (byte/UTF-8 lexical order, id tie-break). Built once with the snapshot
    /// so basename Top-K is one bucket lookup plus at most K+1 candidate
    /// reads, with no query-time sorting or full-bucket scan.
    basename_order: HashMap<String, Vec<i64>>,
    /// Distinct basename keys in UTF-8 byte order, built once per snapshot.
    /// Prefix Top-K binary-searches this sequence for the first key with the
    /// requested prefix, then walks only matching keys/buckets/rows until K+1
    /// rows have been considered. Only key strings are cloned; file paths are
    /// reused from `files` and buckets are reused from `basename_order`.
    basename_sorted_keys: Vec<String>,
    /// Load-time mount-owned exact-basename subranges (#278): mount identity
    /// -> exact basename -> file ids pre-sorted by full normalized path.
    /// Built once from immutable file metadata and the validated #272 catalog
    /// mounts; empty when no mount catalog is available. This is an in-memory
    /// derived index only (no disk format change).
    mount_basename_order: HashMap<String, HashMap<String, Vec<i64>>>,
    /// All non-empty canonical directory paths sorted in UTF-8 byte order
    /// (#120). Built once per immutable snapshot; descendant-directory Top-K
    /// binary-searches the segment-boundary prefix range and reads at most
    /// K+1 paths without traversing or sorting the requested subtree.
    dir_paths_sorted: Vec<String>,
    stats: DirectoryIndexStats,
}

impl PathDirectoryIndex {
    /// Build the immutable index from a snapshot's file metadata. Called once
    /// during snapshot load and shared via `Arc<SnapshotData>`. This baseline
    /// constructor builds no mount-owned scope index; snapshot loading uses
    /// the crate-internal `from_files_with_mounts` when a valid #272 workspace
    /// mount catalog is available.
    pub fn from_files(files: &HashMap<i64, FileMeta>) -> Self {
        Self::from_files_with_mounts(files, &[])
    }

    pub(crate) fn from_files_with_mounts(
        files: &HashMap<i64, FileMeta>,
        mounts: &[String],
    ) -> Self {
        let mut children: HashMap<String, DirChildren> = HashMap::new();
        for (&id, meta) in files {
            if meta.path.is_empty() {
                continue;
            }
            let segments: Vec<&str> = meta.path.split('/').collect();
            let mut parent = String::new();
            for (index, segment) in segments.iter().enumerate() {
                if index + 1 == segments.len() {
                    children.entry(parent).or_default().files.push(id);
                    break;
                } else {
                    children
                        .entry(parent.clone())
                        .or_default()
                        .dirs
                        .push((*segment).to_string());
                    if parent.is_empty() {
                        parent = (*segment).to_string();
                    } else {
                        parent.push('/');
                        parent.push_str(segment);
                    }
                }
            }
        }

        let mut path_order: Vec<i64> = files
            .iter()
            .filter(|(_, meta)| !meta.path.is_empty())
            .map(|(&id, _)| id)
            .collect();
        path_order.sort_by(|a, b| {
            files
                .get(a)
                .map(|meta| meta.path.as_str())
                .cmp(&files.get(b).map(|meta| meta.path.as_str()))
                .then_with(|| a.cmp(b))
        });
        // New sorted basename index (Option A): each bucket holds file ids
        // ranked by full normalized path byte order. One extra i64 per file
        // plus one key String/Vec per distinct basename; built once per
        // immutable snapshot, never per query.
        let mut basename_order: HashMap<String, Vec<i64>> = HashMap::new();
        for (&id, meta) in files {
            if meta.path.is_empty() {
                continue;
            }
            let base = meta.path.rsplit('/').next().unwrap_or(meta.path.as_str());
            basename_order.entry(base.to_string()).or_default().push(id);
        }
        for ids in basename_order.values_mut() {
            ids.sort_by(|a, b| {
                files
                    .get(a)
                    .map(|meta| meta.path.as_str())
                    .cmp(&files.get(b).map(|meta| meta.path.as_str()))
                    .then_with(|| a.cmp(b))
            });
        }
        let mut basename_sorted_keys: Vec<String> = basename_order.keys().cloned().collect();
        basename_sorted_keys.sort();
        // #278: mount-owned exact basename subranges derived once from the
        // same immutable metadata and validated #272 catalog mounts. Every
        // catalog mount gets an entry (even if it owns zero files) so a valid
        // scoped query always performs one mount-scope and one bucket lookup.
        let mut sorted_mounts = mounts.to_vec();
        sorted_mounts.sort();
        let mut mount_basename_order: HashMap<String, HashMap<String, Vec<i64>>> =
            HashMap::with_capacity(sorted_mounts.len());
        for mount in &sorted_mounts {
            mount_basename_order.insert(mount.clone(), HashMap::new());
        }
        if !sorted_mounts.is_empty() {
            for (&id, meta) in files {
                if meta.path.is_empty() {
                    continue;
                }
                let Some(owner) = crate::search::workspace_mount_owner(&meta.path, &sorted_mounts)
                else {
                    continue;
                };
                let base = meta.path.rsplit('/').next().unwrap_or(meta.path.as_str());
                mount_basename_order
                    .get_mut(owner)
                    .expect("owner was returned from mounts")
                    .entry(base.to_string())
                    .or_default()
                    .push(id);
            }
            for buckets in mount_basename_order.values_mut() {
                for ids in buckets.values_mut() {
                    ids.sort_by(|a, b| {
                        files
                            .get(a)
                            .map(|meta| meta.path.as_str())
                            .cmp(&files.get(b).map(|meta| meta.path.as_str()))
                            .then_with(|| a.cmp(b))
                    });
                }
            }
        }
        let mut directory_nodes = 0usize;
        let mut child_dir_links = 0usize;
        let mut file_links = 0usize;
        let mut estimated_heap_bytes = children.capacity()
            * (std::mem::size_of::<String>() + std::mem::size_of::<DirChildren>() + 1);
        estimated_heap_bytes += path_order.capacity() * std::mem::size_of::<i64>();
        for (key, node) in children.iter_mut() {
            node.dirs.sort();
            node.dirs.dedup();
            node.files.sort_by(|a, b| {
                files
                    .get(a)
                    .map(|m| m.path.as_str())
                    .cmp(&files.get(b).map(|m| m.path.as_str()))
            });
            directory_nodes += 1;
            child_dir_links += node.dirs.len();
            file_links += node.files.len();
            estimated_heap_bytes += key.capacity();
            estimated_heap_bytes += node.dirs.capacity() * std::mem::size_of::<String>();
            for name in &node.dirs {
                estimated_heap_bytes += name.capacity();
            }
            estimated_heap_bytes += node.files.capacity() * std::mem::size_of::<i64>();
        }
        let mut basename_keys = 0usize;
        let mut basename_file_links = 0usize;
        let mut basename_estimated_heap_bytes = basename_order.capacity()
            * (std::mem::size_of::<String>() + std::mem::size_of::<Vec<i64>>() + 1);
        for (base, ids) in &basename_order {
            basename_keys += 1;
            basename_file_links += ids.len();
            basename_estimated_heap_bytes += base.capacity();
            basename_estimated_heap_bytes += ids.capacity() * std::mem::size_of::<i64>();
        }
        let mut basename_sorted_keys_estimated_heap_bytes =
            basename_sorted_keys.capacity() * std::mem::size_of::<String>();
        for key in &basename_sorted_keys {
            basename_sorted_keys_estimated_heap_bytes += key.capacity();
        }
        estimated_heap_bytes +=
            basename_estimated_heap_bytes + basename_sorted_keys_estimated_heap_bytes;
        let mut dir_paths_sorted: Vec<String> = children
            .keys()
            .filter(|path| !path.is_empty())
            .cloned()
            .collect();
        dir_paths_sorted.sort();
        let mut directory_paths_sorted_estimated_heap_bytes =
            dir_paths_sorted.capacity() * std::mem::size_of::<String>();
        for path in &dir_paths_sorted {
            directory_paths_sorted_estimated_heap_bytes += path.capacity();
        }
        estimated_heap_bytes += directory_paths_sorted_estimated_heap_bytes;
        let mut mount_basename_keys = 0usize;
        let mut mount_basename_file_links = 0usize;
        let mut mount_basename_estimated_heap_bytes = mount_basename_order.capacity()
            * (std::mem::size_of::<String>()
                + std::mem::size_of::<HashMap<String, Vec<i64>>>()
                + 1);
        for (mount, buckets) in &mount_basename_order {
            mount_basename_estimated_heap_bytes += mount.capacity();
            mount_basename_estimated_heap_bytes += buckets.capacity()
                * (std::mem::size_of::<String>() + std::mem::size_of::<Vec<i64>>() + 1);
            for (base, ids) in buckets {
                mount_basename_keys += 1;
                mount_basename_file_links += ids.len();
                mount_basename_estimated_heap_bytes += base.capacity();
                mount_basename_estimated_heap_bytes += ids.capacity() * std::mem::size_of::<i64>();
            }
        }
        estimated_heap_bytes += mount_basename_estimated_heap_bytes;
        Self {
            children,
            path_order,
            basename_order,
            basename_sorted_keys,
            mount_basename_order,
            dir_paths_sorted,
            stats: DirectoryIndexStats {
                directory_nodes,
                child_dir_links,
                file_links,
                estimated_heap_bytes,
                basename_keys,
                basename_file_links,
                basename_estimated_heap_bytes,
                basename_sorted_keys_estimated_heap_bytes,
                directory_paths_sorted_estimated_heap_bytes,
                mount_basename_keys,
                mount_basename_file_links,
                mount_basename_estimated_heap_bytes,
            },
        }
    }

    /// Bounded path-prefix Top-K over the immutable sorted path index.
    ///
    /// Matching is raw, case-sensitive `path.starts_with(prefix)` on
    /// normalized workspace file paths (no basename-only, substring, symbol
    /// or directory-recursion semantics). It is a byte prefix, not a segment
    /// boundary: `a` also matches `ab`, and `project/src` also matches
    /// `project/src2/other.c`. Ranking is path ascending (byte/UTF-8 lexical
    /// order; paths are unique; id breaks ties). Work is O(log F + limit):
    /// lower-bound binary search (at most `ceil(log2(F + 1))` probes) plus at
    /// most `limit + 1` sequential path checks (entries + one truncation
    /// lookahead/nonmatch), independent of unrelated path count.
    pub fn query_path_prefix(
        &self,
        prefix: &str,
        limit: usize,
        files: &HashMap<i64, FileMeta>,
    ) -> (Vec<PathPrefixEntry>, bool, PathPrefixWork) {
        self.query_path_prefix_after(prefix, None, limit, files)
    }

    /// Same raw, case-sensitive full-path prefix query/order as
    /// [`Self::query_path_prefix`], with an optional keyset continuation
    /// `after` (the last path already emitted). When present the binary search
    /// seeks to the first path strictly greater than `after` instead of the
    /// prefix lower bound; unrelated preceding paths are never re-scanned.
    pub fn query_path_prefix_after(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
        files: &HashMap<i64, FileMeta>,
    ) -> (Vec<PathPrefixEntry>, bool, PathPrefixWork) {
        let limit = limit.max(1);
        let mut work = PathPrefixWork {
            algorithm: "sorted_path_prefix_binary_search",
            ..Default::default()
        };
        // First sorted path >= prefix, or strictly > `after` for a keyset
        // continuation page.
        let mut lo = 0usize;
        let mut hi = self.path_order.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            work.binary_search_probes += 1;
            let path = files
                .get(&self.path_order[mid])
                .map(|meta| meta.path.as_str())
                .unwrap_or("");
            let before = match after {
                Some(last) => path <= last,
                None => path < prefix,
            };
            if before {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut entries = Vec::with_capacity(limit);
        let mut truncated = false;
        let mut index = lo;
        while index < self.path_order.len() {
            let id = self.path_order[index];
            work.sequential_paths_checked += 1;
            let Some(meta) = files.get(&id) else {
                index += 1;
                continue;
            };
            if !meta.path.starts_with(prefix) {
                break;
            }
            if entries.len() == limit {
                truncated = true;
                break;
            }
            entries.push(PathPrefixEntry {
                file_id: id,
                path: meta.path.clone(),
                lang: meta.lang.clone(),
                size: meta.size,
                mtime: meta.mtime,
            });
            index += 1;
        }
        work.paths_accessed = work.binary_search_probes + work.sequential_paths_checked;
        work.entries_returned = entries.len();
        (entries, truncated, work)
    }

    /// Bounded exact-basename Top-K over the immutable snapshot path table.
    ///
    /// Matching is an exact literal bucket lookup on the final normalized
    /// path segment: case-sensitive, no Unicode normalization, and `%`/`_`/`*`
    /// are ordinary characters (no glob/regex interpretation). The bucket is
    /// pre-sorted by full normalized path ascending (byte/UTF-8 lexical
    /// order; id breaks ties), so query work is one hash-bucket lookup plus at
    /// most `limit + 1` candidate reads (the K entries plus one truncation
    /// probe) and zero query-time path comparisons. It returns no total match
    /// count and no continuation cursor.
    ///
    /// `limit` must be `1..=MAX_BASENAME_LIMIT`; empty queries, queries
    /// containing NUL or a path separator (`/` or `\`), and queries longer
    /// than `MAX_BASENAME_BYTES` are rejected with an error (never clamped).
    ///
    /// Crate-internal helper: `files` must be the snapshot metadata used to
    /// build this index. External callers use `Searcher::file_basename_top_k`.
    pub(crate) fn query_basename_top_k(
        &self,
        basename: &str,
        limit: usize,
        files: &HashMap<i64, FileMeta>,
    ) -> anyhow::Result<(Vec<BasenameEntry>, bool, BasenameTopKWork)> {
        if let Err(message) = validate_basename_limit(limit) {
            anyhow::bail!("{message}");
        }
        if let Err(message) = validate_basename_literal(basename) {
            anyhow::bail!("{message}");
        }
        let mut work = BasenameTopKWork {
            algorithm: "sorted_basename_bucket_lookup",
            bucket_lookups: 1,
            ..Default::default()
        };
        let Some(ids) = self.basename_order.get(basename) else {
            return Ok((Vec::new(), false, work));
        };
        let max_candidates = limit.saturating_add(1);
        let mut entries = Vec::with_capacity(limit.min(ids.len()));
        let mut truncated = false;
        for &id in ids {
            // Independent access cap: never rely only on a successful push to
            // stop; missing/duplicate-looking metadata can never raise the
            // candidate scan beyond K+1.
            if work.candidate_entries_accessed == max_candidates {
                break;
            }
            work.candidate_entries_accessed += 1;
            if entries.len() == limit {
                truncated = true;
                break;
            }
            let Some(meta) = files.get(&id) else {
                anyhow::bail!("snapshot metadata is missing for indexed basename file id {id}");
            };
            entries.push(BasenameEntry {
                file_id: id,
                path: meta.path.clone(),
                lang: meta.lang.clone(),
                size: meta.size,
                mtime: meta.mtime,
            });
        }
        work.entries_returned = entries.len();
        Ok((entries, truncated, work))
    }

    /// Bounded exact-basename Top-K restricted to one exact mount identity
    /// (#278) over the load-time mount-owned subrange index.
    ///
    /// Matching and ordering are identical to [`Self::query_basename_top_k`]
    /// (case-sensitive literal basename; full normalized path byte order;
    /// id tie-break), but candidates are limited to files whose longest
    /// segment-boundary owner is `mount`. Query work is one mount-scope lookup
    /// plus one scoped bucket lookup and at most `K + 1` scoped row reads; no
    /// other mount or unrelated bucket rows are examined and no query-time
    /// ownership checks/path comparisons are performed. The public caller
    /// `Searcher::file_basename_top_k_in_mount` first validates the fixed
    /// snapshot pin and #272 catalog/selection with sorted binary search and
    /// injects that actual `selector_validation_probes` count into this work
    /// (and into post-selector errors); this crate-internal helper itself
    /// performs no selector validation.
    pub(crate) fn query_basename_top_k_in_mount(
        &self,
        mount: &str,
        basename: &str,
        limit: usize,
        files: &HashMap<i64, FileMeta>,
        selector_validation_probes: usize,
    ) -> std::result::Result<
        (Vec<BasenameEntry>, bool, BasenameMountTopKWork),
        BasenameMountQueryError,
    > {
        if validate_basename_limit(limit).is_err() {
            return Err(BasenameMountQueryError::InvalidLimit {
                limit,
                max: MAX_BASENAME_LIMIT,
                selector_validation_probes,
            });
        }
        if let Err(message) = validate_basename_literal(basename) {
            return Err(BasenameMountQueryError::InvalidBasename {
                message,
                selector_validation_probes,
            });
        }
        let Some(buckets) = self.mount_basename_order.get(mount) else {
            return Err(BasenameMountQueryError::UnknownMount {
                mount: mount.to_string(),
                selector_validation_probes,
            });
        };
        let mut work = BasenameMountTopKWork {
            algorithm: "sorted_basename_mount_bucket_lookup",
            selector_validation_probes,
            mount_scope_lookups: 1,
            bucket_lookups: 1,
            ..Default::default()
        };
        let Some(ids) = buckets.get(basename) else {
            return Ok((Vec::new(), false, work));
        };
        let max_candidates = limit.saturating_add(1);
        let mut entries = Vec::with_capacity(limit.min(ids.len()));
        let mut truncated = false;
        for &id in ids {
            if work.candidate_entries_accessed == max_candidates {
                break;
            }
            work.candidate_entries_accessed += 1;
            if entries.len() == limit {
                truncated = true;
                break;
            }
            let Some(meta) = files.get(&id) else {
                return Err(BasenameMountQueryError::MissingMetadata {
                    file_id: id,
                    selector_validation_probes,
                });
            };
            entries.push(BasenameEntry {
                file_id: id,
                path: meta.path.clone(),
                lang: meta.lang.clone(),
                size: meta.size,
                mtime: meta.mtime,
            });
        }
        work.entries_returned = entries.len();
        Ok((entries, truncated, work))
    }

    /// Bounded literal basename-prefix Top-K over the immutable snapshot.
    ///
    /// Candidate basenames are the distinct keys in `basename_sorted_keys`
    /// whose bytes start with `prefix`; ordering is basename UTF-8 byte order
    /// ascending first, then each bucket's pre-sorted full normalized path
    /// order ascending. Key positioning is a lower-bound binary search over
    /// the ordered key sequence; after it, only matching keys and their
    /// pre-sorted buckets are walked until K rows plus one lookahead row have
    /// been considered (each visited key contributes at least one row, so
    /// both visited keys and candidate rows are <= K+1). Parent directory
    /// prefixes never match because only the final path segment is keyed.
    ///
    /// Crate-internal helper: `files` must be the snapshot metadata used to
    /// build this index. External callers use
    /// `Searcher::file_basename_prefix_top_k`.
    pub(crate) fn query_basename_prefix_top_k(
        &self,
        prefix: &str,
        limit: usize,
        files: &HashMap<i64, FileMeta>,
    ) -> std::result::Result<
        (Vec<BasenameEntry>, bool, BasenamePrefixTopKWork),
        BasenamePrefixQueryError,
    > {
        if validate_basename_limit(limit).is_err() {
            return Err(BasenamePrefixQueryError::InvalidLimit {
                limit,
                max: MAX_BASENAME_LIMIT,
            });
        }
        if let Err(message) = validate_basename_literal(prefix) {
            return Err(BasenamePrefixQueryError::InvalidPrefix { message });
        }
        let mut work = BasenamePrefixTopKWork {
            algorithm: "sorted_basename_prefix_binary_search",
            ..Default::default()
        };
        let mut lo = 0usize;
        let mut hi = self.basename_sorted_keys.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            work.key_lower_bound_probes += 1;
            if self.basename_sorted_keys[mid].as_str() < prefix {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let max_candidates = limit.saturating_add(1);
        let mut entries = Vec::with_capacity(limit);
        let mut truncated = false;
        'keys: for key in &self.basename_sorted_keys[lo..] {
            if !key.starts_with(prefix) {
                break;
            }
            let Some(ids) = self.basename_order.get(key) else {
                continue;
            };
            work.matching_keys_visited += 1;
            for &id in ids {
                // Independent access cap: stop unconditionally at K+1
                // candidates even if metadata lookup never yields K rows.
                if work.candidate_entries_accessed == max_candidates {
                    break 'keys;
                }
                work.candidate_entries_accessed += 1;
                if entries.len() == limit {
                    truncated = true;
                    break 'keys;
                }
                let Some(meta) = files.get(&id) else {
                    return Err(BasenamePrefixQueryError::MissingMetadata { file_id: id });
                };
                entries.push(BasenameEntry {
                    file_id: id,
                    path: meta.path.clone(),
                    lang: meta.lang.clone(),
                    size: meta.size,
                    mtime: meta.mtime,
                });
            }
        }
        work.entries_returned = entries.len();
        Ok((entries, truncated, work))
    }

    pub fn stats(&self) -> DirectoryIndexStats {
        self.stats
    }

    fn collect(
        &self,
        dir_path: &str,
        remaining_depth: usize,
        dir_paths: &mut Vec<String>,
        file_ids: &mut Vec<i64>,
        work: &mut TreeQueryWork,
    ) {
        if remaining_depth == 0 {
            return;
        }
        let Some(node) = self.children.get(dir_path) else {
            return;
        };
        work.directories_visited += 1;
        work.child_dirs_scanned += node.dirs.len();
        work.child_files_scanned += node.files.len();
        for name in &node.dirs {
            let child = if dir_path.is_empty() {
                name.clone()
            } else {
                format!("{dir_path}/{name}")
            };
            dir_paths.push(child.clone());
            if remaining_depth > 1 {
                self.collect(&child, remaining_depth - 1, dir_paths, file_ids, work);
            }
        }
        file_ids.extend_from_slice(&node.files);
    }

    /// Query tree entries. `depth == 1` is the direct-children fast path;
    /// deeper depths recursively expand only the requested subtree and keep
    /// the legacy ordering (all directories sorted by path, then all files
    /// sorted by path).
    pub fn query(
        &self,
        prefix: &str,
        depth: usize,
        files: &HashMap<i64, FileMeta>,
    ) -> (Vec<TreeEntry>, TreeQueryWork) {
        let prefix = prefix.trim_matches('/');
        let depth = depth.max(1);
        let mut work = TreeQueryWork {
            algorithm: "immutable_directory_index",
            ..Default::default()
        };
        if !self.children.contains_key(prefix) {
            return (Vec::new(), work);
        }
        let mut dir_paths: Vec<String> = Vec::new();
        let mut file_ids: Vec<i64> = Vec::new();
        self.collect(prefix, depth, &mut dir_paths, &mut file_ids, &mut work);
        dir_paths.sort();
        file_ids.sort_by(|a, b| {
            files
                .get(a)
                .map(|m| m.path.as_str())
                .cmp(&files.get(b).map(|m| m.path.as_str()))
        });
        let mut entries = Vec::with_capacity(dir_paths.len() + file_ids.len());
        for path in dir_paths {
            entries.push(TreeEntry {
                path,
                is_dir: true,
                lang: None,
                size: None,
                mtime: None,
            });
        }
        for id in file_ids {
            if let Some(meta) = files.get(&id) {
                entries.push(TreeEntry {
                    path: meta.path.clone(),
                    is_dir: false,
                    lang: Some(meta.lang.clone()),
                    size: Some(meta.size),
                    mtime: Some(meta.mtime),
                });
            }
        }
        work.entries_returned = entries.len();
        (entries, work)
    }

    /// First index whose element compares `Greater` than the cursor boundary.
    /// Counts every accessed element in the caller's diagnostic work counter.
    fn upper_bound<T>(
        slice: &[T],
        mut cmp: impl FnMut(&T) -> Ordering,
        probes: &mut usize,
    ) -> usize {
        let mut lo = 0usize;
        let mut hi = slice.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            *probes += 1;
            if cmp(&slice[mid]) == Ordering::Greater {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    }

    fn child_dir_path(prefix: &str, name: &str) -> String {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        }
    }

    /// Bounded opt-in pagination for direct children only (`depth == 1`).
    ///
    /// Uses the immutable sorted directory vectors: the cursor is located by
    /// binary search and at most `limit` entries are materialized; nothing is
    /// cloned or sorted for the whole directory. Ordering is unchanged:
    /// directories first by full path, then files by full path. Returns
    /// `(entries, has_more, work)` where work counts binary-search probes plus
    /// materialized entries, not the whole child list.
    pub fn query_page(
        &self,
        prefix: &str,
        limit: usize,
        after: Option<&TreePageCursor>,
        files: &HashMap<i64, FileMeta>,
    ) -> (Vec<TreeEntry>, bool, TreeQueryWork) {
        let prefix = prefix.trim_matches('/');
        let limit = limit.max(1);
        let mut work = TreeQueryWork {
            algorithm: "immutable_directory_index_page",
            ..Default::default()
        };
        let Some(node) = self.children.get(prefix) else {
            return (Vec::new(), false, work);
        };
        work.directories_visited = 1;
        let mut dir_pos = 0usize;
        let mut file_pos = 0usize;
        match after {
            None => {}
            Some(cursor) if cursor.after_is_dir => {
                dir_pos = Self::upper_bound(
                    &node.dirs,
                    |name| {
                        Self::child_dir_path(prefix, name)
                            .as_str()
                            .cmp(cursor.after_path.as_str())
                    },
                    &mut work.child_dirs_scanned,
                );
            }
            Some(cursor) => {
                // Directories precede files, so a file boundary means every
                // directory child has already been consumed on earlier pages.
                dir_pos = node.dirs.len();
                file_pos = Self::upper_bound(
                    &node.files,
                    |id| {
                        files
                            .get(id)
                            .map(|meta| meta.path.as_str())
                            .unwrap_or("")
                            .cmp(cursor.after_path.as_str())
                    },
                    &mut work.child_files_scanned,
                );
            }
        }
        let mut entries = Vec::with_capacity(limit);
        while entries.len() < limit && dir_pos < node.dirs.len() {
            let name = &node.dirs[dir_pos];
            work.child_dirs_scanned += 1;
            entries.push(TreeEntry {
                path: Self::child_dir_path(prefix, name),
                is_dir: true,
                lang: None,
                size: None,
                mtime: None,
            });
            dir_pos += 1;
        }
        while entries.len() < limit && file_pos < node.files.len() {
            let id = node.files[file_pos];
            work.child_files_scanned += 1;
            if let Some(meta) = files.get(&id) {
                entries.push(TreeEntry {
                    path: meta.path.clone(),
                    is_dir: false,
                    lang: Some(meta.lang.clone()),
                    size: Some(meta.size),
                    mtime: Some(meta.mtime),
                });
            }
            file_pos += 1;
        }
        let has_more = dir_pos < node.dirs.len() || file_pos < node.files.len();
        work.entries_returned = entries.len();
        (entries, has_more, work)
    }

    /// Bounded recursive descendant-directory Top-K (#120).
    ///
    /// The returned directory is normalized with the shared canonical
    /// relative-path rules (empty/`.`/leading/trailing/duplicate slashes and
    /// `..` resolve to the same canonical directory; escaping `..` is
    /// rejected). Matching is segment-boundary descendant-only: prefix
    /// `"a/b"` matches `"a/b/..."` and never `"a/bc/..."`, the queried
    /// directory itself or files. Entries are ordered by canonical path UTF-8
    /// bytes ascending; K+1 lookahead only proves `truncated`.
    ///
    /// Query work is one lower-bound binary search over `dir_paths_sorted`
    /// plus at most `limit + 1` sequential path checks; it never traverses or
    /// sorts the requested subtree. The sorted directory list is built once
    /// per immutable snapshot; its preprocessing cost is not counted in query
    /// work.
    ///
    /// Crate-internal helper; external callers must use the pinned
    /// `Searcher::directory_descendant_top_k` entry.
    pub(crate) fn query_descendant_directories_top_k(
        &self,
        directory: &str,
        limit: usize,
    ) -> Result<
        (
            String,
            Vec<DirectoryDescendantEntry>,
            bool,
            DirectoryDescendantTopKWork,
        ),
        DirectoryDescendantQueryError,
    > {
        if !(1..=MAX_DIRECTORY_DESCENDANT_LIMIT).contains(&limit) {
            return Err(DirectoryDescendantQueryError::InvalidLimit {
                limit,
                max: MAX_DIRECTORY_DESCENDANT_LIMIT,
            });
        }
        if directory.len() > MAX_DIRECTORY_DESCENDANT_PATH_BYTES {
            return Err(DirectoryDescendantQueryError::InvalidDirectory {
                message: format!(
                    "directory path exceeds {MAX_DIRECTORY_DESCENDANT_PATH_BYTES} bytes"
                ),
            });
        }
        if directory.contains('\0') {
            return Err(DirectoryDescendantQueryError::InvalidDirectory {
                message: "directory path must not contain NUL".to_string(),
            });
        }
        let canonical = xref_core::path::clean_rel_path(directory).ok_or_else(|| {
            DirectoryDescendantQueryError::InvalidDirectory {
                message: "directory path must not escape the snapshot root".to_string(),
            }
        })?;
        let range_prefix = if canonical.is_empty() {
            String::new()
        } else {
            format!("{canonical}/")
        };
        let mut work = DirectoryDescendantTopKWork {
            algorithm: "sorted_directory_paths_prefix_binary_search",
            ..Default::default()
        };
        let mut lo = 0usize;
        let mut hi = self.dir_paths_sorted.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            work.binary_search_probes += 1;
            if self.dir_paths_sorted[mid].as_str() < range_prefix.as_str() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut entries = Vec::with_capacity(limit);
        let mut truncated = false;
        let mut index = lo;
        while index < self.dir_paths_sorted.len() {
            work.sequential_paths_checked += 1;
            let path = &self.dir_paths_sorted[index];
            if !path.starts_with(range_prefix.as_str()) {
                break;
            }
            if entries.len() == limit {
                truncated = true;
                break;
            }
            entries.push(DirectoryDescendantEntry { path: path.clone() });
            index += 1;
        }
        work.paths_accessed = work.binary_search_probes + work.sequential_paths_checked;
        work.entries_returned = entries.len();
        Ok((canonical, entries, truncated, work))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};
    use std::time::Instant;

    fn dummy_meta(id: i64, path: String) -> FileMeta {
        FileMeta {
            id,
            doc_id: id as u32,
            path,
            lang: "c".to_string(),
            size: 12,
            mtime: 345,
            hash: format!("{id:064x}"),
            is_ascii: true,
            content_pack: String::new(),
            content_offset: 0,
            content_length: 0,
        }
    }

    fn prefix_test_meta(id: i64, path: String) -> FileMeta {
        let mut meta = dummy_meta(id, path);
        meta.lang = if id % 3 == 0 { "cpp" } else { "c" }.to_string();
        meta.size = id as u64 * 11 + 7;
        meta.mtime = 1_700_000_000 - id;
        meta
    }
    fn naive_basename_oracle(
        files: &HashMap<i64, FileMeta>,
        basename: &str,
        limit: usize,
    ) -> (Vec<BasenameEntry>, bool, usize) {
        let mut matches: Vec<&FileMeta> = files
            .values()
            .filter(|meta| {
                !meta.path.is_empty()
                    && meta.path.rsplit('/').next().unwrap_or(meta.path.as_str()) == basename
            })
            .collect();
        matches.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
        let total = matches.len();
        let truncated = total > limit;
        let entries = matches
            .into_iter()
            .take(limit)
            .map(|meta| BasenameEntry {
                file_id: meta.id,
                path: meta.path.clone(),
                lang: meta.lang.clone(),
                size: meta.size,
                mtime: meta.mtime,
            })
            .collect();
        (entries, truncated, total)
    }
    fn assert_basename_work_bound(
        work: BasenameTopKWork,
        expected_limit: usize,
        total_matches: usize,
        expected_entries: usize,
        label: &str,
    ) {
        assert_eq!(work.algorithm, "sorted_basename_bucket_lookup", "{label}");
        assert_eq!(work.bucket_lookups, 1, "{label}");
        assert_eq!(work.path_comparisons, 0, "{label}");
        assert_eq!(work.entries_returned, expected_entries, "{label}");
        let expected_accessed = if total_matches > expected_limit {
            expected_limit + 1
        } else {
            total_matches
        };
        assert_eq!(
            work.candidate_entries_accessed, expected_accessed,
            "{label}"
        );
        assert!(
            work.candidate_entries_accessed <= expected_limit + 1,
            "{label}: candidate access must be at most K+1"
        );
    }
    fn naive_basename_prefix_oracle(
        files: &HashMap<i64, FileMeta>,
        prefix: &str,
        limit: usize,
    ) -> (Vec<BasenameEntry>, bool, usize) {
        let mut matches: Vec<(&str, &FileMeta)> = files
            .values()
            .filter_map(|meta| {
                if meta.path.is_empty() {
                    return None;
                }
                let basename = meta.path.rsplit('/').next().unwrap_or(meta.path.as_str());
                basename.starts_with(prefix).then_some((basename, meta))
            })
            .collect();
        matches.sort_by(|(base_a, a), (base_b, b)| {
            base_a
                .cmp(base_b)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.id.cmp(&b.id))
        });
        let total = matches.len();
        let truncated = total > limit;
        let entries = matches
            .into_iter()
            .take(limit)
            .map(|(_, meta)| BasenameEntry {
                file_id: meta.id,
                path: meta.path.clone(),
                lang: meta.lang.clone(),
                size: meta.size,
                mtime: meta.mtime,
            })
            .collect();
        (entries, truncated, total)
    }
    fn lower_bound_probe_bound(key_count: usize) -> usize {
        if key_count == 0 {
            0
        } else {
            key_count.ilog2() as usize + 1
        }
    }
    fn assert_basename_prefix_work_bound(
        work: BasenamePrefixTopKWork,
        expected_limit: usize,
        total_matches: usize,
        expected_entries: usize,
        key_count: usize,
        label: &str,
    ) {
        assert_eq!(
            work.algorithm, "sorted_basename_prefix_binary_search",
            "{label}"
        );
        assert_eq!(work.path_comparisons, 0, "{label}");
        assert_eq!(work.entries_returned, expected_entries, "{label}");
        let expected_accessed = if total_matches > expected_limit {
            expected_limit + 1
        } else {
            total_matches
        };
        assert_eq!(
            work.candidate_entries_accessed, expected_accessed,
            "{label}"
        );
        assert!(
            work.candidate_entries_accessed <= expected_limit + 1,
            "{label}: candidate access must be at most K+1"
        );
        assert!(
            work.matching_keys_visited <= expected_limit + 1,
            "{label}: matching key visits must be at most K+1"
        );
        assert!(
            work.matching_keys_visited <= work.candidate_entries_accessed,
            "{label}: every visited key contributes at least one candidate row"
        );
        assert!(
            work.key_lower_bound_probes <= lower_bound_probe_bound(key_count),
            "{label}: key probes {} exceed lower-bound bound {} for {} keys",
            work.key_lower_bound_probes,
            lower_bound_probe_bound(key_count),
            key_count
        );
    }
    fn assert_basename_prefix_index_query(
        index: &PathDirectoryIndex,
        files: &HashMap<i64, FileMeta>,
        prefix: &str,
        limit: usize,
        label: &str,
    ) -> (Vec<BasenameEntry>, bool, BasenamePrefixTopKWork, usize) {
        let (entries, truncated, work) = index
            .query_basename_prefix_top_k(prefix, limit, files)
            .unwrap_or_else(|error| panic!("{label} prefix={prefix:?}: {error}"));
        let (expected, expected_truncated, total) =
            naive_basename_prefix_oracle(files, prefix, limit);
        assert_eq!(entries, expected, "{label} prefix={prefix:?}");
        assert_eq!(
            truncated, expected_truncated,
            "{label} prefix={prefix:?} total={total}"
        );
        assert_basename_prefix_work_bound(
            work,
            limit,
            total,
            entries.len(),
            index.stats().basename_keys,
            &format!("{label} prefix={prefix:?} limit={limit}"),
        );
        (entries, truncated, work, total)
    }

    #[test]
    fn basename_top_k_100k_matches_oracle_with_special_names_and_bounded_work() {
        #[derive(Debug)]
        struct Built {
            files: HashMap<i64, FileMeta>,
            index: PathDirectoryIndex,
            build_ms: f64,
        }
        fn build_corpus(total: usize) -> Built {
            let mut target_paths: Vec<String> = Vec::new();
            for index in 0..2048 {
                target_paths.push(format!("heavy/{index:04}/heavy.c"));
            }
            for index in 0..13 {
                target_paths.push(format!("rare/{index:02}/rare.c"));
            }
            for index in 0..7 {
                target_paths.push(format!("exact/{index:02}/seven.c"));
            }
            for index in 0..8 {
                target_paths.push(format!("over/{index:02}/eight.c"));
            }
            for index in 0..100 {
                target_paths.push(format!("hundred/{index:03}/hundred.c"));
            }
            for index in 0..101 {
                target_paths.push(format!("over100/{index:03}/over100.c"));
            }
            for path in [
                "Dir/Case.c",
                "dir/case.c",
                "unicode/café.c",
                "unicode2/cafe\u{0301}.c",
                "space dir/space name.c",
                "literals/100%_literal.c",
                "literals/a_b.c",
                "literals/axb.c",
                "literals/star*.c",
                "literals/starX.c",
                "root.c",
                "nested/root.c",
                "single/single.c",
            ] {
                target_paths.push(path.to_string());
            }
            target_paths.sort();
            target_paths.dedup();
            let target_count = target_paths.len();
            assert!(total > target_count + 1000);
            let mut files = HashMap::new();
            // Deliberately assign IDs in reverse path order so the legacy
            // id-sorted basename bucket would return the wrong Top-K order.
            for (position, path) in target_paths.iter().enumerate() {
                let id = (target_count - position) as i64;
                files.insert(id, prefix_test_meta(id, path.clone()));
            }
            let filler = total - target_count;
            for (offset, index) in (0..filler).enumerate() {
                let id = target_count as i64 + 1 + offset as i64;
                let path = format!("unrelated/d{:04}/f{index:06}.c", index / 1000);
                files.insert(id, prefix_test_meta(id, path));
            }
            assert_eq!(files.len(), total);
            let started = Instant::now();
            let index = PathDirectoryIndex::from_files(&files);
            let build_ms = started.elapsed().as_secs_f64() * 1000.0;
            Built {
                files,
                index,
                build_ms,
            }
        }

        let ten = build_corpus(10_000);
        let hundred = build_corpus(100_000);
        let ten_stats = ten.index.stats();
        let hundred_stats = hundred.index.stats();
        assert_eq!(ten_stats.basename_file_links, 10_000);
        assert_eq!(hundred_stats.basename_file_links, 100_000);
        assert!(hundred_stats.basename_keys > ten_stats.basename_keys);
        assert!(
            hundred_stats.basename_estimated_heap_bytes > ten_stats.basename_estimated_heap_bytes
        );
        assert!(hundred_stats.estimated_heap_bytes > ten_stats.estimated_heap_bytes);
        assert!(ten_stats.estimated_heap_bytes >= ten_stats.basename_estimated_heap_bytes);
        assert!(hundred_stats.estimated_heap_bytes >= hundred_stats.basename_estimated_heap_bytes);

        let basenames = [
            ("heavy.c", 2048usize),
            ("rare.c", 13),
            ("seven.c", 7),
            ("eight.c", 8),
            ("hundred.c", 100),
            ("over100.c", 101),
            ("single.c", 1),
            ("Case.c", 1),
            ("case.c", 1),
            ("café.c", 1),
            ("cafe\u{0301}.c", 1),
            ("space name.c", 1),
            ("100%_literal.c", 1),
            ("a_b.c", 1),
            ("axb.c", 1),
            ("star*.c", 1),
            ("root.c", 2),
            ("missing.c", 0),
            ("a%b.c", 0),
            ("a_b", 0),
            ("star*", 0),
        ];
        let mut max_candidate_accessed = 0usize;
        for (basename, expected_total) in basenames {
            for limit in [1usize, 7, DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT] {
                let (entries_10k, truncated_10k, work_10k) = ten
                    .index
                    .query_basename_top_k(basename, limit, &ten.files)
                    .unwrap();
                let (expected, expected_truncated, total) =
                    naive_basename_oracle(&ten.files, basename, limit);
                assert_eq!(total, expected_total, "oracle corpus count {basename:?}");
                assert_eq!(
                    entries_10k, expected,
                    "10k entries basename={basename:?} limit={limit}"
                );
                assert_eq!(
                    truncated_10k, expected_truncated,
                    "10k truncated basename={basename:?} limit={limit}"
                );
                assert_basename_work_bound(
                    work_10k,
                    limit,
                    total,
                    entries_10k.len(),
                    &format!("10k basename={basename:?} limit={limit}"),
                );
                let (entries_100k, truncated_100k, work_100k) = hundred
                    .index
                    .query_basename_top_k(basename, limit, &hundred.files)
                    .unwrap();
                let (expected_100k, expected_truncated_100k, total_100k) =
                    naive_basename_oracle(&hundred.files, basename, limit);
                assert_eq!(total_100k, total);
                assert_eq!(
                    entries_100k, expected_100k,
                    "100k entries basename={basename:?} limit={limit}"
                );
                assert_eq!(
                    entries_100k, entries_10k,
                    "same target corpus entries at 10k/100k"
                );
                assert_eq!(truncated_100k, expected_truncated_100k);
                assert_eq!(truncated_100k, truncated_10k);
                assert_basename_work_bound(
                    work_100k,
                    limit,
                    total,
                    entries_100k.len(),
                    &format!("100k basename={basename:?} limit={limit}"),
                );
                assert_eq!(
                    work_100k, work_10k,
                    "10x unrelated paths must not change basename query work"
                );
                max_candidate_accessed =
                    max_candidate_accessed.max(work_100k.candidate_entries_accessed);
            }
        }
        // The pre-sorted bucket returns full-path byte order, not the legacy
        // id-ascending order: IDs were assigned in reverse path order.
        let (heavy_entries, _, _) = ten
            .index
            .query_basename_top_k("heavy.c", 7, &ten.files)
            .unwrap();
        assert_eq!(heavy_entries.len(), 7);
        assert!(heavy_entries[0].path < heavy_entries[1].path);
        assert!(heavy_entries[0].file_id > heavy_entries[1].file_id);
        // Exact-literal semantics: case, Unicode composed/decomposed, spaces,
        // `%`/`_`/`*` are all literal, and duplicate basenames keep every path in
        // full-path ascending order.
        let expected_special: [(&str, &[&str]); 12] = [
            ("Case.c", &["Dir/Case.c"]),
            ("case.c", &["dir/case.c"]),
            ("café.c", &["unicode/café.c"]),
            ("cafe\u{0301}.c", &["unicode2/cafe\u{0301}.c"]),
            ("space name.c", &["space dir/space name.c"]),
            ("100%_literal.c", &["literals/100%_literal.c"]),
            ("a_b.c", &["literals/a_b.c"]),
            ("axb.c", &["literals/axb.c"]),
            ("star*.c", &["literals/star*.c"]),
            ("starX.c", &["literals/starX.c"]),
            ("root.c", &["nested/root.c", "root.c"]),
            ("missing.c", &[]),
        ];
        for (basename, expected_paths) in expected_special {
            let (entries, truncated, work) = ten
                .index
                .query_basename_top_k(basename, MAX_BASENAME_LIMIT, &ten.files)
                .unwrap();
            let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
            assert_eq!(paths, expected_paths, "literal basename {basename:?}");
            assert!(!truncated);
            assert_eq!(
                work.candidate_entries_accessed,
                expected_paths.len().min(MAX_BASENAME_LIMIT + 1)
            );
        }
        // Boundary counts: exactly K is not truncated; K+1 is truncated after a
        // single lookahead; K=100 max behaves the same way.
        let (seven, seven_trunc, seven_work) = ten
            .index
            .query_basename_top_k("seven.c", 7, &ten.files)
            .unwrap();
        assert_eq!(seven.len(), 7);
        assert!(!seven_trunc);
        assert_eq!(seven_work.candidate_entries_accessed, 7);
        let (eight, eight_trunc, eight_work) = ten
            .index
            .query_basename_top_k("eight.c", 7, &ten.files)
            .unwrap();
        assert_eq!(eight.len(), 7);
        assert!(eight_trunc);
        assert_eq!(eight_work.candidate_entries_accessed, 8);
        let (hundred_entries, hundred_trunc, hundred_work) = ten
            .index
            .query_basename_top_k("hundred.c", 100, &ten.files)
            .unwrap();
        assert_eq!(hundred_entries.len(), 100);
        assert!(!hundred_trunc);
        assert_eq!(hundred_work.candidate_entries_accessed, 100);
        let (over100, over100_trunc, over100_work) = ten
            .index
            .query_basename_top_k("over100.c", 100, &ten.files)
            .unwrap();
        assert_eq!(over100.len(), 100);
        assert!(over100_trunc);
        assert_eq!(over100_work.candidate_entries_accessed, 101);
        // Few vs many same-name candidates at the same K: query read count is
        // capped at K+1 rather than proportional to bucket size.
        let (_, _, rare_work) = ten
            .index
            .query_basename_top_k("rare.c", 7, &ten.files)
            .unwrap();
        let (_, _, heavy_work) = ten
            .index
            .query_basename_top_k("heavy.c", 7, &ten.files)
            .unwrap();
        assert_eq!(rare_work.candidate_entries_accessed, 8);
        assert_eq!(heavy_work.candidate_entries_accessed, 8);
        assert_eq!(rare_work, heavy_work);
        let (_, _, heavy_20_work) = ten
            .index
            .query_basename_top_k("heavy.c", DEFAULT_BASENAME_LIMIT, &ten.files)
            .unwrap();
        let (_, _, rare_20_work) = ten
            .index
            .query_basename_top_k("rare.c", DEFAULT_BASENAME_LIMIT, &ten.files)
            .unwrap();
        assert_eq!(heavy_20_work.candidate_entries_accessed, 21);
        assert_eq!(rare_20_work.candidate_entries_accessed, 13);
        // The low-level index entry point enforces the same K and query bounds
        // as Searcher (errors, never clamped).
        for bad_limit in [0usize, MAX_BASENAME_LIMIT + 1] {
            assert!(ten
                .index
                .query_basename_top_k("heavy.c", bad_limit, &ten.files)
                .is_err());
        }
        for bad_query in ["", "dir/file.c", "dir\\file.c", "file\0.c"] {
            assert!(ten
                .index
                .query_basename_top_k(bad_query, 10, &ten.files)
                .is_err());
        }
        assert!(ten
            .index
            .query_basename_top_k(&"x".repeat(MAX_BASENAME_BYTES + 1), 10, &ten.files)
            .is_err());
        eprintln!(
        "basename top-k 100k diagnostic: 10k build_ms={:.3} keys={} links={} basename_heap={} total_heap={} | 100k build_ms={:.3} keys={} links={} basename_heap={} total_heap={} | max_candidate_accessed={}",
        ten.build_ms,
        ten_stats.basename_keys,
        ten_stats.basename_file_links,
        ten_stats.basename_estimated_heap_bytes,
        ten_stats.estimated_heap_bytes,
        hundred.build_ms,
        hundred_stats.basename_keys,
        hundred_stats.basename_file_links,
        hundred_stats.basename_estimated_heap_bytes,
        hundred_stats.estimated_heap_bytes,
        max_candidate_accessed,
    );
    }

    #[test]
    fn basename_mount_top_k_100k_matches_oracle_with_bounded_work_and_memory() {
        const OTHER: &str = "a other";
        const TARGET: &str = "z target 中文+100% 空格";
        const MOUNTS: [&str; 2] = [OTHER, TARGET];

        #[derive(Debug)]
        struct Built {
            files: HashMap<i64, FileMeta>,
            index: PathDirectoryIndex,
            scoped_build_ms: f64,
            base_build_ms: f64,
            base_stats: DirectoryIndexStats,
            stats: DirectoryIndexStats,
            target_shared: usize,
            other_shared: usize,
        }

        fn owner<'a>(path: &str, mounts: &[&'a str]) -> Option<&'a str> {
            let mut best: Option<&'a str> = None;
            for mount in mounts {
                if (path == *mount
                    || path
                        .strip_prefix(mount)
                        .is_some_and(|rest| rest.starts_with('/')))
                    && best
                        .map(|current| mount.len() > current.len())
                        .unwrap_or(true)
                {
                    best = Some(mount);
                }
            }
            best
        }

        fn oracle_mount(
            files: &HashMap<i64, FileMeta>,
            mount: &str,
            basename: &str,
            limit: usize,
        ) -> (Vec<BasenameEntry>, bool, usize) {
            let mut matches: Vec<&FileMeta> = files
                .values()
                .filter(|meta| {
                    !meta.path.is_empty()
                        && owner(&meta.path, &MOUNTS) == Some(mount)
                        && meta.path.rsplit('/').next().unwrap_or(meta.path.as_str()) == basename
                })
                .collect();
            matches.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
            let total = matches.len();
            let truncated = total > limit;
            let entries = matches
                .into_iter()
                .take(limit)
                .map(|meta| BasenameEntry {
                    file_id: meta.id,
                    path: meta.path.clone(),
                    lang: meta.lang.clone(),
                    size: meta.size,
                    mtime: meta.mtime,
                })
                .collect();
            (entries, truncated, total)
        }

        fn assert_mount_work(
            work: BasenameMountTopKWork,
            limit: usize,
            total: usize,
            entries: usize,
            label: &str,
        ) {
            assert_eq!(
                work.algorithm, "sorted_basename_mount_bucket_lookup",
                "{label}"
            );
            assert_eq!(work.selector_validation_probes, 0, "{label}");
            assert_eq!(work.mount_scope_lookups, 1, "{label}");
            assert_eq!(work.bucket_lookups, 1, "{label}");
            assert_eq!(work.ownership_checks, 0, "{label}");
            assert_eq!(work.path_comparisons, 0, "{label}");
            assert_eq!(work.entries_returned, entries, "{label}");
            let expected_accessed = if total > limit { limit + 1 } else { total };
            assert_eq!(
                work.candidate_entries_accessed, expected_accessed,
                "{label}"
            );
            assert!(work.candidate_entries_accessed <= limit + 1, "{label}");
        }

        fn build_corpus(total: usize, other_shared: usize) -> Built {
            let mut target_paths: Vec<String> = Vec::new();
            for index in 0..150 {
                target_paths.push(format!("{TARGET}/shared/{index:04}/shared.c"));
            }
            for index in 0..1 {
                target_paths.push(format!("{TARGET}/one/{index}/one.c"));
            }
            for index in 0..2 {
                target_paths.push(format!("{TARGET}/two/{index:02}/two.c"));
            }
            for index in 0..20 {
                target_paths.push(format!("{TARGET}/exact20/{index:02}/exact20.c"));
            }
            for index in 0..21 {
                target_paths.push(format!("{TARGET}/over20/{index:02}/over20.c"));
            }
            for index in 0..100 {
                target_paths.push(format!("{TARGET}/exact100/{index:03}/exact100.c"));
            }
            for index in 0..101 {
                target_paths.push(format!("{TARGET}/over100/{index:03}/over100.c"));
            }
            for path in [
                format!("{TARGET}/Case.c"),
                format!("{TARGET}/case.c"),
                format!("{TARGET}/café.c"),
                format!("{TARGET}/cafe\u{0301}.c"),
                format!("{TARGET}/a+b%20 空格.c"),
            ] {
                target_paths.push(path);
            }
            let target_count = target_paths.len();
            assert_eq!(target_count, 400);
            let mut all_paths = target_paths;
            for index in 0..other_shared {
                all_paths.push(format!("{OTHER}/shared/{index:05}/shared.c"));
            }
            let filler = total - all_paths.len();
            for index in 0..filler {
                all_paths.push(format!(
                    "{OTHER}/unrelated/d{:04}/f{index:06}.c",
                    index / 1000
                ));
            }
            assert_eq!(all_paths.len(), total);
            // Assign ids in descending path order so an id-sorted bucket would
            // return the wrong Top-K order.
            all_paths.sort();
            let mut files = HashMap::with_capacity(total);
            for (position, path) in all_paths.into_iter().enumerate() {
                let id = (total - position) as i64;
                files.insert(id, prefix_test_meta(id, path));
            }
            let base_started = Instant::now();
            let base = PathDirectoryIndex::from_files(&files);
            let base_build_ms = base_started.elapsed().as_secs_f64() * 1000.0;
            let base_stats = base.stats();
            drop(base);
            let mounts_vec: Vec<String> = MOUNTS.iter().map(|mount| mount.to_string()).collect();
            let started = Instant::now();
            let index = PathDirectoryIndex::from_files_with_mounts(&files, &mounts_vec);
            let scoped_build_ms = started.elapsed().as_secs_f64() * 1000.0;
            let stats = index.stats();
            Built {
                files,
                index,
                scoped_build_ms,
                base_build_ms,
                base_stats,
                stats,
                target_shared: 150,
                other_shared,
            }
        }

        let ten = build_corpus(10_000, 1_000);
        let hundred = build_corpus(100_000, 50_000);
        let ten_stats = ten.stats;
        let hundred_stats = hundred.stats;
        assert_eq!(ten_stats.mount_basename_file_links, 10_000);
        assert_eq!(hundred_stats.mount_basename_file_links, 100_000);
        assert!(ten_stats.mount_basename_keys > 0);
        assert!(hundred_stats.mount_basename_keys > ten_stats.mount_basename_keys);
        assert!(ten_stats.mount_basename_estimated_heap_bytes > 0);
        assert!(
            hundred_stats.mount_basename_estimated_heap_bytes
                > ten_stats.mount_basename_estimated_heap_bytes
        );
        assert!(
            ten_stats.estimated_heap_bytes
                >= ten.base_stats.estimated_heap_bytes
                    + ten_stats.mount_basename_estimated_heap_bytes
        );
        assert!(
            hundred_stats.estimated_heap_bytes
                >= hundred.base_stats.estimated_heap_bytes
                    + hundred_stats.mount_basename_estimated_heap_bytes
        );
        assert_eq!(ten.target_shared, 150);
        assert_eq!(hundred.target_shared, 150);
        assert_eq!(ten.other_shared, 1_000);
        assert_eq!(hundred.other_shared, 50_000);

        let queries = [
            ("shared.c", 1usize, 150usize),
            ("shared.c", 20, 150),
            ("shared.c", 100, 150),
            ("one.c", 1, 1),
            ("two.c", 1, 2),
            ("exact20.c", 20, 20),
            ("over20.c", 20, 21),
            ("exact100.c", 100, 100),
            ("over100.c", 100, 101),
            ("Case.c", 20, 1),
            ("case.c", 20, 1),
            ("café.c", 20, 1),
            ("cafe\u{0301}.c", 20, 1),
            ("a+b%20 空格.c", 20, 1),
            ("missing.c", 20, 0),
        ];
        let mut max_candidate_accessed = 0usize;
        let mut ten_work_for_shared_20 = None;
        let mut target_shared_20_entries = None;
        for (basename, limit, expected_total) in queries {
            let (entries_10k, truncated_10k, work_10k) = ten
                .index
                .query_basename_top_k_in_mount(TARGET, basename, limit, &ten.files, 0)
                .unwrap();
            let (expected_10k, expected_truncated_10k, total_10k) =
                oracle_mount(&ten.files, TARGET, basename, limit);
            assert_eq!(total_10k, expected_total, "10k {basename:?}");
            assert_eq!(entries_10k, expected_10k, "10k {basename:?} K={limit}");
            assert_eq!(truncated_10k, expected_truncated_10k);
            assert_mount_work(
                work_10k,
                limit,
                total_10k,
                entries_10k.len(),
                &format!("10k {basename:?} K={limit}"),
            );
            let (entries_100k, truncated_100k, work_100k) = hundred
                .index
                .query_basename_top_k_in_mount(TARGET, basename, limit, &hundred.files, 0)
                .unwrap();
            let (expected_100k, expected_truncated_100k, total_100k) =
                oracle_mount(&hundred.files, TARGET, basename, limit);
            assert_eq!(total_100k, expected_total, "100k {basename:?}");
            assert_eq!(entries_100k, expected_100k, "100k {basename:?} K={limit}");
            assert_eq!(entries_100k, entries_10k, "10k/100k target entries");
            assert_eq!(truncated_100k, expected_truncated_100k);
            assert_mount_work(
                work_100k,
                limit,
                total_100k,
                entries_100k.len(),
                &format!("100k {basename:?} K={limit}"),
            );
            assert_eq!(
                work_100k, work_10k,
                "10x total and higher non-owned ratio must not change scoped work"
            );
            max_candidate_accessed =
                max_candidate_accessed.max(work_100k.candidate_entries_accessed);
            if basename == "shared.c" && limit == 20 {
                ten_work_for_shared_20 = Some(work_10k);
                target_shared_20_entries = Some(entries_100k);
            }
        }
        let target_shared_20_entries = target_shared_20_entries.unwrap();
        assert_eq!(target_shared_20_entries.len(), 20);
        assert!(target_shared_20_entries
            .iter()
            .all(|entry| entry.path.starts_with(TARGET)));
        let ten_work_for_shared_20 = ten_work_for_shared_20.unwrap();

        // Negative control: global unscoped Top-K for the same high-frequency
        // basename lands entirely in the other mount, while scoped still returns
        // the target's complete true Top-K above.
        let (global_entries, global_truncated, global_work) = ten
            .index
            .query_basename_top_k("shared.c", 20, &ten.files)
            .unwrap();
        assert_eq!(global_entries.len(), 20);
        assert!(global_truncated);
        assert!(global_entries
            .iter()
            .all(|entry| entry.path.starts_with(OTHER)));
        assert_eq!(global_work.algorithm, "sorted_basename_bucket_lookup");
        assert_eq!(global_work.bucket_lookups, 1);
        assert_eq!(global_work.candidate_entries_accessed, 21);
        assert_eq!(global_work.path_comparisons, 0);

        // Validation reuses #86 criteria with typed errors.
        assert!(matches!(
            ten.index.query_basename_top_k_in_mount(TARGET, "shared.c", 0, &ten.files, 0),
            Err(BasenameMountQueryError::InvalidLimit {
                limit: 0,
                max,
                selector_validation_probes: 0,
            }) if max == MAX_BASENAME_LIMIT
        ));
        assert!(matches!(
            ten.index.query_basename_top_k_in_mount(
                TARGET,
                "shared.c",
                MAX_BASENAME_LIMIT + 1,
                &ten.files,
                0
            ),
            Err(BasenameMountQueryError::InvalidLimit {
                selector_validation_probes: 0,
                ..
            })
        ));
        for bad in ["", "dir/file.c", "dir\\file.c", "file\0.c"] {
            assert!(matches!(
                ten.index
                    .query_basename_top_k_in_mount(TARGET, bad, 20, &ten.files, 0),
                Err(BasenameMountQueryError::InvalidBasename {
                    selector_validation_probes: 0,
                    ..
                })
            ));
        }
        assert!(matches!(
            ten.index
                .query_basename_top_k_in_mount("unknown mount", "shared.c", 20, &ten.files, 0),
            Err(BasenameMountQueryError::UnknownMount {
                selector_validation_probes: 0,
                ..
            })
        ));

        eprintln!(
            "mount basename top-k 100k diagnostic: 10k total=10000 target_shared=150 other_shared=1000 other_ratio={:.4} base_build_ms={:.3} scoped_build_ms={:.3} base_heap={} scoped_mount_keys={} scoped_mount_links={} scoped_mount_heap={} scoped_total_heap={} | 100k total=100000 target_shared=150 other_shared=50000 other_ratio={:.4} base_build_ms={:.3} scoped_build_ms={:.3} base_heap={} scoped_mount_keys={} scoped_mount_links={} scoped_mount_heap={} scoped_total_heap={} | max_candidate_accessed={} K20_work={:?} global_top1={}",
            ten.other_shared as f64 / (ten.other_shared + ten.target_shared) as f64,
            ten.base_build_ms,
            ten.scoped_build_ms,
            ten.base_stats.estimated_heap_bytes,
            ten_stats.mount_basename_keys,
            ten_stats.mount_basename_file_links,
            ten_stats.mount_basename_estimated_heap_bytes,
            ten_stats.estimated_heap_bytes,
            hundred.other_shared as f64
                / (hundred.other_shared + hundred.target_shared) as f64,
            hundred.base_build_ms,
            hundred.scoped_build_ms,
            hundred.base_stats.estimated_heap_bytes,
            hundred_stats.mount_basename_keys,
            hundred_stats.mount_basename_file_links,
            hundred_stats.mount_basename_estimated_heap_bytes,
            hundred_stats.estimated_heap_bytes,
            max_candidate_accessed,
            ten_work_for_shared_20,
            global_entries[0].path,
        );
    }

    #[test]
    fn basename_prefix_top_k_100k_matches_oracle_with_common_prefix_and_bounded_work() {
        #[derive(Debug)]
        struct Built {
            files: HashMap<i64, FileMeta>,
            index: PathDirectoryIndex,
            build_ms: f64,
        }
        fn build_corpus(total: usize) -> Built {
            let mut target_paths: Vec<String> = Vec::new();
            // One large same-name bucket.
            for index in 0..512 {
                target_paths.push(format!("heavy/{index:04}/sched_heavy.c"));
            }
            // A very common prefix spanning many small same-name buckets.
            for index in 0..512 {
                let key = format!("sched_common_{index:04}.c");
                target_paths.push(format!("c0/{index:04}/{key}"));
                target_paths.push(format!("c1/{index:04}/{key}"));
            }
            for index in 0..7 {
                target_paths.push(format!("b7/{index}/b7.c"));
            }
            for index in 0..8 {
                target_paths.push(format!("b8/{index}/b8.c"));
            }
            for path in [
                "case_upper/Case.c",
                "case_lower/case.c",
                "case_extra/caseExtra.c",
                "unicode_nfc/café.c",
                "unicode_nfd/cafe\u{0301}.c",
                "zh/中文.c",
                "zh_lead/ 中文 文件.c",
                "trail/a/trailing.c",
                "trail/b/trailing.c ",
                "lit/100%_literal.c",
                "lit/a_b.c",
                "lit/axb.c",
                "lit/star*.c",
                "lit/starX.c",
                "srcdir/child.c",
                "other/srcdir_file.c",
            ] {
                target_paths.push(path.to_string());
            }
            target_paths.sort();
            target_paths.dedup();
            let target_count = target_paths.len();
            assert!(total > target_count + 1000);
            let mut files = HashMap::new();
            // Reverse IDs relative to path order so an id-sorted implementation
            // would fail the within-bucket full-path ordering checks.
            for (position, path) in target_paths.iter().enumerate() {
                let id = (target_count - position) as i64;
                files.insert(id, prefix_test_meta(id, path.clone()));
            }
            let filler = total - target_count;
            for (offset, index) in (0..filler).enumerate() {
                let id = target_count as i64 + 1 + offset as i64;
                let path = format!("unrelated/d{:04}/f{index:06}.c", index / 1000);
                files.insert(id, prefix_test_meta(id, path));
            }
            assert_eq!(files.len(), total);
            let started = Instant::now();
            let index = PathDirectoryIndex::from_files(&files);
            let build_ms = started.elapsed().as_secs_f64() * 1000.0;
            Built {
                files,
                index,
                build_ms,
            }
        }

        let ten = build_corpus(10_000);
        let hundred = build_corpus(100_000);
        let ten_stats = ten.index.stats();
        let hundred_stats = hundred.index.stats();
        let expected_keys_10: HashSet<String> = ten
            .files
            .values()
            .filter(|meta| !meta.path.is_empty())
            .map(|meta| {
                meta.path
                    .rsplit('/')
                    .next()
                    .unwrap_or(meta.path.as_str())
                    .to_string()
            })
            .collect();
        let expected_keys_100: HashSet<String> = hundred
            .files
            .values()
            .filter(|meta| !meta.path.is_empty())
            .map(|meta| {
                meta.path
                    .rsplit('/')
                    .next()
                    .unwrap_or(meta.path.as_str())
                    .to_string()
            })
            .collect();
        assert_eq!(ten_stats.basename_file_links, 10_000);
        assert_eq!(hundred_stats.basename_file_links, 100_000);
        assert_eq!(ten_stats.basename_keys, expected_keys_10.len());
        assert_eq!(hundred_stats.basename_keys, expected_keys_100.len());
        assert!(ten_stats.basename_sorted_keys_estimated_heap_bytes > 0);
        assert!(
            hundred_stats.basename_sorted_keys_estimated_heap_bytes
                > ten_stats.basename_sorted_keys_estimated_heap_bytes
        );
        assert!(
            ten_stats.estimated_heap_bytes
                >= ten_stats.basename_estimated_heap_bytes
                    + ten_stats.basename_sorted_keys_estimated_heap_bytes
        );
        assert!(
            hundred_stats.estimated_heap_bytes
                >= hundred_stats.basename_estimated_heap_bytes
                    + hundred_stats.basename_sorted_keys_estimated_heap_bytes
        );

        // (prefix, expected total matching rows)
        let prefixes = [
            ("sched_common_", 1024usize),
            ("sched_heavy", 512),
            ("b7", 7),
            ("b8", 8),
            ("Case", 1),
            ("case", 2),
            ("caf", 2),
            ("café", 1),
            ("中文", 1),
            (" 中文", 1),
            ("trailing.c ", 1),
            ("trailing.c", 2),
            ("100%_", 1),
            ("a_b", 1),
            ("star", 2),
            ("star*", 1),
            ("srcdir", 1),
            ("missing", 0),
        ];
        let mut max_candidate_accessed = 0usize;
        let mut max_matching_keys = 0usize;
        let mut max_probes_10k = 0usize;
        let mut max_probes_100k = 0usize;
        for (prefix, expected_total) in prefixes {
            for limit in [1usize, 7, DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT] {
                let (entries_10k, truncated_10k, work_10k, total_10k) =
                    assert_basename_prefix_index_query(
                        &ten.index, &ten.files, prefix, limit, "10k",
                    );
                assert_eq!(
                    total_10k, expected_total,
                    "oracle corpus count prefix={prefix:?}"
                );
                let (entries_100k, truncated_100k, work_100k, total_100k) =
                    assert_basename_prefix_index_query(
                        &hundred.index,
                        &hundred.files,
                        prefix,
                        limit,
                        "100k",
                    );
                assert_eq!(total_100k, expected_total);
                assert_eq!(
                    entries_100k, entries_10k,
                    "same target rows at 10k/100k prefix={prefix:?} limit={limit}"
                );
                assert_eq!(truncated_100k, truncated_10k);
                assert_eq!(
                    work_100k.candidate_entries_accessed, work_10k.candidate_entries_accessed,
                    "unrelated keys/rows must not change sequential candidate access"
                );
                assert_eq!(
                    work_100k.matching_keys_visited, work_10k.matching_keys_visited,
                    "unrelated keys/rows must not change visited matching keys"
                );
                assert_eq!(work_100k.path_comparisons, 0);
                assert_eq!(work_10k.path_comparisons, 0);
                assert!(
                work_100k.key_lower_bound_probes <= work_10k.key_lower_bound_probes + 4,
                "10x unrelated keys may add only O(log keys) lower-bound probes: 10k={} 100k={} prefix={prefix:?}",
                work_10k.key_lower_bound_probes,
                work_100k.key_lower_bound_probes
            );
                max_candidate_accessed =
                    max_candidate_accessed.max(work_100k.candidate_entries_accessed);
                max_matching_keys = max_matching_keys.max(work_100k.matching_keys_visited);
                max_probes_10k = max_probes_10k.max(work_10k.key_lower_bound_probes);
                max_probes_100k = max_probes_100k.max(work_100k.key_lower_bound_probes);
            }
        }

        // Common-prefix counter evidence: only the rows needed for K+1 lookahead
        // and the matching keys that contain them are visited, far short of 1024
        // rows / 512 matching keys.
        let (common_entries, common_truncated, common_work, _) = assert_basename_prefix_index_query(
            &ten.index,
            &ten.files,
            "sched_common_",
            7,
            "common K=7",
        );
        assert_eq!(common_entries.len(), 7);
        assert!(common_truncated);
        assert_eq!(common_work.candidate_entries_accessed, 8);
        assert_eq!(common_work.matching_keys_visited, 4);
        assert_eq!(
            common_entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "c0/0000/sched_common_0000.c",
                "c1/0000/sched_common_0000.c",
                "c0/0001/sched_common_0001.c",
                "c1/0001/sched_common_0001.c",
                "c0/0002/sched_common_0002.c",
                "c1/0002/sched_common_0002.c",
                "c0/0003/sched_common_0003.c",
            ]
        );
        let (_, _, common_20_work, _) = assert_basename_prefix_index_query(
            &ten.index,
            &ten.files,
            "sched_common_",
            DEFAULT_BASENAME_LIMIT,
            "common K=20",
        );
        assert_eq!(common_20_work.candidate_entries_accessed, 21);
        assert_eq!(common_20_work.matching_keys_visited, 11);
        let (_, _, common_100_work, _) = assert_basename_prefix_index_query(
            &ten.index,
            &ten.files,
            "sched_common_",
            MAX_BASENAME_LIMIT,
            "common K=100",
        );
        assert_eq!(common_100_work.candidate_entries_accessed, 101);
        assert_eq!(common_100_work.matching_keys_visited, 51);

        // One large same-name bucket: one key visit, K+1 row reads, full-path order.
        let (heavy_20, heavy_20_truncated, heavy_20_work, _) = assert_basename_prefix_index_query(
            &ten.index,
            &ten.files,
            "sched_heavy",
            DEFAULT_BASENAME_LIMIT,
            "heavy K=20",
        );
        assert_eq!(heavy_20.len(), 20);
        assert!(heavy_20_truncated);
        assert_eq!(heavy_20_work.matching_keys_visited, 1);
        assert_eq!(heavy_20_work.candidate_entries_accessed, 21);
        assert_eq!(heavy_20[0].path, "heavy/0000/sched_heavy.c");
        assert_eq!(heavy_20[1].path, "heavy/0001/sched_heavy.c");
        assert!(heavy_20[0].path < heavy_20[1].path);
        assert!(
            heavy_20[0].file_id > heavy_20[1].file_id,
            "bucket must be ordered by full path, not file id"
        );
        let (_, _, heavy_100_work, _) = assert_basename_prefix_index_query(
            &ten.index,
            &ten.files,
            "sched_heavy",
            MAX_BASENAME_LIMIT,
            "heavy K=100",
        );
        assert_eq!(heavy_100_work.matching_keys_visited, 1);
        assert_eq!(heavy_100_work.candidate_entries_accessed, 101);

        // Exact K vs K+1, literal wildcard / case / Unicode byte ordering.
        let (b7_entries, b7_truncated, b7_work, _) =
            assert_basename_prefix_index_query(&ten.index, &ten.files, "b7", 7, "exact K");
        assert_eq!(b7_entries.len(), 7);
        assert!(!b7_truncated);
        assert_eq!(b7_work.matching_keys_visited, 1);
        assert_eq!(b7_work.candidate_entries_accessed, 7);
        let (b8_entries, b8_truncated, b8_work, _) =
            assert_basename_prefix_index_query(&ten.index, &ten.files, "b8", 7, "K+1");
        assert_eq!(b8_entries.len(), 7);
        assert!(b8_truncated);
        assert_eq!(b8_work.matching_keys_visited, 1);
        assert_eq!(b8_work.candidate_entries_accessed, 8);
        let (caf_entries, _, _, _) =
            assert_basename_prefix_index_query(&ten.index, &ten.files, "caf", 10, "NFC/NFD");
        assert_eq!(
            caf_entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["unicode_nfd/cafe\u{0301}.c", "unicode_nfc/café.c"]
        );
        let (star_entries, _, _, _) =
            assert_basename_prefix_index_query(&ten.index, &ten.files, "star", 10, "literal star");
        assert_eq!(
            star_entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["lit/star*.c", "lit/starX.c"]
        );
        let (srcdir_entries, _, _, _) =
            assert_basename_prefix_index_query(&ten.index, &ten.files, "srcdir", 10, "parent dir");
        assert_eq!(
            srcdir_entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["other/srcdir_file.c"],
            "parent directory prefix srcdir/ must not match"
        );

        // Low-level validation errors are typed as well.
        assert!(matches!(
            ten.index.query_basename_prefix_top_k("sched", 0, &ten.files),
            Err(BasenamePrefixQueryError::InvalidLimit { limit: 0, max }) if max == MAX_BASENAME_LIMIT
        ));
        assert!(matches!(
            ten.index
                .query_basename_prefix_top_k("sched", MAX_BASENAME_LIMIT + 1, &ten.files),
            Err(BasenamePrefixQueryError::InvalidLimit { limit, max })
                if limit == MAX_BASENAME_LIMIT + 1 && max == MAX_BASENAME_LIMIT
        ));
        for bad in ["", "a/b", "a\\b", "a\0b"] {
            assert!(
                matches!(
                    ten.index.query_basename_prefix_top_k(bad, 10, &ten.files),
                    Err(BasenamePrefixQueryError::InvalidPrefix { .. })
                ),
                "bad prefix {bad:?}"
            );
        }
        assert!(matches!(
            ten.index.query_basename_prefix_top_k(
                &"x".repeat(MAX_BASENAME_BYTES + 1),
                10,
                &ten.files
            ),
            Err(BasenamePrefixQueryError::InvalidPrefix { .. })
        ));
        let max_len = ten
            .index
            .query_basename_prefix_top_k(&"x".repeat(MAX_BASENAME_BYTES), 10, &ten.files)
            .unwrap();
        assert!(max_len.0.is_empty());
        assert!(!max_len.1);
        assert_eq!(max_len.2.candidate_entries_accessed, 0);

        eprintln!(
        "basename prefix top-k 100k diagnostic: 10k build_ms={:.3} keys={} sorted_keys_heap={} total_heap={} | 100k build_ms={:.3} keys={} sorted_keys_heap={} total_heap={} | max_candidate_accessed={} max_matching_keys={} max_key_probes_10k={} max_key_probes_100k={}",
        ten.build_ms,
        ten_stats.basename_keys,
        ten_stats.basename_sorted_keys_estimated_heap_bytes,
        ten_stats.estimated_heap_bytes,
        hundred.build_ms,
        hundred_stats.basename_keys,
        hundred_stats.basename_sorted_keys_estimated_heap_bytes,
        hundred_stats.estimated_heap_bytes,
        max_candidate_accessed,
        max_matching_keys,
        max_probes_10k,
        max_probes_100k,
    );
    }

    #[test]
    fn basename_low_level_helpers_reject_missing_metadata_and_cap_access() {
        let mut files = HashMap::new();
        for index in 0..64 {
            let id = index as i64 + 1;
            files.insert(
                id,
                prefix_test_meta(id, format!("heavy/{index:03}/heavy.c")),
            );
        }
        let index = PathDirectoryIndex::from_files(&files);
        let empty: HashMap<i64, FileMeta> = HashMap::new();
        let exact_error = index
            .query_basename_top_k("heavy.c", 1, &empty)
            .unwrap_err();
        assert!(
            format!("{exact_error:#}").contains("missing"),
            "unexpected exact error: {exact_error:#}"
        );
        match index.query_basename_prefix_top_k("heavy", 1, &empty) {
            Err(BasenamePrefixQueryError::MissingMetadata { file_id }) => {
                assert_eq!(file_id, 1);
            }
            other => panic!("expected typed MissingMetadata, got {other:?}"),
        }

        // A partially supplied metadata map must stop at K+1 candidates; it must
        // not skip missing rows and scan the rest of the 64-row bucket.
        let mut partial = HashMap::new();
        partial.insert(1, prefix_test_meta(1, "heavy/000/heavy.c".to_string()));
        let (entries, truncated, work) = index
            .query_basename_prefix_top_k("heavy", 1, &partial)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(truncated);
        assert_eq!(work.matching_keys_visited, 1);
        assert_eq!(work.candidate_entries_accessed, 2);
        let (entries, truncated, work) =
            index.query_basename_top_k("heavy.c", 1, &partial).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(truncated);
        assert_eq!(work.candidate_entries_accessed, 2);

        // Mount-owned variant uses the same independent K+1 access cap and
        // typed missing-metadata error.
        let mounts = vec!["heavy".to_string()];
        let scoped_index = PathDirectoryIndex::from_files_with_mounts(&files, &mounts);
        match scoped_index.query_basename_top_k_in_mount("heavy", "heavy.c", 1, &empty, 7) {
            Err(BasenameMountQueryError::MissingMetadata {
                file_id,
                selector_validation_probes: 7,
            }) => assert_eq!(file_id, 1),
            other => panic!("expected typed scoped MissingMetadata, got {other:?}"),
        }
        let (entries, truncated, work) = scoped_index
            .query_basename_top_k_in_mount("heavy", "heavy.c", 1, &partial, 0)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(truncated);
        assert_eq!(work.selector_validation_probes, 0);
        assert_eq!(work.mount_scope_lookups, 1);
        assert_eq!(work.bucket_lookups, 1);
        assert_eq!(work.ownership_checks, 0);
        assert_eq!(work.path_comparisons, 0);
        assert_eq!(work.candidate_entries_accessed, 2);
    }

    fn descendant_paths_oracle(
        files: &HashMap<i64, FileMeta>,
        directory: &str,
        limit: usize,
    ) -> (String, Vec<DirectoryDescendantEntry>, bool) {
        let canonical = xref_core::path::clean_rel_path(directory).unwrap();
        let range = if canonical.is_empty() {
            String::new()
        } else {
            format!("{canonical}/")
        };
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        for meta in files.values() {
            let parts: Vec<&str> = meta.path.split('/').collect();
            for end in 1..parts.len() {
                dirs.insert(parts[..end].join("/"));
            }
        }
        let mut matches: Vec<DirectoryDescendantEntry> = dirs
            .into_iter()
            .filter(|path| path.starts_with(&range))
            .map(|path| DirectoryDescendantEntry { path })
            .collect();
        matches.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        let truncated = matches.len() > limit;
        matches.truncate(limit);
        (canonical, matches, truncated)
    }

    #[test]
    fn descendant_directory_aliases_segment_boundary_k_plus_one_missing_and_errors() {
        let paths = [
            "root.c",
            "a/b/c/file.c",
            "a/b/d/file.c",
            "a/b!x/file.c",
            "a/b2/file.c",
            "a/bc/file.c",
            "space dir/sub dir/file.c",
            "中文 目录/子 目录/文件.c",
            "deep/one/two/three/four.c",
        ];
        let files: HashMap<i64, FileMeta> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let id = index as i64 + 1;
                (id, prefix_test_meta(id, (*path).to_string()))
            })
            .collect();
        let index = PathDirectoryIndex::from_files(&files);
        assert!(index.stats().directory_paths_sorted_estimated_heap_bytes > 0);
        assert!(
            index.stats().estimated_heap_bytes
                >= index.stats().directory_paths_sorted_estimated_heap_bytes
        );

        // Same canonical directory under many alias spellings gives identical
        // results; segment boundary excludes a/bc, a/b2 and a/b!x.
        let (canonical, expected_ab, truncated_ab) = descendant_paths_oracle(&files, "a/b", 20);
        assert_eq!(canonical, "a/b");
        assert_eq!(
            expected_ab
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a/b/c", "a/b/d"]
        );
        assert!(!truncated_ab);
        for alias in [
            "a/b", "/a/b/", "a/b/", "a//b", "a/./b", "a/x/../b", "a/b/../b", "a\\b",
        ] {
            let (dir, entries, truncated, work) =
                index.query_descendant_directories_top_k(alias, 20).unwrap();
            assert_eq!(dir, "a/b", "alias {alias:?}");
            assert_eq!(entries, expected_ab, "alias {alias:?}");
            assert!(!truncated, "alias {alias:?}");
            assert_eq!(work.entries_returned, entries.len());
            assert_eq!(
                work.paths_accessed,
                work.binary_search_probes + work.sequential_paths_checked
            );
        }
        // Root aliases: "" / "/" / "." / "./" are identical and return all
        // non-root directories, never files or root itself.
        let (_, expected_root, truncated_root) = descendant_paths_oracle(&files, "", 100);
        assert!(!truncated_root);
        assert!(expected_root.iter().all(|entry| !entry.path.contains(".c")));
        for alias in ["", "/", "///", ".", "./", ".//"] {
            let (dir, entries, truncated, _) = index
                .query_descendant_directories_top_k(alias, 100)
                .unwrap();
            assert_eq!(dir, "", "root alias {alias:?}");
            assert_eq!(entries, expected_root, "root alias {alias:?}");
            assert!(!truncated, "root alias {alias:?}");
        }

        // Full canonical path byte ordering including names with characters
        // before/after '/' and deeply nested directories.
        for (directory, limit) in [
            ("a", 1usize),
            ("a", 3),
            ("a", 6),
            ("a", 7),
            ("space dir", 20),
            ("中文 目录", 20),
            ("deep/one", 20),
            ("deep", 3),
            ("deep", 4),
        ] {
            let (canonical, expected, truncated) =
                descendant_paths_oracle(&files, directory, limit);
            let (dir, entries, actual_truncated, work) = index
                .query_descendant_directories_top_k(directory, limit)
                .unwrap();
            assert_eq!(dir, canonical, "{directory:?}/{limit}");
            assert_eq!(entries, expected, "{directory:?}/{limit}");
            assert_eq!(actual_truncated, truncated, "{directory:?}/{limit}");
            assert!(
                work.sequential_paths_checked <= limit + 1,
                "{directory:?}/{limit}: {:?}",
                work
            );
            assert_eq!(
                work.paths_accessed,
                work.binary_search_probes + work.sequential_paths_checked
            );
            assert_eq!(work.entries_returned, entries.len());
        }
        let (_, a_sorted, _) = descendant_paths_oracle(&files, "a", 100);
        assert_eq!(
            a_sorted
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a/b", "a/b!x", "a/b/c", "a/b/d", "a/b2", "a/bc"]
        );

        // Leaf directory, missing path and file path are complete empty (no
        // fabricated matches); non-root self is excluded.
        for directory in ["a/b/c", "missing/dir", "root.c", "a/b/c/file.c"] {
            let (canonical, entries, truncated, work) = index
                .query_descendant_directories_top_k(directory, 20)
                .unwrap();
            assert_eq!(canonical, directory, "{directory:?}");
            assert!(entries.is_empty(), "{directory:?}");
            assert!(!truncated, "{directory:?}");
            assert_eq!(work.entries_returned, 0);
            assert_eq!(
                work.paths_accessed,
                work.binary_search_probes + work.sequential_paths_checked
            );
        }

        // Validation: limit 1..=100 no clamp; escaping .., NUL and overlong are
        // typed InvalidDirectory; limit precedes directory validation.
        for limit in [0usize, MAX_DIRECTORY_DESCENDANT_LIMIT + 1] {
            match index.query_descendant_directories_top_k("a/b", limit) {
                Err(DirectoryDescendantQueryError::InvalidLimit { limit: got, max }) => {
                    assert_eq!(got, limit);
                    assert_eq!(max, MAX_DIRECTORY_DESCENDANT_LIMIT);
                }
                other => panic!("expected InvalidLimit for {limit}, got {other:?}"),
            }
        }
        for bad in ["..", "../a", "a/../../b"] {
            assert!(
                matches!(
                    index.query_descendant_directories_top_k(bad, 20),
                    Err(DirectoryDescendantQueryError::InvalidDirectory { .. })
                ),
                "{bad:?}"
            );
        }
        assert!(matches!(
            index.query_descendant_directories_top_k("a\0b", 20),
            Err(DirectoryDescendantQueryError::InvalidDirectory { .. })
        ));
        assert!(matches!(
            index.query_descendant_directories_top_k(
                &"x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES + 1),
                20,
            ),
            Err(DirectoryDescendantQueryError::InvalidDirectory { .. })
        ));
        assert!(matches!(
            index.query_descendant_directories_top_k("..", 0),
            Err(DirectoryDescendantQueryError::InvalidLimit { .. })
        ));
        let boundary = index
            .query_descendant_directories_top_k(
                &"x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES),
                MAX_DIRECTORY_DESCENDANT_LIMIT,
            )
            .unwrap();
        assert!(boundary.1.is_empty());
        assert!(!boundary.2);
    }

    #[test]
    fn descendant_directory_10k_100k_deep_wide_work_and_preprocessing_are_reported() {
        #[derive(Debug)]
        struct Built {
            files: HashMap<i64, FileMeta>,
            index: PathDirectoryIndex,
            build_ms: f64,
        }
        fn build_corpus(total_files: usize) -> Built {
            let mut paths: Vec<String> = Vec::new();
            // Fixed target subtree: 21 direct children plus a 16-level chain.
            for index in 0..21 {
                paths.push(format!("target/d{index:02}/f.c"));
            }
            let mut deep = String::from("target/deep");
            for level in 0..16 {
                deep.push_str(&format!("/l{level}"));
            }
            deep.push_str("/f.c");
            paths.push(deep);
            // Same-prefix siblings must never leak into target results.
            paths.extend([
                "target2/f.c".to_string(),
                "target-other/f.c".to_string(),
                "targetx/f.c".to_string(),
            ]);
            // Many files under one directory (directory-poor, file-heavy).
            let wide_files = total_files / 2;
            for index in 0..wide_files {
                paths.push(format!("wide/f{index:06}.c"));
            }
            // Many unrelated directories (repeated prefixes, unique dirs).
            let remaining = total_files - paths.len();
            for index in 0..remaining {
                paths.push(format!("noise/p{index:06}/n.c"));
            }
            assert_eq!(paths.len(), total_files);
            let mut files = HashMap::with_capacity(total_files);
            for (position, path) in paths.into_iter().enumerate() {
                let id = position as i64 + 1;
                files.insert(id, prefix_test_meta(id, path));
            }
            let started = Instant::now();
            let index = PathDirectoryIndex::from_files(&files);
            let build_ms = started.elapsed().as_secs_f64() * 1000.0;
            Built {
                files,
                index,
                build_ms,
            }
        }

        let ten = build_corpus(10_000);
        let hundred = build_corpus(100_000);
        let ten_stats = ten.index.stats();
        let hundred_stats = hundred.index.stats();
        assert!(hundred_stats.directory_nodes > ten_stats.directory_nodes);
        assert!(
            hundred_stats.directory_paths_sorted_estimated_heap_bytes
                > ten_stats.directory_paths_sorted_estimated_heap_bytes
        );
        assert!(
            ten_stats.estimated_heap_bytes >= ten_stats.directory_paths_sorted_estimated_heap_bytes
        );

        let (ten_canonical, ten_entries, ten_truncated, ten_work) = ten
            .index
            .query_descendant_directories_top_k("target", 20)
            .unwrap();
        let (hundred_canonical, hundred_entries, hundred_truncated, hundred_work) = hundred
            .index
            .query_descendant_directories_top_k("target", 20)
            .unwrap();
        let (_, expected, expected_truncated) = descendant_paths_oracle(&ten.files, "target", 20);
        assert_eq!(ten_canonical, "target");
        assert_eq!(hundred_canonical, "target");
        assert_eq!(ten_entries, expected);
        assert_eq!(hundred_entries, expected);
        assert!(ten_truncated && expected_truncated);
        assert_eq!(hundred_truncated, expected_truncated);
        assert_eq!(ten_entries.len(), 20);
        assert_eq!(
            ten_entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            (0..20)
                .map(|index| format!("target/d{index:02}"))
                .collect::<Vec<_>>()
        );
        for (label, work, directory_nodes) in [
            ("10k", ten_work, ten_stats.directory_nodes),
            ("100k", hundred_work, hundred_stats.directory_nodes),
        ] {
            assert_eq!(
                work.algorithm,
                "sorted_directory_paths_prefix_binary_search"
            );
            assert_eq!(work.sequential_paths_checked, 21, "{label}");
            assert!(work.sequential_paths_checked <= 21, "{label}");
            assert_eq!(
                work.paths_accessed,
                work.binary_search_probes + work.sequential_paths_checked,
                "{label}"
            );
            let max_probes = directory_nodes.ilog2() as usize + 1;
            assert!(
                work.binary_search_probes <= max_probes,
                "{label}: probes {} > bound {max_probes}",
                work.binary_search_probes
            );
            assert_eq!(work.entries_returned, 20, "{label}");
        }
        assert_eq!(
            ten_work.sequential_paths_checked,
            hundred_work.sequential_paths_checked
        );
        assert!(
            hundred_work.binary_search_probes >= ten_work.binary_search_probes
                && hundred_work.binary_search_probes - ten_work.binary_search_probes <= 4
        );

        // Deep query returns complete descendants and visits at most K+1 paths.
        let (_, deep_entries, deep_truncated, deep_work) = hundred
            .index
            .query_descendant_directories_top_k("target/deep", 20)
            .unwrap();
        assert_eq!(deep_entries.len(), 16);
        assert!(!deep_truncated);
        assert_eq!(deep_work.entries_returned, 16);
        assert!(deep_work.sequential_paths_checked <= 21);
        assert!(deep_entries[0].path == "target/deep/l0");
        assert!(
            deep_entries[15].path
                == "target/deep/l0/l1/l2/l3/l4/l5/l6/l7/l8/l9/l10/l11/l12/l13/l14/l15"
        );

        // Wide/many-file directory itself has no descendant directories: its
        // many files never expand query access.
        let (_, wide_entries, wide_truncated, wide_work) = hundred
            .index
            .query_descendant_directories_top_k("wide", 20)
            .unwrap();
        assert!(wide_entries.is_empty());
        assert!(!wide_truncated);
        assert_eq!(wide_work.paths_accessed, wide_work.binary_search_probes);

        eprintln!(
            "directory descendant 10k/100k diagnostic: 10k files={} nodes={} sorted_heap={} build_ms={:.3} entries={} probes={} sequential={} paths_accessed={} | 100k files={} nodes={} sorted_heap={} build_ms={:.3} entries={} probes={} sequential={} paths_accessed={}",
            ten.files.len(),
            ten_stats.directory_nodes,
            ten_stats.directory_paths_sorted_estimated_heap_bytes,
            ten.build_ms,
            ten_entries.len(),
            ten_work.binary_search_probes,
            ten_work.sequential_paths_checked,
            ten_work.paths_accessed,
            hundred.files.len(),
            hundred_stats.directory_nodes,
            hundred_stats.directory_paths_sorted_estimated_heap_bytes,
            hundred.build_ms,
            hundred_entries.len(),
            hundred_work.binary_search_probes,
            hundred_work.sequential_paths_checked,
            hundred_work.paths_accessed,
        );
    }
}
