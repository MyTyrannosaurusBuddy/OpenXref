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

use std::collections::{HashMap, HashSet};

use regex::{Regex, RegexBuilder};
use thiserror::Error;

use crate::query_ast::{
    Expr, QueryAst, MAX_QUERY_AST_HEIGHT, MAX_QUERY_AST_NODES, MAX_QUERY_AST_VALUE_BYTES,
    QUERY_AST_VERSION,
};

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

/// Full-file evaluation result plus the unique positive text pattern values
/// whose occurrences contributed to `hits` (used by cursor suffix slicing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalFileHits {
    pub hits: Vec<EvalHit>,
    pub contributors: Vec<String>,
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
    #[error("query AST has {nodes} nodes (limit {limit})")]
    AstNodeLimit { nodes: usize, limit: usize },
    #[error("query AST height is {height} (limit {limit})")]
    AstHeightLimit { height: usize, limit: usize },
    #[error("query AST values total {bytes} bytes (limit {limit})")]
    AstValueByteLimit { bytes: usize, limit: usize },
    #[error("query AST references unknown indexed file id {file_id}")]
    UnknownFileId { file_id: i64 },
    #[error("query AST traversal invariant failed: {context}")]
    AstInvariant { context: &'static str },
    #[error("candidate planning storage error: {message}")]
    CandidatePlanStorage { message: String },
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
    let mut stack: Vec<(&Expr, usize)> = vec![(root, 1)];
    let mut nodes = 0usize;
    let mut value_bytes = 0usize;
    while let Some((expr, depth)) = stack.pop() {
        nodes = nodes.saturating_add(1);
        if nodes > MAX_QUERY_AST_NODES {
            return Err(EvalError::AstNodeLimit {
                nodes,
                limit: MAX_QUERY_AST_NODES,
            });
        }
        if depth > MAX_QUERY_AST_HEIGHT {
            return Err(EvalError::AstHeightLimit {
                height: depth,
                limit: MAX_QUERY_AST_HEIGHT,
            });
        }
        let next_depth = depth.saturating_add(1);
        match expr {
            Expr::Text { value, .. } => {
                if value.is_empty() {
                    return Err(EvalError::EmptyTextPattern);
                }
                value_bytes = value_bytes.saturating_add(value.len());
                if value_bytes > MAX_QUERY_AST_VALUE_BYTES {
                    return Err(EvalError::AstValueByteLimit {
                        bytes: value_bytes,
                        limit: MAX_QUERY_AST_VALUE_BYTES,
                    });
                }
            }
            Expr::File { value, .. } => {
                value_bytes = value_bytes.saturating_add(value.len());
                if value_bytes > MAX_QUERY_AST_VALUE_BYTES {
                    return Err(EvalError::AstValueByteLimit {
                        bytes: value_bytes,
                        limit: MAX_QUERY_AST_VALUE_BYTES,
                    });
                }
                compile_path_pattern(value)?;
            }
            Expr::Not { inner } => stack.push((inner, next_depth)),
            Expr::And { left, right } | Expr::Or { left, right } => {
                stack.push((left, next_depth));
                stack.push((right, next_depth));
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
    /// Unique positive text pattern values whose occurrences contributed to
    /// `hits` through true boolean branches. Used by cursor continuations to
    /// evaluate only a file suffix while preserving full-file AST truth.
    contributors: Vec<String>,
}

fn finish_contributors(acc: &mut Vec<String>, extra: Vec<String>) {
    acc.extend(extra);
    acc.sort();
    acc.dedup();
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

fn pop_truth(values: &mut Vec<Truth>, context: &'static str) -> Result<Truth, EvalError> {
    values.pop().ok_or(EvalError::AstInvariant { context })
}

fn finish_truth(values: &mut Vec<Truth>) -> Result<Truth, EvalError> {
    if values.len() != 1 {
        return Err(EvalError::AstInvariant {
            context: "expression evaluation stack must contain exactly one result",
        });
    }
    values.pop().ok_or(EvalError::AstInvariant {
        context: "expression evaluation result missing",
    })
}

fn eval_expr_on_file(
    root: &Expr,
    path: &str,
    text: &str,
    path_patterns: &HashMap<String, Regex>,
) -> Result<(bool, Vec<EvalHit>, Vec<String>), EvalError> {
    let mut frames = vec![Frame::Eval(root)];
    let mut values: Vec<Truth> = Vec::new();
    while let Some(frame) = frames.pop() {
        match frame {
            Frame::Eval(Expr::Text { value, .. }) => {
                let hits = literal_hits(text, value);
                let contributors = if hits.is_empty() {
                    Vec::new()
                } else {
                    vec![value.clone()]
                };
                values.push(Truth {
                    matched: !hits.is_empty(),
                    hits,
                    contributors,
                });
            }
            Frame::Eval(Expr::File { value, .. }) => {
                let pattern = path_patterns.get(value).ok_or(EvalError::AstInvariant {
                    context: "compiled path pattern missing",
                })?;
                let matched = pattern.is_match(path);
                values.push(Truth {
                    matched,
                    hits: Vec::new(),
                    contributors: Vec::new(),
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
                let inner = pop_truth(&mut values, "evaluation Not operand")?;
                values.push(Truth {
                    matched: !inner.matched,
                    hits: Vec::new(),
                    contributors: Vec::new(),
                });
            }
            Frame::And => {
                let right = pop_truth(&mut values, "evaluation And right operand")?;
                let left = pop_truth(&mut values, "evaluation And left operand")?;
                let matched = left.matched && right.matched;
                let mut hits = Vec::new();
                let mut contributors = Vec::new();
                if matched {
                    finish_hits(&mut hits, left.hits);
                    finish_hits(&mut hits, right.hits);
                    finish_contributors(&mut contributors, left.contributors);
                    finish_contributors(&mut contributors, right.contributors);
                }
                values.push(Truth {
                    matched,
                    hits,
                    contributors,
                });
            }
            Frame::Or => {
                let right = pop_truth(&mut values, "evaluation Or right operand")?;
                let left = pop_truth(&mut values, "evaluation Or left operand")?;
                let matched = left.matched || right.matched;
                let mut hits = Vec::new();
                let mut contributors = Vec::new();
                if matched {
                    if left.matched {
                        finish_hits(&mut hits, left.hits);
                        finish_contributors(&mut contributors, left.contributors);
                    }
                    if right.matched {
                        finish_hits(&mut hits, right.hits);
                        finish_contributors(&mut contributors, right.contributors);
                    }
                }
                values.push(Truth {
                    matched,
                    hits,
                    contributors,
                });
            }
        }
    }
    let value = finish_truth(&mut values)?;
    Ok((value.matched, value.hits, value.contributors))
}

fn collect_file_patterns(root: &Expr) -> Vec<String> {
    let mut patterns = Vec::new();
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        match expr {
            Expr::File { value, .. } => patterns.push(value.clone()),
            Expr::Not { inner } => stack.push(inner),
            Expr::And { left, right } | Expr::Or { left, right } => {
                stack.push(left);
                stack.push(right);
            }
            Expr::Text { .. } => {}
        }
    }
    patterns
}

/// Precompiled exact AST evaluator for streaming arbitrary indexed files
/// without the bounded reference-corpus limits. Path regexes are compiled
/// once and reused; semantics are identical to [`evaluate_query_ast`].
#[derive(Debug, Clone)]
pub struct CompiledQueryAst {
    query: QueryAst,
    path_patterns: HashMap<String, Regex>,
}

impl CompiledQueryAst {
    pub fn compile(query: &QueryAst) -> Result<Self, EvalError> {
        validate_query_ast(query)?;
        let mut path_patterns = HashMap::new();
        for value in collect_file_patterns(&query.root) {
            if let std::collections::hash_map::Entry::Vacant(entry) = path_patterns.entry(value) {
                let regex = compile_path_pattern(entry.key())?;
                entry.insert(regex);
            }
        }
        Ok(Self {
            query: query.clone(),
            path_patterns,
        })
    }

    /// Evaluate one file. `None` means not matched; `Some(hits)` is a matched
    /// file and may contain an empty hit list (pure path/NOT/file-level match).
    pub fn evaluate_file(&self, path: &str, text: &str) -> Result<Option<Vec<EvalHit>>, EvalError> {
        let (matched, hits, _) =
            eval_expr_on_file(&self.query.root, path, text, &self.path_patterns)?;
        Ok(matched.then_some(hits))
    }

    /// Evaluate one file and also return the unique positive text pattern
    /// values whose occurrences contributed to the hit list. Cursor
    /// continuations use these values to evaluate only a suffix slice while
    /// preserving full-file AND/OR/NOT truth.
    pub fn evaluate_file_with_contributors(
        &self,
        path: &str,
        text: &str,
    ) -> Result<Option<EvalFileHits>, EvalError> {
        let (matched, hits, contributors) =
            eval_expr_on_file(&self.query.root, path, text, &self.path_patterns)?;
        Ok(matched.then_some(EvalFileHits { hits, contributors }))
    }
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
    let compiled = CompiledQueryAst::compile(query)?;

    let mut files = Vec::new();
    for file in corpus {
        if let Some(hits) = compiled.evaluate_file(file.path, file.text)? {
            files.push(EvalMatchedFile {
                path: file.path.to_string(),
                hits,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(EvalResult { files })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truth_stack_invariants_return_typed_errors() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        let missing = catch_unwind(AssertUnwindSafe(|| {
            let mut values = Vec::new();
            pop_truth(&mut values, "test missing operand")
        }));
        assert!(matches!(
            missing,
            Ok(Err(EvalError::AstInvariant {
                context: "test missing operand"
            }))
        ));

        let truth = || Truth {
            matched: true,
            hits: Vec::new(),
            contributors: Vec::new(),
        };
        for mut stack in [Vec::new(), vec![truth(), truth()]] {
            let result = catch_unwind(AssertUnwindSafe(|| finish_truth(&mut stack)));
            assert!(matches!(result, Ok(Err(EvalError::AstInvariant { .. }))));
        }
        let mut single = vec![truth()];
        assert!(finish_truth(&mut single).unwrap().matched);
        assert!(single.is_empty());
    }
}
