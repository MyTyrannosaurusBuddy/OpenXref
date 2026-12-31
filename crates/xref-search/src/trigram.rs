//! Immutable trigram inverted index over file contents.
//!
//! File layout (little endian):
//!
//! ```text
//! [0..4]   magic "XTG1"
//! [4..8]   version u32 (= 1)
//! [8..12]  ngram_count u32
//! [12..16] doc_count u32
//! table:   ngram_count * { gram u32, count u32, offset u64 }   (sorted by gram)
//! postings: concatenated sorted doc-id lists (u32), referenced by table offsets
//! ```
//!
//! The index is built once and published atomically; readers mmap it.

use std::collections::{BTreeSet, HashMap, HashSet};

const MAGIC: &[u8; 4] = b"XTG1";
const VERSION: u32 = 2;
const HEADER: usize = 16;
const ENTRY: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum TrigramError {
    #[error("not a trigram index (bad magic)")]
    BadMagic,
    #[error("unsupported trigram index version {0}")]
    Version(u32),
    #[error("truncated trigram index")]
    Truncated,
    #[error("corrupt trigram index: {0}")]
    Corrupt(&'static str),
}

/// Pack the (deduplicated) byte trigrams of `s` into u32 values.
///
/// Callers that want case-insensitive matching should lowercase `s` first
/// (ASCII lowercasing is byte-length preserving).
pub fn trigram_bytes(s: &str) -> Vec<u32> {
    let b = s.as_bytes();
    if b.len() < 3 {
        return Vec::new();
    }
    let mut seen = HashSet::with_capacity(b.len());
    let mut out = Vec::with_capacity(b.len());
    for w in b.windows(3) {
        let g = (w[0] as u32) | ((w[1] as u32) << 8) | ((w[2] as u32) << 16);
        if seen.insert(g) {
            out.push(g);
        }
    }
    out
}

/// Builder for an immutable trigram index.
#[derive(Default, Clone)]
pub struct IndexBuilder {
    postings: HashMap<u32, Vec<u32>>,
    max_doc: u32,
    seen_any: bool,
}

impl IndexBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a document. `doc_id` values need not be contiguous but should be
    /// added in increasing order for compact posting lists.
    pub fn add_doc(&mut self, doc_id: u32, text: &str) {
        let lower = text.to_ascii_lowercase();
        for g in trigram_bytes(&lower) {
            let v = self.postings.entry(g).or_default();
            if v.last() != Some(&doc_id) {
                v.push(doc_id);
            }
        }
        self.max_doc = self.max_doc.max(doc_id);
        self.seen_any = true;
    }

    pub fn doc_count(&self) -> u32 {
        if self.postings.is_empty() {
            0
        } else {
            self.max_doc + 1
        }
    }

    /// Serialize the index: header, table (one row per gram), then all
    /// posting lists encoded as delta+varint.
    pub fn build(self) -> Vec<u8> {
        self.build_in_memory()
    }

    fn build_in_memory(self) -> Vec<u8> {
        let mut grams: Vec<(u32, Vec<u32>)> = self.postings.into_iter().collect();
        grams.sort_by_key(|(g, _)| *g);
        for (_, p) in &mut grams {
            p.sort_unstable();
            p.dedup();
        }
        let n = grams.len() as u32;
        let docs = if self.seen_any { self.max_doc + 1 } else { 0 };

        let encoded: Vec<Vec<u8>> = grams
            .iter()
            .map(|(_, p)| {
                let mut e = Vec::with_capacity(p.len());
                let mut prev = 0u32;
                for (i, d) in p.iter().enumerate() {
                    let delta = if i == 0 { *d } else { *d - prev };
                    prev = *d;
                    let mut v = delta;
                    loop {
                        let mut b = (v & 0x7f) as u8;
                        v >>= 7;
                        if v != 0 {
                            b |= 0x80;
                        }
                        e.push(b);
                        if v == 0 {
                            break;
                        }
                    }
                }
                e
            })
            .collect();

        let total: usize = encoded.iter().map(|e| e.len()).sum();
        let mut buf = Vec::with_capacity(HEADER + grams.len() * ENTRY + total);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        buf.extend_from_slice(&docs.to_le_bytes());

        let mut offset: u64 = 0;
        for ((g, p), e) in grams.iter().zip(&encoded) {
            buf.extend_from_slice(&g.to_le_bytes());
            buf.extend_from_slice(&(p.len() as u32).to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            offset += e.len() as u64;
        }
        for e in &encoded {
            buf.extend_from_slice(e);
        }
        buf
    }
}

/// Bounds for the disk-backed trigram build.
#[derive(Debug, Clone)]
pub struct BuildConfig {
    /// Approximate in-memory bytes before spilling a run.
    pub run_budget_bytes: usize,
    /// Maximum runs merged at once.
    pub merge_fanin: usize,
    /// Max documents per spilled record; a huge gram is split across runs.
    pub max_record_docs: usize,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            run_budget_bytes: 256 * 1024 * 1024,
            merge_fanin: 16,
            max_record_docs: 65_536,
        }
    }
}

impl BuildConfig {
    /// Clamp to legal minimums so the build always makes progress.
    pub fn sanitized(&self) -> Self {
        Self {
            run_budget_bytes: self.run_budget_bytes.max(64 * 1024),
            merge_fanin: self.merge_fanin.max(2),
            max_record_docs: self.max_record_docs.max(1),
        }
    }
}

/// A spilled, sorted run: records `gram u32, count u32, doc u32 * count`.
struct RunReader {
    r: std::io::BufReader<std::fs::File>,
    cur: Option<(u32, Vec<u32>, usize)>,
    /// Reused record byte buffer (4 bytes per doc); avoids a second
    /// allocation per record and keeps the old record from being held while
    /// the next one is read.
    buf: Vec<u8>,
}

impl RunReader {
    fn open(path: &std::path::Path) -> std::io::Result<Self> {
        Ok(Self {
            r: std::io::BufReader::new(std::fs::File::open(path)?),
            cur: None,
            buf: Vec::new(),
        })
    }

    fn advance(&mut self) -> std::io::Result<()> {
        use std::io::Read;
        // Release the finished record before allocating the next docs vector.
        self.cur = None;
        let mut head = [0u8; 8];
        match self.r.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        let gram = u32::from_le_bytes(head[0..4].try_into().unwrap());
        let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        let mut docs = vec![0u32; count];
        self.buf.resize(count * 4, 0);
        self.r.read_exact(&mut self.buf[..count * 4])?;
        for (i, d) in docs.iter_mut().enumerate() {
            *d = u32::from_le_bytes(self.buf[i * 4..i * 4 + 4].try_into().unwrap());
        }
        self.cur = Some((gram, docs, 0));
        Ok(())
    }

    /// Next (gram, doc), consuming the current record's docs in order.
    #[allow(dead_code)] // kept for merge debugging
    fn next(&mut self) -> std::io::Result<Option<(u32, u32)>> {
        loop {
            match &mut self.cur {
                None => return Ok(None),
                Some((gram, docs, i)) => {
                    if *i < docs.len() {
                        let d = docs[*i];
                        *i += 1;
                        return Ok(Some((*gram, d)));
                    }
                    self.advance()?;
                }
            }
        }
    }
}

impl IndexBuilder {
    /// Build the segment with a bounded working set, spilling sorted runs to
    /// `tmp_dir` and merging them. Postings are written as strict v2
    /// delta+varints; the gram table stays in memory (grams * 16B).
    ///
    /// Returns the final segment bytes. Temporary runs and the postings file
    /// are removed on success and on failure.
    pub fn build_bounded(
        self,
        tmp_dir: &std::path::Path,
        cfg: &BuildConfig,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Write;
        let cfg = cfg.sanitized();
        std::fs::create_dir_all(tmp_dir)?;
        let cleanup = |paths: &[std::path::PathBuf]| {
            for p in paths {
                let _ = std::fs::remove_file(p);
            }
        };
        let result = (|| -> std::io::Result<Vec<u8>> {
            let mut grams: Vec<(u32, Vec<u32>)> = self.postings.into_iter().collect();
            grams.sort_by_key(|(g, _)| *g);
            let docs = if self.seen_any { self.max_doc + 1 } else { 0 };

            // Write one sorted run.
            let write_run =
                |path: &std::path::Path, items: &[(u32, Vec<u32>)]| -> std::io::Result<()> {
                    let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
                    for (g, ds) in items {
                        let mut ds = ds.clone();
                        ds.sort_unstable();
                        ds.dedup();
                        for part in ds.chunks(cfg.max_record_docs) {
                            w.write_all(&g.to_le_bytes())?;
                            w.write_all(&(part.len() as u32).to_le_bytes())?;
                            for d in part {
                                w.write_all(&d.to_le_bytes())?;
                            }
                        }
                    }
                    w.flush()
                };

            // Split the sorted stream into budget-bounded runs.
            let mut run_paths: Vec<std::path::PathBuf> = Vec::new();
            let mut cur: Vec<(u32, Vec<u32>)> = Vec::new();
            let mut cur_bytes = 0usize;
            for (g, ds) in grams {
                // Approximate cost: docs plus per-record overhead.
                let records = ds.len().div_ceil(cfg.max_record_docs).max(1);
                cur_bytes += ds.len() * 4 + records * 8 + 8;
                cur.push((g, ds));
                if cur_bytes >= cfg.run_budget_bytes {
                    let p = tmp_dir.join(format!("run-{}.bin", run_paths.len()));
                    write_run(&p, &cur)?;
                    run_paths.push(p);
                    cur.clear();
                    cur_bytes = 0;
                }
            }
            if !cur.is_empty() || run_paths.is_empty() {
                let p = tmp_dir.join(format!("run-{}.bin", run_paths.len()));
                write_run(&p, &cur)?;
                run_paths.push(p);
            }

            // Reduce runs to at most fan-in by merging layers.
            let mut layer = 1usize;
            while run_paths.len() > cfg.merge_fanin {
                let mut next = Vec::new();
                for (i, group) in run_paths.chunks(cfg.merge_fanin).enumerate() {
                    let out = tmp_dir.join(format!("merge-{layer}-{i}.bin"));
                    merge_runs_to_run(group, &out, cfg.max_record_docs)?;
                    next.push(out);
                }
                run_paths = next;
                layer += 1;
            }

            // Final merge: postings to a temp file, table in memory.
            let postings_path = tmp_dir.join("postings.tmp");
            let mut table: Vec<(u32, u32, u64)> = Vec::new();
            {
                let mut readers: Vec<RunReader> = run_paths
                    .iter()
                    .map(|p| RunReader::open(p))
                    .collect::<std::io::Result<_>>()?;
                for rd in &mut readers {
                    rd.advance()?;
                }
                let mut out = std::io::BufWriter::new(std::fs::File::create(&postings_path)?);
                let mut offset: u64 = 0;
                loop {
                    // Smallest gram across runs.
                    let mut min_gram: Option<u32> = None;
                    for rd in &readers {
                        if let Some((g, _, _)) = &rd.cur {
                            min_gram = Some(min_gram.map_or(*g, |m| m.min(*g)));
                        }
                    }
                    let Some(gram) = min_gram else { break };
                    // Collect this gram's docs from every run, dedup.
                    // Stream the union: a single gram group is never held.
                    let start_offset = offset;
                    let mut prev = 0u32;
                    let mut first = true;
                    let count = stream_gram_union(&mut readers, gram, |d| {
                        let delta = if first { d } else { d - prev };
                        first = false;
                        prev = d;
                        let mut v = delta;
                        loop {
                            let mut b = (v & 0x7f) as u8;
                            v >>= 7;
                            if v != 0 {
                                b |= 0x80;
                            }
                            out.write_all(&[b])?;
                            offset += 1;
                            if v == 0 {
                                break;
                            }
                        }
                        Ok(())
                    })?;
                    table.push((gram, count, start_offset));
                }
                out.flush()?;
            }

            // Assemble header + table + payload.
            let mut buf = Vec::new();
            buf.extend_from_slice(MAGIC);
            buf.extend_from_slice(&VERSION.to_le_bytes());
            buf.extend_from_slice(&(table.len() as u32).to_le_bytes());
            buf.extend_from_slice(&docs.to_le_bytes());
            for (g, count, off) in &table {
                buf.extend_from_slice(&g.to_le_bytes());
                buf.extend_from_slice(&count.to_le_bytes());
                buf.extend_from_slice(&off.to_le_bytes());
            }
            let mut payload = std::io::BufReader::new(std::fs::File::open(&postings_path)?);
            std::io::copy(&mut payload, &mut buf)?;
            cleanup(&run_paths);
            let _ = std::fs::remove_file(&postings_path);
            Ok(buf)
        })();
        if result.is_err() {
            if let Ok(entries) = std::fs::read_dir(tmp_dir) {
                for e in entries.flatten() {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        result
    }
}

/// Truly bounded builder: postings spill to disk *during* `add_doc`, so the
/// main indexing path never holds the whole corpus in memory.
///
/// `finish` reduces the runs to one (at most `run_budget` bytes, except a
/// single gram's full posting) and assembles the segment. The gram table is
/// built in memory from that run.
pub struct BoundedIndexBuilder {
    tmp_dir: std::path::PathBuf,
    cfg: BuildConfig,
    postings: HashMap<u32, Vec<u32>>,
    cur_bytes: usize,
    runs: Vec<std::path::PathBuf>,
    max_doc: u32,
    seen_any: bool,
    max_gram_docs: usize,
}

/// Gram table entries: (gram, doc count, payload offset).
type GramTable = Vec<(u32, u32, u64)>;

impl BoundedIndexBuilder {
    pub fn new(tmp_dir: impl Into<std::path::PathBuf>, cfg: BuildConfig) -> std::io::Result<Self> {
        let tmp_dir = tmp_dir.into();
        std::fs::create_dir_all(&tmp_dir)?;
        Ok(Self {
            tmp_dir,
            cfg: cfg.sanitized(),
            postings: HashMap::new(),
            cur_bytes: 0,
            runs: Vec::new(),
            max_doc: 0,
            seen_any: false,
            max_gram_docs: 0,
        })
    }

    /// Add a document. Spills a sorted run whenever the budget is exceeded,
    /// so the resident postings stay bounded.
    pub fn add_doc(&mut self, doc_id: u32, text: &str) -> std::io::Result<()> {
        self.max_doc = self.max_doc.max(doc_id);
        self.seen_any = true;
        let lower = text.to_ascii_lowercase();
        for g in trigram_bytes(&lower) {
            let v = self.postings.entry(g).or_default();
            if v.last() != Some(&doc_id) {
                v.push(doc_id);
                self.cur_bytes += 4;
                if v.len() == 1 {
                    // New gram: hash entry + vec header, roughly.
                    self.cur_bytes += 32;
                }
                self.max_gram_docs = self.max_gram_docs.max(v.len());
            }
        }
        if self.cur_bytes >= self.cfg.run_budget_bytes {
            self.spill()?;
        }
        Ok(())
    }

    fn spill(&mut self) -> std::io::Result<()> {
        use std::io::Write;
        if self.postings.is_empty() {
            return Ok(());
        }
        let mut grams: Vec<(u32, Vec<u32>)> = self.postings.drain().collect();
        grams.sort_by_key(|(g, _)| *g);
        let path = self.tmp_dir.join(format!("run-{}.bin", self.runs.len()));
        let mut w = std::io::BufWriter::new(std::fs::File::create(&path)?);
        for (g, mut ds) in grams {
            ds.sort_unstable();
            ds.dedup();
            for part in ds.chunks(self.cfg.max_record_docs) {
                w.write_all(&g.to_le_bytes())?;
                w.write_all(&(part.len() as u32).to_le_bytes())?;
                for d in part {
                    w.write_all(&d.to_le_bytes())?;
                }
            }
        }
        w.flush()?;
        self.runs.push(path);
        self.cur_bytes = 0;
        Ok(())
    }

    /// Resident postings bytes (for tests and reporting).
    pub fn resident_bytes(&self) -> usize {
        self.cur_bytes
    }

    /// Number of spilled runs (for tests and reporting).
    pub fn run_count(&self) -> usize {
        self.runs.len()
    }

    /// Largest single-gram posting seen (reported, not a hard bound).
    pub fn max_gram_docs(&self) -> usize {
        self.max_gram_docs
    }

    /// Reduce all runs to the final postings file and gram table.
    fn merge_runs(&mut self) -> std::io::Result<(GramTable, std::path::PathBuf)> {
        use std::io::Write;
        self.spill()?;
        // Layered reduction down to at most fan-in runs (never to 1 and
        // then reloaded).
        let mut runs = std::mem::take(&mut self.runs);
        let mut layer = 100usize;
        while runs.len() > self.cfg.merge_fanin {
            let mut next = Vec::new();
            for (i, group) in runs.chunks(self.cfg.merge_fanin).enumerate() {
                let out = self.tmp_dir.join(format!("red-{layer}-{i}.bin"));
                merge_runs_to_run(group, &out, self.cfg.max_record_docs)?;
                for p in group {
                    let _ = std::fs::remove_file(p);
                }
                next.push(out);
            }
            runs = next;
            layer += 1;
        }

        // Stream the final merge into postings.tmp + table.
        let postings_path = self.tmp_dir.join("postings.tmp");
        let mut table: Vec<(u32, u32, u64)> = Vec::new();
        {
            let mut readers: Vec<RunReader> = runs
                .iter()
                .map(|p| RunReader::open(p))
                .collect::<std::io::Result<_>>()?;
            for rd in &mut readers {
                rd.advance()?;
            }
            let mut out = std::io::BufWriter::new(std::fs::File::create(&postings_path)?);
            let mut offset: u64 = 0;
            loop {
                let mut min_gram: Option<u32> = None;
                for rd in &readers {
                    if let Some((g, _, _)) = &rd.cur {
                        min_gram = Some(min_gram.map_or(*g, |m| m.min(*g)));
                    }
                }
                let Some(gram) = min_gram else { break };
                // Stream the union: never materialize a whole gram group.
                let start_offset = offset;
                let mut prev = 0u32;
                let mut first = true;
                let count = stream_gram_union(&mut readers, gram, |d| {
                    let delta = if first { d } else { d - prev };
                    first = false;
                    prev = d;
                    let mut v = delta;
                    loop {
                        let mut b = (v & 0x7f) as u8;
                        v >>= 7;
                        if v != 0 {
                            b |= 0x80;
                        }
                        out.write_all(&[b])?;
                        offset += 1;
                        if v == 0 {
                            break;
                        }
                    }
                    Ok(())
                })?;
                table.push((gram, count, start_offset));
            }
            out.flush()?;
        }
        for p in &runs {
            let _ = std::fs::remove_file(p);
        }
        Ok((table, postings_path))
    }

    fn docs_header(&self) -> u32 {
        if self.seen_any {
            self.max_doc + 1
        } else {
            0
        }
    }

    fn cleanup_tmp(&self, failed: bool) {
        if failed {
            if let Ok(entries) = std::fs::read_dir(&self.tmp_dir) {
                for e in entries.flatten() {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        } else {
            let _ = std::fs::remove_dir_all(&self.tmp_dir);
        }
    }

    /// Merge all runs and assemble the final segment.
    ///
    /// Kept for tests and small inputs; the indexing path uses `finish_to`,
    /// which never holds the segment bytes.
    pub fn finish(mut self) -> std::io::Result<Vec<u8>> {
        let r = (|| -> std::io::Result<Vec<u8>> {
            let (table, postings_path) = self.merge_runs()?;
            let mut buf = Vec::new();
            write_segment(&mut buf, &table, self.docs_header(), &postings_path)?;
            let _ = std::fs::remove_file(&postings_path);
            Ok(buf)
        })();
        self.cleanup_tmp(r.is_err());
        r
    }

    /// Merge all runs and write the segment straight to `path`, returning
    /// its size and counts. Only the gram table (`grams * 16B`) stays in
    /// memory; the payload is never held as one buffer.
    pub fn finish_to(mut self, path: &std::path::Path) -> std::io::Result<SegmentStats> {
        use std::io::Write;
        let r = (|| -> std::io::Result<SegmentStats> {
            let (table, postings_path) = self.merge_runs()?;
            let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
            write_segment(&mut out, &table, self.docs_header(), &postings_path)?;
            out.flush()?;
            let bytes = out.get_ref().metadata()?.len();
            let _ = std::fs::remove_file(&postings_path);
            Ok(SegmentStats {
                bytes,
                ngrams: table.len() as u32,
                docs: self.docs_header(),
            })
        })();
        if r.is_err() {
            // Never leave a half-written segment behind in the staging dir.
            let _ = std::fs::remove_file(path);
        }
        self.cleanup_tmp(r.is_err());
        r
    }
}

/// Statistics for a segment written straight to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentStats {
    pub bytes: u64,
    pub ngrams: u32,
    pub docs: u32,
}

/// Write one segment (header, gram table, postings) to `out`.
fn write_segment(
    out: &mut impl std::io::Write,
    table: &[(u32, u32, u64)],
    docs_header: u32,
    postings_path: &std::path::Path,
) -> std::io::Result<()> {
    out.write_all(MAGIC)?;
    out.write_all(&VERSION.to_le_bytes())?;
    out.write_all(&(table.len() as u32).to_le_bytes())?;
    out.write_all(&docs_header.to_le_bytes())?;
    for (g, count, off) in table {
        out.write_all(&g.to_le_bytes())?;
        out.write_all(&count.to_le_bytes())?;
        out.write_all(&off.to_le_bytes())?;
    }
    let mut payload = std::io::BufReader::new(std::fs::File::open(postings_path)?);
    std::io::copy(&mut payload, out)?;
    Ok(())
}

/// Merge one gram's documents across readers in sorted order, calling
/// `emit` once per distinct doc. Bounded: nothing larger than one doc is held.
fn stream_gram_union(
    readers: &mut [RunReader],
    gram: u32,
    mut emit: impl FnMut(u32) -> std::io::Result<()>,
) -> std::io::Result<u32> {
    let mut last: Option<u32> = None;
    let mut count = 0u32;
    loop {
        let mut min_doc: Option<u32> = None;
        for rd in readers.iter() {
            if let Some((g, ds, i)) = &rd.cur {
                if *g == gram {
                    min_doc = Some(min_doc.map_or(ds[*i], |m: u32| m.min(ds[*i])));
                }
            }
        }
        let Some(d) = min_doc else { break };
        for rd in readers.iter_mut() {
            #[allow(clippy::while_let_loop)] // the rd.cur borrow ends before mutation
            loop {
                let Some((g, ds, i)) = rd.cur.as_ref() else {
                    break;
                };
                if *g != gram || ds[*i] != d {
                    break;
                }
                let done = {
                    let c = rd.cur.as_mut().unwrap();
                    c.2 += 1;
                    c.2 >= c.1.len()
                };
                if done {
                    rd.advance()?;
                }
            }
        }
        if last != Some(d) {
            emit(d)?;
            count += 1;
            last = Some(d);
        }
    }
    Ok(count)
}

impl Drop for BoundedIndexBuilder {
    /// Clean up spilled runs on any early exit (add_doc/spill errors).
    /// Successful `finish` already removed the directory.
    fn drop(&mut self) {
        if let Ok(entries) = std::fs::read_dir(&self.tmp_dir) {
            for e in entries.flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Merge `runs` into one sorted run file (used for layered reduction).
/// Records are re-chunked at `max_record_docs`: merging layers must never
/// recombine a bounded spill record into one unbounded record.
fn merge_runs_to_run(
    runs: &[std::path::PathBuf],
    out: &std::path::Path,
    max_record_docs: usize,
) -> std::io::Result<()> {
    use std::io::Write;
    let max_record_docs = max_record_docs.max(1);
    let mut readers: Vec<RunReader> = runs
        .iter()
        .map(|p| RunReader::open(p))
        .collect::<std::io::Result<_>>()?;
    for rd in &mut readers {
        rd.advance()?;
    }
    let mut w = std::io::BufWriter::new(std::fs::File::create(out)?);
    loop {
        let mut min_gram: Option<u32> = None;
        for rd in &readers {
            if let Some((g, _, _)) = &rd.cur {
                min_gram = Some(min_gram.map_or(*g, |m| m.min(*g)));
            }
        }
        let Some(gram) = min_gram else { break };
        // Stream the union in bounded chunks; each chunk becomes one record.
        let mut chunk: Vec<u32> = Vec::with_capacity(max_record_docs.min(4096));
        let write_chunk =
            |w: &mut std::io::BufWriter<std::fs::File>, docs: &[u32]| -> std::io::Result<()> {
                w.write_all(&gram.to_le_bytes())?;
                w.write_all(&(docs.len() as u32).to_le_bytes())?;
                for d in docs {
                    w.write_all(&d.to_le_bytes())?;
                }
                Ok(())
            };
        stream_gram_union(&mut readers, gram, |d| {
            chunk.push(d);
            if chunk.len() == max_record_docs {
                write_chunk(&mut w, &chunk)?;
                chunk.clear();
            }
            Ok(())
        })?;
        if !chunk.is_empty() {
            write_chunk(&mut w, &chunk)?;
        }
    }
    w.flush()
}
/// Parsed segment header. Full payload validation stays in `validate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub ngrams: u32,
    pub docs: u32,
}

/// Read-only view over a serialized trigram index.
pub struct TrigramIndex<'a> {
    data: &'a [u8],
    ngrams: u32,
    docs: u32,
}

impl<'a> TrigramIndex<'a> {
    /// Parse only the header: magic, version and the two counts. O(1).
    pub fn open_header(data: &'a [u8]) -> Result<Header, TrigramError> {
        if data.len() < HEADER {
            return Err(TrigramError::Truncated);
        }
        if &data[0..4] != MAGIC {
            return Err(TrigramError::BadMagic);
        }
        let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
        if version != VERSION {
            return Err(TrigramError::Version(version));
        }
        Ok(Header {
            ngrams: u32::from_le_bytes(data[8..12].try_into().unwrap()),
            docs: u32::from_le_bytes(data[12..16].try_into().unwrap()),
        })
    }

    /// Wrap bytes whose full [`validate`](Self::validate) already succeeded.
    /// O(1): no table walk, no payload scan. Callers must guarantee that the
    /// same bytes were validated before (the snapshot loader is the only
    /// such place; queries must not validate per request).
    pub fn from_validated(data: &'a [u8], header: Header) -> Self {
        Self {
            data,
            ngrams: header.ngrams,
            docs: header.docs,
        }
    }

    pub fn header(&self) -> Header {
        Header {
            ngrams: self.ngrams,
            docs: self.docs,
        }
    }

    pub fn open(data: &'a [u8]) -> Result<Self, TrigramError> {
        let header = Self::open_header(data)?;
        let ngrams = header.ngrams;
        let table_end = HEADER
            .checked_add(ngrams as usize * ENTRY)
            .ok_or(TrigramError::Truncated)?;
        if table_end > data.len() {
            return Err(TrigramError::Truncated);
        }
        // Cheap structural validation: each entry's start is in bounds. The
        // varint payload is bounds-checked while decoding (no O(n) work at
        // open, which happens per query).
        for i in 0..ngrams {
            let (_, count, offset) = Self::entry_at(data, i);
            let start = table_end
                .checked_add(offset as usize)
                .ok_or(TrigramError::Truncated)?;
            if start > data.len() || (count > 0 && start == data.len()) {
                return Err(TrigramError::Truncated);
            }
        }
        Ok(Self {
            data,
            ngrams,
            docs: header.docs,
        })
    }

    fn entry_at(data: &[u8], i: u32) -> (u32, u32, u64) {
        let p = HEADER + i as usize * ENTRY;
        let gram = u32::from_le_bytes(data[p..p + 4].try_into().unwrap());
        let count = u32::from_le_bytes(data[p + 4..p + 8].try_into().unwrap());
        let offset = u64::from_le_bytes(data[p + 8..p + 16].try_into().unwrap());
        (gram, count, offset)
    }

    fn entry(&self, i: u32) -> (u32, u32, u64) {
        Self::entry_at(self.data, i)
    }

    pub fn doc_count(&self) -> u32 {
        self.docs
    }

    pub fn ngram_count(&self) -> u32 {
        self.ngrams
    }

    /// Binary-search a gram in the sorted table.
    fn find(&self, gram: u32) -> Option<(u32, u64)> {
        let (mut lo, mut hi) = (0u32, self.ngrams);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (g, count, offset) = self.entry(mid);
            match g.cmp(&gram) {
                std::cmp::Ordering::Equal => return Some((count, offset)),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    /// Fully decode and verify every posting list. Call once when a snapshot
    /// is loaded: queries then reuse the same (immutable) data.
    pub fn validate(&self) -> Result<(), TrigramError> {
        let mut expected: u64 = 0;
        for i in 0..self.ngrams {
            let (_, count, offset) = self.entry(i);
            if offset != expected {
                return Err(TrigramError::Corrupt("posting offset gap"));
            }
            let (_, consumed) = self.decode(offset, count)?;
            expected += consumed as u64;
        }
        let end = HEADER + self.ngrams as usize * ENTRY + expected as usize;
        if end != self.data.len() {
            return Err(TrigramError::Corrupt("unconsumed posting bytes"));
        }
        Ok(())
    }

    fn postings_raw(&self, offset: u64, count: u32) -> Result<Vec<u32>, TrigramError> {
        Ok(self.decode(offset, count)?.0)
    }

    /// Strictly decode a posting list, returning it and the bytes consumed.
    /// Any malformation is an error: a partial prefix would silently miss
    /// search results.
    fn decode(&self, offset: u64, count: u32) -> Result<(Vec<u32>, usize), TrigramError> {
        let start = HEADER + self.ngrams as usize * ENTRY + offset as usize;
        if start > self.data.len() {
            return Err(TrigramError::Truncated);
        }
        let mut out = Vec::with_capacity(count as usize);
        let mut p = start;
        let mut prev: u32 = 0;
        for i in 0..count as usize {
            // delta+varint: first value absolute, then positive deltas.
            let mut v: u64 = 0;
            let mut shift = 0u32;
            loop {
                let b = *self.data.get(p).ok_or(TrigramError::Truncated)?;
                p += 1;
                let part = ((b & 0x7f) as u64) << shift;
                if part > u32::MAX as u64 {
                    return Err(TrigramError::Corrupt("varint overflow"));
                }
                v |= part;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
                if shift >= 35 {
                    return Err(TrigramError::Corrupt("varint too long"));
                }
            }
            let v = v as u32;
            let doc = if i == 0 {
                v
            } else {
                if v == 0 {
                    return Err(TrigramError::Corrupt("non-monotonic posting"));
                }
                prev.checked_add(v)
                    .ok_or(TrigramError::Corrupt("posting overflow"))?
            };
            out.push(doc);
            prev = doc;
        }
        Ok((out, p - start))
    }

    /// Posting list for one gram (empty if absent).
    pub fn postings(&self, gram: u32) -> Result<Vec<u32>, TrigramError> {
        match self.find(gram) {
            Some((count, offset)) => self.postings_raw(offset, count),
            None => Ok(Vec::new()),
        }
    }

    /// Intersect posting lists. An empty `grams` slice yields an empty result:
    /// callers should treat "no grams" as "scan everything" themselves.
    pub fn and_candidates(&self, grams: &[u32]) -> Result<Vec<u32>, TrigramError> {
        if grams.is_empty() {
            return Ok(Vec::new());
        }
        let mut lists: Vec<Vec<u32>> = Vec::with_capacity(grams.len());
        for &g in grams {
            match self.find(g) {
                Some((count, offset)) => lists.push(self.postings_raw(offset, count)?),
                // A mandatory gram that never occurs => no document can match.
                None => return Ok(Vec::new()),
            }
        }
        lists.sort_by_key(|l| l.len());
        let mut result = lists[0].clone();
        for l in &lists[1..] {
            result = intersect(&result, l);
            if result.is_empty() {
                break;
            }
        }
        Ok(result)
    }

    /// Union of posting lists (missing grams contribute nothing).
    pub fn or_candidates(&self, grams: &[u32]) -> Result<Vec<u32>, TrigramError> {
        let mut set = BTreeSet::new();
        for &g in grams {
            if let Some((count, offset)) = self.find(g) {
                for d in self.postings_raw(offset, count)? {
                    set.insert(d);
                }
            }
        }
        Ok(set.into_iter().collect())
    }
}

fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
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

// ---------------------------------------------------------------------------
// Regex literal extraction
// ---------------------------------------------------------------------------

/// Literal fragments a regex match is guaranteed (must) or likely (should)
/// to contain. Every fragment is at least 3 bytes, so it maps to trigrams.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RequiredLiterals {
    pub must: Vec<String>,
    pub should: Vec<String>,
}

impl RequiredLiterals {
    pub fn is_empty(&self) -> bool {
        self.must.is_empty() && self.should.is_empty()
    }
}

/// Conservatively extract literal fragments from a regex source string.
///
/// Guarantee: every string matched by the regex contains each `must` fragment.
/// `should` fragments are heuristic (used for alternation).
pub fn required_literals(pattern: &str) -> RequiredLiterals {
    let branches = split_alternatives(pattern);
    if branches.len() == 1 {
        RequiredLiterals {
            must: branch_fragments(&branches[0]),
            should: Vec::new(),
        }
    } else {
        let mut should = Vec::new();
        for b in &branches {
            if let Some(f) = branch_fragments(b).into_iter().max_by_key(|f| f.len()) {
                if !should.contains(&f) {
                    should.push(f);
                }
            }
        }
        RequiredLiterals {
            must: Vec::new(),
            should,
        }
    }
}

/// Split on top-level `|` (outside groups, classes and escapes).
fn split_alternatives(pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_class = false;
    let mut escape = false;
    for c in pattern.chars() {
        if escape {
            cur.push(c);
            escape = false;
            continue;
        }
        match c {
            '\\' => {
                cur.push(c);
                escape = true;
            }
            '[' if !in_class => {
                in_class = true;
                cur.push(c);
            }
            ']' if in_class => {
                in_class = false;
                cur.push(c);
            }
            '(' if !in_class => {
                depth += 1;
                cur.push(c);
            }
            ')' if !in_class => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            '|' if !in_class && depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Extract guaranteed literal fragments from a single (alternation-free at the
/// top level) branch.
fn branch_fragments(branch: &str) -> Vec<String> {
    let mut frags: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = branch.chars().peekable();

    fn flush(cur: &mut String, frags: &mut Vec<String>) {
        if cur.len() >= 3 {
            frags.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    }

    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(n) if is_literal_escape(n) => cur.push(n),
                // \d \w \s \b \n ... are not literal characters.
                _ => flush(&mut cur, &mut frags),
            },
            '.' => flush(&mut cur, &mut frags),
            '[' => {
                skip_class(&mut chars);
                flush(&mut cur, &mut frags);
            }
            '(' => {
                // Conservative: drop group contents entirely.
                skip_group(&mut chars);
                flush(&mut cur, &mut frags);
            }
            ')' => {}
            '^' | '$' => {}
            // Quantifiers: the preceding atom is not guaranteed to appear
            // exactly once, so cut the fragment before it.
            '?' | '*' | '+' | '{' => {
                if c == '{' {
                    for ch in chars.by_ref() {
                        if ch == '}' {
                            break;
                        }
                    }
                }
                cur.pop();
                flush(&mut cur, &mut frags);
            }
            other => cur.push(other),
        }
    }
    flush(&mut cur, &mut frags);
    frags
}

fn is_literal_escape(c: char) -> bool {
    matches!(
        c,
        '.' | '*'
            | '+'
            | '?'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '|'
            | '^'
            | '$'
            | '\\'
            | '/'
            | '-'
    )
}

fn skip_class(chars: &mut std::iter::Peekable<std::str::Chars>) {
    let mut escape = false;
    for c in chars.by_ref() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' => escape = true,
            ']' => break,
            _ => {}
        }
    }
}

fn skip_group(chars: &mut std::iter::Peekable<std::str::Chars>) {
    let mut depth = 1usize;
    let mut in_class = false;
    let mut escape = false;
    for c in chars.by_ref() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' => escape = true,
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
impl TrigramIndex<'_> {
    // Test conveniences over the fallible API.
    fn postings_t(&self, g: u32) -> Vec<u32> {
        self.postings(g).unwrap()
    }
    fn and_t(&self, g: &[u32]) -> Vec<u32> {
        self.and_candidates(g).unwrap()
    }
    fn or_t(&self, g: &[u32]) -> Vec<u32> {
        self.or_candidates(g).unwrap()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_roundtrip() {
        let mut b = IndexBuilder::new();
        b.add_doc(0, "hello world");
        b.add_doc(1, "hello there");
        b.add_doc(2, "nothing here");
        let data = b.build();

        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.and_t(&trigram_bytes("hello")), vec![0, 1]);
        assert_eq!(idx.and_t(&trigram_bytes("hello world")), vec![0]);
        assert_eq!(idx.or_t(&trigram_bytes("hello")), vec![0, 1]);
        assert!(idx.and_t(&trigram_bytes("absent")).is_empty());
        assert_eq!(idx.postings_t(trigram_bytes("hello")[0]), vec![0, 1]);
    }

    #[test]
    fn index_is_case_folded() {
        let mut b = IndexBuilder::new();
        b.add_doc(7, "Hello World");
        let data = b.build();
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.and_t(&trigram_bytes("hello")), vec![7]);
    }

    #[test]
    fn doc_id_near_u32_max_does_not_overflow() {
        // The allocator never hands out u32::MAX; the last id is MAX-1 and
        // doc_count() must stay representable.
        let mut b = IndexBuilder::new();
        b.add_doc(u32::MAX - 1, "hello world");
        let data = b.build();
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.doc_count(), u32::MAX);
        assert_eq!(idx.and_t(&trigram_bytes("hello")), vec![u32::MAX - 1]);
    }

    #[test]
    fn long_posting_list_roundtrips() {
        let mut b = IndexBuilder::new();
        for d in 0..10_000u32 {
            b.add_doc(d * 3, "common");
        }
        let data = b.build();
        let idx = TrigramIndex::open(&data).unwrap();
        let got = idx.and_t(&trigram_bytes("common"));
        assert_eq!(got.len(), 10_000);
        assert_eq!(got[0], 0);
        assert_eq!(got[9_999], 9_999 * 3);
    }

    #[test]
    fn header_only_open_matches_full_open_and_still_validates() {
        let mut b = IndexBuilder::new();
        b.add_doc(1, "hello world");
        b.add_doc(5, "hello");
        let data = b.build();

        // The header path is O(1) and reports the same counts.
        let header = TrigramIndex::open_header(&data).unwrap();
        let full = TrigramIndex::open(&data).unwrap();
        assert_eq!(full.header(), header);

        // A broken payload passes the header check but fails full validation:
        // the loader must use validate, not open_header alone.
        let cut = &data[..data.len() - 1];
        let header = TrigramIndex::open_header(cut).unwrap();
        assert!(
            TrigramIndex::open(cut)
                .and_then(|idx| idx.validate())
                .is_err(),
            "truncated payload must fail full validation"
        );

        // from_validated is the loader-only O(1) wrapper; decoding still
        // bounds-checks and never panics.
        let idx = TrigramIndex::from_validated(cut, header);
        let _ = idx.and_t(&trigram_bytes("hello"));
    }

    #[test]
    fn truncated_varint_payload_does_not_panic() {
        let mut b = IndexBuilder::new();
        b.add_doc(1, "hello world");
        b.add_doc(5, "hello");
        let data = b.build();
        // Cut inside the posting payload: either open rejects it or decoding
        // stops safely, but it must never panic.
        let cut = &data[..data.len() - 1];
        if let Ok(idx) = TrigramIndex::open(cut) {
            let _ = idx.and_t(&trigram_bytes("hello"));
        }
    }

    /// Raw index with one gram and an arbitrary posting payload.
    fn craft(gram: &str, count: u32, payload: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        let g = trigram_bytes(gram)[0];
        buf.extend_from_slice(&g.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(payload);
        buf
    }

    #[test]
    fn decoder_edge_cases() {
        // Single element.
        let data = craft("hel", 1, &[7]);
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.postings(trigram_bytes("hel")[0]).unwrap(), vec![7]);
        // Absent gram -> empty.
        assert!(idx.postings(trigram_bytes("xyz")[0]).unwrap().is_empty());
        // Delta overflow: MAX then +1 is a load error, never a prefix.
        let data = craft("hel", 2, &[0xff, 0xff, 0xff, 0xff, 0x0f, 1]);
        let idx = TrigramIndex::open(&data).unwrap();
        assert!(idx.postings(trigram_bytes("hel")[0]).is_err());
        // Non-monotonic (zero delta) is an error.
        let data = craft("hel", 2, &[5, 0]);
        let idx = TrigramIndex::open(&data).unwrap();
        assert!(idx.postings(trigram_bytes("hel")[0]).is_err());
        // Overlong varint is an error.
        let data = craft("hel", 2, &[1, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
        let idx = TrigramIndex::open(&data).unwrap();
        assert!(idx.postings(trigram_bytes("hel")[0]).is_err());
    }
    #[test]
    fn bounded_build_matches_in_memory_builder() {
        let mut b = IndexBuilder::new();
        // Non-monotonic doc order, duplicates and a near-MAX id.
        let docs = [7u32, 3, 7, 9, 0, u32::MAX - 1, 5, 5];
        for (i, d) in docs.iter().enumerate() {
            b.add_doc(*d, "hello world common");
            if i % 3 == 0 {
                b.add_doc(*d, "hello");
            }
        }
        let expected = b.clone().build();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = BuildConfig {
            run_budget_bytes: 64 * 1024,
            merge_fanin: 2,
            max_record_docs: 2,
        };
        let got = b.build_bounded(tmp.path(), &cfg).unwrap();
        assert_eq!(got, expected, "byte-identical, hence same SHA-256");
        // Temporary files are removed on success.
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn bounded_build_handles_empty_and_single_docs() {
        // No docs at all.
        let tmp = tempfile::tempdir().unwrap();
        let empty = IndexBuilder::new()
            .build_bounded(tmp.path(), &BuildConfig::default())
            .unwrap();
        assert_eq!(empty, IndexBuilder::new().build());

        // A doc with no trigrams still sets doc_count.
        let mut b = IndexBuilder::new();
        b.add_doc(42, "ab"); // shorter than a trigram
        let data = b
            .build_bounded(tmp.path(), &BuildConfig::default())
            .unwrap();
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.doc_count(), 43, "max_doc + 1 even without postings");

        // Single-element posting.
        let mut b = IndexBuilder::new();
        b.add_doc(9, "hello");
        let data = b
            .build_bounded(tmp.path(), &BuildConfig::default())
            .unwrap();
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.postings(trigram_bytes("hello")[0]).unwrap(), vec![9]);
    }

    #[test]
    fn bounded_build_rejects_unwritable_tmp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        let mut b = IndexBuilder::new();
        b.add_doc(1, "hello");
        assert!(b.build_bounded(&file, &BuildConfig::default()).is_err());
    }

    #[test]
    fn bounded_builder_spills_during_add_doc() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = BuildConfig {
            run_budget_bytes: 64 * 1024, // the minimum
            merge_fanin: 2,
            max_record_docs: 16,
        };
        let mut b = BoundedIndexBuilder::new(tmp.path().join("t"), cfg).unwrap();
        // Enough distinct content to cross the budget several times.
        for d in 0..4000u32 {
            b.add_doc(d, &format!("function_number_{d} common_token"))
                .unwrap();
            // Post-spill residency is bounded by the budget plus one file.
            assert!(
                b.resident_bytes() < 64 * 1024 + 64 * 1024,
                "resident postings must stay near the budget, got {}",
                b.resident_bytes()
            );
        }
        assert!(b.run_count() > 0, "the builder must have spilled");
        let data = b.finish().unwrap();
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.doc_count(), 4000);
        // Every doc that mentioned the common token is still found.
        let common = trigram_bytes("common_token")[0];
        let hits = idx.postings(common).unwrap();
        assert_eq!(hits.len(), 4000);
    }

    #[test]
    fn finish_to_matches_finish_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = || BuildConfig {
            run_budget_bytes: 64 * 1024,
            merge_fanin: 2,
            max_record_docs: 2,
        };
        let add = |b: &mut BoundedIndexBuilder| {
            for d in 0..2000u32 {
                b.add_doc(d, &format!("function_number_{d} common_token"))
                    .unwrap();
            }
        };
        let mut b = BoundedIndexBuilder::new(tmp.path().join("a"), cfg()).unwrap();
        add(&mut b);
        let expected = b.finish().unwrap();

        let mut b = BoundedIndexBuilder::new(tmp.path().join("b"), cfg()).unwrap();
        add(&mut b);
        let out = tmp.path().join("seg.xtg");
        let stats = b.finish_to(&out).unwrap();
        assert_eq!(stats.bytes, expected.len() as u64);
        assert!(stats.ngrams > 0);
        assert!(stats.docs > 0);
        assert_eq!(std::fs::read(&out).unwrap(), expected);
        // The written file is a fully valid segment.
        let data = std::fs::read(&out).unwrap();
        TrigramIndex::open(&data).unwrap().validate().unwrap();
    }

    #[test]
    fn layered_merge_rechunks_records() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = BuildConfig {
            run_budget_bytes: 1,
            merge_fanin: 2,
            max_record_docs: 2,
        };
        let mut b = BoundedIndexBuilder::new(tmp.path().join("t"), cfg).unwrap();
        // Four runs of five docs each: the shared trigram's union is 20 docs.
        for chunk in (0..20u32).collect::<Vec<_>>().chunks(5) {
            for d in chunk {
                b.add_doc(*d, "common_token").unwrap();
            }
            b.spill().unwrap();
        }
        let runs = b.runs.clone();
        assert!(
            runs.len() >= 4,
            "need several runs to merge, got {}",
            runs.len()
        );

        let out = tmp.path().join("merged.bin");
        merge_runs_to_run(&runs, &out, 2).unwrap();
        let data = std::fs::read(&out).unwrap();
        let mut pos = 0usize;
        let mut records = 0usize;
        let mut docs: Vec<(u32, u32)> = Vec::new();
        while pos < data.len() {
            assert!(pos + 8 <= data.len(), "truncated record header");
            let gram = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
            let count = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            pos += 8;
            assert!(
                (1..=2).contains(&count),
                "layered merge must re-chunk at max_record_docs, got {count}"
            );
            assert!(pos + count * 4 <= data.len(), "truncated record body");
            for i in 0..count {
                let d = u32::from_le_bytes(data[pos + i * 4..pos + i * 4 + 4].try_into().unwrap());
                docs.push((gram, d));
            }
            pos += count * 4;
            records += 1;
        }
        assert_eq!(pos, data.len(), "no trailing bytes");
        assert!(
            records >= 10,
            "20 docs / 2 per record => >=10 records, got {records}"
        );

        // The shared trigram still carries every doc exactly once, in order.
        let gram = docs[0].0;
        let ids: Vec<u32> = docs
            .iter()
            .filter(|(g, _)| *g == gram)
            .map(|(_, d)| *d)
            .collect();
        assert_eq!(ids, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn bounded_builder_matches_in_memory() {
        let mut oracle = IndexBuilder::new();
        // Keep the temp dir alive for the whole test.
        let tmp = tempfile::tempdir().unwrap();
        let mut b = BoundedIndexBuilder::new(
            tmp.path().join("t"),
            BuildConfig {
                run_budget_bytes: 64 * 1024,
                merge_fanin: 2,
                max_record_docs: 2,
            },
        )
        .unwrap();
        let docs = [7u32, 3, 7, 9, 0, u32::MAX - 1, 5, 5];
        for (i, d) in docs.iter().enumerate() {
            let text = if i % 3 == 0 {
                "hello world"
            } else {
                "hello world common"
            };
            oracle.add_doc(*d, text);
            b.add_doc(*d, text).unwrap();
        }
        let mine = b.finish().unwrap();
        let theirs = oracle.build();
        let mi = TrigramIndex::open(&mine).unwrap();
        let ti = TrigramIndex::open(&theirs).unwrap();
        eprintln!(
            "mine docs={} theirs docs={} mine len={} theirs len={}",
            mi.doc_count(),
            ti.doc_count(),
            mine.len(),
            theirs.len()
        );
        for g in 0u32..10_000_000 {
            let a = mi.postings(g).unwrap();
            if a.is_empty() {
                continue;
            }
            let b2 = ti.postings(g).unwrap();
            if a != b2 {
                eprintln!("gram {g}: mine={a:?} theirs={b2:?}");
            }
        }
        assert_eq!(mine, theirs);
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(
            TrigramIndex::open(b"nope"),
            Err(TrigramError::Truncated)
        ));
        let mut data = IndexBuilder::new().build();
        data[0] = b'Y';
        assert!(matches!(
            TrigramIndex::open(&data),
            Err(TrigramError::BadMagic)
        ));
    }

    #[test]
    fn literal_plain() {
        assert_eq!(required_literals("hello").must, vec!["hello"]);
    }

    #[test]
    fn literal_concat() {
        assert_eq!(required_literals("foo.*bar").must, vec!["foo", "bar"]);
    }

    #[test]
    fn literal_quantifier_is_not_guaranteed() {
        // "hel+o" can match "helo", so "helo" is not a guaranteed substring.
        assert!(required_literals("hel+o").must.is_empty());
    }

    #[test]
    fn literal_alternation_uses_should() {
        let r = required_literals("foo|bar");
        assert!(r.must.is_empty());
        assert_eq!(r.should, vec!["foo", "bar"]);
    }

    #[test]
    fn literal_group_is_dropped_but_suffix_kept() {
        assert_eq!(required_literals("(foo|bar)baz").must, vec!["baz"]);
    }

    #[test]
    fn literal_class_and_escapes() {
        assert_eq!(required_literals("[a-z]foo").must, vec!["foo"]);
        assert_eq!(required_literals(r"foo\d+bar").must, vec!["foo", "bar"]);
        assert_eq!(required_literals(r"\.config").must, vec![".config"]);
    }

    #[test]
    fn literal_short_is_empty() {
        assert!(required_literals("ab").is_empty());
        assert!(required_literals("[0-9]+").is_empty());
    }
}
