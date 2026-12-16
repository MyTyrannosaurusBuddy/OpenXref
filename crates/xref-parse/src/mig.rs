//! Minimal MIG `.defs` parser.
//!
//! MIG interface files declare RPC entry points as
//! `routine NAME(...)` / `simpleroutine NAME(...)`. The rest of the MIG
//! generator grammar is not needed for xref: the routine name is the symbol
//! that C/C++ callers reference (`NAME_rpc` call sites still name-match under
//! the resolver's function rules), so emit a function definition at the exact
//! identifier range and leave parameters/types to the C declarations.

use xref_core::{Language, SymbolKind};

use crate::parsed::{ParsedFile, ParsedSymbol, Pos};

pub fn parse(source: &[u8]) -> ParsedFile {
    let mut out = ParsedFile {
        lang: Some(Language::Mig),
        ..Default::default()
    };
    let masked = mask_comments(source);
    let text = String::from_utf8_lossy(&masked);
    let mut offset = 0usize;
    for (line_index, line) in text.split_inclusive('\n').enumerate() {
        let line_start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let Some(rest) = trimmed
            .strip_prefix("simpleroutine ")
            .or_else(|| trimmed.strip_prefix("routine "))
        else {
            continue;
        };
        // Comments/license text can never satisfy the keyword + identifier
        // shape; require the name to start immediately after the keyword.
        let name_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if name_len == 0 {
            continue;
        }
        let name = &rest[..name_len];
        if !rest[name_len..].trim_start().starts_with('(') {
            continue;
        }
        let start_byte = line_start + indent + (trimmed.len() - rest.len());
        let end_byte = start_byte + name_len;
        let line1 = (line_index + 1) as u32;
        let col1 = (indent + (trimmed.len() - rest.len()) + 1) as u32;
        out.symbols.push(ParsedSymbol {
            name: name.to_string(),
            kind: SymbolKind::Function,
            pos: Pos {
                line: line1,
                col: col1,
                end_line: line1,
                end_col: col1 + name_len as u32,
                start_byte: start_byte as u32,
                end_byte: end_byte as u32,
            },
            container: None,
            scope: Vec::new(),
            signature: None,
            params: None,
            internal_linkage: false,
            is_local: false,
            declaration: false,
        });
    }
    out
}

/// Replace block/line comments with spaces while preserving byte offsets and
/// newlines, so a commented-out `routine` is never extracted.
fn mask_comments(source: &[u8]) -> Vec<u8> {
    let mut out = source.to_vec();
    let mut in_block = false;
    let mut i = 0usize;
    while i < source.len() {
        if in_block {
            if i + 1 < source.len() && source[i] == b'*' && source[i + 1] == b'/' {
                out[i] = b' ';
                out[i + 1] = b' ';
                in_block = false;
                i += 2;
            } else {
                if source[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            continue;
        }
        if i + 1 < source.len() && source[i] == b'/' && source[i + 1] == b'*' {
            out[i] = b' ';
            out[i + 1] = b' ';
            in_block = true;
            i += 2;
            continue;
        }
        if i + 1 < source.len() && source[i] == b'/' && source[i + 1] == b'/' {
            while i < source.len() && source[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_routines_without_subsystem_or_license_noise() {
        let source = br#"/*
routine NotARoutine(x);
*/
subsystem UNDReply 6200;
simpleroutine UNDAlertCompletedWithResult_rpc(
    reply: UNDReplyRef;
    in result: int);
routine UNDNotificationCreated_rpc(
    reply: UNDReplyRef);
"#;
        let parsed = parse(source);
        let names: Vec<&str> = parsed
            .symbols
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "UNDAlertCompletedWithResult_rpc",
                "UNDNotificationCreated_rpc"
            ]
        );
        let first = &parsed.symbols[0];
        assert_eq!(first.kind, SymbolKind::Function);
        assert_eq!(first.pos.line, 5);
        assert_eq!(first.pos.col, 15);
        assert_eq!(
            &source[first.pos.start_byte as usize..first.pos.end_byte as usize],
            b"UNDAlertCompletedWithResult_rpc"
        );
    }

    #[test]
    fn ignores_non_call_shapes() {
        let parsed = parse(b"subsystem X 1;\nroutine Broken\nroutine Good(x);\n");
        assert_eq!(parsed.symbols.len(), 1);
        assert_eq!(parsed.symbols[0].name, "Good");
    }
}
