//! Opt-in structured query AST (#37).
//!
//! This module is a parser/contract only. It is intentionally not wired into
//! HTTP, CLI, the evaluator, or trigram planning; callers must opt in by
//! calling [`parse_query_ast`]. The legacy [`crate::parse_query`] contract is
//! unchanged.
//!
//! Grammar (version 1), highest precedence first:
//!
//! ```text
//! or       := and ( "OR" and )*                 // left associative
//! and      := not ( ["AND"] not )*              // left associative; adjacency is implicit AND
//! not      := "NOT" not | primary
//! primary  := "(" or ")" | term
//! term     := literal | phrase | file-condition | legacy "-path:"/"-file:" negation
//! ```
//!
//! `AND`, `OR`, `NOT` are reserved only as exact uppercase bare words outside
//! quotes/fields; lowercase and quoted forms stay text. `file:`/`path:` are
//! file-level conditions (both preserved in the AST); `literal`/`phrase` are
//! occurrence-level text terms. Evaluation semantics are deliberately out of
//! scope for this slice.
//!
//! Limits: input is at most [`MAX_QUERY_AST_INPUT_BYTES`] UTF-8 bytes, and
//! nesting depth (each group or `NOT` adds one) is at most
//! [`MAX_QUERY_AST_DEPTH`]. Unsupported legacy fields/syntax (`lang:`,
//! `sym:`, `case:`, `/regex/`) are typed errors, never silently ignored.

use serde::Serialize;
use thiserror::Error;

pub const QUERY_AST_VERSION: u32 = 1;
pub const MAX_QUERY_AST_INPUT_BYTES: usize = 4096;
/// Parser syntax nesting limit (groups and `NOT`).
pub const MAX_QUERY_AST_DEPTH: usize = 32;
/// Structural safety limits for programmatically constructed ASTs (and any
/// future deserialization). Parsed ASTs are already bounded by the parser's
/// input/nesting limits; validation still enforces these limits so traversal
/// and candidate planning are bounded for every caller.
pub const MAX_QUERY_AST_NODES: usize = 4096;
/// Maximum AST height (root is depth 1). Higher than the parser's syntax
/// nesting limit because implicit `AND` chains can be deeper; existing
/// evaluator tests exercise a 512-level chain.
pub const MAX_QUERY_AST_HEIGHT: usize = 1024;
/// Maximum total UTF-8 bytes across all `Text`/`File` leaf values.
pub const MAX_QUERY_AST_VALUE_BYTES: usize = MAX_QUERY_AST_INPUT_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryAst {
    pub version: u32,
    pub root: Expr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Expr {
    And {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Or {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Not {
        inner: Box<Expr>,
    },
    Text {
        pattern: TextPatternKind,
        value: String,
    },
    File {
        field: FileField,
        value: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextPatternKind {
    Literal,
    Phrase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileField {
    File,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum QueryAstError {
    #[error("query exceeds {limit} bytes ({bytes} bytes)")]
    InputTooLong { bytes: usize, limit: usize },
    #[error("query nesting exceeds depth limit {limit} at byte {offset}")]
    NestingTooDeep { limit: usize, offset: usize },
    #[error("empty query")]
    EmptyQuery,
    #[error("unterminated quote starting at byte {offset}")]
    UnterminatedQuote { offset: usize },
    #[error("unterminated regex starting at byte {offset}")]
    UnterminatedRegex { offset: usize },
    #[error("empty group at byte {offset}")]
    EmptyGroup { offset: usize },
    #[error("unclosed group starting at byte {offset}")]
    UnclosedGroup { offset: usize },
    #[error("unexpected closing parenthesis at byte {offset}")]
    UnexpectedClosingParen { offset: usize },
    #[error("unexpected token {token:?} at byte {offset}")]
    UnexpectedToken { token: String, offset: usize },
    #[error("unexpected end of query at byte {offset}, expected {expected}")]
    UnexpectedEnd {
        expected: &'static str,
        offset: usize,
    },
    #[error("unsupported field {field:?} at byte {offset}")]
    UnsupportedField { field: String, offset: usize },
    #[error("empty value for field {field:?} at byte {offset}")]
    EmptyFieldValue { field: String, offset: usize },
    #[error("unsupported pattern syntax {pattern:?} at byte {offset}")]
    UnsupportedPattern {
        pattern: &'static str,
        offset: usize,
    },
}

impl QueryAstError {
    /// Stable machine-readable variant name for golden/contract tests.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InputTooLong { .. } => "input_too_long",
            Self::NestingTooDeep { .. } => "nesting_too_deep",
            Self::EmptyQuery => "empty_query",
            Self::UnterminatedQuote { .. } => "unterminated_quote",
            Self::UnterminatedRegex { .. } => "unterminated_regex",
            Self::EmptyGroup { .. } => "empty_group",
            Self::UnclosedGroup { .. } => "unclosed_group",
            Self::UnexpectedClosingParen { .. } => "unexpected_closing_paren",
            Self::UnexpectedToken { .. } => "unexpected_token",
            Self::UnexpectedEnd { .. } => "unexpected_end",
            Self::UnsupportedField { .. } => "unsupported_field",
            Self::EmptyFieldValue { .. } => "empty_field_value",
            Self::UnsupportedPattern { .. } => "unsupported_pattern",
        }
    }

    pub fn offset(&self) -> Option<usize> {
        match self {
            Self::InputTooLong { .. } | Self::EmptyQuery => None,
            Self::NestingTooDeep { offset, .. }
            | Self::UnterminatedQuote { offset }
            | Self::UnterminatedRegex { offset }
            | Self::EmptyGroup { offset }
            | Self::UnclosedGroup { offset }
            | Self::UnexpectedClosingParen { offset }
            | Self::UnexpectedToken { offset, .. }
            | Self::UnexpectedEnd { offset, .. }
            | Self::UnsupportedField { offset, .. }
            | Self::EmptyFieldValue { offset, .. }
            | Self::UnsupportedPattern { offset, .. } => Some(*offset),
        }
    }
}

/// Explicit opt-in parser for the versioned structured query AST.
pub fn parse_query_ast(input: &str) -> Result<QueryAst, QueryAstError> {
    if input.len() > MAX_QUERY_AST_INPUT_BYTES {
        return Err(QueryAstError::InputTooLong {
            bytes: input.len(),
            limit: MAX_QUERY_AST_INPUT_BYTES,
        });
    }
    let tokens = lex(input)?;
    if tokens.is_empty() {
        return Err(QueryAstError::EmptyQuery);
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        input_len: input.len(),
    };
    let root = parser.parse_or(0)?;
    if let Some(token) = parser.peek() {
        let err = match &token.kind {
            TokenKind::RParen => QueryAstError::UnexpectedClosingParen {
                offset: token.offset,
            },
            TokenKind::LParen => QueryAstError::UnexpectedToken {
                token: "(".into(),
                offset: token.offset,
            },
            TokenKind::Word(word) => QueryAstError::UnexpectedToken {
                token: word.clone(),
                offset: token.offset,
            },
        };
        return Err(err);
    }
    Ok(QueryAst {
        version: QUERY_AST_VERSION,
        root,
    })
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    offset: usize,
}

#[derive(Debug, Clone)]
enum TokenKind {
    Word(String),
    LParen,
    RParen,
}

fn flush_word(tokens: &mut Vec<Token>, cur: &mut String, cur_offset: &mut Option<usize>) {
    if let Some(offset) = cur_offset.take() {
        let word = std::mem::take(cur);
        if !word.is_empty() {
            tokens.push(Token {
                kind: TokenKind::Word(word),
                offset,
            });
        }
    }
}

/// Lexer compatible with the legacy tokenizer for quotes/escapes, plus
/// structural parentheses outside quotes/regex and byte offsets for typed
/// errors. Backslashes protect the next character and are retained in the
/// token text (matching `parse_query`); malformed quotes/regex are errors
/// here instead of legacy graceful degradation.
fn lex(input: &str) -> Result<Vec<Token>, QueryAstError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut cur_offset: Option<usize> = None;
    let mut in_quote = false;
    let mut quote_offset = 0usize;
    let mut in_regex = false;
    let mut regex_offset = 0usize;
    let mut escaped = false;

    for (idx, c) in input.char_indices() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => {
                if cur_offset.is_none() {
                    cur_offset = Some(idx);
                }
                cur.push('\\');
                escaped = true;
            }
            '"' if !in_regex => {
                if cur_offset.is_none() {
                    cur_offset = Some(idx);
                }
                if !in_quote {
                    quote_offset = idx;
                    in_quote = true;
                } else {
                    in_quote = false;
                }
                cur.push('"');
            }
            '/' if !in_quote && !in_regex && cur.is_empty() => {
                if cur_offset.is_none() {
                    cur_offset = Some(idx);
                }
                regex_offset = idx;
                in_regex = true;
                cur.push('/');
            }
            '/' if !in_quote && in_regex => {
                in_regex = false;
                cur.push('/');
            }
            '(' | ')' if !in_quote && !in_regex => {
                flush_word(&mut tokens, &mut cur, &mut cur_offset);
                tokens.push(Token {
                    kind: if c == '(' {
                        TokenKind::LParen
                    } else {
                        TokenKind::RParen
                    },
                    offset: idx,
                });
            }
            c if c.is_whitespace() && !in_quote && !in_regex => {
                flush_word(&mut tokens, &mut cur, &mut cur_offset);
            }
            c => {
                if cur_offset.is_none() {
                    cur_offset = Some(idx);
                }
                cur.push(c);
            }
        }
    }
    if in_quote {
        return Err(QueryAstError::UnterminatedQuote {
            offset: quote_offset,
        });
    }
    if in_regex {
        return Err(QueryAstError::UnterminatedRegex {
            offset: regex_offset,
        });
    }
    flush_word(&mut tokens, &mut cur, &mut cur_offset);
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    input_len: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_is_keyword(&self, keyword: &str) -> bool {
        matches!(
            self.peek(),
            Some(Token {
                kind: TokenKind::Word(word),
                ..
            }) if word == keyword
        )
    }

    fn consume_keyword(&mut self, keyword: &str) -> bool {
        if self.peek_is_keyword(keyword) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eof_error(&self, expected: &'static str) -> QueryAstError {
        QueryAstError::UnexpectedEnd {
            expected,
            offset: self.input_len,
        }
    }

    fn parse_or(&mut self, depth: usize) -> Result<Expr, QueryAstError> {
        let mut left = self.parse_and(depth)?;
        while self.consume_keyword("OR") {
            let right = self.parse_and(depth)?;
            left = Expr::Or {
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self, depth: usize) -> Result<Expr, QueryAstError> {
        let mut left = self.parse_not(depth)?;
        loop {
            if self.consume_keyword("AND") {
                let right = self.parse_not(depth)?;
                left = Expr::And {
                    left: Box::new(left),
                    right: Box::new(right),
                };
                continue;
            }
            // Stop at EOF, a closing group, or OR (handled by parse_or).
            let Some(token) = self.peek() else {
                break;
            };
            match &token.kind {
                TokenKind::RParen => break,
                TokenKind::Word(word) if word == "OR" => break,
                TokenKind::Word(word) if word == "AND" => break,
                // Adjacency (including before NOT and "(") is implicit AND,
                // preserving legacy default text such as `foo bar`.
                TokenKind::LParen | TokenKind::Word(_) => {
                    let right = self.parse_not(depth)?;
                    left = Expr::And {
                        left: Box::new(left),
                        right: Box::new(right),
                    };
                }
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self, depth: usize) -> Result<Expr, QueryAstError> {
        let Some(token) = self.peek() else {
            return Err(self.eof_error("expression"));
        };
        if matches!(
            &token.kind,
            TokenKind::Word(word) if word == "NOT"
        ) {
            let offset = token.offset;
            self.pos += 1;
            let next_depth = depth + 1;
            if next_depth > MAX_QUERY_AST_DEPTH {
                return Err(QueryAstError::NestingTooDeep {
                    limit: MAX_QUERY_AST_DEPTH,
                    offset,
                });
            }
            let inner = self.parse_not(next_depth)?;
            return Ok(Expr::Not {
                inner: Box::new(inner),
            });
        }
        self.parse_primary(depth)
    }

    fn parse_primary(&mut self, depth: usize) -> Result<Expr, QueryAstError> {
        let Some(token) = self.peek().cloned() else {
            return Err(self.eof_error("expression"));
        };
        match token.kind {
            TokenKind::LParen => {
                self.pos += 1;
                if let Some(Token {
                    kind: TokenKind::RParen,
                    offset,
                }) = self.peek()
                {
                    return Err(QueryAstError::EmptyGroup { offset: *offset });
                }
                let next_depth = depth + 1;
                if next_depth > MAX_QUERY_AST_DEPTH {
                    return Err(QueryAstError::NestingTooDeep {
                        limit: MAX_QUERY_AST_DEPTH,
                        offset: token.offset,
                    });
                }
                let inner = self.parse_or(next_depth)?;
                match self.peek() {
                    Some(Token {
                        kind: TokenKind::RParen,
                        ..
                    }) => {
                        self.pos += 1;
                        Ok(inner)
                    }
                    None => Err(QueryAstError::UnclosedGroup {
                        offset: token.offset,
                    }),
                    Some(_) => Err(QueryAstError::UnclosedGroup {
                        offset: token.offset,
                    }),
                }
            }
            TokenKind::RParen => Err(QueryAstError::UnexpectedClosingParen {
                offset: token.offset,
            }),
            TokenKind::Word(word) => {
                if word == "AND" || word == "OR" || word == "NOT" {
                    return Err(QueryAstError::UnexpectedToken {
                        token: word,
                        offset: token.offset,
                    });
                }
                self.pos += 1;
                parse_term(&word, token.offset)
            }
        }
    }
}

fn is_field_key(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Split `key:value` at the first unescaped ':' outside quotes, only when the
/// key has field-like shape. Escaped colons and quoted colons stay text.
fn split_field(word: &str) -> Option<(&str, &str)> {
    let mut in_quote = false;
    let mut escaped = false;
    for (i, c) in word.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => in_quote = !in_quote,
            ':' if !in_quote => {
                if i == 0 {
                    return None;
                }
                let key = &word[..i];
                if !is_field_key(key) {
                    return None;
                }
                return Some((key, &word[i + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn unquote(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn text_from_word(word: &str) -> Expr {
    let is_phrase = word.len() >= 2 && word.starts_with('"') && word.ends_with('"');
    Expr::Text {
        pattern: if is_phrase {
            TextPatternKind::Phrase
        } else {
            TextPatternKind::Literal
        },
        value: if is_phrase {
            word[1..word.len() - 1].to_string()
        } else {
            word.to_string()
        },
    }
}

fn parse_term(word: &str, offset: usize) -> Result<Expr, QueryAstError> {
    // Legacy /regex/ syntax is deliberately unsupported in the opt-in AST
    // slice: reject explicitly instead of silently changing it to a literal.
    if word.len() >= 3 && word.starts_with('/') && word.ends_with('/') {
        return Err(QueryAstError::UnsupportedPattern {
            pattern: "regex",
            offset,
        });
    }

    // Legacy negated path/file filter keeps its meaning: -path:x / -file:x.
    if let Some(rest) = word.strip_prefix('-') {
        if let Some((key, raw)) = split_field(rest) {
            if !matches!(key, "path" | "file") {
                return Err(QueryAstError::UnsupportedField {
                    field: key.to_string(),
                    offset,
                });
            }
            let value = unquote(raw);
            if value.is_empty() {
                return Err(QueryAstError::EmptyFieldValue {
                    field: key.to_string(),
                    offset,
                });
            }
            let field = if key == "path" {
                FileField::Path
            } else {
                FileField::File
            };
            return Ok(Expr::Not {
                inner: Box::new(Expr::File {
                    field,
                    value: value.to_string(),
                }),
            });
        }
        // Leading-hyphen words without field syntax stay literal text,
        // preserving legacy `-foo` (and compiler flags such as `-std=c++`).
        return Ok(text_from_word(word));
    }

    if let Some((key, raw)) = split_field(word) {
        let field = match key {
            "file" => FileField::File,
            "path" => FileField::Path,
            other => {
                return Err(QueryAstError::UnsupportedField {
                    field: other.to_string(),
                    offset,
                });
            }
        };
        let value = unquote(raw);
        if value.is_empty() {
            return Err(QueryAstError::EmptyFieldValue {
                field: key.to_string(),
                offset,
            });
        }
        return Ok(Expr::File {
            field,
            value: value.to_string(),
        });
    }
    Ok(text_from_word(word))
}
