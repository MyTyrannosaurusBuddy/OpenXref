//! Library-only AST v1 candidate planner tests (#37 candidate slice).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    AstCandidatePlan, AstPlanBudgetKind, AstPlannerBudget, Searcher, DEFAULT_AST_PLANNER_BUDGET,
};
use xref_search::{
    evaluate_query_ast, parse_query_ast, EvalError, EvalFile, Expr, FileField, QueryAst,
    TextPatternKind, MAX_QUERY_AST_HEIGHT, MAX_QUERY_AST_NODES, MAX_QUERY_AST_VALUE_BYTES,
    QUERY_AST_VERSION,
};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn indexed(files: &[(&str, &str)]) -> (tempfile::TempDir, tempfile::TempDir, Searcher) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in files {
        write(root.path(), rel, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    (root, idx, searcher)
}

fn all_paths(searcher: &Searcher) -> Vec<String> {
    let mut paths: Vec<String> = searcher
        .store()
        .all_files()
        .unwrap()
        .into_iter()
        .map(|meta| meta.path)
        .collect();
    paths.sort();
    paths
}

fn corpus_from_snapshot(searcher: &Searcher) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = searcher
        .store()
        .all_files()
        .unwrap()
        .into_iter()
        .map(|meta| {
            let bytes = searcher.read_file(&meta.path).unwrap();
            (meta.path, String::from_utf8(bytes).unwrap())
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn actual_matches(searcher: &Searcher, ast: &QueryAst) -> Vec<String> {
    let owned = corpus_from_snapshot(searcher);
    let corpus: Vec<EvalFile> = owned
        .iter()
        .map(|(path, text)| EvalFile { path, text })
        .collect();
    evaluate_query_ast(ast, &corpus)
        .unwrap()
        .files
        .into_iter()
        .map(|file| file.path)
        .collect()
}

fn assert_plan_invariants(plan: &AstCandidatePlan, actual: &[String], all: &[String], label: &str) {
    assert_eq!(
        plan.full_scan,
        plan.files.is_none(),
        "{label}: full_scan must match files=None: {plan:?}"
    );
    assert_eq!(
        plan.budget_hit,
        plan.degraded_reason.is_some(),
        "{label}: budget_hit must match degraded_reason: {plan:?}"
    );
    if plan.budget_hit {
        assert!(
            plan.full_scan && plan.files.is_none(),
            "{label}: budget degradation must be full_scan with files=None: {plan:?}"
        );
    }
    let candidates = match &plan.files {
        Some(files) => {
            let set: BTreeSet<&String> = files.iter().collect();
            assert_eq!(set.len(), files.len(), "duplicate candidates for {label}");
            let mut sorted = files.clone();
            sorted.sort();
            assert_eq!(sorted, *files, "candidates not sorted for {label}");
            for path in files {
                assert!(
                    all.binary_search(path).is_ok(),
                    "unknown candidate {path:?} for {label}"
                );
            }
            files.clone()
        }
        None => {
            assert!(plan.full_scan, "files=None must set full_scan for {label}");
            all.to_vec()
        }
    };
    for path in actual {
        assert!(
            candidates.binary_search(path).is_ok(),
            "candidate miss for {label}: actual {path} not in candidates {candidates:?}"
        );
    }
}

fn check_superset(
    searcher: &Searcher,
    input: &str,
) -> (AstCandidatePlan, Vec<String>, Vec<String>) {
    let ast = parse_query_ast(input).unwrap_or_else(|e| panic!("parse {input:?}: {e}"));
    let plan = searcher
        .plan_query_ast_candidates(&ast)
        .unwrap_or_else(|e| panic!("plan {input:?}: {e}"));
    let actual = actual_matches(searcher, &ast);
    let all = all_paths(searcher);
    assert_plan_invariants(&plan, &actual, &all, input);
    eprintln!(
        "ast-candidate {input:?}: full_scan={} budget_hit={} candidates={:?} actual={:?}",
        plan.full_scan, plan.budget_hit, plan.files, actual
    );
    (plan, actual, all)
}

#[test]
fn candidate_plan_superset_and_full_scan_contracts() {
    let files = [
        ("src/a.c", "needle alpha foo bar\n猫 狗\n"),
        ("src/b.md", "alpha only\n"),
        ("src/short.txt", "ab\n"),
        ("docs/note.md", "quoted phrase\n"),
        ("docs/hit.md", "quoted phrase needle\n"),
        ("test/check.txt", "forbidden alpha\n"),
        ("match.txt", "prefix abcdef suffix\n"),
        // Contains every trigram of "abcdef" separately but not the literal:
        // candidate planner must include it as a safe superset, while the
        // reference evaluator must not report it as a match.
        ("collision.txt", "abc bcd cde def\n"),
        ("other/upper.txt", "NEEDLE ALPHA\n"),
        ("unicode/zh.txt", "猫 狗 猫\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let all = all_paths(&s);

    // Positive narrowing: trigram postings restrict below the full file set.
    let (plan, actual, _) = check_superset(&s, "needle");
    assert!(!plan.full_scan);
    let files = plan.files.as_ref().expect("narrowed finite candidates");
    assert!(files.len() < all.len(), "needle must narrow: {plan:?}");
    assert!(files.contains(&"src/a.c".to_string()));
    assert!(!files.contains(&"src/b.md".to_string()));
    // Case-sensitive oracle excludes upper-case text while the ASCII-folded
    // postings may keep it as a candidate (superset, never a false negative).
    assert!(actual.contains(&"src/a.c".to_string()));
    assert!(!actual.contains(&"other/upper.txt".to_string()));
    assert!(files.iter().all(|p| !p.starts_with("missing")));

    // Trigram collision: candidate is deliberately larger than actual hits.
    let (plan_abcdef, actual_abcdef, _) = check_superset(&s, "abcdef");
    assert!(!plan_abcdef.full_scan);
    let files_abcdef = plan_abcdef.files.as_ref().unwrap();
    assert!(files_abcdef.contains(&"match.txt".to_string()));
    assert!(files_abcdef.contains(&"collision.txt".to_string()));
    assert_eq!(actual_abcdef, vec!["match.txt".to_string()]);
    assert_ne!(files_abcdef, &actual_abcdef);

    // AND narrows with trigram ∩ path; OR with a path-only branch stays a
    // safe superset; pure path expressions are exact.
    let (plan_and, _, _) = check_superset(&s, "file:src/ AND needle");
    assert!(!plan_and.full_scan);
    assert_eq!(plan_and.files, Some(vec!["src/a.c".to_string()]));
    let (plan_or, _, _) = check_superset(&s, "needle OR file:docs/");
    assert!(!plan_or.full_scan);
    let files_or = plan_or.files.as_ref().unwrap();
    assert!(files_or.contains(&"src/a.c".to_string()));
    assert!(files_or.contains(&"docs/note.md".to_string()));
    assert!(!files_or.contains(&"src/b.md".to_string()));
    let (plan_paths, actual_paths, _) = check_superset(&s, "file:src/ OR file:docs/");
    assert!(!plan_paths.full_scan);
    assert_eq!(plan_paths.files.as_ref().unwrap(), &actual_paths);
    assert_eq!(
        actual_paths,
        vec![
            "docs/hit.md",
            "docs/note.md",
            "src/a.c",
            "src/b.md",
            "src/short.txt"
        ]
    );
    let (plan_not_path, actual_not_path, _) = check_superset(&s, "NOT file:src/");
    assert!(!plan_not_path.full_scan);
    assert_eq!(plan_not_path.files.as_ref().unwrap(), &actual_not_path);
    assert!(!actual_not_path.iter().any(|p| p.starts_with("src/")));

    // AND with NOT text keeps the positive trigram constraint; OR with a
    // short/negated unconstrained branch requires full scan.
    let (plan_pos_and, _, _) = check_superset(&s, "needle AND NOT alpha");
    assert!(
        !plan_pos_and.full_scan,
        "positive needle constraint still narrows"
    );
    assert!(plan_pos_and.files.as_ref().unwrap().len() < all.len());
    let (plan_short_and, _, _) = check_superset(&s, "ab AND file:src/");
    assert!(
        !plan_short_and.full_scan,
        "exact path branch still constrains"
    );
    assert_eq!(
        plan_short_and.files,
        Some(vec![
            "src/a.c".to_string(),
            "src/b.md".to_string(),
            "src/short.txt".to_string()
        ])
    );
    // `file:src/ AND ab` is only a superset (the short text can filter it), so
    // negating that mixed expression cannot be complemented exactly.
    let (plan_not_mixed, _, _) = check_superset(&s, "NOT (file:src/ AND ab)");
    assert!(plan_not_mixed.full_scan);
    assert!(plan_not_mixed.files.is_none());
    assert!(!plan_not_mixed.budget_hit);
    assert!(plan_not_mixed.degraded_reason.is_none());

    // Without any provable constraint: explicit full scan marker, no file
    // list materialized, and distinct from a budget-degraded plan.
    for input in [
        "NOT needle",
        "ab",
        "needle OR ab",
        "NOT (needle OR file:docs/)",
    ] {
        let (plan, _, _) = check_superset(&s, input);
        assert!(plan.full_scan, "{input} must require full scan");
        assert!(plan.files.is_none(), "{input} full-scan marker");
        assert!(!plan.budget_hit, "{input} must not report budget hit");
        assert!(plan.degraded_reason.is_none());
    }

    // UTF-8, phrase quotes and escaped literals are byte-constrained safely
    // and still agree with the evaluator oracle.
    let (plan_zh, actual_zh, _) = check_superset(&s, "猫");
    assert!(!plan_zh.full_scan);
    let files_zh = plan_zh.files.as_ref().unwrap();
    assert!(files_zh.contains(&"unicode/zh.txt".to_string()));
    assert!(files_zh.len() < all.len());
    assert!(actual_zh.contains(&"unicode/zh.txt".to_string()));
    let (plan_zh_phrase, actual_zh_phrase, _) = check_superset(&s, "\"猫 狗\"");
    assert!(!plan_zh_phrase.full_scan);
    assert_eq!(actual_zh_phrase, vec!["src/a.c", "unicode/zh.txt"]);
    let (plan_quote, actual_quote, _) = check_superset(&s, "\"quoted phrase\"");
    assert!(!plan_quote.full_scan);
    assert_eq!(actual_quote, vec!["docs/hit.md", "docs/note.md"]);
    let (plan_mixed_quote, _, _) = check_superset(&s, "\"quoted\" AND needle");
    assert!(!plan_mixed_quote.full_scan);
    assert_eq!(
        plan_mixed_quote.files,
        Some(vec!["docs/hit.md".to_string()])
    );
    // Backslash is retained in the parsed literal (legacy escape contract),
    // so this searches for a literal backslash; it must never false-positive
    // or become an empty unsafe plan when actual results exist.
    let (plan_escape, actual_escape, _) = check_superset(&s, "foo\\ bar");
    assert!(actual_escape.is_empty());
    assert!(!plan_escape.full_scan);
    assert!(
        plan_escape.files.as_ref().unwrap().is_empty(),
        "no file contains the retained-backslash literal"
    );
}

#[test]
fn candidate_plan_errors_match_evaluator_validation() {
    let (_root, _idx, s) = indexed(&[("a.txt", "needle\n")]);
    let bad_version = QueryAst {
        version: QUERY_AST_VERSION + 1,
        root: Expr::Text {
            pattern: TextPatternKind::Literal,
            value: "needle".into(),
        },
    };
    let err = s.plan_query_ast_candidates(&bad_version).unwrap_err();
    assert!(matches!(err, EvalError::UnsupportedVersion { .. }));
    assert!(err.to_string().contains("unsupported query AST version"));

    let empty = parse_query_ast("\"\"").unwrap();
    let err = s.plan_query_ast_candidates(&empty).unwrap_err();
    assert!(matches!(err, EvalError::EmptyTextPattern));

    let invalid_path = parse_query_ast("file:\"[\"").unwrap();
    let err = s.plan_query_ast_candidates(&invalid_path).unwrap_err();
    assert!(matches!(err, EvalError::InvalidPathPattern { .. }));
}

#[test]
fn candidate_plan_tracks_incremental_delete_and_rewrite() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (path, content) in [
        ("a.txt", "needle\n"),
        ("b.txt", "other\n"),
        ("c.txt", "needle keep\n"),
        ("gone.txt", "uniqueword\n"),
    ] {
        write(root.path(), path, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let old = Searcher::open(root.path(), idx.path()).unwrap();
    let (old_needle, old_actual, _) = check_superset(&old, "needle");
    assert!(!old_needle.full_scan);
    assert_eq!(
        old_needle.files,
        Some(vec!["a.txt".to_string(), "c.txt".to_string()])
    );
    assert_eq!(old_actual, vec!["a.txt", "c.txt"]);
    let (old_unique, old_unique_actual, _) = check_superset(&old, "uniqueword");
    assert_eq!(old_unique.files, Some(vec!["gone.txt".to_string()]));
    assert_eq!(old_unique_actual, vec!["gone.txt"]);

    // Incremental generation: rewrite a.txt without needle, delete c.txt and
    // gone.txt, add d.txt with needle. Old postings live in older segments and
    // must be hidden by doc_states rather than leaking stale candidates.
    write(root.path(), "a.txt", "replaced\n");
    fs::remove_file(root.path().join("c.txt")).unwrap();
    fs::remove_file(root.path().join("gone.txt")).unwrap();
    write(root.path(), "d.txt", "needle new\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let new = Searcher::open(root.path(), idx.path()).unwrap();
    let (new_needle, new_actual, all) = check_superset(&new, "needle");
    assert!(!new_needle.full_scan);
    assert_eq!(new_needle.files, Some(vec!["d.txt".to_string()]));
    assert_eq!(new_actual, vec!["d.txt"]);
    assert!(!new_needle
        .files
        .as_ref()
        .unwrap()
        .contains(&"a.txt".to_string()));
    assert!(!new_needle
        .files
        .as_ref()
        .unwrap()
        .contains(&"c.txt".to_string()));
    assert_eq!(all, vec!["a.txt", "b.txt", "d.txt"]);
    let (new_unique, new_unique_actual, _) = check_superset(&new, "uniqueword");
    assert!(!new_unique.full_scan);
    assert_eq!(
        new_unique.files,
        Some(Vec::<String>::new()),
        "proven empty is safe only for a real constraint"
    );
    assert!(new_unique_actual.is_empty());

    // The already-loaded old searcher, its immutable postings and planner
    // candidates remain on the old snapshot after a new generation is built.
    let old_again = actual_matches(&old, &parse_query_ast("needle").unwrap());
    assert_eq!(old_again, vec!["a.txt", "c.txt"]);
    let (old_needle_again, old_actual_again, old_all) = check_superset(&old, "needle");
    assert!(!old_needle_again.full_scan);
    assert_eq!(
        old_needle_again.files,
        Some(vec!["a.txt".to_string(), "c.txt".to_string()])
    );
    assert_eq!(old_actual_again, vec!["a.txt", "c.txt"]);
    assert_eq!(old_all, vec!["a.txt", "b.txt", "c.txt", "gone.txt"]);
    let (old_unique_again, old_unique_actual_again, _) = check_superset(&old, "uniqueword");
    assert_eq!(old_unique_again.files, Some(vec!["gone.txt".to_string()]));
    assert_eq!(old_unique_actual_again, vec!["gone.txt"]);
}

#[test]
fn candidate_plan_has_expected_positive_narrowing_and_unprovable_full_scan() {
    // Explicit compact proof of the two required classes:
    // 1) >=3-byte literal narrows against real postings.
    // 2) unconstrained NOT / short literal must return full_scan=true + all files.
    let files = [
        ("hit.txt", "the needle appears here\n"),
        ("miss.txt", "something else entirely\n"),
        ("short.txt", "ab\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let all = all_paths(&s);
    let (narrow, actual, _) = check_superset(&s, "needle");
    assert_eq!(narrow.files, Some(vec!["hit.txt".to_string()]));
    assert_eq!(actual, vec!["hit.txt"]);
    assert!(!narrow.full_scan);
    assert!(narrow.files.as_ref().unwrap().len() < all.len());
    let (full, _, _) = check_superset(&s, "NOT needle");
    assert!(full.full_scan);
    assert!(full.files.is_none());
    assert!(!full.budget_hit);
    assert!(full.degraded_reason.is_none());
    assert!(!all.is_empty());
}

fn text_expr(value: &str) -> Expr {
    Expr::Text {
        pattern: TextPatternKind::Literal,
        value: value.to_string(),
    }
}

fn balanced_and(leaves: usize, leaf: &Expr) -> Expr {
    let mut level: Vec<Expr> = (0..leaves).map(|_| leaf.clone()).collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        let mut iter = level.into_iter();
        while let Some(left) = iter.next() {
            if let Some(right) = iter.next() {
                next.push(Expr::And {
                    left: Box::new(left),
                    right: Box::new(right),
                });
            } else {
                next.push(left);
            }
        }
        level = next;
    }
    level.pop().expect("at least one leaf")
}

fn nested_not(layers: usize, leaf: &Expr) -> Expr {
    let mut expr = leaf.clone();
    for _ in 0..layers {
        expr = Expr::Not {
            inner: Box::new(expr),
        };
    }
    expr
}

fn expect_plan_error_no_panic(searcher: &Searcher, ast: QueryAst, label: &str) -> EvalError {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let result = catch_unwind(AssertUnwindSafe(|| {
        searcher.plan_query_ast_candidates(&ast)
    }))
    .unwrap_or_else(|_| panic!("planner panicked for {label}"));
    result.expect_err(&format!("{label} must return a typed error"))
}

#[test]
fn candidate_plan_rejects_oversized_and_deep_ast_without_panicking() {
    let (_root, _idx, s) = indexed(&[("a.txt", "needle\n")]);

    let oversized = QueryAst {
        version: QUERY_AST_VERSION,
        root: text_expr(&"a".repeat(MAX_QUERY_AST_VALUE_BYTES + 1)),
    };
    let error = expect_plan_error_no_panic(&s, oversized, "oversized value bytes");
    assert!(matches!(
        error,
        EvalError::AstValueByteLimit { bytes, limit }
            if bytes == MAX_QUERY_AST_VALUE_BYTES + 1 && limit == MAX_QUERY_AST_VALUE_BYTES
    ));

    // Height: root is depth 1, so MAX_HEIGHT wrappers put the leaf at
    // depth MAX_HEIGHT + 1.
    let deep = QueryAst {
        version: QUERY_AST_VERSION,
        root: nested_not(MAX_QUERY_AST_HEIGHT, &text_expr("needle")),
    };
    let error = expect_plan_error_no_panic(&s, deep, "oversized AST height");
    assert!(matches!(
        error,
        EvalError::AstHeightLimit { height, limit }
            if height == MAX_QUERY_AST_HEIGHT + 1 && limit == MAX_QUERY_AST_HEIGHT
    ));

    // A balanced tree with 2049 one-byte leaves has 4097 nodes (within the
    // value-byte limit, one node over the structural node limit).
    let huge = QueryAst {
        version: QUERY_AST_VERSION,
        root: balanced_and(MAX_QUERY_AST_NODES / 2 + 1, &text_expr("x")),
    };
    let error = expect_plan_error_no_panic(&s, huge, "oversized AST node count");
    assert!(matches!(
        error,
        EvalError::AstNodeLimit { nodes, limit }
            if nodes == MAX_QUERY_AST_NODES + 1 && limit == MAX_QUERY_AST_NODES
    ));

    let bad_regex = parse_query_ast("file:\"[\"").unwrap();
    let error = expect_plan_error_no_panic(&s, bad_regex, "invalid path regex");
    assert!(matches!(error, EvalError::InvalidPathPattern { .. }));

    let empty_text = parse_query_ast("\"\"").unwrap();
    let error = expect_plan_error_no_panic(&s, empty_text, "empty text pattern");
    assert!(matches!(error, EvalError::EmptyTextPattern));

    let bad_version = QueryAst {
        version: QUERY_AST_VERSION + 1,
        root: text_expr("needle"),
    };
    let error = expect_plan_error_no_panic(&s, bad_version, "unsupported AST version");
    assert!(matches!(error, EvalError::UnsupportedVersion { .. }));
}

#[test]
fn candidate_plan_deep_implicit_and_chains_stay_bounded_supersets() {
    let (_root, _idx, s) = indexed(&[("a.txt", "needle\n"), ("b.txt", "other\n")]);

    // >32 implicit ANDs parsed into a left-deep AST.
    let parsed_query = vec!["needle"; 45].join(" ");
    let (plan, actual, all) = check_superset(&s, &parsed_query);
    assert!(!plan.full_scan);
    assert_eq!(plan.files, Some(vec!["a.txt".to_string()]));
    assert_eq!(actual, vec!["a.txt".to_string()]);
    assert_eq!(all, vec!["a.txt".to_string(), "b.txt".to_string()]);

    // Programmatic 512-level left-deep AST (1025 nodes, height 513) stays
    // within the structural safety limits and is planned iteratively.
    let leaf = text_expr("needle");
    let mut expr = leaf.clone();
    for _ in 0..512 {
        expr = Expr::And {
            left: Box::new(expr),
            right: Box::new(leaf.clone()),
        };
    }
    let deep_ast = QueryAst {
        version: QUERY_AST_VERSION,
        root: expr,
    };
    // 512 repeated leaves exceed the default duplicate-term guard (64); raise
    // only that guard to isolate the deep-AST traversal check.
    let deep_budget = AstPlannerBudget {
        max_duplicate_terms: 1024,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&deep_ast, deep_budget)
        .unwrap();
    assert!(!plan.full_scan);
    assert_eq!(plan.files, Some(vec!["a.txt".to_string()]));
    assert!(!plan.budget_hit);
    assert!(plan.degraded_reason.is_none());
    // With default budgets the repeated leaves degrade conservatively
    // instead of returning a truncated subset.
    let default_plan = s.plan_query_ast_candidates(&deep_ast).unwrap();
    assert!(default_plan.full_scan && default_plan.files.is_none());
    assert!(default_plan.budget_hit);
    assert_eq!(
        default_plan.degraded_reason.unwrap().kind,
        AstPlanBudgetKind::DuplicateTerms
    );
}

#[test]
fn candidate_plan_budgets_degrade_to_full_scan_marker_without_materializing() {
    let files = [
        ("src/a.txt", "needle\n"),
        ("src/b.txt", "needle\n"),
        ("docs/a.txt", "needle\n"),
        ("docs/b.txt", "needle\n"),
        ("test/a.txt", "needle\n"),
        ("u/note.txt", "needle\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let all = all_paths(&s);
    let needle_ast = parse_query_ast("needle").unwrap();
    let needle_actual = actual_matches(&s, &needle_ast);

    // Baseline: finite explicit candidates and no budget hit.
    let baseline = s.plan_query_ast_candidates(&needle_ast).unwrap();
    assert_plan_invariants(&baseline, &needle_actual, &all, "baseline");
    assert!(!baseline.full_scan);
    assert!(!baseline.budget_hit);
    assert_eq!(baseline.files.as_ref().unwrap().len(), needle_actual.len());

    // Normal unprovable full scan vs budget degradation are distinguishable.
    let normal_full = parse_query_ast("ab").unwrap();
    let normal_plan = s.plan_query_ast_candidates(&normal_full).unwrap();
    assert!(normal_plan.full_scan);
    assert!(normal_plan.files.is_none());
    assert!(!normal_plan.budget_hit);
    assert!(normal_plan.degraded_reason.is_none());

    let universe_budget = AstPlannerBudget {
        max_universe_files: 2,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&needle_ast, universe_budget)
        .unwrap();
    assert_plan_invariants(&plan, &needle_actual, &all, "universe budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    let reason = plan.degraded_reason.expect("universe reason");
    assert_eq!(reason.kind, AstPlanBudgetKind::UniverseFiles);
    assert_eq!(reason.limit, 2);
    assert_eq!(reason.used, files.len());

    // Two Expr::File nodes scan files × 2 = 12 paths; limit 6 triggers on the
    // second pattern without returning partial candidates.
    let file_pair = parse_query_ast("file:src/ AND file:docs/").unwrap();
    let file_actual = actual_matches(&s, &file_pair);
    let scan_budget = AstPlannerBudget {
        max_file_regex_scans: files.len(),
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&file_pair, scan_budget)
        .unwrap();
    assert_plan_invariants(&plan, &file_actual, &all, "file regex budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    let reason = plan.degraded_reason.expect("file regex reason");
    assert_eq!(reason.kind, AstPlanBudgetKind::FileRegexScans);
    assert_eq!(reason.limit, files.len());
    assert_eq!(reason.used, files.len() * 2);

    let or_ast = parse_query_ast("needle OR needle OR needle").unwrap();
    let or_actual = actual_matches(&s, &or_ast);
    let or_budget = AstPlannerBudget {
        max_or_terms: 1,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&or_ast, or_budget)
        .unwrap();
    assert_plan_invariants(&plan, &or_actual, &all, "or terms budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    let reason = plan.degraded_reason.expect("or terms reason");
    assert_eq!(reason.kind, AstPlanBudgetKind::OrTerms);
    assert_eq!(reason.limit, 1);
    assert_eq!(reason.used, 2);

    let duplicate_budget = AstPlannerBudget {
        max_or_terms: 10,
        max_duplicate_terms: 1,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&or_ast, duplicate_budget)
        .unwrap();
    assert_plan_invariants(&plan, &or_actual, &all, "duplicate terms budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    let reason = plan.degraded_reason.expect("duplicate terms reason");
    assert_eq!(reason.kind, AstPlanBudgetKind::DuplicateTerms);
    assert_eq!(reason.limit, 1);
    assert_eq!(reason.used, 2);

    let set_budget = AstPlannerBudget {
        max_set_entries: 2,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&needle_ast, set_budget)
        .unwrap();
    assert_plan_invariants(&plan, &needle_actual, &all, "set entries budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    let reason = plan.degraded_reason.expect("set entries reason");
    assert_eq!(reason.kind, AstPlanBudgetKind::SetEntries);
    assert_eq!(reason.limit, 2);
    assert_eq!(reason.used, 3);
}

#[test]
fn candidate_plan_extreme_fanout_degrades_without_truncating_candidates() {
    let names: Vec<String> = (0..40).map(|i| format!("fanout/f{i}.txt")).collect();
    let files: Vec<(&str, &str)> = names
        .iter()
        .map(|name| (name.as_str(), "needle\n"))
        .collect();
    let (_root, _idx, s) = indexed(&files);
    let all = all_paths(&s);
    let ast = parse_query_ast("needle").unwrap();
    let actual = actual_matches(&s, &ast);
    assert_eq!(actual.len(), 40);

    let full = s.plan_query_ast_candidates(&ast).unwrap();
    assert_plan_invariants(&full, &actual, &all, "fanout default");
    assert_eq!(full.files.as_ref().unwrap().len(), 40);

    let set_budget = AstPlannerBudget {
        max_set_entries: 8,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&ast, set_budget)
        .unwrap();
    assert_plan_invariants(&plan, &actual, &all, "fanout set budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    assert_eq!(
        plan.degraded_reason.unwrap().kind,
        AstPlanBudgetKind::SetEntries
    );

    let universe_budget = AstPlannerBudget {
        max_universe_files: 10,
        ..DEFAULT_AST_PLANNER_BUDGET
    };
    let plan = s
        .plan_query_ast_candidates_with_budget(&ast, universe_budget)
        .unwrap();
    assert_plan_invariants(&plan, &actual, &all, "fanout universe budget");
    assert!(plan.full_scan && plan.files.is_none() && plan.budget_hit);
    assert_eq!(
        plan.degraded_reason.unwrap().kind,
        AstPlanBudgetKind::UniverseFiles
    );
}

#[test]
fn candidate_plan_non_ascii_case_boundaries_remain_supersets() {
    let (_root, _idx, s) = indexed(&[
        ("k.txt", "k\n"),
        ("kelvin.txt", "K\n"),
        ("i.txt", "i\n"),
        ("istanbul.txt", "İstanbul\n"),
        ("upper.txt", "KELVIN\n"),
    ]);
    for query in ["K", "k", "İ", "i", "İstan", "istan", "KELVIN"] {
        let (plan, actual, all) = check_superset(&s, query);
        if let Some(files) = &plan.files {
            assert!(
                actual.iter().all(|path| files.binary_search(path).is_ok()),
                "non-ASCII query {query:?} lost matches: {plan:?}"
            );
        } else {
            assert!(plan.full_scan);
            assert!(actual.iter().all(|path| all.binary_search(path).is_ok()));
        }
    }
    let (kelvin_plan, kelvin_actual, _) = check_superset(&s, "K");
    assert_eq!(kelvin_actual, vec!["kelvin.txt".to_string()]);
    assert!(kelvin_plan
        .files
        .as_ref()
        .is_some_and(|files| files.binary_search(&"kelvin.txt".to_string()).is_ok()));
    let (k_plan, k_actual, _) = check_superset(&s, "k");
    assert_eq!(k_actual, vec!["k.txt".to_string()]);
    assert!(k_plan.full_scan && k_plan.files.is_none());
}

const PROPERTY_TEXT_VALUES: &[&str] = &[
    "needle",
    "NEEDLE",
    "alpha",
    "ab",
    "abc",
    "abcdef",
    "猫",
    "狗",
    "K",
    "İ",
    "i",
    "k",
    "quoted phrase",
    "foo",
];

const PROPERTY_FILE_PATTERNS: &[&str] = &["src/", "docs/", r"\.txt$", "^u/", "a|b", "[A-Z]+"];

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 32) as usize) % n
    }
}

fn random_ast(rng: &mut Lcg, depth: usize) -> Expr {
    if depth == 0 || rng.below(4) == 0 {
        if rng.below(4) == 0 {
            Expr::File {
                field: if rng.below(2) == 0 {
                    FileField::File
                } else {
                    FileField::Path
                },
                value: PROPERTY_FILE_PATTERNS[rng.below(PROPERTY_FILE_PATTERNS.len())].to_string(),
            }
        } else {
            Expr::Text {
                pattern: if rng.below(2) == 0 {
                    TextPatternKind::Literal
                } else {
                    TextPatternKind::Phrase
                },
                value: PROPERTY_TEXT_VALUES[rng.below(PROPERTY_TEXT_VALUES.len())].to_string(),
            }
        }
    } else {
        match rng.below(3) {
            0 => Expr::And {
                left: Box::new(random_ast(rng, depth - 1)),
                right: Box::new(random_ast(rng, depth - 1)),
            },
            1 => Expr::Or {
                left: Box::new(random_ast(rng, depth - 1)),
                right: Box::new(random_ast(rng, depth - 1)),
            },
            _ => Expr::Not {
                inner: Box::new(random_ast(rng, depth - 1)),
            },
        }
    }
}

fn indexed_owned(files: &[(String, String)]) -> (tempfile::TempDir, tempfile::TempDir, Searcher) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for (rel, content) in files {
        write(root.path(), rel, content);
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    (root, idx, searcher)
}

fn random_corpus(seed: u64) -> Vec<(String, String)> {
    let mut rng = Lcg(seed);
    let count = 6 + rng.below(5);
    let dirs = ["src", "docs", "u", "test"];
    let mut files = Vec::new();
    for i in 0..count {
        let dir = dirs[rng.below(dirs.len())];
        let ext = if dir == "docs" { "md" } else { "txt" };
        let path = format!("{dir}/f{i}.{ext}");
        let words = 1 + rng.below(4);
        let mut content = String::new();
        for _ in 0..words {
            content.push_str(PROPERTY_TEXT_VALUES[rng.below(PROPERTY_TEXT_VALUES.len())]);
            content.push(' ');
        }
        content.push('\n');
        files.push((path, content));
    }
    files
}

#[test]
fn candidate_plan_random_ast_and_corpus_property_is_always_a_superset() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    for seed in [11u64, 22, 33] {
        let corpus = random_corpus(seed);
        let (_root, _idx, searcher) = indexed_owned(&corpus);
        let all = all_paths(&searcher);
        let mut rng = Lcg(seed ^ 0x9e37_79b9_7f4a_7c15);
        for case in 0..60 {
            let ast = QueryAst {
                version: QUERY_AST_VERSION,
                root: random_ast(&mut rng, 4),
            };
            let actual = actual_matches(&searcher, &ast);
            let plan = catch_unwind(AssertUnwindSafe(|| {
                searcher.plan_query_ast_candidates(&ast)
            }))
            .unwrap_or_else(|_| panic!("planner panicked on seed {seed} case {case}"))
            .unwrap_or_else(|error| panic!("planner error on seed {seed} case {case}: {error:#}"));
            assert_plan_invariants(&plan, &actual, &all, &format!("seed {seed} case {case}"));
            assert!(
                !plan.budget_hit,
                "tiny property ASTs must fit default budgets"
            );

            if case % 10 == 0 {
                let budget = AstPlannerBudget {
                    max_universe_files: 0,
                    ..DEFAULT_AST_PLANNER_BUDGET
                };
                let planned = searcher
                    .plan_query_ast_candidates_with_budget(&ast, budget)
                    .unwrap();
                assert_plan_invariants(
                    &planned,
                    &actual,
                    &all,
                    &format!("seed {seed} case {case} forced budget"),
                );
                assert!(planned.full_scan && planned.files.is_none() && planned.budget_hit);
                assert_eq!(
                    planned.degraded_reason.unwrap().kind,
                    AstPlanBudgetKind::UniverseFiles
                );
            }
        }
    }
}
