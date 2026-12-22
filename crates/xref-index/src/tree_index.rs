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
    pub fn query_basename_top_k(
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
        let mut entries = Vec::with_capacity(limit.min(ids.len()));
        let mut truncated = false;
        for id in ids.iter().take(limit.saturating_add(1)) {
            work.candidate_entries_accessed += 1;
            if entries.len() == limit {
                truncated = true;
                break;
            }
            if let Some(meta) = files.get(id) {
                entries.push(BasenameEntry {
                    file_id: *id,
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
    pub fn query_basename_prefix_top_k(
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
                work.candidate_entries_accessed += 1;
                if entries.len() == limit {
                    truncated = true;
                    break 'keys;
                }
                if let Some(meta) = files.get(&id) {
                    entries.push(BasenameEntry {
                        file_id: id,
                        path: meta.path.clone(),
                        lang: meta.lang.clone(),
                        size: meta.size,
                        mtime: meta.mtime,
                    });
                }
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
