//! Query execution: trigram candidates → file filters → regex verification.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use memmap2::Mmap;
use regex::{Regex, RegexBuilder};
use xref_search::{
    query::{Pattern, Query},
    required_literals,
    trigram::{trigram_bytes, TrigramIndex},
};

use crate::store::{FileMeta, Store};

/// Hard cap on matches considered per file (protects against pathological regexes).
const PER_FILE_MATCH_CAP: usize = 500;

pub struct Searcher {
    root: PathBuf,
    store: Store,
    segments: Vec<Mmap>,
    files: HashMap<i64, FileMeta>,
    generation: String,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub line: u32,
    /// 1-based byte column in the line.
    pub col: u32,
    pub text: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    pub files_matched: usize,
    pub candidate_files: usize,
    pub scanned_files: usize,
    pub truncated: bool,
    /// True when no trigram constraint was available and every file was scanned.
    pub full_scan: bool,
    /// True when the query could not be fully evaluated (e.g. unsupported regex).
    pub degraded: bool,
}

impl Searcher {
    pub fn open(root: &Path, index_dir: &Path) -> Result<Self> {
        let current = fs::read_to_string(index_dir.join("CURRENT"))
            .context("read CURRENT (is the index built?)")?;
        let gen_dir = index_dir.join("generations").join(current.trim());
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(gen_dir.join("manifest.json"))?)?;
        let mut segments = Vec::new();
        if let Some(arr) = manifest["segments"].as_array() {
            for s in arr {
                let name = s["name"].as_str().context("segment name")?;
                let f = fs::File::open(gen_dir.join(name))?;
                segments.push(unsafe { Mmap::map(&f)? });
            }
        }
        let store = Store::open(&gen_dir.join("index.sqlite"))?;
        let files = store
            .all_files()?
            .into_iter()
            .map(|f| (f.id, f))
            .collect();
        Ok(Self {
            root: root.to_path_buf(),
            store,
            segments,
            files,
            generation: current.trim().to_string(),
        })
    }

    pub fn generation(&self) -> &str {
        &self.generation
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Execute a query, returning up to `limit` hits.
    pub fn search(&self, q: &Query, limit: usize) -> Result<SearchOutcome> {
        // 1. Compile patterns.
        let mut compiled: Vec<(Regex, Pattern)> = Vec::new();
        let mut degraded = false;
        for p in q.patterns() {
            let expr = match p {
                Pattern::Substring(s) | Pattern::Phrase(s) => regex::escape(s),
                Pattern::Regex(r) => r.clone(),
            };
            let re = RegexBuilder::new(&expr)
                .case_insensitive(!q.case_sensitive)
                .multi_line(true)
                .size_limit(10 * 1024 * 1024)
                .build();
            match re {
                Ok(re) => compiled.push((re, p.clone())),
                Err(_) => {
                    // Unsupported regex dialect: fall back to a literal search
                    // and flag the result as degraded.
                    degraded = true;
                    if let Ok(re) = RegexBuilder::new(&regex::escape(p.text()))
                        .case_insensitive(!q.case_sensitive)
                        .multi_line(true)
                        .build()
                    {
                        compiled.push((re, Pattern::Substring(p.text().to_string())));
                    }
                }
            }
        }

        // 2. Collect guaranteed / heuristic literals for the trigram prefilter.
        let mut must_lits: Vec<String> = Vec::new();
        let mut should_lits: Vec<String> = Vec::new();
        for p in q.patterns() {
            match p {
                Pattern::Substring(s) | Pattern::Phrase(s) => must_lits.push(s.clone()),
                Pattern::Regex(r) => {
                    let req = required_literals(r);
                    must_lits.extend(req.must);
                    should_lits.extend(req.should);
                }
            }
        }
        // Case folding is only guaranteed for ASCII; non-ASCII queries fall
        // back to a full scan rather than risking false negatives.
        if must_lits
            .iter()
            .chain(&should_lits)
            .any(|l| !l.is_ascii())
        {
            must_lits.clear();
            should_lits.clear();
        }

        // 3. Candidate file ids from all segments (union: a file lives in one segment).
        let use_index = !must_lits.is_empty() || !should_lits.is_empty();
        let mut candidate: Option<HashSet<u32>> = None;
        if use_index {
            let mut set: HashSet<u32> = HashSet::new();
            for mmap in &self.segments {
                let idx = TrigramIndex::open(&mmap[..])?;
                if !must_lits.is_empty() {
                    let mut grams: Vec<u32> = Vec::new();
                    for l in &must_lits {
                        grams.extend(trigram_bytes(&l.to_ascii_lowercase()));
                    }
                    set.extend(idx.and_candidates(&grams));
                } else {
                    for l in &should_lits {
                        let grams = trigram_bytes(&l.to_ascii_lowercase());
                        set.extend(idx.and_candidates(&grams));
                    }
                }
            }
            candidate = Some(set);
        }
        let full_scan = candidate.is_none();
        let candidate_files = candidate.as_ref().map(|s| s.len()).unwrap_or(self.files.len());

        // 4. File-level filters.
        let file_res: Vec<Regex> = q.file_filters().map(compile_filter).collect();
        let neg_res: Vec<Regex> = q.neg_paths().map(compile_filter).collect();
        let langs: Vec<String> = q.langs().map(|s| s.to_lowercase()).collect();

        let mut ids: Vec<i64> = match candidate {
            Some(set) => set.into_iter().map(|d| d as i64).collect(),
            None => self.files.keys().copied().collect(),
        };
        ids.sort_unstable();

        // 5. Verify candidates by reading file contents.
        let mut hits: Vec<SearchHit> = Vec::new();
        let mut files_matched: HashSet<i64> = HashSet::new();
        let mut scanned = 0usize;
        let mut truncated = false;
        let mut seen: HashSet<(String, u32, u32)> = HashSet::new();

        'files: for id in ids {
            let Some(meta) = self.files.get(&id) else {
                continue;
            };
            if !file_res.is_empty() && !file_res.iter().all(|re| re.is_match(&meta.path)) {
                continue;
            }
            if !langs.is_empty() && !langs.contains(&meta.lang.to_lowercase()) {
                continue;
            }
            if neg_res.iter().any(|re| re.is_match(&meta.path)) {
                continue;
            }
            scanned += 1;
            let Ok(bytes) = fs::read(self.abspath(&meta.path)) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let line_starts = line_starts(&bytes);

            for (re, _p) in &compiled {
                for m in re.find_iter(&text).take(PER_FILE_MATCH_CAP) {
                    let start = m.start();
                    let line_idx = match line_starts.binary_search(&start) {
                        Ok(i) => i,
                        Err(i) => i.saturating_sub(1),
                    };
                    let line_no = line_idx as u32 + 1;
                    let line_start = line_starts[line_idx];
                    let line_end = line_starts
                        .get(line_idx + 1)
                        .copied()
                        .unwrap_or(text.len());
                    let line_text = text[line_start..line_end].trim_end_matches(['\n', '\r']);
                    let col = (start - line_start) as u32 + 1;
                    if !seen.insert((meta.path.clone(), line_no, col)) {
                        continue;
                    }
                    hits.push(SearchHit {
                        path: meta.path.clone(),
                        line: line_no,
                        col,
                        text: snippet(line_text, start - line_start, 200),
                        kind: "match".to_string(),
                    });
                    files_matched.insert(id);
                    if hits.len() >= limit {
                        truncated = true;
                        break 'files;
                    }
                }
            }
        }

        // Group deterministically: path, then line.
        hits.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)).then(a.col.cmp(&b.col)));

        Ok(SearchOutcome {
            hits,
            files_matched: files_matched.len(),
            candidate_files,
            scanned_files: scanned,
            truncated,
            full_scan,
            degraded,
        })
    }

    /// File contents, path-checked against the index root.
    pub fn read_file(&self, rel: &str) -> Result<Vec<u8>> {
        let full = self.checked_path(rel)?;
        Ok(fs::read(full)?)
    }

    /// Directory listing derived from the file table.
    pub fn tree(&self, prefix: &str, depth: usize) -> Vec<TreeEntry> {
        let mut out: Vec<TreeEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let prefix = prefix.trim_matches('/');
        for meta in self.files.values() {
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
                        lang: if is_dir { None } else { Some(meta.lang.clone()) },
                    });
                }
            }
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.path.cmp(&b.path)));
        out
    }

    fn abspath(&self, rel: &str) -> PathBuf {
        self.root
            .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
    }

    fn checked_path(&self, rel: &str) -> Result<PathBuf> {
        let clean = xref_core::path::clean_rel_path(rel)
            .with_context(|| format!("invalid path: {rel}"))?;
        let full = self
            .root
            .join(clean.replace('/', std::path::MAIN_SEPARATOR_STR));
        let canon = full.canonicalize().context("path does not exist")?;
        let root_canon = self.root.canonicalize()?;
        if !canon.starts_with(&root_canon) {
            anyhow::bail!("path escapes index root");
        }
        Ok(canon)
    }
}

#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: String,
    pub is_dir: bool,
    pub lang: Option<String>,
}

fn line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut v = vec![0usize];
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

fn compile_filter(s: &str) -> Regex {
    RegexBuilder::new(s)
        .case_insensitive(true)
        .build()
        .unwrap_or_else(|_| Regex::new(&regex::escape(s)).expect("escaped literal is valid"))
}

/// Center a one-line snippet around `col` (byte offset in line).
fn snippet(line: &str, col: usize, max: usize) -> String {
    let line = line.trim_end();
    if line.len() <= max {
        return line.to_string();
    }
    let start = col.saturating_sub(max / 2);
    // Snap to char boundaries.
    let mut start = start.min(line.len().saturating_sub(1));
    while start > 0 && !line.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + max).min(line.len());
    while end < line.len() && !line.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&line[start..end]);
    if end < line.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_centers_and_truncates() {
        let line = "a".repeat(300);
        let s = snippet(&line, 150, 100);
        assert!(s.starts_with('…'));
        assert!(s.ends_with('…'));
        assert!(s.chars().count() <= 102);
    }

    #[test]
    fn line_starts_are_correct() {
        let ls = line_starts(b"ab\ncd\n");
        assert_eq!(ls, vec![0, 3, 6]);
    }

    #[test]
    fn filter_falls_back_to_literal() {
        let re = compile_filter("a(b");
        assert!(re.is_match("xxa(bxx"));
    }
}
