//! xref-search: query language and trigram text index.

pub mod candidate;
pub mod query;
pub mod query_ast;
pub mod query_eval;
pub mod trigram;

pub use candidate::Constraint;
pub use query::{parse_query, Pattern, Query, QueryTerm};
pub use query_ast::{
    parse_query_ast, Expr, FileField, QueryAst, QueryAstError, TextPatternKind,
    MAX_QUERY_AST_DEPTH, MAX_QUERY_AST_HEIGHT, MAX_QUERY_AST_INPUT_BYTES, MAX_QUERY_AST_NODES,
    MAX_QUERY_AST_VALUE_BYTES, QUERY_AST_VERSION,
};
pub use query_eval::{
    evaluate_query_ast, validate_query_ast, CompiledQueryAst, EvalError, EvalFile, EvalFileHits,
    EvalHit, EvalMatchedFile, EvalResult, MAX_EVAL_FILES, MAX_EVAL_FILE_BYTES,
    MAX_EVAL_TOTAL_BYTES,
};
pub use trigram::{required_literals, IndexBuilder, TrigramIndex};
