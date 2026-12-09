//! End-to-end index build: discover → parse → store → resolve → trigram →
//! publish a generation.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use rayon::prelude::*;
use xref_core::language::detect;
use xref_core::Language;
use xref_parse::{parse_file, ParsedFile, ParsedSymbol};
use xref_search::IndexBuilder;

use crate::resolver::{self, ResolveReport};
use crate::store::{FileInsert, Store};

pub const INDEX_FORMAT: u32 = 1;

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
    pub elapsed_ms: u128,
    pub trigram_bytes: u64,
}

struct FileWork {
    abs: PathBuf,
    rel: String,
    lang: Language,
    size: u64,
    mtime: i64,
    hash: String,
    parsed: ParsedFile,
}

pub fn build_index(opts: &IndexOptions) -> Result<IndexReport> {
    let start = Instant::now();
    let root = opts.root.canonicalize().context("canonicalize root")?;
    if !root.is_dir() {
        anyhow::bail!("root is not a directory: {}", root.display());
    }

    // 1. Discover files.
    let discovered = discover_files(&root, opts.max_file_size)?;
    let discovered_count = discovered.len();

    // 2. Read + parse in parallel.
    let works: Vec<FileWork> = discovered
        .into_par_iter()
        .filter_map(|abs| process_file(&root, abs, opts.max_file_size))
        .collect();
    let parsed_files = works.iter().filter(|w| w.parsed.lang.map(|l| l.is_parsed()).unwrap_or(false)).count();
    let include_count: usize = works.iter().map(|w| w.parsed.includes.len()).sum();
    if works.is_empty() {
        anyhow::bail!("no indexable files under {}", root.display());
    }

    // 3. Write a new generation.
    let gen_id = format!("gen-{}", now_ms());
    let gen_dir = opts.out_dir.join("generations").join(&gen_id);
    fs::create_dir_all(&gen_dir).with_context(|| format!("create {}", gen_dir.display()))?;

    let db_path = gen_dir.join("index.sqlite");
    let mut store = Store::create(&db_path)?;
    store.set_meta("format", &INDEX_FORMAT.to_string())?;
    store.set_meta("root", &root.display().to_string())?;
    store.set_meta("generation", &gen_id)?;

    // Immutable content pack: every indexed byte lives here, so a published
    // snapshot never depends on the (mutable) working tree.
    let content_name = "content.bin";
    let mut content_writer =
        std::io::BufWriter::new(fs::File::create(gen_dir.join(content_name))?);
    let mut content_offset: u64 = 0;

    store.begin()?;
    let mut file_ids: Vec<i64> = Vec::with_capacity(works.len());
    for (i, w) in works.iter().enumerate() {
        use std::io::Write;
        let bytes = fs::read(&w.abs).with_context(|| format!("read {}", w.abs.display()))?;
        content_writer.write_all(&bytes)?;
        let doc_id = i as u32;
        let fid = store.insert_file(&FileInsert {
            doc_id,
            path: &w.rel,
            repo: None,
            lang: w.lang.name(),
            size: w.size,
            mtime: w.mtime,
            hash: &w.hash,
            content_pack: content_name,
            content_offset,
            content_length: bytes.len() as u64,
        })?;
        content_offset += bytes.len() as u64;
        file_ids.push(fid);
        for sym in &w.parsed.symbols {
            let key = make_key(w.lang, &w.rel, sym);
            let sid = store.upsert_symbol(
                "l1",
                &key,
                w.lang.name(),
                &sym.name,
                sym.kind.as_str(),
                sym.container.as_deref(),
                sym.signature.as_deref(),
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
                "definition",
            )?;
        }
        for r in &w.parsed.refs {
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
            )?;
        }
        for inc in &w.parsed.includes {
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

    // Flush and fsync the content pack before the manifest is published.
    {
        use std::io::Write;
        content_writer.flush()?;
        let f = content_writer
            .into_inner()
            .map_err(|e| anyhow::anyhow!("flush content pack: {e}"))?;
        f.sync_all()?;
    }

    // 4. Name resolution (L1).
    let resolve = resolver::resolve(&mut store)?;

    // 5. Trigram segment (re-read contents streaming; keeps peak memory low).
    let mut builder = IndexBuilder::new();
    for (i, w) in works.iter().enumerate() {
        if let Ok(bytes) = fs::read(&w.abs) {
            let text = String::from_utf8_lossy(&bytes);
            builder.add_doc(i as u32, &text);
        }
    }
    let segment = builder.build();
    let seg_name = "seg-0000.xtg";
    fs::write(gen_dir.join(seg_name), &segment)?;
    let trigram_bytes = segment.len() as u64;

    let (files, symbols, refs) = store.counts()?;

    // 6. Manifest + atomic CURRENT.
    let manifest = serde_json::json!({
        "format": INDEX_FORMAT,
        "generation": gen_id,
        "created_ms": now_ms(),
        "root": root.display().to_string(),
        "files": files,
        "symbols": symbols,
        "refs": refs,
        "segments": [{ "name": seg_name, "docs": files }],
        "content": {
            "default": content_name,
            "packs": [{ "id": content_name, "file": content_name, "bytes": content_offset }],
        },
    });
    fs::write(
        gen_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    let tmp = opts.out_dir.join("CURRENT.tmp");
    fs::write(&tmp, &gen_id)?;
    fs::rename(&tmp, opts.out_dir.join("CURRENT"))
        .context("publish CURRENT (atomic rename)")?;

    let elapsed_ms = start.elapsed().as_millis();
    Ok(IndexReport {
        generation: gen_id,
        files: works.len(),
        parsed_files,
        skipped_files: discovered_count.saturating_sub(works.len()),
        symbols,
        refs,
        includes: include_count,
        resolve,
        elapsed_ms,
        trigram_bytes,
    })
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
                ".git" | ".repo" | "out" | "node_modules" | "target" | ".gradle" | ".idea" | ".vscode"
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
            if fs::metadata(&p).map(|m| m.len() <= max_size).unwrap_or(false) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn process_file(root: &Path, abs: PathBuf, max_size: u64) -> Option<FileWork> {
    let meta = fs::metadata(&abs).ok()?;
    if !meta.is_file() || meta.len() > max_size {
        return None;
    }
    let bytes = fs::read(&abs).ok()?;
    // Binary sniff: NUL byte in the first 8 KiB.
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    // M1 indexes valid UTF-8 only (frozen review decision). Non-UTF-8 files
    // are counted as skipped and left for a later encoding-aware layer.
    if std::str::from_utf8(&bytes).is_err() {
        return None;
    }
    let rel = xref_core::path::normalize_path(root, &abs)?;
    let lang = detect(Path::new(&rel));
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let parsed = if lang.is_parsed() {
        parse_file(lang, &bytes)
    } else {
        ParsedFile {
            lang: Some(lang),
            ..Default::default()
        }
    };
    Some(FileWork {
        abs,
        rel,
        lang,
        size: meta.len(),
        mtime,
        hash,
        parsed,
    })
}

/// L1 symbol identity key (scheme `l1`).
///
/// C/C++ file-level symbols may have internal linkage (`static`), so they are
/// file-scoped: identical names in different files stay distinct. Class and
/// namespace members are project-level and merge by language evidence.
fn make_key(lang: Language, rel_path: &str, sym: &ParsedSymbol) -> String {
    let scope = sym.scope.join("::");
    let file_part = if matches!(lang, Language::C | Language::Cpp) && sym.scope.is_empty() {
        format!("{rel_path}|")
    } else {
        String::new()
    };
    format!(
        "{}|{}{}|{}|{}",
        lang.name(),
        file_part,
        scope,
        sym.kind.as_str(),
        sym.name
    )
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

