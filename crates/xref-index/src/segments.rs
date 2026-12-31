//! Generation state for multi-segment trigram indexes.
//!
//! Each segment has a monotonically increasing sequence number. A document's
//! postings from older segments are hidden once a newer generation replaced
//! or deleted it:
//!
//! - `replaced_below_seq = B`: postings with `seq < B` are stale; `seq >= B`
//!   (including the newest delta) are current.
//! - `deleted`: every posting is stale, until the document is re-added and
//!   its state is replaced.
//!
//! Compaction preserves the meaning: one base segment with a high seq and no
//! document states is equivalent to the un-compacted history.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentMeta {
    pub name: String,
    pub seq: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocState {
    pub doc_id: u32,
    pub replaced_below_seq: u32,
    pub deleted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GenerationIndex {
    pub segments: Vec<SegmentMeta>,
    pub doc_states: HashMap<u32, DocState>,
}

/// Number of segments above which the next build should compact.
pub const MAX_SEGMENTS: usize = 8;

/// A manifest path component (generation id, segment name, pack file) must be
/// a single safe relative component: no separators, drive letters or `..`.
pub fn is_safe_component(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains(':')
        && !s.contains('\0')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentRef {
    pub name: String,
    pub seq: u32,
    pub generation: String,
}

/// Validate and read segment references from a manifest.
pub fn segment_refs(
    manifest: &serde_json::Value,
    current: &str,
) -> anyhow::Result<Vec<SegmentRef>> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Missing/null is the legacy path (single implicit segment); any other
    // non-array type is a corrupt manifest.
    let arr = match manifest.get("segments") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => Some(
            v.as_array()
                .ok_or_else(|| anyhow::anyhow!("manifest 'segments' must be an array"))?,
        ),
    };
    if let Some(arr) = arr {
        for s in arr {
            let name = s["name"].as_str().unwrap_or_default();
            anyhow::ensure!(is_safe_component(name), "unsafe segment name {name:?}");
            let generation = s["generation"].as_str().unwrap_or(current);
            anyhow::ensure!(
                is_safe_component(generation),
                "unsafe segment generation {generation:?}"
            );
            // Legacy segments have no seq (implicit 0); a present field must
            // be a non-negative integer.
            let raw_seq = match s.get("seq") {
                None => 0,
                Some(v) => v.as_u64().ok_or_else(|| {
                    anyhow::anyhow!("segment seq must be a non-negative integer, got {v}")
                })?,
            };
            let seq = u32::try_from(raw_seq)
                .map_err(|_| anyhow::anyhow!("segment seq out of range: {raw_seq}"))?;
            anyhow::ensure!(seen.insert(seq), "duplicate segment seq {seq}");
            out.push(SegmentRef {
                name: name.to_string(),
                seq,
                generation: generation.to_string(),
            });
        }
    }
    Ok(out)
}

/// Validate and read per-document generation states.
pub fn doc_states(manifest: &serde_json::Value) -> anyhow::Result<HashMap<u32, DocState>> {
    let mut out = HashMap::new();
    let arr = match manifest.get("doc_states") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => Some(
            v.as_array()
                .ok_or_else(|| anyhow::anyhow!("manifest 'doc_states' must be an array"))?,
        ),
    };
    if let Some(arr) = arr {
        for st in arr {
            let ds: DocState = serde_json::from_value(st.clone())?;
            anyhow::ensure!(
                out.insert(ds.doc_id, ds.clone()).is_none(),
                "duplicate doc state for {}",
                ds.doc_id
            );
        }
    }
    Ok(out)
}

impl GenerationIndex {
    /// Whether a posting for `doc_id` read from a segment with `segment_seq`
    /// is current.
    pub fn posting_is_current(&self, doc_id: u32, segment_seq: u32) -> bool {
        match self.doc_states.get(&doc_id) {
            None => true,
            Some(st) if st.deleted => false,
            Some(st) => segment_seq >= st.replaced_below_seq,
        }
    }

    pub fn next_seq(&self) -> u32 {
        self.segments
            .iter()
            .map(|s| s.seq)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0)
    }

    pub fn needs_compaction(&self) -> bool {
        self.segments.len() > MAX_SEGMENTS
    }

    /// Record that `doc_id` now has content in `seq` (replacing older ones).
    pub fn mark_replaced(&mut self, doc_id: u32, seq: u32) {
        self.doc_states.insert(
            doc_id,
            DocState {
                doc_id,
                replaced_below_seq: seq,
                deleted: false,
            },
        );
    }

    /// Record that `doc_id` was removed at `seq`.
    pub fn mark_deleted(&mut self, doc_id: u32, seq: u32) {
        self.doc_states.insert(
            doc_id,
            DocState {
                doc_id,
                replaced_below_seq: seq,
                deleted: true,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(b: u32, deleted: bool) -> DocState {
        DocState {
            doc_id: 7,
            replaced_below_seq: b,
            deleted,
        }
    }

    #[test]
    fn replaced_below_seq_boundaries() {
        // Parameterized over the boundary: below is stale, equal and above
        // are current (the newest delta must stay valid).
        for (seq, want) in [(4u32, false), (5, true), (6, true)] {
            let mut g = GenerationIndex::default();
            g.doc_states.insert(7, state(5, false));
            assert_eq!(
                g.posting_is_current(7, seq),
                want,
                "seq={seq} with replaced_below_seq=5"
            );
        }
        // A document without state is always current.
        assert!(GenerationIndex::default().posting_is_current(8, 0));
    }

    #[test]
    fn deleted_hides_everything_until_readded() {
        let mut g = GenerationIndex::default();
        g.doc_states.insert(7, state(5, true));
        assert!(!g.posting_is_current(7, 4));
        assert!(!g.posting_is_current(7, 5));
        // Re-adding replaces the state.
        g.mark_replaced(7, 9);
        assert!(!g.posting_is_current(7, 8));
        assert!(g.posting_is_current(7, 9));
    }

    #[test]
    fn empty_or_short_files_still_get_replacement_state() {
        // An empty file has no trigrams, but a replacement state must still
        // be recorded so older postings for the same doc are hidden.
        let mut g = GenerationIndex::default();
        g.segments.push(SegmentMeta {
            name: "seg-0".into(),
            seq: 0,
        });
        g.mark_replaced(42, 3);
        assert!(
            !g.posting_is_current(42, 0),
            "old postings hidden even when the new content has none"
        );
        assert!(g.posting_is_current(42, 3));
    }

    #[test]
    fn path_components_are_validated() {
        for ok in ["gen-1", "seg-0.xtg", "content.bin", "a_b-c.d"] {
            assert!(is_safe_component(ok), "{ok}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "C:\\x", "a:b", "x\0y"] {
            assert!(!is_safe_component(bad), "{bad}");
        }
    }

    #[test]
    fn manifest_segment_and_state_validation() {
        let m = serde_json::json!({
            "segments": [
                { "name": "seg-0.xtg", "seq": 0, "generation": "gen-1" },
                { "name": "seg-1.xtg", "seq": 1 }
            ],
            "doc_states": [{ "doc_id": 3, "replaced_below_seq": 1, "deleted": false }]
        });
        let refs = segment_refs(&m, "gen-2").unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[1].generation, "gen-2");
        assert_eq!(doc_states(&m).unwrap().len(), 1);

        // Duplicate seq.
        let dup = serde_json::json!({ "segments": [
            { "name": "a", "seq": 1 }, { "name": "b", "seq": 1 } ] });
        assert!(segment_refs(&dup, "g").is_err());
        // Escaping names.
        let esc = serde_json::json!({ "segments": [
            { "name": "../a", "seq": 0 } ] });
        assert!(segment_refs(&esc, "g").is_err());
        // Duplicate doc states.
        let dup_state = serde_json::json!({ "doc_states": [
            { "doc_id": 1, "replaced_below_seq": 0, "deleted": false },
            { "doc_id": 1, "replaced_below_seq": 2, "deleted": true } ] });
        assert!(doc_states(&dup_state).is_err());
    }

    #[test]
    fn manifest_type_errors_are_rejected() {
        // A present seq must be a non-negative integer.
        for bad in [
            serde_json::json!({"segments":[{"name":"a","seq":"x"}]}),
            serde_json::json!({"segments":[{"name":"a","seq":-1}]}),
            serde_json::json!({"segments":[{"name":"a","seq":1.5}]}),
            serde_json::json!({"segments":[{"name":"a","seq":null}]}),
        ] {
            assert!(segment_refs(&bad, "g").is_err(), "seq: {bad}");
        }
        // Non-array containers.
        assert!(segment_refs(&serde_json::json!({"segments":{}}), "g").is_err());
        assert!(doc_states(&serde_json::json!({"doc_states":"x"})).is_err());

        // Legacy compatibility: missing fields are still accepted.
        let legacy = serde_json::json!({"segments":[{"name":"a"}]});
        assert_eq!(segment_refs(&legacy, "g").unwrap()[0].seq, 0);
        assert!(doc_states(&serde_json::json!({})).unwrap().is_empty());
        assert!(segment_refs(&serde_json::json!({"segments":null}), "g")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn compaction_preserves_meaning() {
        let mut g = GenerationIndex::default();
        g.segments.push(SegmentMeta {
            name: "seg-0".into(),
            seq: 0,
        });
        g.doc_states.insert(7, state(5, false));
        assert!(!g.posting_is_current(7, 0));

        // Compaction: one base segment with a high seq, no doc states.
        let compacted = GenerationIndex {
            segments: vec![SegmentMeta {
                name: "seg-base".into(),
                seq: 100,
            }],
            doc_states: HashMap::new(),
        };
        assert!(compacted.posting_is_current(7, 100));
    }

    #[test]
    fn next_seq_and_compaction_threshold() {
        let mut g = GenerationIndex::default();
        assert_eq!(g.next_seq(), 0);
        for i in 0..MAX_SEGMENTS as u32 {
            g.segments.push(SegmentMeta {
                name: format!("seg-{i}"),
                seq: i,
            });
        }
        assert_eq!(g.next_seq(), MAX_SEGMENTS as u32);
        assert!(!g.needs_compaction());
        g.segments.push(SegmentMeta {
            name: "seg-extra".into(),
            seq: MAX_SEGMENTS as u32,
        });
        assert!(g.needs_compaction());
    }
}
