//! Content-addressed cache of per-file parse facts.
//!
//! A cache entry is valid only for the exact combination
//! `content hash + detected language + facts schema version + extractor
//! version`: the same bytes may parse differently as C or Python, and a
//! changed extraction rule invalidates old facts.
//!
//! Entries are immutable JSON files sharded by key prefix. Writers use a
//! unique temporary file and an atomic rename, so concurrent builds never
//! observe partial entries; a corrupt entry is treated as a miss.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use xref_core::Language;
use xref_parse::ParsedFile;

/// Bump when the serialized shape of `ParsedFile` changes.
pub const FACTS_SCHEMA_VERSION: u32 = 2;
/// Bump when extraction rules (queries, classification, scopes) change.
pub const EXTRACTOR_VERSION: u32 = 38;

/// Makes temporary names unique even when the system clock has coarse
/// resolution and several writers share a nanosecond.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize, Deserialize)]
struct Entry {
    key: String,
    facts: ParsedFile,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FactsStats {
    pub hits: usize,
    pub misses: usize,
}

pub struct FactsCache {
    dir: PathBuf,
}

impl FactsCache {
    pub fn new(index_root: &Path) -> Self {
        Self {
            dir: index_root.join("facts"),
        }
    }

    /// Cache key: every input that can change the parse result.
    pub fn key(lang: Language, content_hash: &str) -> String {
        format!(
            "v{FACTS_SCHEMA_VERSION}-e{EXTRACTOR_VERSION}-{}-{content_hash}",
            lang.name()
        )
    }

    fn path_for(&self, key: &str) -> PathBuf {
        // Shard by the content hash (the last key component): every key
        // starts with the same version prefix, so sharding on the head would
        // put everything in one directory.
        //
        // Note: changing this rule makes entries written under the old shard
        // layout a cache miss; they are simply re-parsed.
        let hash = key.rsplit('-').next().unwrap_or(key);
        let shard = &hash[..2.min(hash.len())];
        self.dir.join(shard).join(format!("{key}.json"))
    }

    /// Load facts for `key`; any error (missing, corrupt, mismatched) is a miss.
    pub fn get(&self, key: &str) -> Option<ParsedFile> {
        let data = fs::read(self.path_for(key)).ok()?;
        let entry: Entry = serde_json::from_slice(&data).ok()?;
        if entry.key != key {
            return None;
        }
        Some(entry.facts)
    }

    /// Store facts atomically. Concurrent writers of the same key produce the
    /// same content, and rename is atomic, so the last one wins harmlessly.
    pub fn put(&self, key: &str, facts: &ParsedFile) -> Result<()> {
        let path = self.path_for(key);
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let entry = Entry {
            key: key.to_string(),
            facts: facts.clone(),
        };
        let tmp = dir.join(format!(
            ".{key}.{}.{}.{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&tmp, serde_json::to_vec(&entry)?)?;
        fs::rename(&tmp, &path).with_context(|| format!("publish {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xref_parse::ParsedSymbol;
    use xref_parse::Pos;

    fn sample(name: &str) -> ParsedFile {
        ParsedFile {
            lang: Some(Language::C),
            symbols: vec![ParsedSymbol {
                name: name.to_string(),
                kind: xref_core::SymbolKind::Function,
                pos: Pos {
                    line: 1,
                    col: 1,
                    end_line: 1,
                    end_col: 5,
                    start_byte: 0,
                    end_byte: 4,
                },
                container: None,
                scope: vec![],
                signature: None,
                params: None,
                internal_linkage: false,
                is_local: false,
                declaration: false,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let c = FactsCache::new(dir.path());
        let k = FactsCache::key(Language::C, "abc");
        assert!(c.get(&k).is_none());
        c.put(&k, &sample("f")).unwrap();
        assert_eq!(c.get(&k).unwrap().symbols[0].name, "f");
    }

    #[test]
    fn key_depends_on_language_and_content() {
        assert_ne!(
            FactsCache::key(Language::C, "abc"),
            FactsCache::key(Language::Python, "abc")
        );
        assert_ne!(
            FactsCache::key(Language::C, "abc"),
            FactsCache::key(Language::C, "abd")
        );
    }

    #[test]
    fn corrupt_entry_is_a_miss_and_can_be_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let c = FactsCache::new(dir.path());
        let k = FactsCache::key(Language::C, "abc");
        c.put(&k, &sample("f")).unwrap();
        fs::write(c.path_for(&k), b"{not json").unwrap();
        assert!(c.get(&k).is_none());
        c.put(&k, &sample("g")).unwrap();
        assert_eq!(c.get(&k).unwrap().symbols[0].name, "g");
    }

    #[test]
    fn mismatched_key_in_entry_is_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let c = FactsCache::new(dir.path());
        let k = FactsCache::key(Language::C, "abc");
        c.put(&k, &sample("f")).unwrap();
        // Copy the entry to another key's path: the embedded key no longer
        // matches, so it must be treated as a miss.
        let other = FactsCache::key(Language::C, "xyz");
        let other_path = c.path_for(&other);
        std::fs::create_dir_all(other_path.parent().unwrap()).unwrap();
        std::fs::copy(c.path_for(&k), &other_path).unwrap();
        assert!(c.get(&other).is_none());
    }

    #[test]
    fn extractor_version_change_invalidates_old_entries() {
        // Scope extraction changed: old facts must never satisfy a new key.
        let old_key = format!("v{FACTS_SCHEMA_VERSION}-e{}-c-abc", EXTRACTOR_VERSION - 1);
        let new_key = FactsCache::key(Language::C, "abc");
        assert_ne!(new_key, old_key);
        assert!(new_key.starts_with(&format!("v{FACTS_SCHEMA_VERSION}-e{EXTRACTOR_VERSION}-")));

        let dir = tempfile::tempdir().unwrap();
        let c = FactsCache::new(dir.path());
        c.put(&old_key, &sample("stale")).unwrap();
        assert!(
            c.get(&new_key).is_none(),
            "old extractor facts must be a miss for the new scope semantics"
        );
        // The stale entry is still readable under its own key (not deleted,
        // just unreachable from the new key).
        assert_eq!(c.get(&old_key).unwrap().symbols[0].name, "stale");
    }

    #[test]
    fn grammar_flavor_changes_facts_key() {
        assert_ne!(
            FactsCache::key(Language::TypeScript, "abc"),
            FactsCache::key(Language::Tsx, "abc"),
            ".ts and .tsx must never share facts"
        );
    }

    #[test]
    fn later_writes_replace_earlier_ones() {
        // Different facts under the same key: last writer wins by design.
        let dir = tempfile::tempdir().unwrap();
        let c = FactsCache::new(dir.path());
        let k = FactsCache::key(Language::C, "abc");
        c.put(&k, &sample("first")).unwrap();
        c.put(&k, &sample("second")).unwrap();
        assert_eq!(c.get(&k).unwrap().symbols[0].name, "second");
    }

    #[test]
    fn concurrent_writers_leave_exactly_the_same_facts() {
        let dir = tempfile::tempdir().unwrap();
        let c = std::sync::Arc::new(FactsCache::new(dir.path()));
        let k = FactsCache::key(Language::C, "abc");
        // Same key means same facts: every writer writes the identical value.
        let expected = sample("same");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let c = std::sync::Arc::clone(&c);
                let k = k.clone();
                let expected = expected.clone();
                std::thread::spawn(move || {
                    c.put(&k, &expected).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let got = c
            .get(&k)
            .expect("entry must be valid after concurrent writes");
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(&expected).unwrap(),
            "concurrent writers of one key must yield exactly the same facts"
        );
        // No temporary files are left behind.
        let leftovers = walkdir::WalkDir::new(dir.path())
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }
}
