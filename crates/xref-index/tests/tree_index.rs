//! Directory-index tree tests: naive oracle match, retained isolation and 100k paths (#38).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Instant;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, TreeEntry, TreePageCursor};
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
