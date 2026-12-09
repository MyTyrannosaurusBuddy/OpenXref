//! xref-core: shared data model, language detection and path utilities.

pub mod language;
pub mod model;
pub mod path;

pub use language::Language;
pub use model::{Edge, EdgeKind, FileRecord, RefKind, Reference, Symbol, SymbolKind};
pub use path::normalize_path;
