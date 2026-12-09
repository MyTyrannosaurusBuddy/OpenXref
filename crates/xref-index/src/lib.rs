//! xref-index: indexing pipeline, storage and search over an indexed tree.

pub mod pipeline;
pub mod resolver;
pub mod search;
pub mod store;

pub use pipeline::{build_index, IndexOptions, IndexReport};
pub use search::{SearchHit, SearchOutcome, Searcher};
pub use store::Store;
