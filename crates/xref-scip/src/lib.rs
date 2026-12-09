//! SCIP import: index parsing and position conversion.
//!
//! The current parser decodes the whole index message with a hard size cap.
//! SCIP's official guidance is to consume fields incrementally; a streaming
//! reader is the next step, so this parser is a **restricted MVP**, not yet an
//! AOSP-scale importer.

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

/// Small top-level data collected while streaming.
#[derive(Debug, Default)]
pub struct ScipIndexMeta {
    pub metadata: Option<Metadata>,
    pub external_symbols: Vec<SymbolInformation>,
    pub documents: usize,
    /// Documents whose position encoding was unspecified (defaulted to UTF-8).
    pub defaulted_encodings: usize,
}

/// Stream a SCIP index from a reader.
///
/// Documents are decoded one at a time and handed to `on_document`; they are
/// never all retained. Metadata and external symbols are small and returned.
/// `max_document_bytes` bounds a single document; the caller still owns the
/// overall file-size policy.
pub fn read_index<R: Read>(
    reader: &mut R,
    max_document_bytes: usize,
    mut on_document: impl FnMut(Document) -> Result<()>,
) -> Result<ScipIndexMeta> {
    let mut is = CodedInputStream::new(reader);
    is.set_recursion_limit(200);
    let mut meta = ScipIndexMeta::default();
    while let Some(tag) = is.read_raw_tag_or_eof().context("read SCIP field tag")? {
        let field = tag >> 3;
        match field {
            // Index: metadata=1, documents=2, external_symbols=3.
            1 | 2 | 3 => {
                let len = is.read_raw_varint64().context("read SCIP field length")?;
                if field == 2 {
                    anyhow::ensure!(
                        len <= max_document_bytes as u64,
                        "SCIP document is {len} bytes, over the {max_document_bytes} limit"
                    );
                }
                let old = is.push_limit(len)?;
                match field {
                    1 => meta.metadata = Some(Metadata::parse_from(&mut is)?),
                    2 => {
                        let doc = Document::parse_from(&mut is)?;
                        if encoding_of(&doc)?.1 {
                            meta.defaulted_encodings += 1;
                        }
                        meta.documents += 1;
                        // Process and drop: the document is not retained.
                        on_document(doc)?;
                    }
                    _ => meta
                        .external_symbols
                        .push(SymbolInformation::parse_from(&mut is)?),
                }
                is.pop_limit(old);
            }
            _ => skip_field(&mut is, tag & 7)?,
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

    #[test]
    fn streams_documents_one_at_a_time() {
        let bytes = fixture_bytes();
        let mut reader = std::io::Cursor::new(bytes);
        let mut docs = Vec::new();
        let meta = read_index(&mut reader, DEFAULT_MAX_INDEX_BYTES, |d| {
            docs.push(d.relative_path);
            Ok(())
        })
        .unwrap();
        assert_eq!(meta.documents, 2);
        assert_eq!(docs, vec!["a.c", "b.c"]);
        assert!(meta.metadata.is_some());
        assert_eq!(meta.external_symbols.len(), 1);
        assert_eq!(meta.defaulted_encodings, 0);
    }

    #[test]
    fn streaming_enforces_the_document_cap() {
        let bytes = fixture_bytes();
        let mut reader = std::io::Cursor::new(bytes);
        assert!(read_index(&mut reader, 4, |_| Ok(())).is_err());
    }

    #[test]
    fn streaming_counts_defaulted_encodings() {
        let mut index = Index::default();
        index.documents.push(Document::default()); // unspecified encoding
        let bytes = index.write_to_bytes().unwrap();
        let mut reader = std::io::Cursor::new(bytes);
        let meta = read_index(&mut reader, DEFAULT_MAX_INDEX_BYTES, |_| Ok(())).unwrap();
        assert_eq!(meta.defaulted_encodings, 1);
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
