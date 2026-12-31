//! Benchmark for the immutable directory index used by `/api/v1/tree` (#38).
//!
//! Run with:
//!   cargo run --release -p xref-index --example tree_index_bench -- \
//!     --files 100000 --repeats 200 --naive-repeats 20 --out result.json

use std::collections::HashMap;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::json;
use xref_index::store::FileMeta;
use xref_index::tree_index::{PathDirectoryIndex, TreeEntry};

fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let rank = ((p * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    Some(sorted[rank])
}

fn round_ms(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn summary(values: &[f64]) -> serde_json::Value {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    json!({
        "samples": values.len(),
        "min_ms": sorted.first().copied().map(round_ms),
        "p50_ms": percentile(values, 0.50).map(round_ms),
        "p95_ms": percentile(values, 0.95).map(round_ms),
        "max_ms": sorted.last().copied().map(round_ms),
    })
}

/// Old O(F) scan implementation kept here only as the benchmark oracle.
fn naive_tree(files: &HashMap<i64, FileMeta>, prefix: &str, depth: usize) -> Vec<TreeEntry> {
    let mut out: Vec<TreeEntry> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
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

fn dummy_meta(id: i64, path: String) -> FileMeta {
    FileMeta {
        id,
        doc_id: id as u32,
        path,
        lang: "c".to_string(),
        size: 64,
        mtime: 123,
        hash: format!("{id:064x}"),
        is_ascii: true,
        content_pack: String::new(),
        content_offset: 0,
        content_length: 0,
    }
}

fn generate(files: usize) -> HashMap<i64, FileMeta> {
    let mut map = HashMap::with_capacity(files.max(5));
    let mut id = 0i64;
    // A small non-root target directory that stays fixed across corpus sizes.
    for i in 0..5u32 {
        map.insert(id, dummy_meta(id, format!("project/target/f{i}.c")));
        id += 1;
    }
    let unrelated = files.saturating_sub(5);
    for i in 0..unrelated {
        let dir = format!("unrelated/d{:04}", i / 1000);
        let local = i % 1000;
        let name = if local == 0 {
            "dup.c".to_string()
        } else if i % 37 == 0 {
            format!("f{i:06}_中文.c")
        } else {
            format!("f{i:06}.c")
        };
        let path = if i % 100 == 0 {
            format!("{dir}/Case/{name}")
        } else {
            format!("{dir}/{name}")
        };
        map.insert(id, dummy_meta(id, path));
        id += 1;
    }
    map
}

fn main() {
    let mut files = 100_000usize;
    let mut repeats = 200usize;
    let mut naive_repeats = 20usize;
    let mut out: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--files" => files = args.next().unwrap().parse().unwrap(),
            "--repeats" => repeats = args.next().unwrap().parse().unwrap(),
            "--naive-repeats" => naive_repeats = args.next().unwrap().parse().unwrap(),
            "--out" => out = Some(PathBuf::from(args.next().unwrap())),
            other => panic!("unknown argument: {other}"),
        }
    }
    let meta = generate(files);
    let rss_before = memory_stats::memory_stats().map(|m| m.physical_mem);

    let build_started = Instant::now();
    let index = PathDirectoryIndex::from_files(&meta);
    let build_ms = build_started.elapsed().as_secs_f64() * 1000.0;
    let rss_after = memory_stats::memory_stats().map(|m| m.physical_mem);
    let stats = index.stats();

    let prefix = "project/target";
    let (entries, work) = index.query(prefix, 1, &meta);
    let indexed_names: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();

    let mut indexed_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let started = Instant::now();
        let (result, _) = index.query(prefix, 1, &meta);
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        black_box(result);
        indexed_ms.push(elapsed);
    }

    let naive_started = Instant::now();
    let naive_entries = naive_tree(&meta, prefix, 1);
    let naive_first_ms = naive_started.elapsed().as_secs_f64() * 1000.0;
    let naive_names: Vec<&str> = naive_entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        indexed_names, naive_names,
        "index must match naive ordering"
    );
    let mut naive_ms = Vec::with_capacity(naive_repeats);
    naive_ms.push(naive_first_ms);
    for _ in 1..naive_repeats {
        let started = Instant::now();
        let result = naive_tree(&meta, prefix, 1);
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        black_box(result);
        naive_ms.push(elapsed);
    }

    let report = json!({
        "schema_version": 1,
        "kind": "openxref-tree-index-bench",
        "tool": "crates/xref-index/examples/tree_index_bench.rs",
        "files": meta.len(),
        "target_prefix": prefix,
        "target_entries": indexed_names,
        "index_build_ms": (build_ms * 1000.0).round() / 1000.0,
        "index_stats": {
            "directory_nodes": stats.directory_nodes,
            "child_dir_links": stats.child_dir_links,
            "file_links": stats.file_links,
            "estimated_heap_bytes": stats.estimated_heap_bytes,
            "basename_keys": stats.basename_keys,
            "basename_file_links": stats.basename_file_links,
            "basename_estimated_heap_bytes": stats.basename_estimated_heap_bytes,
            "basename_sorted_keys_estimated_heap_bytes": stats
                .basename_sorted_keys_estimated_heap_bytes,
        },
        "rss": {
            "supported": rss_before.is_some() && rss_after.is_some(),
            "before_bytes": rss_before,
            "after_bytes": rss_after,
            "delta_bytes": match (rss_before, rss_after) {
                (Some(a), Some(b)) => Some(b as i64 - a as i64),
                _ => None,
            },
        },
        "small_dir_query": {
            "work": {
                "algorithm": work.algorithm,
                "directories_visited": work.directories_visited,
                "child_dirs_scanned": work.child_dirs_scanned,
                "child_files_scanned": work.child_files_scanned,
                "entries_returned": work.entries_returned,
            },
            "naive_files_scanned": meta.len(),
            "indexed_latency": summary(&indexed_ms),
            "naive_latency": summary(&naive_ms),
        },
        "naive_matches_index": true,
    });
    let text = serde_json::to_string_pretty(&report).unwrap() + "\n";
    if let Some(path) = out {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, &text).unwrap();
    }
    println!("{text}");
}
