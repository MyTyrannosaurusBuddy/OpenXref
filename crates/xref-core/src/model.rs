//! Core records stored in the index.

use serde::{Deserialize, Serialize};

/// A file tracked by the index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: i64,
    /// Path relative to the index root, using '/' separators.
    pub path: String,
    /// AOSP-style sub-repository name, if the tree is a repo checkout.
    pub repo: Option<String>,
    pub lang: String,
    pub size: u64,
    pub mtime: i64,
    /// Content hash (blake3 hex).
    pub hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Union,
    Interface,
    Enum,
    Trait,
    Field,
    Variable,
    Macro,
    Namespace,
    TypeAlias,
    Module,
    Constructor,
    Other,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Union => "union",
            SymbolKind::Interface => "interface",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Field => "field",
            SymbolKind::Variable => "variable",
            SymbolKind::Macro => "macro",
            SymbolKind::Namespace => "namespace",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Module => "module",
            SymbolKind::Constructor => "constructor",
            SymbolKind::Other => "other",
        }
    }
}

/// A symbol definition (one row per declaration site).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Symbol {
    pub id: i64,
    /// Language-agnostic unique symbol identifier.
    pub usr: String,
    pub name: String,
    pub kind: SymbolKind,
    pub file_id: i64,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    /// Enclosing symbol (class / namespace / function), if any.
    pub container: Option<String>,
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Reference,
    Call,
    Extends,
    Implements,
    Include,
    Import,
    Instantiation,
    Write,
    Type,
}

impl RefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RefKind::Reference => "reference",
            RefKind::Call => "call",
            RefKind::Extends => "extends",
            RefKind::Implements => "implements",
            RefKind::Include => "include",
            RefKind::Import => "import",
            RefKind::Instantiation => "instantiation",
            RefKind::Write => "write",
            RefKind::Type => "type",
        }
    }
}

/// A reference site: an identifier occurrence that may resolve to a symbol.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    pub id: i64,
    pub file_id: i64,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub name: String,
    pub kind: RefKind,
    /// Resolved target, if name resolution linked it.
    pub symbol_id: Option<i64>,
}

/// A semantic edge between two symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Extends,
    Implements,
    Calls,
    Overrides,
    Defines,
    Instantiates,
}

impl EdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Extends => "extends",
            EdgeKind::Implements => "implements",
            EdgeKind::Calls => "calls",
            EdgeKind::Overrides => "overrides",
            EdgeKind::Defines => "defines",
            EdgeKind::Instantiates => "instantiates",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub src: i64,
    pub dst: i64,
    pub kind: EdgeKind,
}
