//! Language-agnostic parse output.

use xref_core::{Language, RefKind, SymbolKind};

use serde::{Deserialize, Serialize};

/// 1-based line, 1-based byte column. Byte offsets are the stored truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start_byte: u32,
    pub end_byte: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub pos: Pos,
    /// Nearest enclosing named scope (class / namespace / function).
    pub container: Option<String>,
    /// Full enclosing scope path, outermost first.
    pub scope: Vec<String>,
    pub signature: Option<String>,
    /// Normalized parameter list (methods/functions), when available.
    pub params: Option<String>,
    /// C/C++ `static` (internal linkage) symbol.
    pub internal_linkage: bool,
    /// Nearest enclosing scope is a function/method (local symbol).
    pub is_local: bool,
    /// This location is a declaration without a body.
    pub declaration: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedRef {
    pub name: String,
    pub kind: RefKind,
    pub pos: Pos,
    pub scope: Vec<String>,
    /// Unambiguous encoding (length-prefixed segments) of the enclosing
    /// scope path, e.g. `5:Widget3:draw`.
    pub enclosing_key: Option<String>,
    /// A construct we cannot resolve yet (e.g. dynamic member access).
    /// Recorded as `unsupported`, never guessed.
    pub unsupported: bool,
}

/// Encode a scope path without assuming names lack separators.
pub fn encode_scope(segs: &[String]) -> String {
    let mut out = String::new();
    for s in segs {
        out.push_str(&s.len().to_string());
        out.push(':');
        out.push_str(s);
    }
    out
}

/// Decode a path produced by [`encode_scope`].
///
/// Returns `None` for malformed input, including a length that splits a
/// UTF-8 character (never panics on corrupt index data).
pub fn decode_scope(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let (len, tail) = rest.split_once(':')?;
        let len: usize = len.parse().ok()?;
        let seg = tail.get(..len)?;
        rest = tail.get(len..)?;
        out.push(seg.to_string());
    }
    Some(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Include {
    pub kind: RefKind,
    /// Header path (`stdio.h`) or import target (`java.util.List`).
    pub target: String,
    /// True for `#include "x"`, false for `#include <x>`.
    pub quoted: bool,
    /// Location of the include/import declaration.
    pub pos: Pos,
    /// 1-based location of the target text itself, used for exact decorations.
    pub target_line: u32,
    pub target_col: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParsedFile {
    pub lang: Option<Language>,
    pub symbols: Vec<ParsedSymbol>,
    pub refs: Vec<ParsedRef>,
    pub includes: Vec<Include>,
    /// 1 if the tree contains syntax errors.
    pub errors: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_encoding_roundtrips_unicode() {
        let segs = vec!["Widget".to_string(), "名字".to_string(), "draw".to_string()];
        assert_eq!(decode_scope(&encode_scope(&segs)), Some(segs));
    }

    #[test]
    fn decode_scope_rejects_malformed_input() {
        assert_eq!(decode_scope("3:ab"), None); // shorter than the length
        assert_eq!(decode_scope("x:abc"), None); // non-numeric length
        assert_eq!(decode_scope("5:abc"), None); // longer than the tail
                                                 // "é" is 2 bytes: a length of 1 would split the character.
        assert_eq!(decode_scope("1:é"), None);
        assert_eq!(decode_scope(""), Some(vec![]));
    }
}
