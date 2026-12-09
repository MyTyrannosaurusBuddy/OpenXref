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
const VERSION: u32 = 1;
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
#[derive(Default)]
pub struct IndexBuilder {
    postings: HashMap<u32, Vec<u32>>,
    max_doc: u32,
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
    }

    pub fn doc_count(&self) -> u32 {
        if self.postings.is_empty() {
            0
        } else {
            self.max_doc + 1
        }
    }

    /// Serialize the index.
    pub fn build(self) -> Vec<u8> {
        let mut grams: Vec<(u32, Vec<u32>)> = self.postings.into_iter().collect();
        grams.sort_by_key(|(g, _)| *g);
        for (_, p) in &mut grams {
            p.sort_unstable();
            p.dedup();
        }
        let n = grams.len() as u32;
        let docs = if grams.is_empty() {
            0
        } else {
            self.max_doc + 1
        };
        let total: usize = grams.iter().map(|(_, p)| p.len()).sum();

        let mut buf = Vec::with_capacity(HEADER + grams.len() * ENTRY + total * 4);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        buf.extend_from_slice(&docs.to_le_bytes());

        let mut offset: u64 = 0;
        for (g, p) in &grams {
            buf.extend_from_slice(&g.to_le_bytes());
            buf.extend_from_slice(&(p.len() as u32).to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            offset += (p.len() * 4) as u64;
        }
        for (_, p) in &grams {
            for d in p {
                buf.extend_from_slice(&d.to_le_bytes());
            }
        }
        buf
    }
}

/// Read-only view over a serialized trigram index.
pub struct TrigramIndex<'a> {
    data: &'a [u8],
    ngrams: u32,
    docs: u32,
}

impl<'a> TrigramIndex<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self, TrigramError> {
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
        let ngrams = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let docs = u32::from_le_bytes(data[12..16].try_into().unwrap());
        let table_end = HEADER
            .checked_add(ngrams as usize * ENTRY)
            .ok_or(TrigramError::Truncated)?;
        if table_end > data.len() {
            return Err(TrigramError::Truncated);
        }
        // Validate every entry's posting range.
        for i in 0..ngrams {
            let (_, count, offset) = Self::entry_at(data, i);
            let start = table_end
                .checked_add(offset as usize)
                .ok_or(TrigramError::Truncated)?;
            let end = start
                .checked_add(count as usize * 4)
                .ok_or(TrigramError::Truncated)?;
            if end > data.len() {
                return Err(TrigramError::Truncated);
            }
        }
        Ok(Self { data, ngrams, docs })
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

    fn postings_raw(&self, offset: u64, count: u32) -> Vec<u32> {
        let start = HEADER + self.ngrams as usize * ENTRY + offset as usize;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let p = start + i * 4;
            out.push(u32::from_le_bytes(self.data[p..p + 4].try_into().unwrap()));
        }
        out
    }

    /// Posting list for one gram (empty if absent).
    pub fn postings(&self, gram: u32) -> Vec<u32> {
        match self.find(gram) {
            Some((count, offset)) => self.postings_raw(offset, count),
            None => Vec::new(),
        }
    }

    /// Intersect posting lists. An empty `grams` slice yields an empty result:
    /// callers should treat "no grams" as "scan everything" themselves.
    pub fn and_candidates(&self, grams: &[u32]) -> Vec<u32> {
        if grams.is_empty() {
            return Vec::new();
        }
        let mut lists: Vec<Vec<u32>> = Vec::with_capacity(grams.len());
        for &g in grams {
            match self.find(g) {
                Some((count, offset)) => lists.push(self.postings_raw(offset, count)),
                // A mandatory gram that never occurs => no document can match.
                None => return Vec::new(),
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
        result
    }

    /// Union of posting lists (missing grams contribute nothing).
    pub fn or_candidates(&self, grams: &[u32]) -> Vec<u32> {
        let mut set = BTreeSet::new();
        for &g in grams {
            if let Some((count, offset)) = self.find(g) {
                for d in self.postings_raw(offset, count) {
                    set.insert(d);
                }
            }
        }
        set.into_iter().collect()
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
        assert_eq!(idx.and_candidates(&trigram_bytes("hello")), vec![0, 1]);
        assert_eq!(idx.and_candidates(&trigram_bytes("hello world")), vec![0]);
        assert_eq!(idx.or_candidates(&trigram_bytes("hello")), vec![0, 1]);
        assert!(idx.and_candidates(&trigram_bytes("absent")).is_empty());
        assert_eq!(idx.postings(trigram_bytes("hello")[0]), vec![0, 1]);
    }

    #[test]
    fn index_is_case_folded() {
        let mut b = IndexBuilder::new();
        b.add_doc(7, "Hello World");
        let data = b.build();
        let idx = TrigramIndex::open(&data).unwrap();
        assert_eq!(idx.and_candidates(&trigram_bytes("hello")), vec![7]);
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
        assert_eq!(
            idx.and_candidates(&trigram_bytes("hello")),
            vec![u32::MAX - 1]
        );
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
