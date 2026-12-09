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
use xref_core::language::detect;
use xref_core::Language;
use xref_parse::{parse_file, ParsedFile, ParsedSymbol};
use xref_search::{IndexBuilder, TrigramIndex};

use crate::docids::DocIdAllocator;
use crate::facts::{FactsCache, FactsStats};
use crate::resolver::{self, ResolveReport};
use crate::store::{FileInsert, Store};

/// Bump when the on-disk layout changes; old generations must be rebuilt.
pub const INDEX_FORMAT: u32 = 7;

#[derive(Debug, Clone)]
pub struct IndexOptions {
    pub root: PathBuf,
    pub out_dir: PathBuf,
    /// Files larger than this are skipped (bytes).
    pub max_file_size: u64,
}

impl IndexOptions {
    pub fn new(root: impl Into<PathBuf>, out_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            out_dir: out_dir.into(),
            max_file_size: 8 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone)]
pub struct IndexReport {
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
    content_offset: u64,
    content_length: u64,
}

/// Per-file analysis derived from the pack bytes.
struct FileWork {
    hash: String,
    parsed: ParsedFile,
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
    discovered_count: usize,
    parent: Option<ParentState>,
    started: Instant,
}

/// State inherited from the previous generation.
struct ParentState {
    segments: Vec<serde_json::Value>,
    doc_states: HashMap<u32, crate::segments::DocState>,
    /// path -> (content hash, doc id)
    files: HashMap<String, (String, u32)>,
}

/// Phase 1: read every file exactly once into the content pack.
pub(crate) fn capture_tree(opts: &IndexOptions) -> Result<CapturedTree> {
    let started = Instant::now();
    let root = opts.root.canonicalize().context("canonicalize root")?;
    if !root.is_dir() {
        anyhow::bail!("root is not a directory: {}", root.display());
    }

    // 1. Discover files.
    let discovered = discover_files(&root, opts.max_file_size)?;
    let discovered_count = discovered.len();

    // Everything the next generation inherits: old segments, doc states and
    // the previous path -> hash mapping.
    let parent = load_parent(&opts.out_dir)?;

    let gen_id = format!("gen-{}", now_ms());
    let gen_dir = opts.out_dir.join("generations").join(&gen_id);
    fs::create_dir_all(&gen_dir).with_context(|| format!("create {}", gen_dir.display()))?;

    // 2. Capture each file exactly once into the immutable content pack.
    let content_name = "content.bin";
    let inputs = capture_files(
        &root,
        &discovered,
        opts.max_file_size,
        &gen_dir.join(content_name),
        &opts.out_dir,
    )?;
    if inputs.is_empty() {
        anyhow::bail!("no indexable files under {}", root.display());
    }
    Ok(CapturedTree {
        root,
        out_dir: opts.out_dir.clone(),
        gen_dir,
        gen_id,
        content_name,
        inputs,
        discovered_count,
        parent,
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
        discovered_count,
        parent,
        started,
    } = tree;
    let content_path = gen_dir.join(content_name);
    let content_file = fs::File::open(&content_path)?;
    let content = unsafe { Mmap::map(&content_file)? };
    let content_bytes = content.len() as u64;

    // 3. Hash + parse from the pack (single source of bytes). Parse facts are
    //    cached by content hash + language + schema/extractor versions, so
    //    unchanged files are not re-parsed.
    let cache = FactsCache::new(&out_dir);
    let fact_hits = std::sync::atomic::AtomicUsize::new(0);
    let fact_misses = std::sync::atomic::AtomicUsize::new(0);
    let works: Vec<FileWork> = inputs
        .par_iter()
        .map(|inp| {
            use std::sync::atomic::Ordering;
            let bytes = pack_range(&content, inp);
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
    let facts = FactsStats {
        hits: fact_hits.load(std::sync::atomic::Ordering::Relaxed),
        misses: fact_misses.load(std::sync::atomic::Ordering::Relaxed),
    };
    let parsed_files = works
        .iter()
        .filter(|w| w.parsed.lang.map(|l| l.is_parsed()).unwrap_or(false))
        .count();
    let include_count: usize = works.iter().map(|w| w.parsed.includes.len()).sum();

    // 4. Write metadata and the symbol graph.
    let db_path = gen_dir.join("index.sqlite");
    let mut store = Store::create(&db_path)?;
    store.set_meta("format", &INDEX_FORMAT.to_string())?;
    store.set_meta("root", &root.display().to_string())?;
    store.set_meta("generation", &gen_id)?;

    store.begin()?;
    for (inp, work) in inputs.iter().zip(&works) {
        let fid = store.insert_file(&FileInsert {
            doc_id: inp.doc_id,
            path: &inp.rel,
            repo: inp.repo.as_deref(),
            lang: inp.lang.name(),
            size: inp.size,
            mtime: inp.mtime,
            hash: &work.hash,
            is_ascii: inp.is_ascii,
            content_pack: content_name,
            content_offset: inp.content_offset,
            content_length: inp.content_length,
        })?;
        for sym in &work.parsed.symbols {
            let key = make_key(inp.lang, &inp.rel, sym);
            let scope_enc = xref_parse::parsed::encode_scope(&sym.scope);
            let sid = store.upsert_symbol(
                "l1",
                &key,
                inp.lang.name(),
                &sym.name,
                sym.kind.as_str(),
                sym.container.as_deref(),
                sym.signature.as_deref(),
                sym.params.as_deref(),
                Some(&scope_enc),
                "tree-sitter",
            )?;
            store.insert_symbol_location(
                sid,
                fid,
                sym.pos.start_byte,
                sym.pos.end_byte,
                sym.pos.line,
                sym.pos.col,
                sym.pos.end_line,
                sym.pos.end_col,
                if sym.declaration {
                    "declaration"
                } else {
                    "definition"
                },
            )?;
        }
        for r in &work.parsed.refs {
            store.insert_ref(
                fid,
                r.pos.start_byte,
                r.pos.end_byte,
                r.pos.line,
                r.pos.col,
                r.pos.end_line,
                r.pos.end_col,
                &r.name,
                r.kind.as_str(),
                r.enclosing_key.as_deref(),
                if r.unsupported {
                    crate::store::STATUS_UNSUPPORTED
                } else {
                    crate::store::STATUS_UNRESOLVED
                },
            )?;
        }
        for inc in &work.parsed.includes {
            store.insert_include(
                fid,
                &inc.target,
                inc.quoted,
                inc.kind.as_str(),
                inc.pos.line,
                inc.pos.col,
            )?;
        }
    }
    store.commit()?;

    // 5. Name resolution (L1).
    let resolve = resolver::resolve(&mut store)?;

    // 6. Trigram segments: append a delta for changed docs, or compact to one
    //    base holding the full current content.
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
    let compact = match &parent {
        Some(p) => p.segments.len() + 1 > crate::segments::MAX_SEGMENTS,
        None => true,
    };
    let changed: HashSet<u32> = match &parent {
        None => inputs.iter().map(|i| i.doc_id).collect(),
        Some(p) => inputs
            .iter()
            .filter(|i| {
                p.files
                    .get(&i.rel)
                    .map(|(h, _)| h != &i.hash)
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
                .map(|(_, (_, doc))| *doc)
                .collect()
        }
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

    let mut builder = IndexBuilder::new();
    let mut docs_in_segment = 0usize;
    for inp in &inputs {
        if compact || changed.contains(&inp.doc_id) {
            let bytes = pack_range(&content, inp);
            let text = std::str::from_utf8(bytes).unwrap_or("");
            builder.add_doc(inp.doc_id, text);
            docs_in_segment += 1;
        }
    }
    let segment = builder.build();
    let seg_name = format!("seg-{new_seq}.xtg");
    fs::write(gen_dir.join(&seg_name), &segment)?;
    let trigram_bytes = segment.len() as u64;

    let mut segment_list: Vec<serde_json::Value> = if compact {
        Vec::new()
    } else {
        parent
            .as_ref()
            .map(|p| p.segments.clone())
            .unwrap_or_default()
    };
    segment_list.push(serde_json::json!({
        "name": seg_name,
        "seq": new_seq,
        "generation": &gen_id,
        "docs": docs_in_segment,
    }));

    let (files, symbols, refs) = store.counts()?;

    // 7. Validate and publish: checkpoint/close SQLite, self-check every
    //    artifact, then atomically swap CURRENT.
    store
        .conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    drop(store);
    drop(content);

    anyhow::ensure!(
        content_bytes
            == inputs
                .last()
                .map(|i| i.content_offset + i.content_length)
                .unwrap_or(0),
        "content pack size mismatch"
    );
    TrigramIndex::open(&segment).context("trigram segment self-check")?;

    let manifest = serde_json::json!({
        "format": INDEX_FORMAT,
        "generation": &gen_id,
        "created_ms": now_ms(),
        "root": root.display().to_string(),
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "segments": segment_list,
        "doc_states": doc_states.values().collect::<Vec<_>>(),
        "content": {
            "default": content_name,
            "packs": [{ "id": content_name, "file": content_name, "generation": &gen_id, "bytes": content_bytes }],
        },
    });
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
    Ok(IndexReport {
        generation: gen_id,
        files: inputs.len(),
        parsed_files,
        skipped_files: discovered_count.saturating_sub(inputs.len()),
        symbols,
        refs,
        includes: include_count,
        resolve,
        facts,
        elapsed_ms,
        trigram_bytes,
    })
}

/// Read each file once, write it into the content pack and remember its range.
fn capture_files(
    root: &Path,
    discovered: &[PathBuf],
    max_size: u64,
    pack_path: &Path,
    index_root: &Path,
) -> Result<Vec<FileInput>> {
    use std::io::Write;
    let mut writer = std::io::BufWriter::new(fs::File::create(pack_path)?);
    let mut inputs = Vec::new();
    let mut offset: u64 = 0;
    // Stable doc ids across generations; the allocator is its own SQLite
    // database, so unpublished allocations are harmless holes.
    let mut docids = DocIdAllocator::open(index_root)?;
    // AOSP repo checkout: attribute files to their git project. A missing
    // manifest yields an empty map; a present but broken one fails the build.
    let projects = crate::repo::load_projects(root)?;
    for abs in discovered {
        let Ok(meta) = fs::metadata(abs) else {
            continue;
        };
        if !meta.is_file() || meta.len() > max_size {
            continue;
        }
        let Ok(bytes) = fs::read(abs) else {
            continue;
        };
        // Binary sniff: NUL byte in the first 8 KiB.
        if bytes.iter().take(8192).any(|b| *b == 0) {
            continue;
        }
        // M1 indexes valid UTF-8 only (frozen review decision).
        if std::str::from_utf8(&bytes).is_err() {
            continue;
        }
        let Some(rel) = xref_core::path::normalize_path(root, abs) else {
            continue;
        };
        writer.write_all(&bytes)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        inputs.push(FileInput {
            lang: detect(Path::new(&rel)),
            repo: crate::repo::project_for(&projects, &rel).map(|s| s.to_string()),
            doc_id: docids.allocate(&rel)?,
            hash: blake3::hash(&bytes).to_hex().to_string(),
            rel,
            // Actual captured length, not meta.len(): the file may change
            // between metadata() and read().
            size: bytes.len() as u64,
            mtime,
            is_ascii: bytes.is_ascii(),
            content_offset: offset,
            content_length: bytes.len() as u64,
        });
        offset += bytes.len() as u64;
    }
    writer.flush()?;
    let f = writer
        .into_inner()
        .map_err(|e| anyhow::anyhow!("flush content pack: {e}"))?;
    f.sync_all()?;
    Ok(inputs)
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
    let store = Store::open(&gen_dir.join("index.sqlite"))?;
    let mut files: HashMap<String, (String, u32)> = HashMap::new();
    let mut stmt = store
        .conn()
        .prepare("SELECT path, hash, doc_id FROM files")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get::<_, String>(1)?, r.get::<_, u32>(2)?),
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
    Ok(Some(ParentState {
        segments,
        doc_states,
        files,
    }))
}

fn pack_range<'a>(pack: &'a [u8], inp: &FileInput) -> &'a [u8] {
    let start = inp.content_offset as usize;
    let end = start + inp.content_length as usize;
    &pack[start..end]
}

/// Walk the tree honoring .gitignore and skipping heavy/generated directories.
fn discover_files(root: &Path, max_size: u64) -> Result<Vec<PathBuf>> {
    let mut wb = WalkBuilder::new(root);
    wb.hidden(true)
        .parents(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .threads(1);
    wb.filter_entry(|e| {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git"
                    | ".repo"
                    | "out"
                    | "node_modules"
                    | "target"
                    | ".gradle"
                    | ".idea"
                    | ".vscode"
            )
        } else {
            true
        }
    });
    let mut out = Vec::new();
    for entry in wb.build() {
        let Ok(entry) = entry else { continue };
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            let p = entry.into_path();
            if fs::metadata(&p)
                .map(|m| m.len() <= max_size)
                .unwrap_or(false)
            {
                out.push(p);
            }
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
pub fn build_index(opts: &IndexOptions) -> Result<IndexReport> {
    finish_index(capture_tree(opts)?)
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
}
