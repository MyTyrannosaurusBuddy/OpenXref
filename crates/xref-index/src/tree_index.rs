//! Immutable directory index for bounded `/api/v1/tree` direct-child queries.
//!
//! The index is built once per immutable snapshot and shared by all read
//! workers through `SnapshotData`. Querying a small non-root directory visits
//! only that directory's direct children; work does not grow with unrelated
//! files elsewhere in the snapshot.

use std::cmp::Ordering;
use std::collections::HashMap;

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
    pub estimated_heap_bytes: usize,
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

        let mut directory_nodes = 0usize;
        let mut child_dir_links = 0usize;
        let mut file_links = 0usize;
        let mut estimated_heap_bytes = children.capacity()
            * (std::mem::size_of::<String>() + std::mem::size_of::<DirChildren>() + 1);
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
        Self {
            children,
            stats: DirectoryIndexStats {
                directory_nodes,
                child_dir_links,
                file_links,
                estimated_heap_bytes,
            },
        }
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
