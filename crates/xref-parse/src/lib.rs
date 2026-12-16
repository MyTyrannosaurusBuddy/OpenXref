//! xref-parse: tree-sitter based extraction of symbols, references and
//! include/import edges.

pub mod capabilities;
pub mod langs;
pub mod mig;
pub mod parsed;
pub mod ts;

pub use capabilities::{language_capabilities, LanguageCapability};
pub use parsed::{Include, ParsedFile, ParsedRef, ParsedSymbol, Pos};
pub use ts::parse_file;
