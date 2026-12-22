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
    /// sorted basename bucket index, and the ordered basename key sequence.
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
}

/// Default and hard cap for bounded path-prefix Quick Open Top-K.
pub const DEFAULT_PATH_PREFIX_LIMIT: usize = 20;
pub const MAX_PATH_PREFIX_LIMIT: usize = 100;

/// Default and hard cap for bounded exact-basename Top-K (#86).
pub const DEFAULT_BASENAME_LIMIT: usize = 20;
pub const MAX_BASENAME_LIMIT: usize = 100;
/// Maximum accepted UTF-8 byte length for an exact basename query.
pub const MAX_BASENAME_BYTES: usize = 4096;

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
    stats: DirectoryIndexStats,
}

impl PathDirectoryIndex {
    /// Build the immutable index from a snapshot's file metadata. Called once
    /// during snapshot load and shared via `Arc<SnapshotData>`.
    pub fn from_files(files: &HashMap<i64, FileMeta>) -> Self {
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
        Self {
            children,
            path_order,
            basename_order,
            basename_sorted_keys,
            stats: DirectoryIndexStats {
                directory_nodes,
                child_dir_links,
                file_links,
                estimated_heap_bytes,
                basename_keys,
                basename_file_links,
                basename_estimated_heap_bytes,
                basename_sorted_keys_estimated_heap_bytes,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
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
    }
}
