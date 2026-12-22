//! Directory-index tree tests: naive oracle match, retained isolation and 100k paths (#38).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    BasenameEntry, BasenamePrefixQueryError, BasenamePrefixTopKPage, BasenamePrefixTopKWork,
    BasenameTopKPage, BasenameTopKWork, PathPrefixEntry, PathPrefixWork, Searcher, TreeEntry,
    TreePageCursor, DEFAULT_BASENAME_LIMIT, DEFAULT_PATH_PREFIX_LIMIT, MAX_BASENAME_BYTES,
    MAX_BASENAME_LIMIT, MAX_PATH_PREFIX_LIMIT,
};
use xref_index::store::FileMeta;
use xref_index::tree_index::PathDirectoryIndex;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn naive_tree_files(files: &HashMap<i64, FileMeta>, prefix: &str, depth: usize) -> Vec<TreeEntry> {
    let mut out: Vec<TreeEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let prefix = prefix.trim_matches('/');
    for meta in files.values() {
        let p = &meta.path;
        if !prefix.is_empty() && !(p == prefix || p.starts_with(&format!("{prefix}/"))) {
            continue;
        }
        let rest = if prefix.is_empty() {
            p.as_str()
        } else {
            p.strip_prefix(prefix).unwrap_or(p).trim_start_matches('/')
        };
        if rest.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rest.split('/').collect();
        let n = parts.len().min(depth.max(1));
        for i in 0..n {
            let is_dir = i + 1 < parts.len();
            let path = if prefix.is_empty() {
                parts[..=i].join("/")
            } else {
                format!("{}/{}", prefix, parts[..=i].join("/"))
            };
            if seen.insert(path.clone()) {
                out.push(TreeEntry {
                    path,
                    is_dir,
                    lang: if is_dir {
                        None
                    } else {
                        Some(meta.lang.clone())
                    },
                    size: if is_dir { None } else { Some(meta.size) },
                    mtime: if is_dir { None } else { Some(meta.mtime) },
                });
            }
        }
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.path.cmp(&b.path)));
    out
}

fn naive_tree(searcher: &Searcher, prefix: &str, depth: usize) -> Vec<TreeEntry> {
    let files: HashMap<i64, FileMeta> = searcher
        .store()
        .all_files()
        .unwrap()
        .into_iter()
        .map(|meta| (meta.id, meta))
        .collect();
    naive_tree_files(&files, prefix, depth)
}

fn assert_tree_equal(actual: &[TreeEntry], expected: &[TreeEntry], label: &str) {
    assert_eq!(actual, expected, "{label}");
    let dirs: Vec<&str> = actual
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| e.path.as_str())
        .collect();
    let files: Vec<&str> = actual
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| e.path.as_str())
        .collect();
    let mut sorted_dirs = dirs.clone();
    sorted_dirs.sort();
    let mut sorted_files = files.clone();
    sorted_files.sort();
    assert_eq!(dirs, sorted_dirs, "{label}: directories must sort by path");
    assert_eq!(files, sorted_files, "{label}: files must sort by path");
    if !dirs.is_empty() && !files.is_empty() {
        let last_dir = actual.iter().rposition(|e| e.is_dir).unwrap();
        let first_file = actual.iter().position(|e| !e.is_dir).unwrap();
        assert!(last_dir < first_file, "{label}: directories before files");
    }
}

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

#[test]
fn tree_matches_naive_scan_for_unicode_case_prefix_and_duplicates() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let files = [
        ("a.txt", "root a\n"),
        ("A.txt", "root A\n"),
        ("README.md", "# readme\n"),
        ("中文/文件.txt", "unicode\n"),
        ("a/file.c", "int a_file(void) { return 1; }\n"),
        ("a/sub/dup.c", "int dup_a(void) { return 2; }\n"),
        ("ab/dup.c", "int dup_ab(void) { return 3; }\n"),
        ("b/dup.c", "int dup_b(void) { return 4; }\n"),
        ("Case/File.c", "int upper(uint32_t x) { return 1; }\n"),
        ("space dir/x.txt", "space\n"),
        ("a/deep/one/two/three.c", "int deep(void) { return 0; }\n"),
    ];
    for (path, content) in files {
        write(root.path(), path, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();

    let prefixes = [
        "",
        "/",
        "a",
        "a/",
        "/a/",
        "ab",
        "a/sub",
        "a/deep",
        "a/file.c",
        "a.txt",
        "b",
        "b/dup.c",
        "中文",
        "Case",
        "case",
        "space dir",
        "missing",
        "A",
    ];
    for prefix in prefixes {
        for depth in [1usize, 2, 3, 99] {
            let expected = naive_tree(&searcher, prefix, depth);
            let (actual, work) = searcher.tree_with_work(prefix, depth);
            assert_tree_equal(
                &actual,
                &expected,
                &format!("prefix={prefix:?} depth={depth}"),
            );
            assert_eq!(work.algorithm, "immutable_directory_index");
            assert_eq!(work.entries_returned, actual.len());
            let direct_children = expected.len();
            assert!(
                work.directories_visited + work.child_dirs_scanned + work.child_files_scanned
                    >= direct_children,
                "work counters must be populated"
            );
        }
    }

    // Explicit semantics spot checks.
    let prefix_a = searcher.tree("a", 1);
    assert_eq!(
        prefix_a.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
        vec!["a/deep", "a/sub", "a/file.c"]
    );
    assert!(prefix_a[0].is_dir);
    assert!(prefix_a[1].is_dir);
    assert!(!prefix_a[2].is_dir);
    // Similar prefix must not match, case-sensitive, file prefix returns empty.
    assert!(searcher
        .tree("ab", 1)
        .iter()
        .all(|e| e.path.starts_with("ab/")));
    assert_eq!(
        searcher
            .tree("Case", 1)
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        vec!["Case/File.c"]
    );
    assert!(searcher.tree("case", 1).is_empty());
    assert!(searcher.tree("a.txt", 1).is_empty());
    assert!(searcher.tree("a/file.c", 1).is_empty());
    // Duplicate basenames in different directories remain distinct.
    let root_listing = searcher.tree("", 3);
    assert!(root_listing.iter().any(|e| e.path == "a/sub/dup.c"));
    assert!(root_listing.iter().any(|e| e.path == "ab/dup.c"));
    assert!(root_listing.iter().any(|e| e.path == "b/dup.c"));
}

#[test]
fn directory_index_case_unicode_and_similar_prefix_match_naive_oracle() {
    let paths = [
        "Case/File.c",
        "case/file.c",
        "a/file.c",
        "ab/file.c",
        "中文/测试.c",
        "a/dup.c",
        "b/dup.c",
        "a/sub/deep.c",
    ];
    let files: HashMap<i64, FileMeta> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let id = i as i64 + 1;
            (id, dummy_meta(id, (*path).to_string()))
        })
        .collect();
    let index = PathDirectoryIndex::from_files(&files);
    for prefix in [
        "", "Case", "case", "a", "ab", "A", "中文", "a/dup.c", "b", "missing",
    ] {
        for depth in [1usize, 2, 3] {
            let (actual, work) = index.query(prefix, depth, &files);
            let expected = naive_tree_files(&files, prefix, depth);
            assert_tree_equal(
                &actual,
                &expected,
                &format!("synthetic prefix={prefix:?} depth={depth}"),
            );
            assert_eq!(work.entries_returned, actual.len());
        }
    }
    // Similar prefix "a" must not include "ab" or "Case" children; both
    // duplicate basenames `a/dup.c` and `b/dup.c` remain distinct entries.
    let (a_entries, _) = index.query("a", 1, &files);
    let a_paths: Vec<&str> = a_entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(a_paths, vec!["a/sub", "a/dup.c", "a/file.c"]);
    assert!(a_paths.iter().all(|p| !p.starts_with("ab")));
    let (case_upper, _) = index.query("Case", 1, &files);
    assert_eq!(
        case_upper
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        vec!["Case/File.c"]
    );
    let (case_lower, _) = index.query("case", 1, &files);
    assert_eq!(
        case_lower
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        vec!["case/file.c"]
    );
}

fn paginate_tree(
    searcher: &Searcher,
    prefix: &str,
    limit: usize,
) -> (Vec<TreeEntry>, Vec<xref_index::tree_index::TreeQueryWork>) {
    let mut out: Vec<TreeEntry> = Vec::new();
    let mut works = Vec::new();
    let mut cursor: Option<TreePageCursor> = None;
    let mut pages = 0usize;
    loop {
        let (entries, has_more, work) = searcher.tree_page(prefix, limit, cursor.as_ref());
        pages += 1;
        assert!(pages < 10_000, "pagination loop did not terminate");
        assert_eq!(work.algorithm, "immutable_directory_index_page");
        assert_eq!(work.entries_returned, entries.len());
        assert!(entries.len() <= limit);
        assert!(
            !has_more || !entries.is_empty(),
            "has_more pages must not be empty: prefix={prefix:?} limit={limit} cursor={cursor:?} work={work:?}"
        );
        works.push(work);
        if entries.is_empty() {
            assert!(!has_more);
            break;
        }
        let last = entries.last().unwrap().clone();
        out.extend(entries);
        if !has_more {
            break;
        }
        cursor = Some(TreePageCursor {
            after_is_dir: last.is_dir,
            after_path: last.path,
        });
    }
    (out, works)
}

#[test]
fn tree_page_pagination_matches_full_direct_children_for_seams_and_limits() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let files = [
        ("root.txt", "root\n"),
        ("README.md", "# readme\n"),
        ("a/file.c", "int a_file(void) { return 1; }\n"),
        ("a/sub/dup.c", "int dup_a(void) { return 2; }\n"),
        ("a/sub/z.c", "int z(void) { return 3; }\n"),
        ("a/sub/中文.txt", "unicode\n"),
        ("ab/y.c", "int y(void) { return 4; }\n"),
        ("b/dup.c", "int dup_b(void) { return 5; }\n"),
        ("中文/z.txt", "z\n"),
        ("space dir/x.txt", "space\n"),
    ];
    for (path, content) in files {
        write(root.path(), path, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();

    for prefix in [
        "",
        "/",
        "a",
        "a/",
        "a/sub",
        "ab",
        "中文",
        "space dir",
        "a/file.c",
        "missing",
    ] {
        let full = searcher.tree(prefix, 1);
        for limit in [1usize, 2, 3, 5, 500] {
            let (paged, works) = paginate_tree(&searcher, prefix, limit);
            assert_eq!(paged, full, "prefix={prefix:?} limit={limit}");
            assert!(works.iter().all(|w| w.directories_visited <= 1));
            // Directories must precede files and each group sort by path on
            // every page/splice.
            let dirs: Vec<&str> = paged
                .iter()
                .filter(|e| e.is_dir)
                .map(|e| e.path.as_str())
                .collect();
            let mut sorted_dirs = dirs.clone();
            sorted_dirs.sort();
            assert_eq!(dirs, sorted_dirs);
            let files: Vec<&str> = paged
                .iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.path.as_str())
                .collect();
            let mut sorted_files = files.clone();
            sorted_files.sort();
            assert_eq!(files, sorted_files);
            if !dirs.is_empty() && !files.is_empty() {
                assert!(
                    paged.iter().rposition(|e| e.is_dir).unwrap()
                        < paged.iter().position(|e| !e.is_dir).unwrap()
                );
            }
        }
    }

    // A cursor is a pure boundary: changing the page size between requests
    // still yields the exact same concatenated direct children.
    let full = searcher.tree("", 1);
    let mut out = Vec::new();
    let mut cursor = None;
    let mut limits = [1usize, 2, 3].into_iter().cycle();
    loop {
        let limit = limits.next().unwrap();
        let (entries, has_more, _) = searcher.tree_page("", limit, cursor.as_ref());
        let last = entries.last().unwrap().clone();
        out.extend(entries);
        if !has_more {
            break;
        }
        cursor = Some(TreePageCursor {
            after_is_dir: last.is_dir,
            after_path: last.path,
        });
    }
    assert_eq!(out, full);

    // Seam between the final directory and first file: root has 5 dirs and 2
    // files; limit=5 puts the cursor exactly after the last dir.
    let (first, more, _) = searcher.tree_page("", 5, None);
    assert!(more);
    assert_eq!(first.len(), 5);
    assert!(first.iter().all(|e| e.is_dir));
    let cursor = TreePageCursor {
        after_is_dir: true,
        after_path: first.last().unwrap().path.clone(),
    };
    let (second, more, _) = searcher.tree_page("", 5, Some(&cursor));
    assert!(!more);
    assert_eq!(second, full[5..]);
    assert!(second.iter().all(|e| !e.is_dir));
}

#[test]
fn tree_page_directory_boundary_after_last_file_is_complete_and_empty() {
    let mut files = HashMap::new();
    let id = 1i64;
    files.insert(id, dummy_meta(id, "a/only.c".to_string()));
    let index = PathDirectoryIndex::from_files(&files);
    let cursor = TreePageCursor {
        after_is_dir: false,
        after_path: "a/only.c".to_string(),
    };
    let (entries, has_more, work) = index.query_page("a", 10, Some(&cursor), &files);
    assert!(entries.is_empty());
    assert!(!has_more);
    assert_eq!(work.entries_returned, 0);
    assert_eq!(work.directories_visited, 1);
    // Missing prefix/file-prefix returns a clean empty terminal page.
    let (entries, has_more, work) = index.query_page("a/only.c", 10, None, &files);
    assert!(entries.is_empty() && !has_more);
    assert_eq!(work.directories_visited, 0);
}

#[test]
fn large_directory_pages_do_not_scan_or_sort_all_children() {
    let mut files = HashMap::new();
    let mut id = 0i64;
    // 10,000 direct child directories (each with one nested file).
    for i in 0..10_000u32 {
        let path = format!("big/d{i:05}/f.c");
        files.insert(id, dummy_meta(id, path));
        id += 1;
    }
    // 10,000 direct child files.
    for i in 0..10_000u32 {
        let path = format!("big/f{i:05}.c");
        files.insert(id, dummy_meta(id, path));
        id += 1;
    }
    let index = PathDirectoryIndex::from_files(&files);
    let full = index.query("big", 1, &files).0;
    assert_eq!(full.len(), 20_000);

    let limit = 50usize;
    let mut out = Vec::new();
    let mut cursor = None;
    let mut pages = 0usize;
    let mut max_dir_work = 0usize;
    let mut max_file_work = 0usize;
    loop {
        let (entries, has_more, work) = index.query_page("big", limit, cursor.as_ref(), &files);
        pages += 1;
        assert!(pages < 1_000);
        assert_eq!(work.algorithm, "immutable_directory_index_page");
        assert_eq!(work.directories_visited, 1);
        assert_eq!(work.entries_returned, entries.len());
        assert!(entries.len() <= limit);
        assert!(out.len() + entries.len() <= full.len());
        // Binary-search probes (~log2(10k) = 14) plus page entries, never the
        // 20,000 children. Pages before the seam do not touch files at all.
        assert!(
            work.child_dirs_scanned <= limit + 32,
            "page {pages} scanned too many dirs: {work:?}"
        );
        assert!(
            work.child_files_scanned <= limit + 32,
            "page {pages} scanned too many files: {work:?}"
        );
        if pages == 1 {
            assert_eq!(
                work.child_files_scanned, 0,
                "first dir-only page touches no files"
            );
        }
        max_dir_work = max_dir_work.max(work.child_dirs_scanned);
        max_file_work = max_file_work.max(work.child_files_scanned);
        let last = entries.last().unwrap().clone();
        out.extend(entries);
        if !has_more {
            break;
        }
        cursor = Some(TreePageCursor {
            after_is_dir: last.is_dir,
            after_path: last.path,
        });
    }
    assert_eq!(pages, 400);
    assert_eq!(
        out, full,
        "paged large directory must equal unpaginated listing"
    );
    assert!(max_dir_work <= limit + 32);
    assert!(max_file_work <= limit + 32);
    eprintln!(
        "tree page diagnostic: pages={pages} limit={limit} max_dir_scanned={max_dir_work} max_file_scanned={max_file_work} total_children={}",
        full.len()
    );
}

#[test]
fn incremental_rename_publishes_new_tree_and_keeps_old_generation_isolated() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/old.c", "int old_fn(void) { return 1; }\n");
    write(root.path(), "a/keep.c", "int keep_fn(void) { return 2; }\n");
    write(
        root.path(),
        "b/shared.c",
        "int shared_fn(void) { return 3; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let old = Searcher::open(root.path(), idx.path()).unwrap();
    let old_paths: Vec<String> = old.tree("a", 1).into_iter().map(|e| e.path).collect();
    assert_eq!(old_paths, vec!["a/keep.c", "a/old.c"]);

    fs::rename(root.path().join("a/old.c"), root.path().join("a/new.c")).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let new = Searcher::open(root.path(), idx.path()).unwrap();
    let new_paths: Vec<String> = new.tree("a", 1).into_iter().map(|e| e.path).collect();
    assert_eq!(new_paths, vec!["a/keep.c", "a/new.c"]);
    assert_tree_equal(&new.tree("", 3), &naive_tree(&new, "", 3), "new generation");

    // Loaded A snapshot and its immutable directory index keep the old name.
    let old_after: Vec<String> = old.tree("a", 1).into_iter().map(|e| e.path).collect();
    assert_eq!(old_after, vec!["a/keep.c", "a/old.c"]);
    assert_tree_equal(&old.tree("", 3), &naive_tree(&old, "", 3), "old snapshot");
    // Roll back CURRENT to A and reload: A/B directory lists stay isolated.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    let reloaded_paths: Vec<String> = reloaded.tree("a", 1).into_iter().map(|e| e.path).collect();
    assert_eq!(reloaded_paths, vec!["a/keep.c", "a/old.c"]);
    assert!(reloaded.tree("a", 1).iter().all(|e| e.path != "a/new.c"));
}

#[test]
fn small_directory_query_work_is_invariant_at_10k_and_100k_paths() {
    #[derive(Debug)]
    struct Built {
        files: HashMap<i64, FileMeta>,
        index: PathDirectoryIndex,
        build_ms: f64,
    }
    fn build_corpus(unrelated: usize) -> Built {
        let mut files = HashMap::new();
        let mut id = 0i64;
        for index in 0..5u32 {
            let path = format!("project/target/f{index}.c");
            let meta = dummy_meta(id, path);
            files.insert(id, meta);
            id += 1;
        }
        for index in 0..unrelated {
            let dir = format!("unrelated/d{:04}", index / 1000);
            let local = index % 1000;
            let name = if local == 0 {
                "dup.c".to_string()
            } else {
                format!("f{index:06}.c")
            };
            let path = format!("{dir}/{name}");
            let meta = dummy_meta(id, path);
            files.insert(id, meta);
            id += 1;
        }
        let started = Instant::now();
        let index = PathDirectoryIndex::from_files(&files);
        Built {
            files,
            index,
            build_ms: started.elapsed().as_secs_f64() * 1000.0,
        }
    }

    let ten = build_corpus(10_000);
    let (entries_10k, work_10k) = ten.index.query("project/target", 1, &ten.files);
    assert_eq!(entries_10k.len(), 5);
    assert_eq!(
        work_10k.directories_visited, 1,
        "direct children should visit only the target directory node"
    );
    assert_eq!(work_10k.child_dirs_scanned, 0);
    assert_eq!(work_10k.child_files_scanned, 5);
    assert_eq!(work_10k.entries_returned, 5);

    let hundred = build_corpus(100_000);
    let (entries_100k, work_100k) = hundred.index.query("project/target", 1, &hundred.files);
    assert_eq!(entries_100k.len(), 5);
    assert_eq!(work_100k, work_10k);
    assert_eq!(
        entries_100k
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        entries_10k
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(ten.files.len(), 10_005);
    assert_eq!(hundred.files.len(), 100_005);
    assert_eq!(ten.index.stats().file_links, 10_005);
    assert_eq!(hundred.index.stats().file_links, 100_005);
    assert!(hundred.index.stats().directory_nodes > ten.index.stats().directory_nodes);
    assert!(hundred.index.stats().estimated_heap_bytes > ten.index.stats().estimated_heap_bytes);
    eprintln!(
        "tree-index 10k build_ms={:.3} stats={:?}; 100k build_ms={:.3} stats={:?}; work={:?}",
        ten.build_ms,
        ten.index.stats(),
        hundred.build_ms,
        hundred.index.stats(),
        work_100k
    );
}

const PATH_PREFIX_TARGETS: &[&str] = &[
    "Project/case.c",
    "ab/file.c",
    "project/src/a.c",
    "project/src/dup.c",
    "project/src/sub/dup.c",
    "project/src/sub/deep/z.c",
    "project/src/中文.c",
    "project/src/😀.c",
    "project/src2/other.c",
    "project/z.c",
    "project/中文/dup.c",
    "project/中文/文件.c",
    "project/中文/文件二.c",
];

fn naive_prefix_oracle(
    files: &HashMap<i64, FileMeta>,
    prefix: &str,
    limit: usize,
) -> (Vec<PathPrefixEntry>, bool) {
    let mut matches: Vec<&FileMeta> = files
        .values()
        .filter(|meta| !meta.path.is_empty() && meta.path.starts_with(prefix))
        .collect();
    matches.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    let truncated = matches.len() > limit;
    let entries = matches
        .into_iter()
        .take(limit)
        .map(|meta| PathPrefixEntry {
            file_id: meta.id,
            path: meta.path.clone(),
            lang: meta.lang.clone(),
            size: meta.size,
            mtime: meta.mtime,
        })
        .collect();
    (entries, truncated)
}

fn prefix_test_meta(id: i64, path: String) -> FileMeta {
    let mut meta = dummy_meta(id, path);
    meta.lang = if id % 3 == 0 { "cpp" } else { "c" }.to_string();
    meta.size = id as u64 * 11 + 7;
    meta.mtime = 1_700_000_000 - id;
    meta
}

fn assert_prefix_page_against_oracle(
    files: &HashMap<i64, FileMeta>,
    index: &PathDirectoryIndex,
    prefix: &str,
    limit: usize,
    label: &str,
) -> PathPrefixWork {
    let (entries, truncated, work) = index.query_path_prefix(prefix, limit, files);
    let (expected, expected_truncated) = naive_prefix_oracle(files, prefix, limit);
    assert_eq!(entries, expected, "{label} prefix={prefix:?} limit={limit}");
    assert_eq!(
        truncated, expected_truncated,
        "{label} truncated prefix={prefix:?} limit={limit}"
    );
    assert_eq!(work.algorithm, "sorted_path_prefix_binary_search");
    assert_eq!(work.entries_returned, entries.len());
    assert_eq!(
        work.paths_accessed,
        work.binary_search_probes + work.sequential_paths_checked
    );
    // For N >= 1, bit_width(N) == ceil(log2(N + 1)) lower-bound probes.
    let max_probes = (usize::BITS - files.len().max(1).leading_zeros()) as usize;
    assert!(
        work.binary_search_probes <= max_probes,
        "{label} probes exceed ceil(log2(N+1)): work={work:?} N={}",
        files.len()
    );
    assert!(
        work.sequential_paths_checked <= limit + 1,
        "{label} sequential checks must be bounded by limit+1: work={work:?} limit={limit}"
    );
    assert!(
        work.paths_accessed <= max_probes + limit + 1,
        "{label} total access must be O(log N + limit): work={work:?} limit={limit}"
    );
    work
}

#[test]
fn path_prefix_top_k_100k_matches_oracle_with_duplicates_unicode_and_bounded_work() {
    #[derive(Debug)]
    struct Built {
        files: HashMap<i64, FileMeta>,
        index: PathDirectoryIndex,
        build_ms: f64,
    }
    fn build_corpus(total: usize) -> Built {
        assert!(total > PATH_PREFIX_TARGETS.len() + 200);
        let mut files = HashMap::new();
        let mut id = 1i64;
        for path in PATH_PREFIX_TARGETS {
            files.insert(id, prefix_test_meta(id, (*path).to_string()));
            id += 1;
        }
        let unrelated = total - PATH_PREFIX_TARGETS.len();
        for index in 0..unrelated {
            let dir = format!("unrelated/d{:03}", index / 1000);
            let name = match index % 1000 {
                0 => "dup.c".to_string(),
                1 => "文件.c".to_string(),
                _ => format!("f{index:06}.c"),
            };
            let path = format!("{dir}/{name}");
            files.insert(id, prefix_test_meta(id, path));
            id += 1;
        }
        assert_eq!(files.len(), total);
        let started = Instant::now();
        let index = PathDirectoryIndex::from_files(&files);
        Built {
            files,
            index,
            build_ms: started.elapsed().as_secs_f64() * 1000.0,
        }
    }

    let ten = build_corpus(10_000);
    let hundred = build_corpus(100_000);
    assert!(hundred.index.stats().estimated_heap_bytes > ten.index.stats().estimated_heap_bytes);
    assert_eq!(hundred.index.stats().file_links, 100_000);

    let prefixes = [
        "",
        "a",
        "project/",
        "project/src",
        "project/src/",
        "project/src2",
        "project/中文",
        "project/中文/",
        "Project",
        "unrelated/d009/",
        "unrelated/d009/dup.c",
        "nonexistent/",
        "project/src/a.c",
        "dup.c",
        "src/dup.c",
        "文件.c",
        "project/中文/😀",
    ];
    let mut max_probes_100k = 0usize;
    let mut max_accessed_100k = 0usize;
    for prefix in prefixes {
        for limit in [1usize, 7, 20, 100] {
            assert!(
                limit <= MAX_PATH_PREFIX_LIMIT,
                "test limits must respect the hard cap"
            );
            let work_10k =
                assert_prefix_page_against_oracle(&ten.files, &ten.index, prefix, limit, "10k");
            let work_100k = assert_prefix_page_against_oracle(
                &hundred.files,
                &hundred.index,
                prefix,
                limit,
                "100k",
            );
            assert_eq!(
                work_100k.sequential_paths_checked, work_10k.sequential_paths_checked,
                "sequential work depends only on prefix matches + lookahead, not unrelated paths: prefix={prefix:?} limit={limit}"
            );
            assert!(
                work_100k.binary_search_probes <= work_10k.binary_search_probes + 4,
                "10x unrelated paths must add only O(log N) probes: 10k={work_10k:?} 100k={work_100k:?}"
            );
            assert!(
                work_100k.paths_accessed <= work_10k.paths_accessed + 4,
                "10x unrelated paths must not cause linear access growth: 10k={work_10k:?} 100k={work_100k:?}"
            );
            max_probes_100k = max_probes_100k.max(work_100k.binary_search_probes);
            max_accessed_100k = max_accessed_100k.max(work_100k.paths_accessed);
        }
    }

    // Raw path-prefix semantics: similar names sharing a byte prefix match;
    // case and Unicode bytes matter; basename-only/substring are not covered.
    let (a_entries, _, _) = hundred.index.query_path_prefix("a", 20, &hundred.files);
    assert_eq!(
        a_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["ab/file.c"]
    );
    let (src_entries, _, _) = hundred
        .index
        .query_path_prefix("project/src", 100, &hundred.files);
    assert!(src_entries
        .iter()
        .any(|entry| entry.path == "project/src2/other.c"));
    let (upper_entries, _, _) = hundred
        .index
        .query_path_prefix("Project", 100, &hundred.files);
    assert_eq!(
        upper_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["Project/case.c"]
    );
    let (unicode_entries, _, _) =
        hundred
            .index
            .query_path_prefix("project/中文/", 100, &hundred.files);
    let unicode_paths: Vec<&str> = unicode_entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(
        unicode_paths,
        vec![
            "project/中文/dup.c",
            "project/中文/文件.c",
            "project/中文/文件二.c"
        ]
    );
    for (prefix, label) in [
        ("dup.c", "basename-only"),
        ("文件.c", "unicode basename-only"),
        ("src/dup.c", "substring path"),
        ("deep/z.c", "suffix path"),
    ] {
        let (entries, truncated, work) =
            hundred.index.query_path_prefix(prefix, 20, &hundred.files);
        assert!(
            entries.is_empty() && !truncated,
            "{label} must not be covered by raw path-prefix query: prefix={prefix:?} entries={entries:?} work={work:?}"
        );
    }
    eprintln!(
        "path-prefix 100k diagnostic: 10k build_ms={:.3} 100k build_ms={:.3} max_probes={} max_paths_accessed={} target_prefix_truncated_limit_20={}",
        ten.build_ms,
        hundred.build_ms,
        max_probes_100k,
        max_accessed_100k,
        hundred
            .index
            .query_path_prefix("project/中文/", 20, &hundred.files)
            .1
    );
}

#[test]
fn path_prefix_cursor_deep_pages_seek_in_log_and_do_not_rescan_prefix() {
    fn build_corpus(total: usize) -> (HashMap<i64, FileMeta>, PathDirectoryIndex, Vec<String>) {
        const MATCHES: usize = 200;
        let mut files = HashMap::new();
        let mut targets = Vec::new();
        let mut id = 1i64;
        for index in 0..MATCHES {
            let path = format!("target/d{:02}/f{index:04}.c", index % 10);
            targets.push(path.clone());
            files.insert(id, prefix_test_meta(id, path));
            id += 1;
        }
        targets.sort();
        let unrelated = total - MATCHES;
        for index in 0..unrelated {
            let path = format!("unrelated/d{:03}/f{index:06}.c", index / 1000);
            files.insert(id, prefix_test_meta(id, path));
            id += 1;
        }
        assert_eq!(files.len(), total);
        let index = PathDirectoryIndex::from_files(&files);
        (files, index, targets)
    }

    let (ten_files, ten_index, ten_targets) = build_corpus(10_000);
    let (hundred_files, hundred_index, hundred_targets) = build_corpus(100_000);
    assert_eq!(ten_targets.len(), 200);
    assert_eq!(ten_targets, hundred_targets);
    let limit = 7usize;
    let pages = ten_targets.len().div_ceil(limit);

    let collect = |files: &HashMap<i64, FileMeta>,
                   index: &PathDirectoryIndex,
                   label: &str|
     -> Vec<PathPrefixWork> {
        let mut after: Option<String> = None;
        let mut collected = Vec::new();
        let mut page_works = Vec::new();
        for page_number in 0..pages {
            let (entries, truncated, work) =
                index.query_path_prefix_after("target/", after.as_deref(), limit, files);
            let expected_start = page_number * limit;
            let expected_end = (expected_start + limit).min(ten_targets.len());
            let expected: Vec<PathPrefixEntry> = ten_targets[expected_start..expected_end]
                .iter()
                .map(|path| {
                    let meta = files.values().find(|meta| meta.path == *path).unwrap();
                    PathPrefixEntry {
                        file_id: meta.id,
                        path: path.clone(),
                        lang: meta.lang.clone(),
                        size: meta.size,
                        mtime: meta.mtime,
                    }
                })
                .collect();
            assert_eq!(entries, expected, "{label} page {page_number}");
            assert_eq!(
                truncated,
                page_number + 1 < pages,
                "{label} page {page_number}"
            );
            assert_eq!(work.entries_returned, entries.len());
            assert_eq!(
                work.paths_accessed,
                work.binary_search_probes + work.sequential_paths_checked
            );
            assert!(work.sequential_paths_checked <= limit + 1, "{work:?}");
            let max_probes = (usize::BITS - files.len().max(1).leading_zeros()) as usize;
            assert!(work.binary_search_probes <= max_probes, "{work:?}");
            collected.push(entries);
            page_works.push(work);
            after = collected
                .last()
                .and_then(|entries| entries.last())
                .map(|entry| entry.path.clone());
        }
        page_works
    };

    let ten_work = collect(&ten_files, &ten_index, "10k");
    let hundred_work = collect(&hundred_files, &hundred_index, "100k");
    assert_eq!(ten_work.len(), pages);
    assert_eq!(hundred_work.len(), pages);
    // Early and deep pages share fixed limit + 1 sequential path checks; deep
    // keyset pages do not scan from the first item. 10x unrelated paths only
    // add O(log N) binary probes (same page work at early/deep positions).
    for page in [0usize, pages / 2, pages - 1] {
        assert_eq!(
            ten_work[page].sequential_paths_checked,
            hundred_work[page].sequential_paths_checked
        );
        assert!(hundred_work[page].binary_search_probes <= ten_work[page].binary_search_probes + 4);
        assert!(ten_work[page].paths_accessed <= (usize::BITS as usize) + limit + 1);
    }
    let early = &ten_work[0];
    let deep = &ten_work[pages - 1];
    assert!(deep.binary_search_probes <= early.binary_search_probes + 2);
    assert!(deep.paths_accessed <= early.paths_accessed + 2);
}

#[test]
fn path_prefix_top_k_incremental_rename_isolates_old_pinned_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/old.c", "int old_fn(void) { return 1; }\n");
    write(root.path(), "a/keep.c", "int keep_fn(void) { return 2; }\n");
    write(root.path(), "a/dup.c", "int dup_a(void) { return 3; }\n");
    write(root.path(), "b/dup.c", "int dup_b(void) { return 4; }\n");
    write(
        root.path(),
        "中文/旧名.c",
        "int unicode_old(void) { return 5; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let old = Searcher::open(root.path(), idx.path()).unwrap();

    let assert_searcher_matches_oracle = |searcher: &Searcher,
                                          prefix: &str,
                                          limit: Option<usize>,
                                          expected_limit: usize,
                                          label: &str| {
        let files: HashMap<i64, FileMeta> = searcher
            .store()
            .all_files()
            .unwrap()
            .into_iter()
            .map(|meta| (meta.id, meta))
            .collect();
        let page = searcher
            .file_path_prefix_top_k(prefix, limit)
            .unwrap_or_else(|error| panic!("{label} prefix={prefix:?}: {error:#}"));
        let (expected_entries, expected_truncated) =
            naive_prefix_oracle(&files, prefix, expected_limit);
        assert_eq!(page.prefix, prefix, "{label}");
        assert_eq!(page.limit, expected_limit, "{label}");
        assert_eq!(page.entries, expected_entries, "{label} prefix={prefix:?}");
        assert_eq!(
            page.truncated, expected_truncated,
            "{label} truncated prefix={prefix:?}"
        );
        assert_eq!(page.work.entries_returned, page.entries.len());
        assert_eq!(
            page.work.paths_accessed,
            page.work.binary_search_probes + page.work.sequential_paths_checked
        );
        page
    };

    for prefix in ["", "a/", "b/", "中文/", "a/old.c", "dup.c"] {
        let page = assert_searcher_matches_oracle(&old, prefix, Some(10), 10, "old");
        if prefix == "a/" {
            assert_eq!(
                page.entries
                    .iter()
                    .map(|entry| entry.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["a/dup.c", "a/keep.c", "a/old.c"]
            );
        }
        if prefix == "中文/" {
            assert_eq!(
                page.entries
                    .iter()
                    .map(|entry| entry.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["中文/旧名.c"]
            );
        }
    }
    let default_page =
        assert_searcher_matches_oracle(&old, "a/", None, DEFAULT_PATH_PREFIX_LIMIT, "default");
    assert_eq!(default_page.entries.len(), 3);
    let top1 = assert_searcher_matches_oracle(&old, "a/", Some(1), 1, "top1");
    assert_eq!(
        top1.entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c"]
    );
    assert!(top1.truncated);
    assert!(old.file_path_prefix_top_k("a/", Some(0)).is_err());
    assert!(old
        .file_path_prefix_top_k("a/", Some(MAX_PATH_PREFIX_LIMIT + 1))
        .is_err());
    assert!(old
        .file_path_prefix_top_k(&"x".repeat(4097), Some(10))
        .is_err());

    fs::rename(root.path().join("a/old.c"), root.path().join("a/new.c")).unwrap();
    fs::rename(
        root.path().join("中文/旧名.c"),
        root.path().join("中文/新名.c"),
    )
    .unwrap();
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        !report.noop,
        "rename must publish a real incremental change"
    );
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let new = Searcher::open(root.path(), idx.path()).unwrap();

    let new_a = assert_searcher_matches_oracle(&new, "a/", Some(10), 10, "new");
    assert_eq!(
        new_a
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "a/keep.c", "a/new.c"]
    );
    let new_unicode = assert_searcher_matches_oracle(&new, "中文/", Some(10), 10, "new unicode");
    assert_eq!(
        new_unicode
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/新名.c"]
    );
    assert!(new
        .file_path_prefix_top_k("a/old", Some(10))
        .unwrap()
        .entries
        .is_empty());
    assert!(new
        .file_path_prefix_top_k("中文/旧", Some(10))
        .unwrap()
        .entries
        .is_empty());

    // Loaded A snapshot and its immutable sorted path index keep old names.
    let old_a = assert_searcher_matches_oracle(&old, "a/", Some(10), 10, "old after rename");
    assert_eq!(
        old_a
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "a/keep.c", "a/old.c"]
    );
    assert_eq!(
        old.file_path_prefix_top_k("中文/", Some(10))
            .unwrap()
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/旧名.c"]
    );
    assert!(old
        .file_path_prefix_top_k("a/new", Some(10))
        .unwrap()
        .entries
        .is_empty());

    // Roll back CURRENT to A and reload: A/B prefix results stay isolated.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        reloaded
            .file_path_prefix_top_k("a/", Some(10))
            .unwrap()
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "a/keep.c", "a/old.c"]
    );
    assert!(reloaded
        .file_path_prefix_top_k("a/new", Some(10))
        .unwrap()
        .entries
        .is_empty());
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
    assert!(hundred_stats.basename_estimated_heap_bytes > ten_stats.basename_estimated_heap_bytes);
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
fn basename_top_k_searcher_validates_query_and_matches_snapshot_oracle() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let paths = [
        "a/dup.c",
        "b/dup.c",
        "a/space name.c",
        "a/100%_literal.c",
        "a/a_b.c",
        "a/axb.c",
        "a/file.c",
        "b/File.c",
        "u1/café.c",
        "u2/cafe\u{0301}.c",
        "root.c",
    ];
    for path in paths {
        write(root.path(), path, &format!("// {path}\n"));
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let files: HashMap<i64, FileMeta> = searcher
        .store()
        .all_files()
        .unwrap()
        .into_iter()
        .map(|meta| (meta.id, meta))
        .collect();

    let assert_page = |basename: &str, limit: Option<usize>, label: &str| -> BasenameTopKPage {
        let page = searcher
            .file_basename_top_k(basename, limit)
            .unwrap_or_else(|error| panic!("{label} basename={basename:?}: {error:#}"));
        let expected_limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
        let (expected, expected_truncated, total) =
            naive_basename_oracle(&files, basename, expected_limit);
        assert_eq!(page.basename, basename, "{label}");
        assert_eq!(page.limit, expected_limit, "{label}");
        assert_eq!(page.entries, expected, "{label} basename={basename:?}");
        assert_eq!(page.truncated, expected_truncated, "{label}");
        assert_basename_work_bound(
            page.work,
            expected_limit,
            total,
            page.entries.len(),
            &format!("{label} basename={basename:?} limit={expected_limit}"),
        );
        page
    };

    for basename in [
        "dup.c",
        "space name.c",
        "100%_literal.c",
        "a_b.c",
        "axb.c",
        "file.c",
        "File.c",
        "café.c",
        "cafe\u{0301}.c",
        "cafe.c",
        "root.c",
        "missing.c",
        "dup%",
        "d_p.c",
    ] {
        for limit in [None, Some(1), Some(2), Some(20), Some(100)] {
            assert_page(basename, limit, "real snapshot");
        }
    }
    let dup_default = assert_page("dup.c", None, "default limit");
    assert_eq!(dup_default.limit, DEFAULT_BASENAME_LIMIT);
    assert_eq!(
        dup_default
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c"]
    );
    assert!(!dup_default.truncated);
    let dup_one = assert_page("dup.c", Some(1), "top1");
    assert_eq!(dup_one.entries.len(), 1);
    assert!(dup_one.truncated);
    let literal = assert_page("100%_literal.c", Some(10), "literal percent");
    assert_eq!(
        literal
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/100%_literal.c"]
    );
    assert!(assert_page("a_b.c", Some(10), "literal underscore")
        .entries
        .iter()
        .all(|entry| entry.path == "a/a_b.c"));
    assert!(assert_page("axb.c", Some(10), "not underscore wildcard")
        .entries
        .iter()
        .all(|entry| entry.path == "a/axb.c"));
    for (basename, expected_path) in [
        ("file.c", "a/file.c"),
        ("File.c", "b/File.c"),
        ("café.c", "u1/café.c"),
        ("cafe\u{0301}.c", "u2/cafe\u{0301}.c"),
    ] {
        let page = assert_page(basename, Some(10), "case and unicode literal");
        assert_eq!(
            page.entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec![expected_path],
            "literal basename {basename:?}"
        );
    }
    let missing = assert_page("no_such.c", Some(10), "missing basename");
    assert!(missing.entries.is_empty());
    assert!(!missing.truncated);
    assert_eq!(missing.work.candidate_entries_accessed, 0);

    // K bounds are explicit errors, never clamped.
    assert!(searcher.file_basename_top_k("dup.c", Some(0)).is_err());
    assert!(searcher
        .file_basename_top_k("dup.c", Some(MAX_BASENAME_LIMIT + 1))
        .is_err());
    // Empty, path-separator, NUL and oversized literal queries are rejected.
    assert!(searcher.file_basename_top_k("", None).is_err());
    for bad in ["a/dup.c", "a\\dup.c", "/dup.c", "dup.c/", "dup\0.c"] {
        assert!(
            searcher.file_basename_top_k(bad, None).is_err(),
            "bad basename {bad:?} must be rejected"
        );
    }
    assert!(searcher
        .file_basename_top_k(&"x".repeat(MAX_BASENAME_BYTES + 1), None)
        .is_err());
    let max_len = searcher
        .file_basename_top_k(&"x".repeat(MAX_BASENAME_BYTES), Some(10))
        .unwrap();
    assert!(max_len.entries.is_empty());
    assert!(!max_len.truncated);
    assert_eq!(max_len.work.bucket_lookups, 1);
    assert_eq!(max_len.work.candidate_entries_accessed, 0);
}

#[test]
fn basename_top_k_incremental_rename_isolates_old_pinned_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/old.c", "int old_fn(void) { return 1; }\n");
    write(
        root.path(),
        "a/rename.c",
        "int rename_fn(void) { return 2; }\n",
    );
    write(root.path(), "a/dup.c", "int dup_a(void) { return 3; }\n");
    write(root.path(), "b/dup.c", "int dup_b(void) { return 4; }\n");
    write(
        root.path(),
        "中文/旧名.c",
        "int unicode_old(void) { return 5; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let old = Searcher::open(root.path(), idx.path()).unwrap();

    let assert_searcher_matches_oracle = |searcher: &Searcher,
                                          basename: &str,
                                          limit: Option<usize>,
                                          label: &str|
     -> BasenameTopKPage {
        let files: HashMap<i64, FileMeta> = searcher
            .store()
            .all_files()
            .unwrap()
            .into_iter()
            .map(|meta| (meta.id, meta))
            .collect();
        let page = searcher
            .file_basename_top_k(basename, limit)
            .unwrap_or_else(|error| panic!("{label} basename={basename:?}: {error:#}"));
        let expected_limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
        let (expected, expected_truncated, total) =
            naive_basename_oracle(&files, basename, expected_limit);
        assert_eq!(page.basename, basename, "{label}");
        assert_eq!(page.limit, expected_limit, "{label}");
        assert_eq!(page.entries, expected, "{label} basename={basename:?}");
        assert_eq!(page.truncated, expected_truncated, "{label}");
        assert_basename_work_bound(
            page.work,
            expected_limit,
            total,
            page.entries.len(),
            &format!("{label} basename={basename:?}"),
        );
        page
    };

    for basename in ["dup.c", "old.c", "rename.c", "旧名.c", "missing.c"] {
        assert_searcher_matches_oracle(&old, basename, None, "old");
        assert_searcher_matches_oracle(&old, basename, Some(1), "old top1");
        assert_searcher_matches_oracle(&old, basename, Some(10), "old top10");
    }
    let old_dup = assert_searcher_matches_oracle(&old, "dup.c", Some(10), "old dup");
    assert_eq!(
        old_dup
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c"]
    );

    fs::create_dir_all(root.path().join("z")).unwrap();
    fs::rename(root.path().join("a/dup.c"), root.path().join("z/dup.c")).unwrap();
    fs::rename(
        root.path().join("a/rename.c"),
        root.path().join("a/renamed.c"),
    )
    .unwrap();
    fs::rename(
        root.path().join("中文/旧名.c"),
        root.path().join("中文/新名.c"),
    )
    .unwrap();
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        !report.noop,
        "rename must publish a real incremental change"
    );
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let new = Searcher::open(root.path(), idx.path()).unwrap();

    let new_dup = assert_searcher_matches_oracle(&new, "dup.c", Some(10), "new dup");
    assert_eq!(
        new_dup
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["b/dup.c", "z/dup.c"]
    );
    let new_renamed = assert_searcher_matches_oracle(&new, "renamed.c", Some(10), "new renamed");
    assert_eq!(
        new_renamed
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/renamed.c"]
    );
    let new_unicode = assert_searcher_matches_oracle(&new, "新名.c", Some(10), "new unicode");
    assert_eq!(
        new_unicode
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/新名.c"]
    );
    for missing in ["rename.c", "旧名.c", "missing.c"] {
        let page = assert_searcher_matches_oracle(&new, missing, Some(10), "new missing");
        assert!(page.entries.is_empty());
        assert!(!page.truncated);
    }

    // The already-loaded A snapshot still uses its immutable path metadata.
    let old_dup_after = assert_searcher_matches_oracle(&old, "dup.c", Some(10), "old after B");
    assert_eq!(
        old_dup_after
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c"]
    );
    let old_unicode = assert_searcher_matches_oracle(&old, "旧名.c", Some(10), "old unicode");
    assert_eq!(
        old_unicode
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/旧名.c"]
    );
    assert!(
        assert_searcher_matches_oracle(&old, "renamed.c", Some(10), "old renamed")
            .entries
            .is_empty()
    );
    assert!(
        assert_searcher_matches_oracle(&old, "新名.c", Some(10), "old new name")
            .entries
            .is_empty()
    );

    // Roll back CURRENT to A and reload: old basename Top-K results return.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    let rollback_dup = assert_searcher_matches_oracle(&reloaded, "dup.c", Some(10), "rollback dup");
    assert_eq!(
        rollback_dup
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c"]
    );
    let rollback_unicode =
        assert_searcher_matches_oracle(&reloaded, "旧名.c", Some(10), "rollback unicode");
    assert_eq!(
        rollback_unicode
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/旧名.c"]
    );
    assert!(
        assert_searcher_matches_oracle(&reloaded, "renamed.c", Some(10), "rollback renamed")
            .entries
            .is_empty()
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
    let (expected, expected_truncated, total) = naive_basename_prefix_oracle(files, prefix, limit);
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

fn assert_searcher_basename_prefix_oracle(
    searcher: &Searcher,
    prefix: &str,
    limit: Option<usize>,
    label: &str,
) -> BasenamePrefixTopKPage {
    let pin = searcher.snapshot_id().to_string();
    let requested_limit = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
    let page = searcher
        .file_basename_prefix_top_k(&pin, prefix, limit)
        .unwrap_or_else(|error| panic!("{label} prefix={prefix:?} limit={limit:?}: {error}"));
    assert_eq!(page.snapshot_id, pin, "{label}");
    assert_eq!(page.prefix, prefix, "{label}");
    assert_eq!(page.limit, requested_limit, "{label}");
    let files: HashMap<i64, FileMeta> = searcher
        .store()
        .all_files()
        .unwrap()
        .into_iter()
        .map(|meta| (meta.id, meta))
        .collect();
    let (expected, expected_truncated, total) =
        naive_basename_prefix_oracle(&files, prefix, requested_limit);
    assert_eq!(
        page.entries, expected,
        "{label} prefix={prefix:?} limit={requested_limit}"
    );
    assert_eq!(
        page.truncated, expected_truncated,
        "{label} prefix={prefix:?} total={total}"
    );
    assert_basename_prefix_work_bound(
        page.work,
        requested_limit,
        total,
        page.entries.len(),
        searcher.directory_index_stats().basename_keys,
        &format!("{label} prefix={prefix:?} limit={requested_limit}"),
    );
    page
}

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(
        root,
        &["config", "user.email", "basename-prefix@example.test"],
    );
    run_git(root, &["config", "user.name", "Basename Prefix Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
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
                assert_basename_prefix_index_query(&ten.index, &ten.files, prefix, limit, "10k");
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
        ten.index
            .query_basename_prefix_top_k(&"x".repeat(MAX_BASENAME_BYTES + 1), 10, &ten.files),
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
fn basename_prefix_top_k_searcher_validates_query_and_typed_snapshot_pin() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let paths = [
        "a/dup.c",
        "b/dup.c",
        "a/dup_extra.c",
        "c/Dup_extra.c",
        "a/file.c",
        "b/File.c",
        "u1/café.c",
        "u2/cafe\u{0301}.c",
        "sp/space name.c",
        "lit/100%_literal.c",
        "lit/a_b.c",
        "lit/axb.c",
        "srcdir/child.c",
        "other/srcdir_file.c",
        "root.c",
    ];
    for path in paths {
        write(root.path(), path, &format!("// {path}\n"));
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let loaded_pin = searcher.snapshot_id().to_string();

    for (prefix, limit) in [
        ("dup", None),
        ("dup", Some(1)),
        ("dup", Some(2)),
        ("dup", Some(3)),
        ("dup", Some(MAX_BASENAME_LIMIT)),
        ("Dup", None),
        ("file", None),
        ("File", None),
        ("caf", None),
        ("café", None),
        ("space", None),
        ("100%_", None),
        ("a_b", None),
        ("srcdir", None),
        ("root", None),
        ("missing", None),
    ] {
        assert_searcher_basename_prefix_oracle(&searcher, prefix, limit, "real snapshot");
    }
    let dup_default = assert_searcher_basename_prefix_oracle(&searcher, "dup", None, "dup default");
    assert_eq!(dup_default.limit, DEFAULT_BASENAME_LIMIT);
    assert_eq!(
        dup_default
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c", "a/dup_extra.c"]
    );
    assert!(!dup_default.truncated);
    let dup_two = assert_searcher_basename_prefix_oracle(&searcher, "dup", Some(2), "dup K=2");
    assert_eq!(dup_two.entries.len(), 2);
    assert!(dup_two.truncated);
    assert_eq!(dup_two.work.matching_keys_visited, 2);
    assert_eq!(dup_two.work.candidate_entries_accessed, 3);
    let dup_three = assert_searcher_basename_prefix_oracle(&searcher, "dup", Some(3), "dup K=3");
    assert_eq!(dup_three.entries.len(), 3);
    assert!(!dup_three.truncated);
    let case_upper = assert_searcher_basename_prefix_oracle(&searcher, "Dup", None, "case");
    assert_eq!(
        case_upper
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["c/Dup_extra.c"]
    );
    let srcdir = assert_searcher_basename_prefix_oracle(&searcher, "srcdir", None, "parent dir");
    assert_eq!(
        srcdir
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["other/srcdir_file.c"]
    );

    // Query validation reuses #86 criteria and returns typed errors.
    for bad_limit in [0usize, MAX_BASENAME_LIMIT + 1] {
        assert!(
            matches!(
                searcher.file_basename_prefix_top_k(&loaded_pin, "dup", Some(bad_limit)),
                Err(BasenamePrefixQueryError::InvalidLimit { limit, max })
                    if limit == bad_limit && max == MAX_BASENAME_LIMIT
            ),
            "limit {bad_limit}"
        );
    }
    for bad in ["", "a/dup", "a\\dup", "dup\0.c"] {
        assert!(
            matches!(
                searcher.file_basename_prefix_top_k(&loaded_pin, bad, None),
                Err(BasenamePrefixQueryError::InvalidPrefix { .. })
            ),
            "bad prefix {bad:?}"
        );
    }
    assert!(matches!(
        searcher.file_basename_prefix_top_k(&loaded_pin, &"x".repeat(MAX_BASENAME_BYTES + 1), None),
        Err(BasenamePrefixQueryError::InvalidPrefix { .. })
    ));
    let max_len = searcher
        .file_basename_prefix_top_k(&loaded_pin, &"x".repeat(MAX_BASENAME_BYTES), Some(10))
        .unwrap();
    assert!(max_len.entries.is_empty());
    assert!(!max_len.truncated);
    assert_eq!(max_len.work.candidate_entries_accessed, 0);
    assert_eq!(max_len.work.matching_keys_visited, 0);
    assert!(max_len.work.key_lower_bound_probes > 0);

    // Explicit wrong pins are typed SnapshotMismatch and never fall back.
    for wrong in [
        String::new(),
        "wrong-snapshot-pin".to_string(),
        format!("{loaded_pin}-x"),
    ] {
        match searcher.file_basename_prefix_top_k(&wrong, "dup", None) {
            Err(BasenamePrefixQueryError::SnapshotMismatch { requested, loaded }) => {
                assert_eq!(requested, wrong);
                assert_eq!(loaded, loaded_pin);
            }
            other => panic!("expected typed SnapshotMismatch for {wrong:?}, got {other:?}"),
        }
    }
    assert!(matches!(
        searcher.file_basename_prefix_top_k("wrong-pin", "dup", Some(0)),
        Err(BasenamePrefixQueryError::SnapshotMismatch { .. })
    ));
}

#[test]
fn basename_prefix_top_k_real_git_incremental_rename_isolates_snapshots_and_pins() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    init_git_repo(root.path());
    write(
        root.path(),
        "a/rename_me.c",
        "int rename_old(void) { return 1; }\n",
    );
    write(root.path(), "a/dup.c", "int dup_a(void) { return 2; }\n");
    write(root.path(), "b/dup.c", "int dup_b(void) { return 3; }\n");
    write(
        root.path(),
        "中文/旧名.c",
        "int unicode_old(void) { return 4; }\n",
    );
    run_git(root.path(), &["add", "-A"]);
    run_git(root.path(), &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let old = Searcher::open_generation(Path::new(""), idx.path(), &gen_a).unwrap();

    fs::create_dir_all(root.path().join("z")).unwrap();
    fs::rename(
        root.path().join("a/rename_me.c"),
        root.path().join("a/renamed.c"),
    )
    .unwrap();
    fs::rename(root.path().join("a/dup.c"), root.path().join("z/dup.c")).unwrap();
    fs::rename(
        root.path().join("中文/旧名.c"),
        root.path().join("中文/新名.c"),
    )
    .unwrap();
    write(
        root.path(),
        "a/rename_extra.c",
        "int rename_extra(void) { return 5; }\n",
    );
    run_git(root.path(), &["add", "-A"]);
    run_git(root.path(), &["commit", "-q", "-m", "generation B rename"]);
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report.noop, "Git rename must publish generation B");
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let new = Searcher::open_generation(Path::new(""), idx.path(), &gen_b).unwrap();

    // A snapshot sees old paths; B sees renamed/new paths; each matches its
    // own store oracle.
    let old_rename = assert_searcher_basename_prefix_oracle(&old, "rename", None, "A rename");
    assert_eq!(
        old_rename
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/rename_me.c"]
    );
    let new_rename = assert_searcher_basename_prefix_oracle(&new, "rename", None, "B rename");
    assert_eq!(
        new_rename
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/rename_extra.c", "a/renamed.c"]
    );
    assert_eq!(old_rename.snapshot_id, gen_a);
    assert_eq!(new_rename.snapshot_id, gen_b);
    let old_dup = assert_searcher_basename_prefix_oracle(&old, "dup", Some(10), "A dup");
    assert_eq!(
        old_dup
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c"]
    );
    let new_dup = assert_searcher_basename_prefix_oracle(&new, "dup", Some(10), "B dup");
    assert_eq!(
        new_dup
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["b/dup.c", "z/dup.c"]
    );

    // Dirty worktree after B is invisible to both fixed snapshots.
    write(
        root.path(),
        "dirty/rename_dirty.c",
        "int dirty_only(void) { return 6; }\n",
    );
    write(
        root.path(),
        "a/rename_me.c",
        "int dirty_recreated(void) { return 7; }\n",
    );
    let old_dirty = assert_searcher_basename_prefix_oracle(&old, "rename_dirty", None, "A dirty");
    assert!(old_dirty.entries.is_empty());
    let new_dirty = assert_searcher_basename_prefix_oracle(&new, "rename_dirty", None, "B dirty");
    assert!(new_dirty.entries.is_empty());
    let old_after_b = assert_searcher_basename_prefix_oracle(&old, "dup", Some(10), "A after B");
    assert_eq!(
        old_after_b
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/dup.c", "b/dup.c"]
    );
    let old_after_b_rename =
        assert_searcher_basename_prefix_oracle(&old, "rename", None, "A rename after B");
    assert_eq!(
        old_after_b_rename
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/rename_me.c"]
    );
    let old_unicode = assert_searcher_basename_prefix_oracle(&old, "旧名", None, "A unicode");
    assert_eq!(
        old_unicode
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/旧名.c"]
    );
    assert_eq!(old_unicode.snapshot_id, gen_a);
    assert!(
        assert_searcher_basename_prefix_oracle(&old, "新名", None, "A new absent")
            .entries
            .is_empty()
    );
    let new_unicode = assert_searcher_basename_prefix_oracle(&new, "新名", None, "B unicode");
    assert_eq!(
        new_unicode
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["中文/新名.c"]
    );
    assert_eq!(new_unicode.snapshot_id, gen_b);
    assert!(
        assert_searcher_basename_prefix_oracle(&new, "旧名", None, "B old absent")
            .entries
            .is_empty()
    );

    // Explicit wrong pins return typed SnapshotMismatch and never fall back
    // to CURRENT or the other generation.
    match old.file_basename_prefix_top_k(&gen_b, "rename", None) {
        Err(BasenamePrefixQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected A snapshot mismatch for pin B, got {other:?}"),
    }
    match new.file_basename_prefix_top_k(&gen_a, "rename", None) {
        Err(BasenamePrefixQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected B snapshot mismatch for pin A, got {other:?}"),
    }
    let current_b = Searcher::open(root.path(), idx.path()).unwrap();
    match current_b.file_basename_prefix_top_k(&gen_a, "rename", None) {
        Err(BasenamePrefixQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected CURRENT B mismatch for pin A, got {other:?}"),
    }

    // Roll back CURRENT to A: reopening returns A results and rejects pin B.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(reloaded.snapshot_id(), gen_a);
    let rollback = assert_searcher_basename_prefix_oracle(&reloaded, "rename", None, "rollback A");
    assert_eq!(
        rollback
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/rename_me.c"]
    );
    match reloaded.file_basename_prefix_top_k(&gen_b, "rename", None) {
        Err(BasenamePrefixQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_b);
            assert_eq!(loaded, gen_a);
        }
        other => panic!("expected rollback A mismatch for pin B, got {other:?}"),
    }
}
