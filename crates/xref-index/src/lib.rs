//! xref-index: indexing pipeline, storage and search over an indexed tree.

pub mod docids;
pub mod facts;
pub mod pipeline;
pub mod repo;
pub mod resolver;
pub mod search;
pub mod segments;
pub mod store;

pub use pipeline::{build_index, IndexOptions, IndexReport};
pub use search::{
    byte_to_utf16_position, utf16_to_byte_col, QueryError, SearchHit, SearchOutcome, Searcher,
};
pub use store::Store;
