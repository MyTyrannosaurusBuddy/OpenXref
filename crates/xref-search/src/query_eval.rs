//! Minimal reference semantics for the opt-in query AST v1 (#37).
//!
//! Library-only and intentionally not wired to HTTP/CLI/trigram. The contract
//! is documented in `docs/query-eval.md`:
//!
//! - `file:`/`path:` are file-level, case-insensitive unanchored path regex
//!   predicates (both fields are synonyms, matching legacy filters).
//! - `Text` literal/phrase terms are exact, case-sensitive, UTF-8 byte
//!   substring occurrences (non-overlapping leftmost).
//! - Boolean `AND`/`OR`/`NOT` combine truth per file only. Adjacent text terms
//!   are therefore satisfied by the same file even when on different lines;
//!   terms in different files never combine. Evidence contains only positive
//!   text occurrences from branches that evaluated true; negation contributes
//!   no positive hits. A file may match with an empty hit list (pure filter,
//!   negated-only, filter-satisfied OR branch, or double negation).
//!
//! Traversal is iterative and never assumes the parser's 32-level syntax
//! nesting limit equals AST height (implicit `AND` chains can be deeper).

use std::collections::HashSet;

use regex::{Regex, RegexBuilder};
use thiserror::Error;

use crate::query_ast::{Expr, QueryAst, QUERY_AST_VERSION};

pub const MAX_EVAL_FILES: usize = 64;
pub const MAX_EVAL_FILE_BYTES: usize = 64 * 1024;
pub const MAX_EVAL_TOTAL_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct EvalFile<'a> {
    pub path: &'a str,
    pub text: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvalHit {
    pub start_byte: usize,
    pub end_byte: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalMatchedFile {
    pub path: String,
    pub hits: Vec<EvalHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvalResult {
    pub files: Vec<EvalMatchedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EvalError {
    #[error("unsupported query AST version {version} (expected {expected})")]
    UnsupportedVersion { version: u32, expected: u32 },
    #[error("query text pattern must not be empty")]
    EmptyTextPattern,
    #[error("invalid path pattern {value:?}: {message}")]
    InvalidPathPattern { value: String, message: String },
    #[error("corpus has {files} files (limit {limit})")]
    CorpusFileLimit { files: usize, limit: usize },
    #[error("corpus has {bytes} bytes (limit {limit})")]
    CorpusByteLimit { bytes: usize, limit: usize },
    #[error("file {path:?} has {bytes} bytes (limit {limit})")]
    FileTooLarge {
        path: String,
        bytes: usize,
        limit: usize,
    },
    #[error("duplicate corpus file path {path:?}")]
    DuplicatePath { path: String },
}

fn compile_path_pattern(value: &str) -> Result<Regex, EvalError> {
    RegexBuilder::new(value)
        .case_insensitive(true)
        .build()
        .map_err(|error| EvalError::InvalidPathPattern {
            value: value.to_string(),
            message: error.to_string(),
        })
}

/// Validate an AST against the same typed version/pattern rules used by
/// evaluation. Exposed so candidate planning and reference evaluation reject
/// invalid queries identically.
pub fn validate_query_ast(query: &QueryAst) -> Result<(), EvalError> {
    if query.version != QUERY_AST_VERSION {
        return Err(EvalError::UnsupportedVersion {
            version: query.version,
            expected: QUERY_AST_VERSION,
        });
    }
    validate_ast(&query.root)
}

fn validate_ast(root: &Expr) -> Result<(), EvalError> {
    let mut stack: Vec<&Expr> = vec![root];
    while let Some(expr) = stack.pop() {
        match expr {
            Expr::Text { value, .. } => {
                if value.is_empty() {
                    return Err(EvalError::EmptyTextPattern);
                }
            }
            Expr::File { value, .. } => {
                compile_path_pattern(value)?;
            }
            Expr::Not { inner } => stack.push(inner),
            Expr::And { left, right } | Expr::Or { left, right } => {
                stack.push(left);
                stack.push(right);
            }
        }
    }
    Ok(())
}

fn validate_corpus(corpus: &[EvalFile<'_>]) -> Result<(), EvalError> {
    if corpus.len() > MAX_EVAL_FILES {
        return Err(EvalError::CorpusFileLimit {
            files: corpus.len(),
            limit: MAX_EVAL_FILES,
        });
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(corpus.len());
    let mut total = 0usize;
    for file in corpus {
        if !seen.insert(file.path) {
            return Err(EvalError::DuplicatePath {
                path: file.path.to_string(),
            });
        }
        if file.text.len() > MAX_EVAL_FILE_BYTES {
            return Err(EvalError::FileTooLarge {
                path: file.path.to_string(),
                bytes: file.text.len(),
                limit: MAX_EVAL_FILE_BYTES,
            });
        }
        total = total.saturating_add(file.text.len());
        if total > MAX_EVAL_TOTAL_BYTES {
            return Err(EvalError::CorpusByteLimit {
                bytes: total,
                limit: MAX_EVAL_TOTAL_BYTES,
            });
        }
    }
    Ok(())
}

fn literal_hits(text: &str, needle: &str) -> Vec<EvalHit> {
    text.match_indices(needle)
        .map(|(start, _)| EvalHit {
            start_byte: start,
            end_byte: start + needle.len(),
        })
        .collect()
}

struct Truth {
    matched: bool,
    hits: Vec<EvalHit>,
}

enum Frame<'a> {
    Eval(&'a Expr),
    And,
    Or,
    Not,
}

fn finish_hits(acc: &mut Vec<EvalHit>, extra: Vec<EvalHit>) {
    acc.extend(extra);
    acc.sort();
    acc.dedup();
}

fn eval_expr_on_file(
    root: &Expr,
    path: &str,
    text: &str,
) -> Result<(bool, Vec<EvalHit>), EvalError> {
    let mut frames = vec![Frame::Eval(root)];
    let mut values: Vec<Truth> = Vec::new();
    while let Some(frame) = frames.pop() {
        match frame {
            Frame::Eval(Expr::Text { value, .. }) => {
                let hits = literal_hits(text, value);
                values.push(Truth {
                    matched: !hits.is_empty(),
                    hits,
                });
            }
            Frame::Eval(Expr::File { value, .. }) => {
                let matched = compile_path_pattern(value)?.is_match(path);
                values.push(Truth {
                    matched,
                    hits: Vec::new(),
                });
            }
            Frame::Eval(Expr::Not { inner }) => {
                frames.push(Frame::Not);
                frames.push(Frame::Eval(inner));
            }
            Frame::Eval(Expr::And { left, right }) => {
                frames.push(Frame::And);
                frames.push(Frame::Eval(right));
                frames.push(Frame::Eval(left));
            }
            Frame::Eval(Expr::Or { left, right }) => {
                frames.push(Frame::Or);
                frames.push(Frame::Eval(right));
                frames.push(Frame::Eval(left));
            }
            Frame::Not => {
                let inner = values.pop().expect("balanced Not operand");
                values.push(Truth {
                    matched: !inner.matched,
                    hits: Vec::new(),
                });
            }
            Frame::And => {
                let right = values.pop().expect("balanced And right operand");
                let left = values.pop().expect("balanced And left operand");
                let matched = left.matched && right.matched;
                let mut hits = Vec::new();
                if matched {
                    finish_hits(&mut hits, left.hits);
                    finish_hits(&mut hits, right.hits);
                }
                values.push(Truth { matched, hits });
            }
            Frame::Or => {
                let right = values.pop().expect("balanced Or right operand");
                let left = values.pop().expect("balanced Or left operand");
                let matched = left.matched || right.matched;
                let mut hits = Vec::new();
                if matched {
                    if left.matched {
                        finish_hits(&mut hits, left.hits);
                    }
                    if right.matched {
                        finish_hits(&mut hits, right.hits);
                    }
                }
                values.push(Truth { matched, hits });
            }
        }
    }
    let value = values.pop().expect("balanced expression result");
    assert!(values.is_empty(), "unexpected extra evaluation values");
    Ok((value.matched, value.hits))
}

/// Evaluate an opt-in AST against a bounded in-memory corpus.
///
/// Returns only matched files, sorted by path. Each matched file's `hits`
/// contains positive text occurrence byte ranges (sorted/deduplicated); an
/// empty `hits` list is a valid file-level match without text evidence.
pub fn evaluate_query_ast(
    query: &QueryAst,
    corpus: &[EvalFile<'_>],
) -> Result<EvalResult, EvalError> {
    validate_query_ast(query)?;
    validate_corpus(corpus)?;

    let mut files = Vec::new();
    for file in corpus {
        let (matched, hits) = eval_expr_on_file(&query.root, file.path, file.text)?;
        if matched {
            files.push(EvalMatchedFile {
                path: file.path.to_string(),
                hits,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(EvalResult { files })
}
