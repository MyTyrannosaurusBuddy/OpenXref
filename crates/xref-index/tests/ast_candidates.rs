//! Library-only AST v1 candidate planner tests (#37 candidate slice).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{AstCandidatePlan, Searcher};
use xref_search::{
    evaluate_query_ast, parse_query_ast, EvalFile, Expr, QueryAst, TextPatternKind,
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
    // Candidate list is deterministic, sorted and duplicate-free.
    let set: BTreeSet<&String> = plan.files.iter().collect();
    assert_eq!(
        set.len(),
        plan.files.len(),
        "duplicate candidates for {input:?}"
    );
    let mut sorted = plan.files.clone();
    sorted.sort();
    assert_eq!(sorted, plan.files, "candidates not sorted for {input:?}");
    // Candidates must be a superset of true evaluator matches.
    for path in &actual {
        assert!(
            plan.files.binary_search(path).is_ok(),
            "candidate miss for {input:?}: actual {path} not in candidates {:?}",
            plan.files
        );
    }
    if plan.full_scan {
        assert_eq!(
            plan.files, all,
            "full-scan plan must explicitly list every indexed file for {input:?}"
        );
        assert!(
            plan.files.iter().all(|p| all.binary_search(p).is_ok()),
            "full-scan plan contains unknown path for {input:?}"
        );
    }
    eprintln!(
        "ast-candidate {input:?}: full_scan={} candidates={:?} actual={:?}",
        plan.full_scan, plan.files, actual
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
    assert!(plan.files.len() < all.len(), "needle must narrow: {plan:?}");
    assert!(plan.files.contains(&"src/a.c".to_string()));
    assert!(!plan.files.contains(&"src/b.md".to_string()));
    // Case-sensitive oracle excludes upper-case text while the ASCII-folded
    // postings may keep it as a candidate (superset, never a false negative).
    assert!(actual.contains(&"src/a.c".to_string()));
    assert!(!actual.contains(&"other/upper.txt".to_string()));
    assert!(plan.files.iter().all(|p| !p.starts_with("missing")));

    // Trigram collision: candidate is deliberately larger than actual hits.
    let (plan_abcdef, actual_abcdef, _) = check_superset(&s, "abcdef");
    assert!(!plan_abcdef.full_scan);
    assert!(plan_abcdef.files.contains(&"match.txt".to_string()));
    assert!(plan_abcdef.files.contains(&"collision.txt".to_string()));
    assert_eq!(actual_abcdef, vec!["match.txt".to_string()]);
    assert_ne!(plan_abcdef.files, actual_abcdef);

    // AND narrows with trigram ∩ path; OR with a path-only branch stays a
    // safe superset; pure path expressions are exact.
    let (plan_and, _, _) = check_superset(&s, "file:src/ AND needle");
    assert!(!plan_and.full_scan);
    assert_eq!(plan_and.files, vec!["src/a.c".to_string()]);
    let (plan_or, _, _) = check_superset(&s, "needle OR file:docs/");
    assert!(!plan_or.full_scan);
    assert!(plan_or.files.contains(&"src/a.c".to_string()));
    assert!(plan_or.files.contains(&"docs/note.md".to_string()));
    assert!(!plan_or.files.contains(&"src/b.md".to_string()));
    let (plan_paths, actual_paths, _) = check_superset(&s, "file:src/ OR file:docs/");
    assert!(!plan_paths.full_scan);
    assert_eq!(plan_paths.files, actual_paths);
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
    assert_eq!(plan_not_path.files, actual_not_path);
    assert!(!plan_not_path.files.iter().any(|p| p.starts_with("src/")));

    // AND with NOT text keeps the positive trigram constraint; OR with a
    // short/negated unconstrained branch requires full scan.
    let (plan_pos_and, _, _) = check_superset(&s, "needle AND NOT alpha");
    assert!(
        !plan_pos_and.full_scan,
        "positive needle constraint still narrows"
    );
    assert!(plan_pos_and.files.len() < all.len());
    let (plan_short_and, _, _) = check_superset(&s, "ab AND file:src/");
    assert!(
        !plan_short_and.full_scan,
        "exact path branch still constrains"
    );
    assert_eq!(
        plan_short_and.files,
        vec!["src/a.c", "src/b.md", "src/short.txt"]
    );
    // `file:src/ AND ab` is only a superset (the short text can filter it), so
    // negating that mixed expression cannot be complemented exactly.
    let (plan_not_mixed, _, _) = check_superset(&s, "NOT (file:src/ AND ab)");
    assert!(plan_not_mixed.full_scan);
    assert_eq!(plan_not_mixed.files, all);

    // Without any provable constraint: explicit full scan, never empty.
    for input in [
        "NOT needle",
        "ab",
        "needle OR ab",
        "NOT (needle OR file:docs/)",
    ] {
        let (plan, _, _) = check_superset(&s, input);
        assert!(plan.full_scan, "{input} must require full scan");
        assert_eq!(plan.files, all, "{input} full-scan listing");
        assert!(
            !plan.files.is_empty(),
            "{input} must not return empty candidates"
        );
    }

    // UTF-8, phrase quotes and escaped literals are byte-constrained safely
    // and still agree with the evaluator oracle.
    let (plan_zh, actual_zh, _) = check_superset(&s, "猫");
    assert!(!plan_zh.full_scan);
    assert!(plan_zh.files.contains(&"unicode/zh.txt".to_string()));
    assert!(plan_zh.files.len() < all.len());
    assert!(actual_zh.contains(&"unicode/zh.txt".to_string()));
    let (plan_zh_phrase, actual_zh_phrase, _) = check_superset(&s, "\"猫 狗\"");
    assert!(!plan_zh_phrase.full_scan);
    assert_eq!(actual_zh_phrase, vec!["src/a.c", "unicode/zh.txt"]);
    let (plan_quote, actual_quote, _) = check_superset(&s, "\"quoted phrase\"");
    assert!(!plan_quote.full_scan);
    assert_eq!(actual_quote, vec!["docs/hit.md", "docs/note.md"]);
    let (plan_mixed_quote, _, _) = check_superset(&s, "\"quoted\" AND needle");
    assert!(!plan_mixed_quote.full_scan);
    assert_eq!(plan_mixed_quote.files, vec!["docs/hit.md".to_string()]);
    // Backslash is retained in the parsed literal (legacy escape contract),
    // so this searches for a literal backslash; it must never false-positive
    // or become an empty unsafe plan when actual results exist.
    let (plan_escape, actual_escape, _) = check_superset(&s, "foo\\ bar");
    assert!(actual_escape.is_empty());
    assert!(!plan_escape.full_scan);
    assert!(
        plan_escape.files.is_empty(),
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
    let err = s
        .plan_query_ast_candidates(&bad_version)
        .unwrap_err()
        .to_string();
    assert!(err.contains("unsupported query AST version"), "{err}");

    let empty = parse_query_ast("\"\"").unwrap();
    let err = s.plan_query_ast_candidates(&empty).unwrap_err().to_string();
    assert!(err.contains("must not be empty"), "{err}");

    let invalid_path = parse_query_ast("file:\"[\"").unwrap();
    let err = s
        .plan_query_ast_candidates(&invalid_path)
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid path pattern"), "{err}");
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
    assert_eq!(old_needle.files, vec!["a.txt", "c.txt"]);
    assert_eq!(old_actual, vec!["a.txt", "c.txt"]);
    let (old_unique, old_unique_actual, _) = check_superset(&old, "uniqueword");
    assert_eq!(old_unique.files, vec!["gone.txt"]);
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
    assert_eq!(new_needle.files, vec!["d.txt"]);
    assert_eq!(new_actual, vec!["d.txt"]);
    assert!(!new_needle.files.contains(&"a.txt".to_string()));
    assert!(!new_needle.files.contains(&"c.txt".to_string()));
    assert_eq!(all, vec!["a.txt", "b.txt", "d.txt"]);
    let (new_unique, new_unique_actual, _) = check_superset(&new, "uniqueword");
    assert!(!new_unique.full_scan);
    assert!(
        new_unique.files.is_empty(),
        "proven empty is safe only for a real constraint"
    );
    assert!(new_unique_actual.is_empty());

    // The already-loaded old snapshot and its immutable postings are untouched.
    let old_again = actual_matches(&old, &parse_query_ast("needle").unwrap());
    assert_eq!(old_again, vec!["a.txt", "c.txt"]);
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
    assert_eq!(narrow.files, vec!["hit.txt"]);
    assert_eq!(actual, vec!["hit.txt"]);
    assert!(!narrow.full_scan);
    assert!(narrow.files.len() < all.len());
    let (full, _, _) = check_superset(&s, "NOT needle");
    assert!(full.full_scan);
    assert_eq!(full.files, all);
    assert!(!full.files.is_empty());
}
