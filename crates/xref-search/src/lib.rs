//! xref-search: query language and trigram text index.

pub mod candidate;
pub mod query;
pub mod trigram;

pub use candidate::Constraint;
pub use query::{parse_query, Pattern, Query, QueryTerm};
pub use trigram::{required_literals, IndexBuilder, TrigramIndex};
