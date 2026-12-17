//! Opt-in query AST contract + legacy parser compatibility tests (#37).

use serde_json::Value;
use xref_search::{
    parse_query, parse_query_ast, Expr, FileField, Pattern, QueryAstError, TextPatternKind,
    MAX_QUERY_AST_DEPTH, MAX_QUERY_AST_INPUT_BYTES, QUERY_AST_VERSION,
};

fn text(pattern: TextPatternKind, value: &str) -> Expr {
    Expr::Text {
        pattern,
        value: value.to_string(),
    }
}

fn literal(value: &str) -> Expr {
    text(TextPatternKind::Literal, value)
}

fn file(field: FileField, value: &str) -> Expr {
    Expr::File {
        field,
        value: value.to_string(),
    }
}

#[test]
fn golden_query_ast_cases_match_serialized_contract() {
    let golden: Value =
        serde_json::from_str(include_str!("golden/query_ast.json")).expect("valid golden JSON");
    assert_eq!(golden["schema_version"], 1);
    let cases = golden["cases"].as_array().expect("golden cases array");
    assert!(cases.len() >= 40, "golden coverage unexpectedly small");
    let mut names = std::collections::BTreeSet::new();
    for case in cases {
        let name = case["name"].as_str().expect("case name");
        assert!(
            names.insert(name.to_string()),
            "duplicate golden name {name}"
        );
        let input = case["input"].as_str().expect("case input");
        if let Some(expected) = case.get("ast") {
            let actual = parse_query_ast(input)
                .unwrap_or_else(|err| panic!("case {name} ({input:?}) failed: {err}"));
            let actual_json = serde_json::to_value(&actual).unwrap();
            assert_eq!(&actual_json, expected, "case {name} ({input:?})");
        } else {
            let expected = case.get("error").expect("case must have ast or error");
            let err =
                parse_query_ast(input).expect_err(&format!("case {name} ({input:?}) should fail"));
            assert_eq!(
                err.kind(),
                expected["kind"].as_str().unwrap(),
                "case {name} ({input:?}) error: {err}"
            );
            let expected_offset = expected
                .get("offset")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            assert_eq!(
                err.offset(),
                expected_offset,
                "case {name} ({input:?}) error offset: {err}"
            );
        }
    }
}

#[test]
fn parser_version_and_basic_ast_shape() {
    let ast = parse_query_ast("foo").unwrap();
    assert_eq!(ast.version, QUERY_AST_VERSION);
    assert_eq!(ast.version, 1);
    assert_eq!(ast.root, literal("foo"));
}

#[test]
fn input_length_limit_is_enforced_on_utf8_bytes() {
    let exact = "a".repeat(MAX_QUERY_AST_INPUT_BYTES);
    let ast = parse_query_ast(&exact).expect("exactly 4096 bytes is allowed");
    assert_eq!(
        ast.root,
        literal(&exact),
        "exact-limit query must parse without truncation"
    );

    let over = "a".repeat(MAX_QUERY_AST_INPUT_BYTES + 1);
    let err = parse_query_ast(&over).unwrap_err();
    assert_eq!(
        err,
        QueryAstError::InputTooLong {
            bytes: MAX_QUERY_AST_INPUT_BYTES + 1,
            limit: MAX_QUERY_AST_INPUT_BYTES,
        }
    );

    // Limit is measured in bytes, not characters: 2049 x 2-byte 'é' = 4098.
    let multibyte = "é".repeat(2049);
    assert_eq!(multibyte.chars().count(), 2049);
    assert_eq!(multibyte.len(), 4098);
    let err = parse_query_ast(&multibyte).unwrap_err();
    assert_eq!(
        err,
        QueryAstError::InputTooLong {
            bytes: 4098,
            limit: MAX_QUERY_AST_INPUT_BYTES,
        }
    );
}

#[test]
fn nesting_depth_limit_is_enforced_for_groups_and_not() {
    let allowed_groups = format!(
        "{}a{}",
        "(".repeat(MAX_QUERY_AST_DEPTH),
        ")".repeat(MAX_QUERY_AST_DEPTH)
    );
    let ast = parse_query_ast(&allowed_groups).unwrap();
    assert_eq!(ast.root, literal("a"));

    let too_deep_groups = format!(
        "{}a{}",
        "(".repeat(MAX_QUERY_AST_DEPTH + 1),
        ")".repeat(MAX_QUERY_AST_DEPTH + 1)
    );
    let err = parse_query_ast(&too_deep_groups).unwrap_err();
    assert_eq!(
        err,
        QueryAstError::NestingTooDeep {
            limit: MAX_QUERY_AST_DEPTH,
            offset: MAX_QUERY_AST_DEPTH,
        }
    );

    let allowed_not = format!("{}a", "NOT ".repeat(MAX_QUERY_AST_DEPTH));
    let ast = parse_query_ast(&allowed_not).unwrap();
    let mut node = &ast.root;
    for _ in 0..MAX_QUERY_AST_DEPTH {
        let Expr::Not { inner } = node else {
            panic!("expected NOT chain, got {node:?}");
        };
        node = inner;
    }
    assert_eq!(node, &literal("a"));

    let too_deep_not = format!("{}a", "NOT ".repeat(MAX_QUERY_AST_DEPTH + 1));
    let err = parse_query_ast(&too_deep_not).unwrap_err();
    assert_eq!(
        err,
        QueryAstError::NestingTooDeep {
            limit: MAX_QUERY_AST_DEPTH,
            offset: MAX_QUERY_AST_DEPTH * "NOT ".len(),
        }
    );
}

fn legacy_patterns(input: &str) -> Vec<Pattern> {
    parse_query(input).patterns().cloned().collect()
}

#[test]
fn legacy_parse_query_contract_is_unchanged() {
    // Default whitespace text remains implicit AND of substring patterns.
    assert_eq!(
        legacy_patterns("foo bar"),
        vec![
            Pattern::Substring("foo".into()),
            Pattern::Substring("bar".into())
        ]
    );
    // -foo remains a plain substring, not negation.
    let q = parse_query("-foo");
    assert_eq!(patterns(&q), vec![Pattern::Substring("-foo".into())]);
    assert_eq!(q.neg_paths().collect::<Vec<_>>(), Vec::<&str>::new());
    // -path: / -file: remain negated file filters, including quoted values.
    let q = parse_query("-path:test/ -file:\"a b.cpp\"");
    assert_eq!(q.neg_paths().collect::<Vec<_>>(), vec!["test/", "a b.cpp"]);
    assert!(q.patterns().next().is_none());
    // Positive file/path filters and quoted values are unchanged.
    let q = parse_query("file:\"a b/c.cpp\" path:src/");
    assert_eq!(
        q.file_filters().collect::<Vec<_>>(),
        vec!["a b/c.cpp", "src/"]
    );
    assert!(q.patterns().next().is_none());
    // Phrases, escapes, and backslashes retain their legacy meaning: only
    // the outer quotes are stripped; escape backslashes stay in the text.
    assert_eq!(
        legacy_patterns("\"foo bar\""),
        vec![Pattern::Phrase("foo bar".into())]
    );
    assert_eq!(
        legacy_patterns("foo\\ bar"),
        vec![Pattern::Substring("foo\\ bar".into())]
    );
    assert_eq!(
        legacy_patterns("\"a \\\"b\\\" c\""),
        vec![Pattern::Phrase("a \\\"b\\\" c".into())]
    );
    // Unsupported-in-new-AST features still parse with legacy semantics.
    assert_eq!(
        legacy_patterns("/foo+/"),
        vec![Pattern::Regex("foo+".into())]
    );
    let q = parse_query("lang:c++ sym:main case:yes");
    assert_eq!(q.langs().collect::<Vec<_>>(), vec!["c++"]);
    assert_eq!(q.symbols().collect::<Vec<_>>(), vec!["main"]);
    assert!(q.case_sensitive);
    // Legacy graceful degradation on malformed/empty syntax is untouched.
    assert_eq!(
        legacy_patterns("file:"),
        vec![Pattern::Substring("file:".into())]
    );
    assert_eq!(
        legacy_patterns("\"unterminated"),
        vec![Pattern::Substring("\"unterminated".into())]
    );
}

fn patterns(q: &xref_search::Query) -> Vec<Pattern> {
    q.patterns().cloned().collect()
}

#[test]
fn new_ast_preserves_legacy_interpretations_for_supported_subset() {
    // Default text / implicit AND agrees with legacy pattern order.
    let ast = parse_query_ast("foo bar").unwrap();
    assert_eq!(
        ast.root,
        Expr::And {
            left: Box::new(literal("foo")),
            right: Box::new(literal("bar")),
        }
    );
    assert_eq!(
        ast.root.root_text_literals(),
        vec![("literal", "foo"), ("literal", "bar")]
    );

    // -foo remains literal text in both parsers.
    assert_eq!(parse_query_ast("-foo").unwrap().root, literal("-foo"));
    assert_eq!(
        legacy_patterns("-foo"),
        vec![Pattern::Substring("-foo".into())]
    );

    // -path:x maps to explicit NOT path:x, matching legacy NegPath text.
    assert_eq!(
        parse_query_ast("-path:test/").unwrap().root,
        Expr::Not {
            inner: Box::new(file(FileField::Path, "test/")),
        }
    );
    assert_eq!(
        parse_query("-path:test/").neg_paths().collect::<Vec<_>>(),
        vec!["test/"]
    );

    // Quotes/escapes produce the same value text as the legacy parser.
    for (input, pattern_kind, legacy_pattern) in [
        (
            "\"foo bar\"",
            TextPatternKind::Phrase,
            Pattern::Phrase("foo bar".into()),
        ),
        (
            "foo\\ bar",
            TextPatternKind::Literal,
            Pattern::Substring("foo\\ bar".into()),
        ),
        (
            "\"a \\\"b\\\" c\"",
            TextPatternKind::Phrase,
            Pattern::Phrase("a \\\"b\\\" c".into()),
        ),
        (
            "foo\\(bar\\)",
            TextPatternKind::Literal,
            Pattern::Substring("foo\\(bar\\)".into()),
        ),
    ] {
        assert_eq!(
            parse_query_ast(input).unwrap().root,
            text(pattern_kind, legacy_pattern.text())
        );
        assert_eq!(legacy_patterns(input), vec![legacy_pattern]);
    }

    // Quoted field values match legacy file_filters.
    assert_eq!(
        parse_query_ast("file:\"a b/c.cpp\"").unwrap().root,
        file(FileField::File, "a b/c.cpp")
    );
    assert_eq!(
        parse_query("file:\"a b/c.cpp\"")
            .file_filters()
            .collect::<Vec<_>>(),
        vec!["a b/c.cpp"]
    );
}

#[test]
fn unsupported_fields_and_regex_are_rejected_not_silently_ignored() {
    for (input, field) in [
        ("lang:c++", "lang"),
        ("-lang:c++", "lang"),
        ("sym:main", "sym"),
        ("case:yes", "case"),
        ("bogus:value", "bogus"),
        ("std::vector", "std"),
    ] {
        let err = parse_query_ast(input).unwrap_err();
        assert_eq!(err.kind(), "unsupported_field", "{input}: {err}");
        assert_eq!(
            err,
            QueryAstError::UnsupportedField {
                field: field.into(),
                offset: 0,
            }
        );
    }
    assert_eq!(
        parse_query_ast("/foo+/").unwrap_err(),
        QueryAstError::UnsupportedPattern {
            pattern: "regex",
            offset: 0,
        }
    );
    // Legacy parser still handles the same inputs as before.
    assert_eq!(
        legacy_patterns("/foo+/"),
        vec![Pattern::Regex("foo+".into())]
    );
    assert_eq!(
        parse_query("lang:c++").langs().collect::<Vec<_>>(),
        vec!["c++"]
    );
    // Legacy malformed `file:` degraded to substring; opt-in AST rejects it.
    assert_eq!(
        parse_query_ast("file:").unwrap_err(),
        QueryAstError::EmptyFieldValue {
            field: "file".into(),
            offset: 0,
        }
    );
    // Legacy unmatched quote degraded to substring; opt-in AST rejects it.
    assert_eq!(
        parse_query_ast("\"unterminated").unwrap_err(),
        QueryAstError::UnterminatedQuote { offset: 0 }
    );
    // Error offsets are UTF-8 byte offsets.
    assert_eq!(
        parse_query_ast("\"😀\" file:").unwrap_err(),
        QueryAstError::EmptyFieldValue {
            field: "file".into(),
            offset: 7,
        }
    );
}

/// Small test-only view helper: flattens Text nodes in left-to-right order.
trait RootTextLiterals {
    fn root_text_literals(&self) -> Vec<(&'static str, &str)>;
}

impl RootTextLiterals for Expr {
    fn root_text_literals(&self) -> Vec<(&'static str, &str)> {
        match self {
            Expr::Text { pattern, value } => vec![(
                match pattern {
                    TextPatternKind::Literal => "literal",
                    TextPatternKind::Phrase => "phrase",
                },
                value.as_str(),
            )],
            Expr::And { left, right } | Expr::Or { left, right } => {
                let mut out = left.root_text_literals();
                out.extend(right.root_text_literals());
                out
            }
            Expr::Not { inner } => inner.root_text_literals(),
            Expr::File { .. } => Vec::new(),
        }
    }
}
