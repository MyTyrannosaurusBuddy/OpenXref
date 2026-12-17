//! Reference evaluation semantics + independent small oracle tests (#37).

use std::collections::BTreeMap;

use regex::RegexBuilder;
use xref_search::{
    evaluate_query_ast, parse_query, parse_query_ast, EvalError, EvalFile, Expr, QueryAst,
    MAX_EVAL_FILES, MAX_EVAL_FILE_BYTES, MAX_EVAL_TOTAL_BYTES,
};

const CORPUS: &[(&str, &str)] = &[
    (
        "src/a.c",
        "int alpha(void) { return 1; }\nint beta(void) { return alpha() + needle; }\nint gamma(void) { return needle; }\n",
    ),
    ("src/same.txt", "alpha needle alpha\n"),
    ("src/split.txt", "alpha\nneedle\n"),
    ("src/only_a.txt", "alpha only\n"),
    ("src/only_b.txt", "needle only\n"),
    ("src/types.h", "typedef int alpha;\n"),
    ("src/upper.txt", "ALPHA\n"),
    ("src/cat.txt", "猫 狗 猫\nquoted phrase here\n\"quoted\"\n"),
    ("docs/note.md", "quoted phrase\n猫\n"),
    ("docs/alpha.md", "alpha doc\n"),
    ("test/check.txt", "forbidden alpha 猫\n"),
    ("test/local.h", "forbidden 狗\n"),
];

fn corpus_files() -> Vec<EvalFile<'static>> {
    CORPUS
        .iter()
        .map(|(path, text)| EvalFile { path, text })
        .collect()
}

fn matched_paths(result: &xref_search::EvalResult) -> Vec<&str> {
    result.files.iter().map(|f| f.path.as_str()).collect()
}

fn hit_slices<'a>(text: &'a str, result: &xref_search::EvalResult, path: &str) -> Vec<&'a str> {
    let file = result
        .files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("missing matched file {path}"));
    file.hits
        .iter()
        .map(|h| &text[h.start_byte..h.end_byte])
        .collect()
}

// ---------------------------------------------------------------------------
// Independent small oracle: recursive truth/evidence over the parsed AST,
// manual byte-boundary literal scanning, and a tiny path-pattern matcher for
// the fixed fixture patterns. It does not call query_eval code.
// ---------------------------------------------------------------------------

fn oracle_path_matches(pattern: &str, path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    match pattern {
        "src/" | "docs/" | "test/" => path.contains(pattern),
        r"\.h$" => path.ends_with(".h"),
        other => panic!("oracle does not support path pattern {other:?}"),
    }
}

fn oracle_literal_hits(text: &str, needle: &str) -> Vec<(usize, usize)> {
    assert!(!needle.is_empty());
    let hay = text.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + needle_bytes.len() <= hay.len() {
        if &hay[i..i + needle_bytes.len()] == needle_bytes {
            out.push((i, i + needle_bytes.len()));
            i += needle_bytes.len();
        } else {
            i += text[i..].chars().next().unwrap().len_utf8();
        }
    }
    out
}

fn oracle_merge(a: Vec<(usize, usize)>, b: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    let mut out = a;
    out.extend(b);
    out.sort();
    out.dedup();
    out
}

fn oracle_eval(expr: &Expr, path: &str, text: &str) -> (bool, Vec<(usize, usize)>) {
    match expr {
        Expr::Text { value, .. } => {
            let hits = oracle_literal_hits(text, value);
            (!hits.is_empty(), hits)
        }
        Expr::File { value, .. } => (oracle_path_matches(value, path), Vec::new()),
        Expr::Not { inner } => (!oracle_eval(inner, path, text).0, Vec::new()),
        Expr::And { left, right } => {
            let (lt, lh) = oracle_eval(left, path, text);
            let (rt, rh) = oracle_eval(right, path, text);
            if lt && rt {
                (true, oracle_merge(lh, rh))
            } else {
                (false, Vec::new())
            }
        }
        Expr::Or { left, right } => {
            let (lt, lh) = oracle_eval(left, path, text);
            let (rt, rh) = oracle_eval(right, path, text);
            let matched = lt || rt;
            let mut hits = Vec::new();
            if matched {
                if lt {
                    hits = oracle_merge(hits, lh);
                }
                if rt {
                    hits = oracle_merge(hits, rh);
                }
            }
            (matched, hits)
        }
    }
}

fn oracle_run(ast: &QueryAst, corpus: &[EvalFile<'_>]) -> BTreeMap<String, Vec<(usize, usize)>> {
    let mut out = BTreeMap::new();
    for file in corpus {
        let (matched, hits) = oracle_eval(&ast.root, file.path, file.text);
        if matched {
            out.insert(file.path.to_string(), hits);
        }
    }
    out
}

fn production_map(result: &xref_search::EvalResult) -> BTreeMap<String, Vec<(usize, usize)>> {
    result
        .files
        .iter()
        .map(|f| {
            (
                f.path.clone(),
                f.hits.iter().map(|h| (h.start_byte, h.end_byte)).collect(),
            )
        })
        .collect()
}

const DIFFERENTIAL_QUERIES: &[&str] = &[
    "alpha",
    "alpha AND beta",
    "alpha AND needle",
    "alpha AND forbidden",
    "alpha AND NOT forbidden",
    "NOT forbidden",
    "NOT NOT alpha",
    "alpha OR alpha",
    "alpha AND needle OR file:docs/",
    "alpha AND (needle OR file:docs/)",
    "file:src/",
    "path:\\.h$",
    "file:src/ AND path:\\.h$",
    "file:docs/ OR alpha",
    "NOT file:src/",
    "\"quoted phrase\"",
    "猫",
    "猫 AND 狗",
    "\"猫 狗\"",
    "\"quoted\" AND 猫",
    "file:src/ AND NOT path:\\.h$",
];

#[test]
fn independent_oracle_agrees_on_all_boolean_text_and_filter_cases() {
    let corpus = corpus_files();
    for input in DIFFERENTIAL_QUERIES {
        let ast = parse_query_ast(input).unwrap_or_else(|e| panic!("parse {input:?}: {e}"));
        let actual =
            evaluate_query_ast(&ast, &corpus).unwrap_or_else(|e| panic!("eval {input:?}: {e}"));
        assert_eq!(
            production_map(&actual),
            oracle_run(&ast, &corpus),
            "oracle mismatch for {input:?}"
        );
    }
}

#[test]
fn text_and_combines_within_one_file_only_across_lines() {
    let corpus = corpus_files();
    let ast = parse_query_ast("alpha AND beta").unwrap();
    let result = evaluate_query_ast(&ast, &corpus).unwrap();
    assert_eq!(matched_paths(&result), vec!["src/a.c"]);
    let hits = hit_slices(CORPUS[0].1, &result, "src/a.c");
    assert_eq!(
        hits,
        vec!["alpha", "beta", "alpha"],
        "both patterns anywhere in the same file are positive evidence"
    );

    // Same line (same.txt) and different lines (split.txt) both satisfy AND;
    // only_a + only_b across two files never combine.
    let ast = parse_query_ast("alpha AND needle").unwrap();
    let result = evaluate_query_ast(&ast, &corpus).unwrap();
    assert_eq!(
        matched_paths(&result),
        vec!["src/a.c", "src/same.txt", "src/split.txt"]
    );
    assert!(!matched_paths(&result).contains(&"src/only_a.txt"));
    assert!(!matched_paths(&result).contains(&"src/only_b.txt"));
    assert_eq!(
        hit_slices("alpha needle alpha\n", &result, "src/same.txt"),
        vec!["alpha", "needle", "alpha"]
    );
    assert_eq!(
        hit_slices("alpha\nneedle\n", &result, "src/split.txt"),
        vec!["alpha", "needle"]
    );
}

#[test]
fn negation_pure_filters_and_mixed_or_return_explicit_empty_evidence() {
    let corpus = corpus_files();

    // Pure file filter: matched files carry an empty hit list (file-level match).
    let result = evaluate_query_ast(&parse_query_ast("file:src/").unwrap(), &corpus).unwrap();
    assert!(result.files.iter().all(|f| f.hits.is_empty()));
    assert_eq!(
        matched_paths(&result),
        vec![
            "src/a.c",
            "src/cat.txt",
            "src/only_a.txt",
            "src/only_b.txt",
            "src/same.txt",
            "src/split.txt",
            "src/types.h",
            "src/upper.txt",
        ]
    );

    // Negation-only matches without positive text evidence.
    let result = evaluate_query_ast(&parse_query_ast("NOT forbidden").unwrap(), &corpus).unwrap();
    assert_eq!(result.files.len(), CORPUS.len() - 2);
    assert!(result.files.iter().all(|f| f.hits.is_empty()));

    // alpha AND NOT forbidden returns alpha hits for allowed files only; the
    // negated term contributes no positive evidence.
    let result = evaluate_query_ast(
        &parse_query_ast("alpha AND NOT forbidden").unwrap(),
        &corpus,
    )
    .unwrap();
    assert_eq!(
        matched_paths(&result),
        vec![
            "docs/alpha.md",
            "src/a.c",
            "src/only_a.txt",
            "src/same.txt",
            "src/split.txt",
            "src/types.h",
        ]
    );
    for file in &result.files {
        let text = corpus.iter().find(|f| f.path == file.path).unwrap().text;
        assert!(
            file.hits
                .iter()
                .all(|h| &text[h.start_byte..h.end_byte] == "alpha"),
            "unexpected evidence in {}: {:?}",
            file.path,
            file.hits
        );
    }

    // Mixed OR: pure-filter branch yields empty evidence; text branches yield
    // their positive occurrences.
    let result =
        evaluate_query_ast(&parse_query_ast("file:docs/ OR alpha").unwrap(), &corpus).unwrap();
    let docs_note = result
        .files
        .iter()
        .find(|f| f.path == "docs/note.md")
        .expect("docs filter-only match");
    assert!(docs_note.hits.is_empty());
    let docs_alpha = result
        .files
        .iter()
        .find(|f| f.path == "docs/alpha.md")
        .unwrap();
    assert_eq!(docs_alpha.hits.len(), 1);
    assert_eq!(
        &"alpha doc\n"[docs_alpha.hits[0].start_byte..docs_alpha.hits[0].end_byte],
        "alpha"
    );

    // Double negation preserves truth but carries no positive text evidence.
    let result = evaluate_query_ast(&parse_query_ast("NOT NOT alpha").unwrap(), &corpus).unwrap();
    assert!(result.files.iter().all(|f| f.hits.is_empty()));
    assert!(result.files.iter().any(|f| f.path == "src/a.c"));

    // Duplicate OR branches dedupe identical occurrence ranges.
    let single = evaluate_query_ast(&parse_query_ast("alpha").unwrap(), &corpus).unwrap();
    let duplicate =
        evaluate_query_ast(&parse_query_ast("alpha OR alpha").unwrap(), &corpus).unwrap();
    assert_eq!(single, duplicate);
}

#[test]
fn quotes_unicode_and_case_sensitivity_have_exact_byte_ranges() {
    let corpus = corpus_files();

    let result =
        evaluate_query_ast(&parse_query_ast("\"quoted phrase\"").unwrap(), &corpus).unwrap();
    assert_eq!(matched_paths(&result), vec!["docs/note.md", "src/cat.txt"]);
    for file in &result.files {
        let text = corpus.iter().find(|f| f.path == file.path).unwrap().text;
        assert_eq!(file.hits.len(), 1);
        let hit = &file.hits[0];
        assert_eq!(&text[hit.start_byte..hit.end_byte], "quoted phrase");
    }

    // Unicode literal is matched as UTF-8 bytes; repeated occurrences are
    // reported with exact byte offsets and same-line evidence is preserved.
    let result = evaluate_query_ast(&parse_query_ast("猫").unwrap(), &corpus).unwrap();
    assert_eq!(
        matched_paths(&result),
        vec!["docs/note.md", "src/cat.txt", "test/check.txt"]
    );
    let cat_text = corpus
        .iter()
        .find(|f| f.path == "src/cat.txt")
        .unwrap()
        .text;
    assert_eq!(
        hit_slices(cat_text, &result, "src/cat.txt"),
        vec!["猫", "猫"]
    );
    let test_text = corpus
        .iter()
        .find(|f| f.path == "test/check.txt")
        .unwrap()
        .text;
    assert_eq!(hit_slices(test_text, &result, "test/check.txt"), vec!["猫"]);
    let note_text = corpus
        .iter()
        .find(|f| f.path == "docs/note.md")
        .unwrap()
        .text;
    assert_eq!(hit_slices(note_text, &result, "docs/note.md"), vec!["猫"]);

    // Phrase containing CJK + space + CJK is exact; AND across the same file
    // is file-level.
    let result = evaluate_query_ast(&parse_query_ast("\"猫 狗\"").unwrap(), &corpus).unwrap();
    assert_eq!(matched_paths(&result), vec!["src/cat.txt"]);
    let result = evaluate_query_ast(&parse_query_ast("猫 AND 狗").unwrap(), &corpus).unwrap();
    assert_eq!(matched_paths(&result), vec!["src/cat.txt"]);
    assert_eq!(
        hit_slices(cat_text, &result, "src/cat.txt"),
        vec!["猫", "狗", "猫"]
    );

    // AST v1 text patterns are case-sensitive; uppercase ALPHA does not match.
    let result = evaluate_query_ast(&parse_query_ast("alpha").unwrap(), &corpus).unwrap();
    assert!(!matched_paths(&result).contains(&"src/upper.txt"));
    let result = evaluate_query_ast(&parse_query_ast("ALPHA").unwrap(), &corpus).unwrap();
    assert_eq!(matched_paths(&result), vec!["src/upper.txt"]);
}

/// Tiny independent legacy matcher mirroring the documented platform
/// behavior: case-insensitive file-level AND over all patterns, file filters
/// and excluded paths are case-insensitive unanchored regexes. It callers the
/// legacy parser, not the AST evaluator or evaluator module.
fn legacy_matches(query: &xref_search::Query, path: &str, text: &str) -> bool {
    let flags = !query.case_sensitive;
    if !query.patterns().all(|pattern| {
        let expr = match pattern {
            xref_search::Pattern::Substring(s) | xref_search::Pattern::Phrase(s) => {
                regex::escape(s)
            }
            xref_search::Pattern::Regex(r) => r.clone(),
        };
        RegexBuilder::new(&expr)
            .case_insensitive(flags)
            .build()
            .unwrap()
            .is_match(text)
    }) {
        return false;
    }
    if !query.file_filters().all(|f| {
        RegexBuilder::new(f)
            .case_insensitive(true)
            .build()
            .unwrap()
            .is_match(path)
    }) {
        return false;
    }
    !query.neg_paths().any(|f| {
        RegexBuilder::new(f)
            .case_insensitive(true)
            .build()
            .unwrap()
            .is_match(path)
    })
}

#[test]
fn legacy_mode_contract_is_unchanged() {
    let legacy_corpus = [
        ("src/a.c", "ALPHA beta\n"),
        ("src/other.c", "alpha only\n"),
        ("test/a.c", "alpha beta\n"),
        ("src/phrase.c", "\"quoted phrase\" -foo\n"),
    ];
    let paths = |input: &str| -> Vec<&'static str> {
        let q = parse_query(input);
        legacy_corpus
            .iter()
            .filter(|(path, text)| legacy_matches(&q, path, text))
            .map(|(path, _)| *path)
            .collect()
    };
    // Old default is case-insensitive file-level AND, and case: flag works.
    assert!(!parse_query("alpha beta").case_sensitive);
    assert_eq!(paths("alpha beta"), vec!["src/a.c", "test/a.c"]);
    // -foo stays a literal pattern, not negation.
    assert_eq!(
        parse_query("-foo").patterns().cloned().collect::<Vec<_>>(),
        vec![xref_search::Pattern::Substring("-foo".into())]
    );
    assert_eq!(paths("-foo"), vec!["src/phrase.c"]);
    // -path: excludes paths; file:/path: filter by regex.
    assert_eq!(paths("alpha -path:test/"), vec!["src/a.c", "src/other.c"]);
    assert_eq!(paths("alpha file:src/"), vec!["src/a.c", "src/other.c"]);
    assert_eq!(paths("\"quoted phrase\""), vec!["src/phrase.c"]);
    // New AST v1 remains stricter (case-sensitive) and sees the same corpus
    // differently only by its explicit documented contract.
    let ast_files: Vec<EvalFile> = legacy_corpus
        .iter()
        .map(|(path, text)| EvalFile { path, text })
        .collect();
    let ast = parse_query_ast("alpha AND beta").unwrap();
    let result = evaluate_query_ast(&ast, &ast_files).unwrap();
    assert!(result.files.iter().any(|f| f.path == "test/a.c"));
    assert!(!result.files.iter().any(|f| f.path == "src/a.c"));
}

#[test]
fn iterative_traversal_supports_ast_height_beyond_syntax_nesting_limit() {
    // The parser's 32 limit counts syntax nesting (groups/NOT), not implicit
    // AND chain height: 45 terms produce a 44-level left-deep AST.
    let input = vec!["x"; 45].join(" ");
    let ast = parse_query_ast(&input).unwrap();
    let corpus = [EvalFile {
        path: "a.txt",
        text: "x\n",
    }];
    let result = evaluate_query_ast(&ast, &corpus).unwrap();
    assert_eq!(result.files.len(), 1);
    assert_eq!(result.files[0].hits.len(), 1);

    // Parenthesized syntax nesting is still capped at 32 by the parser.
    let deep_syntax = format!("{}x{}", "(".repeat(33), ")".repeat(33));
    assert_eq!(
        parse_query_ast(&deep_syntax).unwrap_err().kind(),
        "nesting_too_deep"
    );

    // Build a much taller AST programmatically (512 left-deep ANDs) to prove
    // evaluation traversal is iterative and does not assume height <= 32.
    let literal = Expr::Text {
        pattern: xref_search::TextPatternKind::Literal,
        value: "x".into(),
    };
    let mut expr = literal.clone();
    for _ in 0..512 {
        expr = Expr::And {
            left: Box::new(expr),
            right: Box::new(literal.clone()),
        };
    }
    let ast = QueryAst {
        version: xref_search::QUERY_AST_VERSION,
        root: expr,
    };
    let result = evaluate_query_ast(&ast, &corpus).unwrap();
    assert_eq!(result.files[0].hits.len(), 1);
}

#[test]
fn evaluator_bounds_and_typed_errors_are_explicit() {
    let corpus = [EvalFile {
        path: "a.txt",
        text: "x",
    }];

    let bad_version = QueryAst {
        version: xref_search::QUERY_AST_VERSION + 1,
        root: Expr::Text {
            pattern: xref_search::TextPatternKind::Literal,
            value: "x".into(),
        },
    };
    assert_eq!(
        evaluate_query_ast(&bad_version, &corpus),
        Err(EvalError::UnsupportedVersion {
            version: xref_search::QUERY_AST_VERSION + 1,
            expected: xref_search::QUERY_AST_VERSION,
        })
    );

    let empty = parse_query_ast("\"\"").unwrap();
    assert_eq!(
        evaluate_query_ast(&empty, &corpus),
        Err(EvalError::EmptyTextPattern)
    );

    let invalid_path = parse_query_ast("file:\"[\"").unwrap();
    assert!(matches!(
        evaluate_query_ast(&invalid_path, &corpus),
        Err(EvalError::InvalidPathPattern { .. })
    ));

    let duplicate = [
        EvalFile {
            path: "a.txt",
            text: "x",
        },
        EvalFile {
            path: "a.txt",
            text: "y",
        },
    ];
    assert_eq!(
        evaluate_query_ast(&parse_query_ast("x").unwrap(), &duplicate),
        Err(EvalError::DuplicatePath {
            path: "a.txt".into(),
        })
    );

    let names: Vec<String> = (0..MAX_EVAL_FILES + 1).map(|i| format!("f{i}")).collect();
    let too_many: Vec<EvalFile> = names
        .iter()
        .map(|name| EvalFile {
            path: name.as_str(),
            text: "",
        })
        .collect();
    assert_eq!(
        evaluate_query_ast(&parse_query_ast("x").unwrap(), &too_many),
        Err(EvalError::CorpusFileLimit {
            files: MAX_EVAL_FILES + 1,
            limit: MAX_EVAL_FILES,
        })
    );

    let big = "a".repeat(MAX_EVAL_FILE_BYTES + 1);
    assert_eq!(
        evaluate_query_ast(
            &parse_query_ast("a").unwrap(),
            &[EvalFile {
                path: "big.txt",
                text: &big,
            }],
        ),
        Err(EvalError::FileTooLarge {
            path: "big.txt".into(),
            bytes: MAX_EVAL_FILE_BYTES + 1,
            limit: MAX_EVAL_FILE_BYTES,
        })
    );

    let chunk = "a".repeat(MAX_EVAL_FILE_BYTES);
    let names: Vec<String> = (0..17).map(|i| format!("t{i}")).collect();
    let total_over: Vec<EvalFile> = names
        .iter()
        .map(|name| EvalFile {
            path: name.as_str(),
            text: &chunk,
        })
        .collect();
    assert!(total_over.iter().map(|f| f.text.len()).sum::<usize>() > MAX_EVAL_TOTAL_BYTES);
    assert!(matches!(
        evaluate_query_ast(&parse_query_ast("a").unwrap(), &total_over),
        Err(EvalError::CorpusByteLimit { .. })
    ));
}
