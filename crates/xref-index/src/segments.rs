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
