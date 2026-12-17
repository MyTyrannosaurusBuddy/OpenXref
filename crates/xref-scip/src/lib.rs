//! SCIP import: index parsing and position conversion.
//!
//! `read_index` streams the protobuf top-level fields (metadata, documents,
//! external symbols) so documents are processed one at a time. `parse_index`
//! decodes the whole message and is a **restricted MVP** for small inputs.

pub mod source_manifest;

use std::io::Read;

use anyhow::{bail, Context, Result};
use protobuf::{CodedInputStream, Message};
use scip::types::{
    occurrence, Document, Index, Metadata, Occurrence, PositionEncoding, SymbolInformation,
};

/// Hard cap on a SCIP index file.
pub const DEFAULT_MAX_INDEX_BYTES: usize = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct ScipIndex {
    pub metadata: Option<Metadata>,
    pub documents: Vec<Document>,
    pub external_symbols: Vec<SymbolInformation>,
}

/// Decode a SCIP index. The whole message is held in memory (restricted MVP).
pub fn parse_index(bytes: &[u8], max_bytes: usize) -> Result<ScipIndex> {
    anyhow::ensure!(
        bytes.len() <= max_bytes,
        "SCIP index is {} bytes, over the {max_bytes} limit",
        bytes.len()
    );
    let index = Index::parse_from_bytes(bytes).context("decode SCIP index")?;
    Ok(ScipIndex {
        metadata: index.metadata.into_option(),
        documents: index.documents,
        external_symbols: index.external_symbols,
    })
}

/// Bounds for streaming a SCIP index.
#[derive(Debug, Clone)]
pub struct StreamLimits {
    /// Max bytes of one Document message.
    pub max_document_bytes: usize,
    /// Max bytes of any other length-delimited field (metadata, external).
    pub max_field_bytes: usize,
    /// Max number of external symbols.
    pub max_external_symbols: usize,
    /// Max cumulative bytes of external symbols.
    pub max_external_bytes: usize,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            max_document_bytes: DEFAULT_MAX_INDEX_BYTES,
            max_field_bytes: 64 * 1024 * 1024,
            max_external_symbols: 1_000_000,
            max_external_bytes: 256 * 1024 * 1024,
        }
    }
}

/// Small top-level data collected while streaming.
#[derive(Debug, Default)]
pub struct ScipIndexMeta {
    pub metadata: Option<Metadata>,
    pub documents: usize,
    pub external_symbols: usize,
    pub external_bytes: usize,
    /// Documents whose position encoding was unspecified (defaulted to UTF-8).
    pub defaulted_encodings: usize,
}

/// Stream a SCIP index from a reader.
///
/// Documents and external symbols are decoded one at a time and handed to the
/// callbacks; they are never accumulated here. Metadata is returned (small,
/// at most one). All field lengths are bounded by `limits`, and a callback
/// error stops reading immediately.
///
/// The caller (importer) is responsible for requiring `metadata.project_root`
/// and for transactional writes so a callback error publishes nothing.
pub fn read_index<R: Read>(
    reader: &mut R,
    limits: &StreamLimits,
    mut on_metadata: impl FnMut(&Metadata) -> Result<()>,
    mut on_document: impl FnMut(Document) -> Result<()>,
    mut on_external_symbol: impl FnMut(SymbolInformation) -> Result<()>,
) -> Result<ScipIndexMeta> {
    let mut is = CodedInputStream::new(reader);
    is.set_recursion_limit(200);
    let mut meta = ScipIndexMeta::default();
    while let Some(tag) = is.read_raw_tag_or_eof().context("read SCIP field tag")? {
        let field = tag >> 3;
        let wire = tag & 7;
        if !(1..=3).contains(&field) {
            skip_field(&mut is, wire)?;
            continue;
        }
        // Index: metadata=1, documents=2, external_symbols=3, all messages.
        anyhow::ensure!(
            wire == 2,
            "SCIP field {field} must be length-delimited, got wire type {wire}"
        );
        let len = is.read_raw_varint64().context("read SCIP field length")?;
        let len = usize::try_from(len).context("SCIP field length out of range")?;
        match field {
            1 => {
                anyhow::ensure!(meta.metadata.is_none(), "duplicate SCIP metadata");
                anyhow::ensure!(meta.documents == 0, "SCIP metadata must precede documents");
                anyhow::ensure!(
                    len <= limits.max_field_bytes,
                    "SCIP metadata is {len} bytes, over the field limit"
                );
                let old = is.push_limit(len as u64)?;
                let md = Metadata::parse_from(&mut is)?;
                is.pop_limit(old);
                // The root mapping must exist before any document callback.
                on_metadata(&md)?;
                meta.metadata = Some(md);
            }
            2 => {
                anyhow::ensure!(
                    meta.metadata.is_some(),
                    "SCIP document appears before metadata"
                );
                anyhow::ensure!(
                    len <= limits.max_document_bytes,
                    "SCIP document is {len} bytes, over the {} limit",
                    limits.max_document_bytes
                );
                let old = is.push_limit(len as u64)?;
                let doc = Document::parse_from(&mut is)?;
                is.pop_limit(old);
                if encoding_of(&doc)?.1 {
                    meta.defaulted_encodings += 1;
                }
                meta.documents += 1;
                // Process and drop: the document is not retained.
                on_document(doc)?;
            }
            _ => {
                anyhow::ensure!(
                    len <= limits.max_field_bytes,
                    "SCIP external symbol is {len} bytes, over the field limit"
                );
                anyhow::ensure!(
                    meta.external_symbols < limits.max_external_symbols,
                    "too many external symbols"
                );
                anyhow::ensure!(
                    meta.external_bytes + len <= limits.max_external_bytes,
                    "external symbols exceed the byte limit"
                );
                let old = is.push_limit(len as u64)?;
                let sym = SymbolInformation::parse_from(&mut is)?;
                is.pop_limit(old);
                meta.external_symbols += 1;
                meta.external_bytes += len;
                on_external_symbol(sym)?;
            }
        }
    }
    Ok(meta)
}

/// Skip an unknown protobuf field (WireType is not exported by the crate).
fn skip_field(is: &mut CodedInputStream, wire: u32) -> Result<()> {
    match wire {
        0 => {
            is.read_raw_varint64()?;
        }
        1 => is.skip_raw_bytes(8)?,
        2 => {
            let len = is.read_raw_varint64()?;
            is.skip_raw_bytes(u32::try_from(len).context("protobuf field too large")?)?;
        }
        5 => is.skip_raw_bytes(4)?,
        3..=4 => bail!("protobuf groups are not supported"),
        _ => bail!("invalid protobuf wire type {wire}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Positions
// ---------------------------------------------------------------------------

/// Position encoding used by a document's ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}

/// A SCIP range: 0-based lines, 0-based characters, half-open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScipRange {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

/// The document's declared encoding. Unspecified defaults to UTF-8 and is
/// reported as `defaulted` so callers can count or reject it.
pub fn encoding_of(doc: &Document) -> Result<(Encoding, bool)> {
    match doc.position_encoding.enum_value() {
        Ok(PositionEncoding::UTF8CodeUnitOffsetFromLineStart) => Ok((Encoding::Utf8, false)),
        Ok(PositionEncoding::UTF16CodeUnitOffsetFromLineStart) => Ok((Encoding::Utf16, false)),
        Ok(PositionEncoding::UTF32CodeUnitOffsetFromLineStart) => Ok((Encoding::Utf32, false)),
        Ok(PositionEncoding::UnspecifiedPositionEncoding) => Ok((Encoding::Utf8, true)),
        _ => bail!("unsupported SCIP position encoding"),
    }
}

/// Range of an occurrence: `typed_range` when present, else the legacy
/// repeated range (3 or 4 elements). Other shapes are rejected.
pub fn occurrence_range(occ: &Occurrence) -> Result<ScipRange> {
    if let Some(t) = &occ.typed_range {
        return match t {
            occurrence::Typed_range::SingleLineRange(s) => {
                let line = non_negative(s.line, "single_line_range.line")?;
                Ok(ScipRange {
                    start_line: line,
                    start_character: non_negative(
                        s.start_character,
                        "single_line_range.start_character",
                    )?,
                    end_line: line,
                    end_character: non_negative(
                        s.end_character,
                        "single_line_range.end_character",
                    )?,
                })
            }
            occurrence::Typed_range::MultiLineRange(m) => Ok(ScipRange {
                start_line: non_negative(m.start_line, "multi_line_range.start_line")?,
                start_character: non_negative(
                    m.start_character,
                    "multi_line_range.start_character",
                )?,
                end_line: non_negative(m.end_line, "multi_line_range.end_line")?,
                end_character: non_negative(m.end_character, "multi_line_range.end_character")?,
            }),
            _ => bail!("unsupported typed range variant"),
        };
    }
    let r = &occ.range;
    match r.len() {
        3 => Ok(ScipRange {
            start_line: non_negative(r[0], "range[0]")?,
            start_character: non_negative(r[1], "range[1]")?,
            end_line: non_negative(r[0], "range[0]")?,
            end_character: non_negative(r[2], "range[2]")?,
        }),
        4 => Ok(ScipRange {
            start_line: non_negative(r[0], "range[0]")?,
            start_character: non_negative(r[1], "range[1]")?,
            end_line: non_negative(r[2], "range[2]")?,
            end_character: non_negative(r[3], "range[3]")?,
        }),
        n => bail!("unsupported legacy SCIP range with {n} elements"),
    }
}

fn non_negative(v: i32, what: &str) -> Result<u32> {
    u32::try_from(v).with_context(|| format!("{what} must be non-negative, got {v}"))
}

/// Convert a SCIP range to absolute byte offsets in `content`.
///
/// Rules: lines must exist; characters past the line end are an error; a
/// position inside a character (UTF-8 continuation byte or UTF-16 low
/// surrogate) rounds down to the character start; `end < start` is rejected.
pub fn range_to_bytes(content: &str, enc: Encoding, r: ScipRange) -> Result<(u32, u32)> {
    let starts = line_starts(content);
    range_to_bytes_with_starts(content, enc, r, &starts)
}

/// Same as [`range_to_bytes`] with the line index computed once by the
/// caller: per-document conversion must not rescan the file per occurrence.
pub fn range_to_bytes_with_starts(
    content: &str,
    enc: Encoding,
    r: ScipRange,
    starts: &[usize],
) -> Result<(u32, u32)> {
    let line_text = |line: u32| -> Result<&str> {
        let idx = line as usize;
        anyhow::ensure!(idx < starts.len(), "line {line} out of range");
        let s = starts[idx];
        let e = starts.get(idx + 1).copied().unwrap_or(content.len());
        Ok(content[s..e].trim_end_matches(['\n', '\r']))
    };
    let to_byte = |line: u32, character: u32| -> Result<usize> {
        let text = line_text(line)?;
        let off = character_to_byte(text, enc, character)?;
        Ok(starts[line as usize] + off)
    };
    let start = to_byte(r.start_line, r.start_character)?;
    let end = to_byte(r.end_line, r.end_character)?;
    anyhow::ensure!(start <= end, "range end {end} before start {start}");
    Ok((start as u32, end as u32))
}

fn character_to_byte(line: &str, enc: Encoding, character: u32) -> Result<usize> {
    match enc {
        Encoding::Utf8 => {
            let mut c = character as usize;
            anyhow::ensure!(c <= line.len(), "character {character} past line end");
            while c > 0 && !line.is_char_boundary(c) {
                c -= 1;
            }
            Ok(c)
        }
        Encoding::Utf16 => {
            let mut units = 0u32;
            for (i, ch) in line.char_indices() {
                let next = units + ch.len_utf16() as u32;
                if character < next {
                    // Inside a surrogate pair: round down to the start.
                    return Ok(i);
                }
                units = next;
            }
            anyhow::ensure!(character == units, "character {character} past line end");
            Ok(line.len())
        }
        Encoding::Utf32 => {
            let mut n = 0u32;
            for (i, _) in line.char_indices() {
                if n == character {
                    return Ok(i);
                }
                n += 1;
            }
            anyhow::ensure!(character == n, "character {character} past line end");
            Ok(line.len())
        }
    }
}

fn line_starts(content: &str) -> Vec<usize> {
    let mut v = vec![0usize];
    for (i, b) in content.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

// ---------------------------------------------------------------------------
// Roles
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OccurrenceRole {
    Definition,
    Declaration,
    Reference,
}

/// Map the SymbolRole bitset. `ForwardDefinition` wins over `Definition`
/// (a forward declaration is a declaration even if both bits are set).
pub fn occurrence_role(occ: &Occurrence) -> OccurrenceRole {
    let bits = occ.symbol_roles;
    if bits & 64 != 0 {
        OccurrenceRole::Declaration
    } else if bits & 1 != 0 {
        OccurrenceRole::Definition
    } else {
        OccurrenceRole::Reference
    }
}

// ---------------------------------------------------------------------------
// L2 facts extracted from one document
// ---------------------------------------------------------------------------

/// A symbol referenced or defined by a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipSymbolFacts {
    /// Internal unique key: the raw global symbol, or a document-qualified
    /// key for `local N` (which is only unique within its document).
    pub key: String,
    /// The original SCIP symbol string, always preserved.
    pub raw_symbol: String,
    pub name: String,
    pub kind: String,
    pub container: Option<String>,
    /// Document path for local symbols.
    pub document: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipOccurrenceFacts {
    pub symbol_key: String,
    pub raw_symbol: String,
    pub start_byte: u32,
    pub end_byte: u32,
    /// 1-based line and byte column (display cache, same as L1 locations).
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub role: OccurrenceRole,
}

/// Typed relation evidence derived strictly from SCIP relationship flags.
/// An empty list means the producer supplied no flag evidence (producer gap);
/// names are never used to infer an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScipRelationKind {
    Implementation,
    TypeDefinition,
    Definition,
    Reference,
}

impl ScipRelationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ScipRelationKind::Implementation => "implementation",
            ScipRelationKind::TypeDefinition => "type_definition",
            ScipRelationKind::Definition => "definition",
            ScipRelationKind::Reference => "reference",
        }
    }
}

/// Raw `SymbolInformation.relationships` entry with flags and typed evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipRelationshipFacts {
    /// Source symbol carrying the relationship in `Document.symbols`.
    pub source_symbol: String,
    /// Relationship endpoint symbol.
    pub target_symbol: String,
    pub is_reference: bool,
    pub is_implementation: bool,
    pub is_type_definition: bool,
    pub is_definition: bool,
    /// Only flag-backed typed relations; empty when all flags are false.
    pub typed_relations: Vec<ScipRelationKind>,
}

impl ScipRelationshipFacts {
    pub fn has_flag_evidence(&self) -> bool {
        !self.typed_relations.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct ScipDocumentFacts {
    pub path: String,
    pub encoding: Encoding,
    pub encoding_defaulted: bool,
    pub occurrences: Vec<ScipOccurrenceFacts>,
    pub symbols: Vec<ScipSymbolFacts>,
    pub relationships: Vec<ScipRelationshipFacts>,
}

/// Convert one SCIP document into byte-ranged L2 facts.
///
/// `content` is the file text of that document (from the snapshot) and
/// `document_path` is its mapped, normalized workspace path: local symbol
/// keys use it, so identical relative paths from different project roots do
/// not collide. Every occurrence range must convert successfully; any error
/// fails the document.
pub fn document_facts(
    doc: &Document,
    content: &str,
    document_path: &str,
) -> Result<ScipDocumentFacts> {
    let (enc, defaulted) = encoding_of(doc)?;
    let starts = line_starts(content);
    let pos_of = |byte: u32| -> (u32, u32) {
        let b = byte as usize;
        let li = match starts.binary_search(&b) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        (li as u32 + 1, (b - starts[li]) as u32 + 1)
    };
    let mut occurrences = Vec::new();
    let mut symbols: std::collections::BTreeMap<String, ScipSymbolFacts> =
        std::collections::BTreeMap::new();
    for occ in &doc.occurrences {
        if occ.symbol.is_empty() {
            continue;
        }
        let range = occurrence_range(occ)?;
        let (start, end) = range_to_bytes_with_starts(content, enc, range, &starts)?;
        let key = symbol_key(&occ.symbol, document_path);
        symbols
            .entry(key.clone())
            .or_insert_with(|| symbol_facts(&occ.symbol, document_path));
        let (line, col) = pos_of(start);
        let (end_line, end_col) = pos_of(end);
        occurrences.push(ScipOccurrenceFacts {
            symbol_key: key,
            raw_symbol: occ.symbol.clone(),
            start_byte: start,
            end_byte: end,
            line,
            col,
            end_line,
            end_col,
            role: occurrence_role(occ),
        });
    }
    // Symbols listed by the document without an occurrence (metadata such as
    // imported symbols) are kept as placeholders, never dropped.
    let mut relationships = Vec::new();
    for info in &doc.symbols {
        if info.symbol.is_empty() {
            continue;
        }
        let key = symbol_key(&info.symbol, document_path);
        symbols
            .entry(key)
            .or_insert_with(|| symbol_facts(&info.symbol, document_path));
        for rel in &info.relationships {
            if rel.symbol.is_empty() {
                continue;
            }
            // Record typed relations only from explicit SCIP flags. Never
            // infer an edge from symbol names or declarations.
            let mut typed_relations = Vec::new();
            if rel.is_implementation {
                typed_relations.push(ScipRelationKind::Implementation);
            }
            if rel.is_type_definition {
                typed_relations.push(ScipRelationKind::TypeDefinition);
            }
            if rel.is_definition {
                typed_relations.push(ScipRelationKind::Definition);
            }
            if rel.is_reference {
                typed_relations.push(ScipRelationKind::Reference);
            }
            relationships.push(ScipRelationshipFacts {
                source_symbol: info.symbol.clone(),
                target_symbol: rel.symbol.clone(),
                is_reference: rel.is_reference,
                is_implementation: rel.is_implementation,
                is_type_definition: rel.is_type_definition,
                is_definition: rel.is_definition,
                typed_relations,
            });
        }
    }
    Ok(ScipDocumentFacts {
        path: document_path.to_string(),
        encoding: enc,
        encoding_defaulted: defaulted,
        occurrences,
        symbols: symbols.into_values().collect(),
        relationships,
    })
}

/// Internal key for a raw SCIP symbol in a document.
pub fn symbol_key(raw: &str, document: &str) -> String {
    if scip::symbol::is_local_symbol(raw) {
        format!("scip|{document}|{raw}")
    } else {
        raw.to_string()
    }
}

/// Canonical internal key for a raw SCIP symbol in one analysis context.
///
/// Local symbols are only unique inside their (origin, document) scope, so
/// both descriptors/occurrences and relationship-only endpoints must use this
/// same `origin + document + raw` key rule. Non-local symbols keep their raw
/// identity regardless of origin/document.
pub fn symbol_key_scoped(raw: &str, document: &str, origin: &str) -> String {
    if scip::symbol::is_local_symbol(raw) {
        format!(
            "scip|o{}:{}|d{}:{}|{}",
            origin.len(),
            origin,
            document.len(),
            document,
            raw
        )
    } else {
        raw.to_string()
    }
}

fn symbol_facts(raw: &str, document: &str) -> ScipSymbolFacts {
    let key = symbol_key(raw, document);
    if scip::symbol::is_local_symbol(raw) {
        ScipSymbolFacts {
            key,
            raw_symbol: raw.to_string(),
            name: raw.to_string(),
            kind: "local".to_string(),
            container: None,
            document: Some(document.to_string()),
        }
    } else {
        let (name, kind, container) = describe_symbol(raw);
        ScipSymbolFacts {
            key,
            raw_symbol: raw.to_string(),
            name,
            kind,
            container,
            document: None,
        }
    }
}

fn describe_symbol(raw: &str) -> (String, String, Option<String>) {
    match scip::symbol::parse_symbol(raw) {
        Ok(sym) => {
            let last = sym.descriptors.last();
            let name = last
                .map(|d| d.name.clone())
                .unwrap_or_else(|| raw.to_string());
            let kind = last
                .map(|d| suffix_kind(d.suffix.enum_value().ok()))
                .unwrap_or("symbol")
                .to_string();
            let container = if sym.descriptors.len() > 1 {
                Some(
                    sym.descriptors[..sym.descriptors.len() - 1]
                        .iter()
                        .map(|d| d.name.as_str())
                        .collect::<Vec<_>>()
                        .join("::"),
                )
            } else {
                None
            };
            (name, kind, container)
        }
        Err(_) => (raw.to_string(), "symbol".to_string(), None),
    }
}

fn suffix_kind(s: Option<scip::types::descriptor::Suffix>) -> &'static str {
    use scip::types::descriptor::Suffix;
    match s {
        Some(Suffix::Method) => "method",
        Some(Suffix::Type) => "class",
        Some(Suffix::Term) => "variable",
        Some(Suffix::Macro) => "macro",
        Some(Suffix::Namespace) => "namespace",
        Some(Suffix::TypeParameter) => "type_parameter",
        Some(Suffix::Parameter) => "parameter",
        Some(Suffix::Meta) => "meta",
        Some(Suffix::Local) => "local",
        _ => "symbol",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protobuf::EnumOrUnknown;
    use scip::types::{
        Document, Index, Metadata, MultiLineRange, Occurrence, SingleLineRange, SymbolInformation,
    };

    fn utf16() -> EnumOrUnknown<PositionEncoding> {
        EnumOrUnknown::new(PositionEncoding::UTF16CodeUnitOffsetFromLineStart)
    }

    fn fixture_bytes() -> Vec<u8> {
        let index = Index {
            metadata: Some(Metadata {
                project_root: "file:///src".into(),
                ..Default::default()
            })
            .into(),
            documents: vec![
                Document {
                    relative_path: "a.c".into(),
                    position_encoding: utf16(),
                    occurrences: vec![
                        // legacy 4-element range
                        Occurrence {
                            range: vec![0, 0, 0, 5],
                            symbol: "cxx a.c fn#".into(),
                            symbol_roles: 1,
                            ..Default::default()
                        },
                        // typed single-line range
                        Occurrence {
                            typed_range: Some(occurrence::Typed_range::SingleLineRange(
                                SingleLineRange {
                                    line: 1,
                                    start_character: 0,
                                    end_character: 3,
                                    ..Default::default()
                                },
                            )),
                            symbol: "cxx a.c fn#".into(),
                            symbol_roles: 8,
                            ..Default::default()
                        },
                        // both Definition and ForwardDefinition set
                        Occurrence {
                            typed_range: Some(occurrence::Typed_range::MultiLineRange(
                                MultiLineRange {
                                    start_line: 2,
                                    start_character: 0,
                                    end_line: 2,
                                    end_character: 4,
                                    ..Default::default()
                                },
                            )),
                            symbol: "local 7".into(),
                            symbol_roles: 1 | 64,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                Document {
                    relative_path: "b.c".into(),
                    position_encoding: utf16(),
                    occurrences: vec![Occurrence {
                        range: vec![0, 0, 2],
                        symbol: "local 7".into(),
                        symbol_roles: 8,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            external_symbols: vec![SymbolInformation {
                symbol: "cxx std lib#".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        index.write_to_bytes().unwrap()
    }

    #[test]
    fn scoped_local_keys_use_origin_document_and_preserve_global_identity() {
        let a = symbol_key_scoped("local 0", "demo.c", "build-a");
        let b = symbol_key_scoped("local 0", "demo.c", "build-b");
        let c = symbol_key_scoped("local 0", "other.c", "build-a");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.contains("build-a") && a.contains("demo.c") && a.ends_with("local 0"));
        let global = "scip-java maven . . demo/Animal#";
        assert_eq!(symbol_key_scoped(global, "demo.c", "build-a"), global);
        assert_eq!(symbol_key_scoped(global, "other.c", "build-b"), global);
    }

    #[test]
    fn local_keys_use_the_mapped_document_path() {
        let content = "int x;\n";
        let doc = |path: &str| Document {
            relative_path: path.into(),
            occurrences: vec![Occurrence {
                range: vec![0, 0, 0, 5],
                symbol: "local 1".into(),
                symbol_roles: 8,
                ..Default::default()
            }],
            ..Default::default()
        };
        // Two project roots both contain src/a.c; the importer maps each to a
        // distinct workspace path. Keys must follow the mapped path.
        let one = document_facts(&doc("src/a.c"), content, "proj1/src/a.c").unwrap();
        let two = document_facts(&doc("src/a.c"), content, "proj2/src/a.c").unwrap();
        assert_eq!(one.symbols[0].key, "scip|proj1/src/a.c|local 1");
        assert_eq!(two.symbols[0].key, "scip|proj2/src/a.c|local 1");
        assert_ne!(one.symbols[0].key, two.symbols[0].key);
        assert_eq!(one.path, "proj1/src/a.c");
        assert_eq!(one.symbols[0].document.as_deref(), Some("proj1/src/a.c"));
    }

    #[test]
    fn document_facts_qualify_locals_and_keep_raw_symbols() {
        let content = "int x;\n";
        let doc = |path: &str| Document {
            relative_path: path.into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![
                // Same range, two occurrences: both are kept.
                Occurrence {
                    range: vec![0, 0, 0, 5],
                    symbol: "local 7".into(),
                    symbol_roles: 8,
                    ..Default::default()
                },
                Occurrence {
                    range: vec![0, 0, 0, 5],
                    symbol: "local 7".into(),
                    symbol_roles: 8,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let a = document_facts(&doc("a.c"), content, "a.c").unwrap();
        assert_eq!(a.occurrences.len(), 2, "same-range occurrences are kept");
        assert_eq!(a.symbols.len(), 1);
        assert_eq!(a.symbols[0].key, "scip|a.c|local 7");
        assert_eq!(a.symbols[0].raw_symbol, "local 7");
        assert_eq!(a.symbols[0].document.as_deref(), Some("a.c"));

        // The same local string in another document is a different symbol.
        let b = document_facts(&doc("b.c"), content, "b.c").unwrap();
        assert_ne!(a.symbols[0].key, b.symbols[0].key);

        // Second document with UTF-8 encoding is not defaulted.
        assert!(!a.encoding_defaulted);
        assert_eq!(a.encoding, Encoding::Utf8);
    }

    #[test]
    fn document_facts_map_global_symbols() {
        let raw = "cxx . a.c/ x#";
        let doc = Document {
            relative_path: "a.c".into(),
            occurrences: vec![Occurrence {
                range: vec![0, 0, 0, 5],
                symbol: raw.into(),
                symbol_roles: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let facts = document_facts(&doc, "int x;\n", "a.c").unwrap();
        assert_eq!(facts.symbols[0].key, raw);
        assert_eq!(facts.symbols[0].raw_symbol, raw);
        // Display name falls back to the raw symbol when it cannot be parsed.
        assert!(!facts.symbols[0].name.is_empty());
        assert_eq!(facts.occurrences[0].role, OccurrenceRole::Definition);
    }

    #[test]
    fn document_facts_fail_on_bad_ranges() {
        let doc = Document {
            relative_path: "a.c".into(),
            occurrences: vec![Occurrence {
                range: vec![99, 0, 99, 1],
                symbol: "cxx . a.c/ x#".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(document_facts(&doc, "int x;\n", "a.c").is_err());
    }

    #[test]
    fn document_symbols_without_occurrences_are_kept() {
        let doc = Document {
            relative_path: "a.c".into(),
            symbols: vec![SymbolInformation {
                symbol: "cxx . a.c/ listed#".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let facts = document_facts(&doc, "int x;\n", "a.c").unwrap();
        assert_eq!(facts.symbols.len(), 1);
        assert_eq!(facts.symbols[0].key, "cxx . a.c/ listed#");
        assert_eq!(facts.symbols[0].raw_symbol, "cxx . a.c/ listed#");
        assert!(facts.occurrences.is_empty());
    }

    #[test]
    fn parses_fixture() {
        let idx = parse_index(&fixture_bytes(), DEFAULT_MAX_INDEX_BYTES).unwrap();
        assert_eq!(idx.documents.len(), 2);
        assert_eq!(idx.documents[0].relative_path, "a.c");
        assert_eq!(idx.external_symbols.len(), 1);
        assert!(idx.metadata.is_some());
        assert_eq!(
            occurrence_range(&idx.documents[0].occurrences[1]).unwrap(),
            ScipRange {
                start_line: 1,
                start_character: 0,
                end_line: 1,
                end_character: 3
            }
        );
    }

    fn collect_stream(
        bytes: Vec<u8>,
        limits: &StreamLimits,
    ) -> Result<(ScipIndexMeta, Vec<Document>, Vec<SymbolInformation>)> {
        let mut reader = std::io::Cursor::new(bytes);
        let mut docs = Vec::new();
        let mut ext = Vec::new();
        let meta = read_index(
            &mut reader,
            limits,
            |_| Ok(()),
            |d| {
                docs.push(d);
                Ok(())
            },
            |e| {
                ext.push(e);
                Ok(())
            },
        )?;
        Ok((meta, docs, ext))
    }

    #[test]
    fn streaming_matches_the_whole_message_parse() {
        let idx = parse_index(&fixture_bytes(), DEFAULT_MAX_INDEX_BYTES).unwrap();
        let (meta, docs, ext) = collect_stream(fixture_bytes(), &StreamLimits::default()).unwrap();
        assert_eq!(meta.documents, 2);
        // Full Document equality, occurrences included.
        assert_eq!(docs, idx.documents);
        assert_eq!(ext, idx.external_symbols);
        assert_eq!(meta.metadata.unwrap().project_root, "file:///src");
        assert_eq!(meta.defaulted_encodings, 0);
    }

    #[test]
    fn streaming_enforces_the_document_cap() {
        let limits = StreamLimits {
            max_document_bytes: 4,
            ..Default::default()
        };
        assert!(collect_stream(fixture_bytes(), &limits).is_err());
    }

    #[test]
    fn streaming_counts_defaulted_encodings() {
        let index = Index {
            metadata: Some(Metadata::default()).into(),
            documents: vec![Document::default()], // unspecified encoding
            ..Default::default()
        };
        let bytes = index.write_to_bytes().unwrap();
        let (meta, docs, _) = collect_stream(bytes, &StreamLimits::default()).unwrap();
        assert_eq!(meta.defaulted_encodings, 1);
        assert_eq!(docs.len(), 1);
    }

    #[test]
    fn callback_error_stops_streaming() {
        let mut reader = std::io::Cursor::new(fixture_bytes());
        let mut calls = 0;
        let res = read_index(
            &mut reader,
            &StreamLimits::default(),
            |_| Ok(()),
            |_| {
                calls += 1;
                anyhow::bail!("stop")
            },
            |_| Ok(()),
        );
        assert!(res.is_err());
        assert_eq!(calls, 1, "no document may be processed after an error");
    }

    #[test]
    fn protocol_order_and_wire_types_are_enforced() {
        fn varint(mut v: u64) -> Vec<u8> {
            let mut out = vec![];
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
            out
        }
        fn field(num: u32, payload: &[u8]) -> Vec<u8> {
            let mut out = varint(((num as u64) << 3) | 2);
            out.extend(varint(payload.len() as u64));
            out.extend_from_slice(payload);
            out
        }
        let doc = Document {
            relative_path: "a.c".into(),
            ..Default::default()
        }
        .write_to_bytes()
        .unwrap();
        let meta = Metadata {
            project_root: "file:///src".into(),
            ..Default::default()
        }
        .write_to_bytes()
        .unwrap();

        // Document before metadata: rejected before any callback.
        let mut bytes = field(2, &doc);
        bytes.extend(field(1, &meta));
        let mut reader = std::io::Cursor::new(bytes);
        let mut calls = 0;
        let res = read_index(
            &mut reader,
            &StreamLimits::default(),
            |_| Ok(()),
            |_| {
                calls += 1;
                Ok(())
            },
            |_| Ok(()),
        );
        assert!(res.is_err());
        assert_eq!(calls, 0);

        // Duplicate metadata.
        let mut bytes = field(1, &meta);
        bytes.extend(field(1, &meta));
        assert!(collect_stream(bytes, &StreamLimits::default()).is_err());

        // Wrong wire type for field 1 (varint instead of length-delimited).
        assert!(collect_stream(vec![0x08, 0x01], &StreamLimits::default()).is_err());
    }

    #[test]
    fn external_symbols_are_bounded() {
        let index = Index {
            external_symbols: (0..3)
                .map(|i| SymbolInformation {
                    symbol: format!("cxx ext{i}#"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let bytes = index.write_to_bytes().unwrap();
        let limits = StreamLimits {
            max_external_symbols: 2,
            ..Default::default()
        };
        assert!(collect_stream(bytes.clone(), &limits).is_err());
        let limits = StreamLimits {
            max_external_bytes: 1,
            ..Default::default()
        };
        assert!(collect_stream(bytes, &limits).is_err());
    }

    #[test]
    fn size_cap_is_enforced() {
        assert!(parse_index(&fixture_bytes(), 8).is_err());
    }

    #[test]
    fn roles_follow_the_bit_priority() {
        let idx = parse_index(&fixture_bytes(), DEFAULT_MAX_INDEX_BYTES).unwrap();
        let occ = &idx.documents[0].occurrences;
        assert_eq!(occurrence_role(&occ[0]), OccurrenceRole::Definition);
        assert_eq!(occurrence_role(&occ[1]), OccurrenceRole::Reference);
        // Definition | ForwardDefinition => declaration
        assert_eq!(occurrence_role(&occ[2]), OccurrenceRole::Declaration);
        let occ = Occurrence {
            symbol_roles: 64,
            ..Default::default()
        };
        assert_eq!(occurrence_role(&occ), OccurrenceRole::Declaration);
    }

    #[test]
    fn legacy_range_shapes() {
        let occ = |r: Vec<i32>| Occurrence {
            range: r,
            ..Default::default()
        };
        assert_eq!(
            occurrence_range(&occ(vec![1, 2, 3])).unwrap(),
            ScipRange {
                start_line: 1,
                start_character: 2,
                end_line: 1,
                end_character: 3
            }
        );
        assert_eq!(
            occurrence_range(&occ(vec![1, 2, 3, 4])).unwrap(),
            ScipRange {
                start_line: 1,
                start_character: 2,
                end_line: 3,
                end_character: 4
            }
        );
        assert!(occurrence_range(&occ(vec![1, 2])).is_err());
        assert!(occurrence_range(&occ(vec![1, -2, 3])).is_err());
        // typed range wins over legacy
        let mut mixed = occ(vec![9, 9, 9]);
        mixed.typed_range = Some(occurrence::Typed_range::SingleLineRange(SingleLineRange {
            line: 0,
            start_character: 0,
            end_character: 1,
            ..Default::default()
        }));
        assert_eq!(occurrence_range(&mixed).unwrap().start_line, 0);
    }

    #[test]
    fn relationship_flags_map_to_typed_evidence_without_name_inference() {
        use scip::types::Relationship;
        let doc = Document {
            relative_path: "A.java".into(),
            symbols: vec![SymbolInformation {
                symbol: "scip-java maven . . demo/A#foo().".into(),
                relationships: vec![
                    Relationship {
                        symbol: "scip-java maven . . demo/B#foo().".into(),
                        is_implementation: true,
                        is_reference: true,
                        ..Default::default()
                    },
                    // Same simple name but no flags: producer gap, never infer
                    // an edge from the matching name.
                    Relationship {
                        symbol: "scip-java maven . . other/B#foo().".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let facts = document_facts(&doc, "", "A.java").unwrap();
        assert_eq!(facts.relationships.len(), 2);
        let flagged = &facts.relationships[0];
        assert_eq!(flagged.source_symbol, "scip-java maven . . demo/A#foo().");
        assert_eq!(flagged.target_symbol, "scip-java maven . . demo/B#foo().");
        assert!(flagged.is_implementation);
        assert!(flagged.is_reference);
        assert!(!flagged.is_type_definition);
        assert!(!flagged.is_definition);
        assert_eq!(
            flagged.typed_relations,
            vec![
                ScipRelationKind::Implementation,
                ScipRelationKind::Reference
            ]
        );
        assert!(flagged.has_flag_evidence());
        let gap = &facts.relationships[1];
        assert_eq!(gap.target_symbol, "scip-java maven . . other/B#foo().");
        assert!(gap.typed_relations.is_empty());
        assert!(!gap.has_flag_evidence());
    }

    #[test]
    fn encoding_defaults_and_rejects() {
        let mut doc = Document::default();
        assert_eq!(encoding_of(&doc).unwrap(), (Encoding::Utf8, true));
        doc.position_encoding = utf16();
        assert_eq!(encoding_of(&doc).unwrap(), (Encoding::Utf16, false));
        doc.position_encoding =
            EnumOrUnknown::new(PositionEncoding::UTF32CodeUnitOffsetFromLineStart);
        assert_eq!(encoding_of(&doc).unwrap(), (Encoding::Utf32, false));
        // Unspecified is accepted as UTF-8 but reported as defaulted.
        doc.position_encoding = EnumOrUnknown::new(PositionEncoding::UnspecifiedPositionEncoding);
        assert_eq!(encoding_of(&doc).unwrap(), (Encoding::Utf8, true));
    }

    #[test]
    fn range_conversion_utf8_utf16_utf32() {
        // Line 1 has CJK (1 UTF-16 unit) and an emoji (2 units).
        let content = "first\n中x😀 end\n";
        // UTF-8
        let (s, e) = range_to_bytes(
            content,
            Encoding::Utf8,
            ScipRange {
                start_line: 1,
                start_character: 3,
                end_line: 1,
                end_character: 8,
            },
        )
        .unwrap();
        assert_eq!(&content[s as usize..e as usize], "x😀");
        // UTF-16: after 中(1) x(1) emoji(2)
        let (s, _) = range_to_bytes(
            content,
            Encoding::Utf16,
            ScipRange {
                start_line: 1,
                start_character: 4,
                end_line: 1,
                end_character: 5,
            },
        )
        .unwrap();
        assert_eq!(&content[s as usize..s as usize + 1], " ");
        // Inside the surrogate pair rounds down to the emoji start.
        let (s, e) = range_to_bytes(
            content,
            Encoding::Utf16,
            ScipRange {
                start_line: 1,
                start_character: 3,
                end_line: 1,
                end_character: 3,
            },
        )
        .unwrap();
        assert_eq!(s, e);
        assert_eq!(&content[s as usize..], "😀 end\n");
        // UTF-32
        let (s, _) = range_to_bytes(
            content,
            Encoding::Utf32,
            ScipRange {
                start_line: 1,
                start_character: 2,
                end_line: 1,
                end_character: 3,
            },
        )
        .unwrap();
        assert_eq!(&content[s as usize..s as usize + 4], "😀");
    }

    #[test]
    fn range_conversion_rejects_bad_input() {
        let content = "ab\ncd\n";
        let r = |sl, sc, el, ec| ScipRange {
            start_line: sl,
            start_character: sc,
            end_line: el,
            end_character: ec,
        };
        assert!(range_to_bytes(content, Encoding::Utf8, r(9, 0, 9, 1)).is_err());
        assert!(range_to_bytes(content, Encoding::Utf8, r(0, 0, 0, 99)).is_err());
        assert!(range_to_bytes(content, Encoding::Utf8, r(1, 1, 0, 0)).is_err());
        // CRLF: columns are counted without the trailing \r.
        let crlf = "a\r\nbc\r\n";
        let (s, e) = range_to_bytes(crlf, Encoding::Utf8, r(1, 0, 1, 2)).unwrap();
        assert_eq!(&crlf[s as usize..e as usize], "bc");
    }
}
