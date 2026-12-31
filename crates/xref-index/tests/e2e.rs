//! End-to-end: build an index over a fixture tree, then search and xref it.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use regex::RegexBuilder;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};
use xref_search::parse_query;
use xref_search::query::Pattern;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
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

fn hit_paths(searcher: &Searcher, q: &str) -> HashSet<String> {
    searcher
        .search(&parse_query(q), 100_000)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.path)
        .collect()
}

/// The default-view postings must be exactly the deduplicated set of
/// occurrence ranges with at least one default-visible target. This is the
/// same SQL filter used by `rebuild_ref_occurrence_keys`, so an incremental,
/// no-op or SCIP-updated generation cannot silently keep stale keys.
fn assert_occurrence_postings_consistent(s: &Searcher, label: &str) {
    let conn = s.store().conn();
    let marker: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key='ref_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .ok();
    assert_eq!(
        marker.as_deref(),
        Some("1"),
        "{label}: materialized postings marker"
    );
    let actual: i64 = conn
        .query_row("SELECT COUNT(*) FROM ref_occurrence_keys", [], |r| r.get(0))
        .unwrap();
    let expected: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (
               SELECT t.symbol_id, f.path, r.start_byte, r.end_byte
               FROM ref_targets t
               JOIN refs r ON r.id=t.ref_id
               JOIN files f ON f.id=r.file_id
               WHERE r.origin!='l1'
                  OR NOT EXISTS (SELECT 1 FROM document_coverage dc
                                 WHERE dc.file_id=r.file_id)
               GROUP BY t.symbol_id, f.path, r.start_byte, r.end_byte)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        actual, expected,
        "{label}: postings must equal default-visible target occurrences"
    );
    let origin_marker: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .ok();
    assert_eq!(
        origin_marker.as_deref(),
        Some("1"),
        "{label}: materialized explicit-origin postings marker"
    );
    let origin_actual: i64 = conn
        .query_row("SELECT COUNT(*) FROM ref_origin_occurrence_keys", [], |r| {
            r.get(0)
        })
        .unwrap();
    let origin_expected: i64 = conn
        .query_row(
            "WITH origins(origin) AS (
                 SELECT DISTINCT origin FROM refs
                 UNION
                 SELECT DISTINCT origin FROM document_coverage
                 UNION
                 SELECT 'l1'
             )
             SELECT COUNT(*) FROM (
               SELECT o.origin, t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte
               FROM origins o
               JOIN refs r ON r.origin=o.origin OR (
                   r.origin='l1' AND NOT EXISTS (
                       SELECT 1 FROM document_coverage dc
                       WHERE dc.file_id=r.file_id AND dc.origin=o.origin))
               JOIN ref_targets t ON t.ref_id=r.id
               JOIN files f ON f.id=r.file_id
               GROUP BY o.origin, t.symbol_id, r.file_id, f.path,
                        r.start_byte, r.end_byte)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        origin_actual, origin_expected,
        "{label}: explicit-origin postings must equal per-origin visible target occurrences"
    );
}

#[test]
fn unnamed_parameter_type_name_does_not_shadow_same_header_type_alias() {
    let mach_types = "typedef struct thread *thread_t;\n";
    let thread_h = "#include \"mach_types.h\"\nstruct thread;\nextern void act_machine_sv_free(thread_t, int);\nextern void stack_handoff(thread_t from, thread_t to);\n";
    let (_root, _idx, s) = indexed(&[("mach_types.h", mach_types), ("thread.h", thread_h)]);
    let conn = s.store().conn();
    let bogus_vars: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='l1' AND name='thread_t' AND kind='variable'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        bogus_vars, 0,
        "unnamed parameter type must not define a variable"
    );
    let file = s.store().file_by_path("thread.h").unwrap().unwrap();
    // 1-based line 3, column inside `thread_t` in the unnamed parameter.
    let col = (thread_h.lines().nth(2).unwrap().find("thread_t").unwrap() + 1) as u32;
    let x = s.store().xref_at(file.id, 3, col).unwrap();
    assert_eq!(x.status, "resolved", "{:?}", x.targets);
    let target = &x.targets[0];
    assert_eq!(target.name, "thread_t");
    assert_eq!(
        target.kind, "type_alias",
        "type must not resolve to variable: {target:?}"
    );
    assert_eq!(
        target.location.as_ref().map(|loc| loc.path.as_str()),
        Some("mach_types.h")
    );
}

#[test]
fn full_text_core_rejects_symbol_and_filter_only_queries() {
    let (_root, _idx, s) = indexed(&[("a.c", "int main(void) { return 0; }\n")]);
    let err = s
        .search(&parse_query("file:a.c"), 10)
        .unwrap_err()
        .to_string();
    assert!(err.contains("at least one text pattern"), "{err}");
    let err = s
        .search(&parse_query("main sym:main"), 10)
        .unwrap_err()
        .to_string();
    assert!(err.contains("sym:"), "{err}");
}

/// Number of L1 symbol identities with this exact name.
fn symbol_count(searcher: &Searcher, name: &str) -> i64 {
    searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='l1' AND name=?1",
            [name],
            |r| r.get(0),
        )
        .unwrap()
}

// ---------------------------------------------------------------------------
// M1 correctness gate: regressions for the known P0 bugs.
// ---------------------------------------------------------------------------

#[test]
fn short_literal_without_trigram_must_not_return_empty() {
    // "ab" has a literal but no trigram: the index cannot constrain it.
    // The old planner called and_candidates([]) and returned no files.
    let (_root, _idx, s) = indexed(&[("a.txt", "xxabyy\n"), ("b.txt", "nothing\n")]);
    let paths = hit_paths(&s, "ab");
    assert!(paths.contains("a.txt"), "hits: {paths:?}");
}

#[test]
fn alternation_branch_without_literal_must_not_be_constrained() {
    // "abcdef|xy": the xy branch has no >=3-byte literal, so the whole
    // alternation is unconstrained (All), not filtered by "abcdef".
    let (_root, _idx, s) = indexed(&[("only_xy.txt", "xy\n"), ("has_abcdef.txt", "abcdef\n")]);
    let paths = hit_paths(&s, "/abcdef|xy/");
    assert!(paths.contains("only_xy.txt"), "hits: {paths:?}");
    assert!(paths.contains("has_abcdef.txt"), "hits: {paths:?}");
}

#[test]
fn multiple_terms_require_all_of_them_per_file() {
    // Counterexample: contains foo, abc and bcd (so the trigram candidates
    // match) but NOT the contiguous literal "abcd". The old evaluator
    // collected per-pattern hits without requiring the full AND.
    let files = [
        ("counter.txt", "foo abc bcd\n"),
        ("both.txt", "foo abcd\n"),
        ("only_foo.txt", "foo\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let paths = hit_paths(&s, "foo abcd");
    assert!(!paths.contains("counter.txt"), "hits: {paths:?}");
    assert!(!paths.contains("only_foo.txt"), "hits: {paths:?}");
    assert!(paths.contains("both.txt"), "hits: {paths:?}");
}

// ---------------------------------------------------------------------------
// Randomized differential test against a full-scan oracle.
// ---------------------------------------------------------------------------

fn line_starts(content: &str) -> Vec<usize> {
    let mut v = vec![0usize];
    for (i, b) in content.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

/// Full-scan oracle: same file set and regex/case semantics as the engine.
/// Returns the set of (path, line, 1-based byte column) match starts.
fn oracle(files: &[(&str, &str)], q: &str) -> HashSet<(String, u32, u32)> {
    let query = parse_query(q);
    let mut out = HashSet::new();
    for (path, content) in files {
        let starts = line_starts(content);
        let mut per_pattern: Vec<Vec<(u32, u32)>> = Vec::new();
        let mut all_match = true;
        for p in query.patterns() {
            let expr = match p {
                Pattern::Substring(s) | Pattern::Phrase(s) => regex::escape(s),
                Pattern::Regex(r) => r.clone(),
            };
            let re = RegexBuilder::new(&expr)
                .case_insensitive(!query.case_sensitive)
                .multi_line(true)
                .build()
                .unwrap();
            let spans: Vec<(u32, u32)> = re
                .find_iter(content)
                .map(|m| {
                    let start = m.start();
                    let li = match starts.binary_search(&start) {
                        Ok(i) => i,
                        Err(i) => i.saturating_sub(1),
                    };
                    (li as u32 + 1, (start - starts[li]) as u32 + 1)
                })
                .collect();
            if spans.is_empty() {
                all_match = false;
                break;
            }
            per_pattern.push(spans);
        }
        if all_match {
            for spans in per_pattern {
                for (l, c) in spans {
                    out.insert((path.to_string(), l, c));
                }
            }
        }
    }
    out
}

#[test]
fn randomized_differential_against_full_scan_oracle() {
    // Deterministic LCG so failures are reproducible.
    let mut state: u64 = 0x5eed_1234;
    let mut next = move || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as u32
    };
    let alphabet: Vec<char> = "abABc dfoo/12_K".chars().collect();
    let mut owned: Vec<(String, String)> = Vec::new();
    for i in 0..24 {
        let len = 5 + (next() % 180) as usize;
        let content: String = (0..len)
            .map(|_| alphabet[(next() as usize) % alphabet.len()])
            .collect();
        owned.push((format!("f{i:02}.txt"), content));
    }
    let files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let (_root, _idx, s) = indexed(&files);

    let queries = [
        "ab",
        "AB",
        "abc",
        "foo",
        "abcd|foo",
        "/a.c/",
        "ab cd",
        "foo ab",
        "o",
        "/ab+c/",
        "case:yes AB",
        "d foo",
        "/f.o/",
    ];
    for q in queries {
        let got: HashSet<(String, u32, u32)> = s
            .search(&parse_query(q), 100_000)
            .unwrap()
            .hits
            .into_iter()
            .map(|h| (h.path, h.line, h.col))
            .collect();
        let want = oracle(&files, q);
        assert_eq!(got, want, "query {q:?} diverges from oracle");
    }
}

#[test]
fn indexes_fixture_and_supports_search_and_xref() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "src/util.h", "int helper(int x);\n");
    write(
        root.path(),
        "src/util.c",
        "#include \"util.h\"\nint helper(int x) { return x + 1; }\n",
    );
    write(
        root.path(),
        "src/main.c",
        "#include \"util.h\"\nint main(void) { return helper(2); }\n",
    );
    write(
        root.path(),
        "src/Thing.java",
        "package p;\nclass Thing {\n  int size() { return 1; }\n}\n",
    );

    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(report.files >= 4, "files: {}", report.files);
    assert!(report.symbols > 0);
    assert!(report.refs > 0);
    assert!(report.resolve.resolved > 0);

    let searcher = Searcher::open(root.path(), idx.path()).unwrap();

    // Substring search.
    let out = searcher.search(&parse_query("helper"), 100).unwrap();
    assert!(out.hits.iter().any(|h| h.path == "src/util.c"));
    assert!(!out.full_scan);

    // File filter.
    let out = searcher
        .search(&parse_query(r"helper file:main\.c$"), 100)
        .unwrap();
    assert!(!out.hits.is_empty());
    assert!(out.hits.iter().all(|h| h.path.ends_with("main.c")));

    // Regex with a guaranteed literal.
    let out = searcher
        .search(&parse_query(r"/int\s+helper/"), 100)
        .unwrap();
    assert!(out.hits.iter().any(|h| h.path == "src/util.c"));

    // No match.
    let out = searcher.search(&parse_query("zzz_nothing"), 100).unwrap();
    assert!(out.hits.is_empty());

    // Xref: the `helper` call in main.c resolves to a definition.
    let conn = searcher.store().conn();
    let (fid, line, col): (i64, u32, u32) = conn
        .query_row(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='src/main.c' AND r.name='helper' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = searcher.store().xref_at(fid, line, col).unwrap();
    assert!(!x.targets.is_empty(), "definition resolved");
    let def = &x.targets[0];
    let def_path = def.location.as_ref().map(|l| l.path.as_str());
    assert!(
        def_path == Some("src/util.h") || def_path == Some("src/util.c"),
        "def path: {def_path:?}"
    );
    assert!(x.via_ref);
}

#[test]
fn snapshot_content_is_immutable() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "original_marker\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    // Mutate the working tree after the snapshot was published.
    write(root.path(), "a.txt", "changed_marker\n");
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        s.search(&parse_query("original_marker"), 10)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert!(s
        .search(&parse_query("changed_marker"), 10)
        .unwrap()
        .hits
        .is_empty());
    let content = String::from_utf8(s.read_file("a.txt").unwrap()).unwrap();
    assert!(content.contains("original_marker"));
}

#[test]
fn unknown_or_escaping_paths_are_rejected() {
    let (_root, _idx, s) = indexed(&[("a.txt", "hello\n")]);
    assert!(s.read_file("nope.txt").is_err());
    assert!(s.read_file("../outside.txt").is_err());
    assert!(s.read_file("/etc/passwd").is_err());
}

#[test]
fn unicode_case_folding_is_not_missed() {
    // Kelvin sign (U+212A) folds to ASCII 'k' under Unicode case folding.
    let (_root, _idx, s) = indexed(&[("k.txt", "loc\u{212A}\n"), ("plain.txt", "nothing\n")]);
    let paths = hit_paths(&s, "lock");
    assert!(paths.contains("k.txt"), "hits: {paths:?}");
}

#[test]
fn hir_decoded_non_ascii_is_not_filtered_by_ascii_pattern() {
    // The pattern source is ASCII, but the HIR decodes to the Kelvin sign,
    // which matches ASCII "kkk" under case-insensitive matching.
    let (_root, _idx, s) = indexed(&[("kkk.txt", "kkk\n")]);
    let paths = hit_paths(&s, r"/(?i)\x{212A}\x{212A}\x{212A}/");
    assert!(paths.contains("kkk.txt"), "hits: {paths:?}");
}

#[test]
fn per_file_cap_boundary_sets_truncated() {
    let exactly = "needle\n".repeat(500);
    let over = "needle\n".repeat(501);

    let (_r1, _i1, s1) = indexed(&[("a.txt", exactly.as_str())]);
    let out = s1.search(&parse_query("needle"), 10_000).unwrap();
    assert_eq!(out.hits.len(), 500);
    assert!(!out.truncated, "exactly at cap must not be truncated");

    let (_r2, _i2, s2) = indexed(&[("a.txt", over.as_str())]);
    let out = s2.search(&parse_query("needle"), 10_000).unwrap();
    assert_eq!(out.hits.len(), 500);
    assert!(out.truncated, "one past the cap must be truncated");
}

#[test]
fn global_limit_boundary_sets_truncated() {
    let (_root, _idx, s) = indexed(&[("a.txt", "x1\nx2\n"), ("b.txt", "x3\nx4\n")]);
    let exact = s.search(&parse_query("x"), 4).unwrap();
    assert_eq!(exact.hits.len(), 4);
    assert!(!exact.truncated, "exactly at limit must not be truncated");

    let over = s.search(&parse_query("x"), 3).unwrap();
    assert_eq!(over.hits.len(), 3);
    assert!(over.truncated, "one past the limit must be truncated");
}

// ---------------------------------------------------------------------------
// M2: symbol identity fixtures
// ---------------------------------------------------------------------------

fn ref_pos(s: &Searcher, path: &str, name: &str) -> (i64, u32, u32) {
    s.store()
        .conn()
        .query_row(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path=?1 AND r.name=?2 ORDER BY r.line, r.col LIMIT 1",
            rusqlite::params![path, name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

#[test]
fn same_named_static_functions_stay_distinct() {
    let files = [
        (
            "a.c",
            "static int helper(void) { return 1; }\nint a(void) { return helper(); }\n",
        ),
        (
            "b.c",
            "static int helper(void) { return 2; }\nint b(void) { return helper(); }\n",
        ),
    ];
    let (_root, _idx, s) = indexed(&files);
    let n: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(DISTINCT s.id) FROM symbols s WHERE s.name='helper'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2, "static helpers in different files must not merge");

    for path in ["a.c", "b.c"] {
        let (fid, line, col) = ref_pos(&s, path, "helper");
        let x = s.store().xref_at(fid, line, col).unwrap();
        assert_eq!(
            x.targets[0].location.as_ref().map(|l| l.path.as_str()),
            Some(path),
            "call in {path} must target its own file"
        );
    }
}

#[test]
fn java_overloads_are_not_merged() {
    let src = "class Over {\n  int f(int x) { return x; }\n  int f(String y) { return y.length(); }\n  int g() { return f(1); }\n}\n";
    let (_root, _idx, s) = indexed(&[("Over.java", src)]);
    let n: i64 = s
        .store()
        .conn()
        .query_row("SELECT COUNT(*) FROM symbols WHERE name='f'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(n >= 2, "overloads must stay distinct, got {n}");

    // A call keeps both overloads as candidates and is ambiguous.
    let (fid, line, col) = ref_pos(&s, "Over.java", "f");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "ambiguous", "targets: {:?}", x.targets);
    assert!(
        x.targets.len() >= 2,
        "both overloads must be candidates: {:?}",
        x.targets
    );
    // Clients page references through the bounded refs path instead.
    let page = s
        .store()
        .refs_for_symbol_page(x.targets[0].symbol_id, 10, 0)
        .unwrap();
    assert!(page.len() <= 10);
}

#[test]
fn python_locals_in_different_functions_stay_distinct() {
    let src = "\
def f1():
    value = 1
    return value

def f2():
    value = 2
    return value

class A:
    def m1(self):
        value = 3
        return value
    def m2(self):
        value = 4
        return value
";
    let (_root, _idx, s) = indexed(&[("m.py", src)]);
    let rows: Vec<(i64, String)> = s
        .store()
        .conn()
        .prepare("SELECT id, key FROM symbols WHERE name='value'")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let ids: HashSet<i64> = rows.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids.len(), 4, "per-function locals must not merge: {rows:?}");
    for scope in ["f1", "f2", "m1", "m2"] {
        assert!(
            rows.iter().any(|(_, key)| key.contains(scope)),
            "no key scoped to {scope}: {rows:?}"
        );
    }
}

#[test]
fn external_linkage_declaration_and_definition_merge() {
    let files = [
        ("a.h", "int shared_fn(int x);\n"),
        (
            "a.c",
            "#include \"a.h\"\nint shared_fn(int x) { return x; }\n",
        ),
    ];
    let (_root, _idx, s) = indexed(&files);
    let (n, locs): (i64, i64) = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(DISTINCT s.id), COUNT(l.id) FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id WHERE s.name='shared_fn'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(n, 1, "external declaration+definition must merge");
    assert_eq!(locs, 2, "both locations are kept");
    let mut roles: Vec<String> = s
        .store()
        .conn()
        .prepare(
            "SELECT DISTINCT l.role FROM symbol_locations l
             JOIN symbols s ON s.id=l.symbol_id WHERE s.name='shared_fn'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    roles.sort();
    assert_eq!(roles, vec!["declaration", "definition"]);
}

#[test]
fn merge_requires_same_language_and_scope() {
    // Same signature, include-connected, but C declaration vs C++ definition.
    let (_r, _i, s) = indexed(&[
        ("h.h", "int f(void);\n"),
        ("b.cpp", "#include \"h.h\"\nint f(void) { return 0; }\n"),
    ]);
    assert_eq!(symbol_count(&s, "f"), 2, "never merge across languages");

    // Same file, same signature, different namespaces.
    let (_r, _i, s) = indexed(&[(
        "ns.cpp",
        "namespace n1 { int f(void); }\nnamespace n2 { int f(void) { return 0; } }\n",
    )]);
    assert_eq!(
        symbol_count(&s, "f"),
        2,
        "different namespaces must not merge"
    );

    // Same file, same signature, different classes.
    let (_r, _i, s) = indexed(&[(
        "cls.cpp",
        "class A { public: void g(void); };\nclass B { public: void g(void) {} };\n",
    )]);
    assert_eq!(symbol_count(&s, "g"), 2, "different classes must not merge");
}

#[test]
fn merge_respects_c_linkage() {
    // Same file: internal declaration + definition merge.
    let (_r, _i, s) = indexed(&[(
        "s1.c",
        "static int st(void);\nstatic int st(void) { return 0; }\n",
    )]);
    assert_eq!(symbol_count(&s, "st"), 1);

    // Include-connected but different files: internal symbols never merge.
    let (_r, _i, s) = indexed(&[
        ("s.h", "static int st2(void);\n"),
        (
            "s2.c",
            "#include \"s.h\"\nstatic int st2(void) { return 0; }\n",
        ),
    ]);
    assert_eq!(symbol_count(&s, "st2"), 2);

    // extern declaration vs static definition: different linkage classes.
    let (_r, _i, s) = indexed(&[
        ("e.h", "extern int mix(void);\n"),
        (
            "e.c",
            "#include \"e.h\"\nstatic int mix(void) { return 0; }\n",
        ),
    ]);
    assert_eq!(symbol_count(&s, "mix"), 2);
}

#[test]
fn cpp_out_of_class_definitions_merge_with_their_declarations() {
    // Qualifier becomes the definition scope, so it matches the in-class
    // declaration instead of the global scope.
    let (_r, _i, s) = indexed(&[(
        "out.cpp",
        "class A { public: void h(int x); };\nvoid A::h(int x) { }\n",
    )]);
    assert_eq!(symbol_count(&s, "h"), 1);

    // Nested namespace, destructor and operator keep their spelled names.
    let (_r, _i, s) = indexed(&[(
        "n.cpp",
        "namespace n { class A { public: void k(void); ~A(); bool operator==(const A&); }; }\n\
         void n::A::k(void) { }\n\
         n::A::~A() { }\n\
         bool n::A::operator==(const A&) { return true; }\n",
    )]);
    assert_eq!(symbol_count(&s, "k"), 1);
    assert_eq!(symbol_count(&s, "~A"), 1);
    assert_eq!(symbol_count(&s, "operator=="), 1);
}

#[test]
fn adding_a_definition_breaks_global_uniqueness() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/x.c", "int helper(void) { return 1; }\n");
    write(
        root.path(),
        "c/use.c",
        "int main(void) { return helper(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        let (fid, line, col) = ref_pos(&s, "c/use.c", "helper");
        let x = s.store().xref_at(fid, line, col).unwrap();
        assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
        assert_eq!(x.targets.len(), 1);
    }

    // A second definition elsewhere, with no include/import/same-package or
    // same-directory evidence, must turn the old unique resolution ambiguous.
    write(root.path(), "b/y.c", "int helper(void) { return 2; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (fid, line, col) = ref_pos(&s, "c/use.c", "helper");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "ambiguous", "targets: {:?}", x.targets);
    assert!(x.targets.len() >= 2, "targets: {:?}", x.targets);
}

#[test]
fn declaration_only_duplicates_do_not_break_the_build() {
    // Two declarations of the same name in connected headers, no definition.
    // Merging must never pick an already-deleted symbol as canonical.
    let files = [
        ("a.h", "int only_decl(int x);\n"),
        ("b.h", "#include \"a.h\"\nint only_decl(int x);\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let n: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE name='only_decl'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(n >= 1);
}

#[test]
fn multiple_connected_definitions_stay_ambiguous() {
    // A shared header declaration included by two files that each define the
    // name: the declaration must not merge into an arbitrary definition.
    let files = [
        ("shared.h", "int multi(int x);\n"),
        (
            "a.c",
            "#include \"shared.h\"\nstatic int multi(int x) { return 1; }\n",
        ),
        (
            "b.c",
            "#include \"shared.h\"\nstatic int multi(int x) { return 2; }\n",
        ),
    ];
    let (_root, _idx, s) = indexed(&files);
    let n: i64 = s
        .store()
        .conn()
        .query_row("SELECT COUNT(*) FROM symbols WHERE name='multi'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 3, "1 declaration + 2 definitions must stay separate");
}

#[test]
fn incompatible_signatures_do_not_merge() {
    let files = [
        ("a.h", "int incompat(int x);\n"),
        (
            "a.c",
            "#include \"a.h\"\nint incompat(char *s) { return 0; }\n",
        ),
    ];
    let (_root, _idx, s) = indexed(&files);
    let n: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE name='incompat'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2, "different parameter lists must not merge");
}

#[test]
fn cpp_overloads_stay_distinct_and_ambiguous() {
    let src = "class Calc {\npublic:\n  int add(int a) { return a; }\n  int add(double b) { return (int)b; }\n  int use() { return add(1); }\n};\n";
    let (_root, _idx, s) = indexed(&[("Calc.cpp", src)]);
    let n: i64 = s
        .store()
        .conn()
        .query_row("SELECT COUNT(*) FROM symbols WHERE name='add'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(n >= 2, "C++ overloads must stay distinct, got {n}");
    let (fid, line, col) = ref_pos(&s, "Calc.cpp", "add");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "ambiguous", "targets: {:?}", x.targets);
    assert!(x.targets.len() >= 2, "targets: {:?}", x.targets);
}

#[test]
fn cpp_cv_qualified_overloads_stay_distinct() {
    let src = "class Q {\npublic:\n  int f() { return 0; }\n  int f() const { return 1; }\n};\n";
    let (_root, _idx, s) = indexed(&[("Q.cpp", src)]);
    let n: i64 = s
        .store()
        .conn()
        .query_row("SELECT COUNT(*) FROM symbols WHERE name='f'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 2, "f() and f() const must stay distinct");
}

#[test]
fn enclosing_symbol_is_backfilled_from_scope() {
    let (_root, _idx, s) =
        indexed(&[("a.c", "int outer(void) { int inner = 1; return inner; }\n")]);
    let conn = s.store().conn();
    let (enclosing, outer_id, enc): (Option<i64>, i64, Option<String>) = conn
        .query_row(
            "SELECT r.enclosing_symbol_id, s.id, r.enclosing_key FROM refs r
             JOIN files f ON f.id=r.file_id
             JOIN symbols s ON s.name='outer'
             WHERE f.path='a.c' AND r.name='inner' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(enclosing, Some(outer_id), "enclosing_key={enc:?}");
}

#[test]
fn ambiguous_enclosing_is_not_guessed() {
    // Two overloads of x: the enclosing scope of helper() cannot pick one.
    let src = "class A {\n  void x(int a) { helper(); }\n  void x(double b) { helper(); }\n};\n";
    let (_root, _idx, s) = indexed(&[("A.java", src)]);
    let n: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='A.java' AND r.name='helper' AND r.enclosing_symbol_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(n >= 1, "ambiguous enclosing must stay NULL");
}

#[test]
fn dynamic_member_access_is_unsupported() {
    let src = "class T { int n; int get() { return this.n; } }\n";
    let (_root, _idx, s) = indexed(&[("T.java", src)]);
    let status: String = s
        .store()
        .conn()
        .query_row(
            "SELECT r.resolution_status FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='T.java' AND r.name='n' AND r.kind='reference' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "unsupported");
    // No target is guessed for it.
    let n: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM ref_targets t JOIN refs r ON r.id=t.ref_id WHERE r.name='n'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn python_local_shadowing_resolves_to_the_local() {
    let src = "value = 1\ndef f():\n    value = 2\n    return value\n";
    let (_root, _idx, s) = indexed(&[("m.py", src)]);
    let (fid, line, col) = ref_pos(&s, "m.py", "value");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
    let local_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE name='value' AND container='f'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        x.targets[0].symbol_id, local_id,
        "must resolve to the local definition, not the global"
    );
}

#[test]
fn python_parameter_shadowing_resolves_to_the_parameter() {
    let src = "value = 1\ndef g(value):\n    return value\n";
    let (_root, _idx, s) = indexed(&[("m.py", src)]);
    let (fid, line, col) = ref_pos(&s, "m.py", "value");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
    let param_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE name='value' AND container='g'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        x.targets[0].symbol_id, param_id,
        "must resolve to the parameter"
    );
}

#[test]
fn pool_does_not_serialize_work() {
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "hello\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 2).unwrap();

    // Two workers must be able to hold connections at the same time.
    let state = Arc::new((Mutex::new(0usize), Condvar::new()));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let pool = Arc::clone(&pool);
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                let s = pool.acquire().expect("pool has idle connections");
                let (m, cv) = &*state;
                let mut active = m.lock().unwrap();
                *active += 1;
                cv.notify_all();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while *active < 2 {
                    let now = std::time::Instant::now();
                    assert!(now < deadline, "work was serialized by the pool");
                    let (guard, _) = cv.wait_timeout(active, deadline - now).unwrap();
                    active = guard;
                }
                drop(active);
                // Real query while holding the connection.
                s.store().counts().unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn repo_manifest_attributes_files_to_projects() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest><project name="proj/a" path="a"/></manifest>"#,
    );
    write(root.path(), "a/src/x.c", "int f(void) { return 0; }\n");
    write(root.path(), "other/y.c", "int g(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows: Vec<(String, Option<String>)> = s
        .store()
        .conn()
        .prepare("SELECT path, repo FROM files ORDER BY path")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        rows,
        vec![
            ("a/src/x.c".to_string(), Some("proj/a".to_string())),
            ("other/y.c".to_string(), None),
        ]
    );
}

#[test]
fn broken_manifest_fails_the_build() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    // Missing include: a manifest exists but cannot be parsed.
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest><include name="missing.xml"/></manifest>"#,
    );
    assert!(build_index(&IndexOptions::new(root.path(), idx.path())).is_err());

    // Invalid XML fails too.
    write(root.path(), ".repo/manifest.xml", "<manifest><project");
    assert!(build_index(&IndexOptions::new(root.path(), idx.path())).is_err());

    // No manifest at all is fine.
    std::fs::remove_dir_all(root.path().join(".repo")).unwrap();
    assert!(build_index(&IndexOptions::new(root.path(), idx.path())).is_ok());
}

#[test]
fn facts_cache_reuses_unchanged_files() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    write(root.path(), "b.py", "def b():\n    return 1\n");
    let first = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert_eq!(first.facts.hits, 0);
    assert_eq!(first.facts.misses, 2);

    // Change only b.py: a.c is served from the facts cache. (A fully
    // unchanged build now takes the no-op path and parses nothing.)
    write(root.path(), "b.py", "def b():\n    return 2\n");
    let second = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!second.noop);
    assert_eq!(second.facts.hits, 1);
    assert_eq!(second.facts.misses, 1);
    assert!(second.symbols > 0);

    // Change a.c too: still one hit, one miss.
    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    let third = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert_eq!(third.facts.hits, 1);
    assert_eq!(third.facts.misses, 1);
}

#[test]
fn corrupt_facts_fall_back_to_parsing() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    write(root.path(), "b.c", "int b(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    for entry in walkdir::WalkDir::new(idx.path().join("facts"))
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
    {
        std::fs::write(entry.path(), b"garbage").unwrap();
    }
    // A changed file forces a real build; a.c's corrupt cache entry must be
    // a miss, not silently reused.
    write(root.path(), "b.c", "int b(void) { return 1; }\n");
    let again = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!again.noop);
    assert_eq!(again.facts.hits, 0);
    assert_eq!(again.facts.misses, 2);
    assert!(again.symbols > 0);
}

#[test]
fn doc_ids_are_stable_and_never_reused() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    write(root.path(), "b/c.c", "int c(void) { return 0; }\n");

    let ids = |s: &Searcher| -> std::collections::HashMap<String, u32> {
        s.store()
            .conn()
            .prepare("SELECT path, doc_id FROM files")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let first = ids(&Searcher::open(root.path(), idx.path()).unwrap());
    assert_eq!(first.len(), 2);

    // Rebuild: identical ids.
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let second = ids(&Searcher::open(root.path(), idx.path()).unwrap());
    assert_eq!(first, second);

    // Rename: the new path gets a new id.
    std::fs::rename(root.path().join("a.c"), root.path().join("d.c")).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let renamed = ids(&Searcher::open(root.path(), idx.path()).unwrap());
    assert_ne!(renamed["d.c"], first["a.c"]);
    assert_eq!(renamed["b/c.c"], first["b/c.c"]);

    // Rename back: the original id returns.
    std::fs::rename(root.path().join("d.c"), root.path().join("a.c")).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let reverted = ids(&Searcher::open(root.path(), idx.path()).unwrap());
    assert_eq!(reverted["a.c"], first["a.c"]);

    // A deleted file's id is not handed to another file.
    let deleted = first["b/c.c"];
    std::fs::remove_file(root.path().join("b/c.c")).unwrap();
    write(root.path(), "e.c", "int e(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let after = ids(&Searcher::open(root.path(), idx.path()).unwrap());
    assert_ne!(after["e.c"], deleted);
}

#[test]
fn rebuild_keeps_search_and_xref_results_equivalent() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int needle(void) { return 1; }\n");
    write(
        root.path(),
        "b.c",
        "int caller(void) { return needle(); }\n",
    );

    type Xref = (String, Vec<(String, Option<String>, Option<u32>, String)>);
    let snapshot = |s: &Searcher| -> (Vec<(String, u32, u32)>, Xref) {
        let out = s.search(&parse_query("needle"), 100).unwrap();
        let search = out
            .hits
            .iter()
            .map(|h| (h.path.clone(), h.line, h.col))
            .collect::<Vec<_>>();
        let (fid, line, col) = ref_pos(s, "b.c", "needle");
        let x = s.store().xref_at(fid, line, col).unwrap();
        let targets = x
            .targets
            .iter()
            .map(|t| {
                let loc = t.location.as_ref();
                (
                    t.name.clone(),
                    loc.map(|l| l.path.clone()),
                    loc.map(|l| l.line),
                    t.role.clone(),
                )
            })
            .collect::<Vec<_>>();
        (search, (x.status, targets))
    };

    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let before = snapshot(&Searcher::open(root.path(), idx.path()).unwrap());
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let after = snapshot(&Searcher::open(root.path(), idx.path()).unwrap());
    assert_eq!(before, after, "search and xref must survive a rebuild");
    assert_eq!(before.1 .0, "resolved");
    assert!(!before.1 .1.is_empty());
}

// ---------------------------------------------------------------------------
// M4: incremental builds must be equivalent to a full rebuild
// ---------------------------------------------------------------------------

fn search_dump(s: &Searcher) -> Vec<String> {
    let mut out = Vec::new();
    for q in [
        "int",
        "needle",
        "foo",
        "helper",
        r"/int\s+\w+\(",
        "file:a.c int",
    ] {
        let res = s.search(&parse_query(q), 1000).unwrap();
        out.push(format!("Q {q}"));
        out.extend(
            res.hits
                .iter()
                .map(|h| format!("{}:{}:{}", h.path, h.line, h.col)),
        );
    }
    out
}

fn xref_dump(s: &Searcher) -> Vec<String> {
    let conn = s.store().conn();
    let mut out = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT f.path, r.line, r.col, r.name, r.resolution_status
             FROM refs r JOIN files f ON f.id=r.file_id
             ORDER BY f.path, r.line, r.col, r.name",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok(format!(
                "R {}:{}:{} {} {}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?
            ))
        })
        .unwrap();
    for row in rows {
        out.push(row.unwrap());
    }
    let mut stmt = conn
        .prepare(
            "SELECT f.path, r.line, r.col, s.name, f2.path, l2.line, l2.role
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             JOIN symbols s ON s.id=t.symbol_id
             JOIN symbol_locations l2 ON l2.id = (
                 SELECT x.id FROM symbol_locations x WHERE x.symbol_id=s.id
                 ORDER BY CASE x.role WHEN 'definition' THEN 0 ELSE 1 END, x.id LIMIT 1)
             JOIN files f2 ON f2.id=l2.file_id
             ORDER BY f.path, r.line, r.col, s.name, f2.path, l2.line",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok(format!(
                "T {}:{}:{} -> {} @ {}:{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?
            ))
        })
        .unwrap();
    for row in rows {
        out.push(row.unwrap());
    }
    out
}

fn dump_query(conn: &rusqlite::Connection, sql: &str, cols: usize) -> Vec<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    let rows = stmt
        .query_map([], |r| {
            let mut parts = Vec::new();
            for i in 0..cols {
                let v: rusqlite::types::Value = r.get(i).unwrap();
                parts.push(match v {
                    rusqlite::types::Value::Null => "∅".to_string(),
                    rusqlite::types::Value::Integer(i) => i.to_string(),
                    rusqlite::types::Value::Real(f) => f.to_string(),
                    rusqlite::types::Value::Text(t) => t,
                    rusqlite::types::Value::Blob(_) => "<blob>".to_string(),
                });
            }
            Ok(parts.join("\u{1f}"))
        })
        .unwrap();
    rows.map(|r| r.unwrap()).collect()
}

/// Semantic dump of the index DB: ids, generation names and allocator state
/// are physical and excluded; every user-visible field is compared.
fn db_dump(s: &Searcher) -> Vec<String> {
    let conn = s.store().conn();
    let queries: &[(&str, &str, usize)] = &[
        (
            "F",
            "SELECT path, COALESCE(repo,''), lang, size, hash, is_ascii, content_length
             FROM files ORDER BY path",
            7,
        ),
        (
            "S",
            "SELECT name, kind, COALESCE(container,''), COALESCE(signature,''),
                    COALESCE(params,''), COALESCE(scope,''), origin
             FROM symbols ORDER BY 1,2,6,5,7",
            7,
        ),
        (
            "L",
            "SELECT f.path, s.name, s.kind, COALESCE(s.scope,''), l.start_byte, l.end_byte, l.role
             FROM symbol_locations l
             JOIN symbols s ON s.id=l.symbol_id JOIN files f ON f.id=l.file_id
             ORDER BY 1,2,3,4,5,7",
            7,
        ),
        (
            "R",
            "SELECT f.path, r.start_byte, r.end_byte, r.name, r.kind, r.resolution_status,
                    COALESCE(r.enclosing_key,''), COALESCE(r.candidate_count,-1),
                    r.candidates_truncated, COALESCE(ef.path,''), COALESCE(es.name,''),
                    COALESCE(es.scope,'')
             FROM refs r JOIN files f ON f.id=r.file_id
             LEFT JOIN symbols es ON es.id=r.enclosing_symbol_id
             LEFT JOIN symbol_locations el ON el.id =
                 (SELECT MIN(x.id) FROM symbol_locations x WHERE x.symbol_id=es.id)
             LEFT JOIN files ef ON ef.id=el.file_id
             ORDER BY 1,2,4",
            12,
        ),
        (
            "T",
            "SELECT f.path, r.start_byte, r.name, s.name, s.kind, COALESCE(s.scope,''),
                    t.rank, t.origin, t.confidence
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
             JOIN symbols s ON s.id=t.symbol_id
             ORDER BY 1,2,3,7,4,6",
            9,
        ),
        (
            "I",
            "SELECT f.path, i.target, i.quoted, i.kind, i.line, i.col
             FROM includes i JOIN files f ON f.id=i.file_id
             ORDER BY 1,5,2",
            6,
        ),
        (
            "K",
            "SELECT s.name, s.kind, COALESCE(s.scope,''), COALESCE(s.container,''),
                    f.path, k.start_byte, k.end_byte, k.line, k.col,
                    k.end_line, k.end_col
             FROM ref_occurrence_keys k
             JOIN symbols s ON s.id=k.symbol_id
             JOIN files f ON f.id=k.file_id
             ORDER BY 5,6,1,2,3,4",
            11,
        ),
        (
            "O",
            "SELECT o.origin, s.name, s.kind, COALESCE(s.scope,''),
                    f.path, o.start_byte, o.end_byte, o.line, o.col
             FROM ref_origin_occurrence_keys o
             JOIN symbols s ON s.id=o.symbol_id
             JOIN files f ON f.id=o.file_id
             ORDER BY 1,5,6,2,3,4",
            9,
        ),
        (
            "M",
            "SELECT key, value FROM meta WHERE key='ref_occurrence_keys' ORDER BY 1",
            2,
        ),
        (
            "OM",
            "SELECT key, value FROM meta WHERE key='ref_origin_occurrence_keys' ORDER BY 1",
            2,
        ),
    ];
    let mut out = Vec::new();
    for (tag, sql, cols) in queries {
        for row in dump_query(conn, sql, *cols) {
            out.push(format!("{tag} {row}"));
        }
    }
    out
}

#[test]
fn incremental_matches_full_rebuild() {
    let root = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    let full = tempfile::tempdir().unwrap();

    let check = |label: &str| {
        build_index(&IndexOptions::new(root.path(), inc.path()))
            .unwrap_or_else(|e| panic!("incremental build failed at {label}: {e:#}"));
        // A true full rebuild: wipe every generation and the id allocator.
        std::fs::remove_dir_all(full.path()).unwrap();
        std::fs::create_dir_all(full.path()).unwrap();
        build_index(&IndexOptions::new(root.path(), full.path())).unwrap();
        let a = Searcher::open(root.path(), inc.path()).unwrap();
        let b = Searcher::open(root.path(), full.path()).unwrap();
        assert_occurrence_postings_consistent(&a, &format!("{label} incremental"));
        assert_occurrence_postings_consistent(&b, &format!("{label} full"));
        assert_eq!(
            search_dump(&a),
            search_dump(&b),
            "search mismatch at {label}"
        );
        assert_eq!(xref_dump(&a), xref_dump(&b), "xref mismatch at {label}");
        assert_eq!(db_dump(&a), db_dump(&b), "db mismatch at {label}");
    };

    write(root.path(), "a.c", "int needle(void) { return 1; }\n");
    write(
        root.path(),
        "b.c",
        "int caller(void) { return needle(); }\n",
    );
    check("initial");

    write(
        root.path(),
        "a.c",
        "int needle(void) { return 2; } int foo;\n",
    );
    check("modify");

    std::fs::remove_file(root.path().join("b.c")).unwrap();
    check("delete");

    write(
        root.path(),
        "c.c",
        "int helper(void) { return needle(); }\n",
    );
    check("add");

    std::fs::rename(root.path().join("a.c"), root.path().join("d.c")).unwrap();
    check("rename");

    std::fs::rename(root.path().join("d.c"), root.path().join("a.c")).unwrap();
    check("rename back");

    write(root.path(), "a.c", "");
    check("empty");

    write(root.path(), "a.c", "int needle(void) { return 3; }\n");
    check("restore");

    // Same size and mtime, different bytes: the strict mode hashes content.
    let p = root.path().join("a.c");
    let meta = fs::metadata(&p).unwrap();
    let mtime = meta.modified().unwrap();
    fs::write(&p, "z".repeat(meta.len() as usize)).unwrap();
    let f = fs::OpenOptions::new().write(true).open(&p).unwrap();
    f.set_modified(mtime).unwrap();
    drop(f);
    check("same size+mtime");

    // Binary <-> text <-> binary.
    write(root.path(), "bin.dat", "abc\0def");
    check("binary added (skipped)");
    write(root.path(), "bin.dat", "plain text\n");
    check("binary to text");
    write(root.path(), "bin.dat", "abc\0def");
    check("text to binary");

    // Empty <-> short repeatedly.
    write(root.path(), "short.c", "");
    check("short empty");
    write(root.path(), "short.c", "a\n");
    check("short one");
    write(root.path(), "short.c", "");
    check("short empty again");

    // Drive past the fan-in threshold and observe a real compaction.
    let mut saw_compaction = false;
    for i in 0..12 {
        write(
            root.path(),
            "a.c",
            &format!("int needle(void) {{ return {}; }}\n", 10 + i),
        );
        check(&format!("generation {i}"));
        let (segs, states) = manifest_stats(inc.path());
        if i > 0 && segs == 1 {
            saw_compaction = true;
            assert_eq!(states, 0, "compaction must clear doc states");
        }
    }
    assert!(
        saw_compaction,
        "the sequence must trigger a real compaction"
    );

    // A failed build must not move CURRENT; the old snapshot stays usable.
    let before = fs::read_to_string(inc.path().join("CURRENT")).unwrap();
    write(root.path(), ".repo/manifest.xml", "<manifest><project");
    assert!(build_index(&IndexOptions::new(root.path(), inc.path())).is_err());
    assert_eq!(
        fs::read_to_string(inc.path().join("CURRENT")).unwrap(),
        before,
        "a failed build must not publish"
    );
    let s = Searcher::open(root.path(), inc.path()).unwrap();
    assert!(!s
        .search(&parse_query("needle"), 10)
        .unwrap()
        .hits
        .is_empty());
    fs::remove_dir_all(root.path().join(".repo")).unwrap();
}

/// (segment count, doc state count) from the current manifest.
fn manifest_stats(idx: &Path) -> (usize, usize) {
    let current = fs::read_to_string(idx.join("CURRENT")).unwrap();
    let manifest = fs::read_to_string(
        idx.join("generations")
            .join(current.trim())
            .join("manifest.json"),
    )
    .unwrap();
    let seg = &manifest[manifest.find("\"segments\":").unwrap()..];
    let seg = &seg[..seg.find(']').unwrap()];
    let st = &manifest[manifest.find("\"doc_states\":").unwrap()..];
    let st = &st[..st.find(']').unwrap()];
    (
        seg.matches("\"name\"").count(),
        st.matches("\"doc_id\"").count(),
    )
}

#[test]
fn unchanged_rebuild_writes_no_empty_delta() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int needle(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert_eq!(
        manifest_stats(idx.path()).0,
        1,
        "first build is a single base"
    );

    // Grow to the 8-segment limit: 7 changed rebuilds on top of the base.
    for i in 0..7 {
        write(
            root.path(),
            "a.c",
            &format!("int needle(void) {{ return {}; }}\n", i + 2),
        );
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    }
    let at_limit = manifest_stats(idx.path());
    assert_eq!(at_limit.0, 8, "at the segment limit");

    // Ten unchanged rebuilds: the limit must not trigger a compaction (which
    // would reindex everything and reset the segment and doc-state lists).
    for _ in 0..10 {
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        assert_eq!(
            manifest_stats(idx.path()),
            at_limit,
            "no new segment and no compaction when nothing changed"
        );
    }

    // The snapshot still serves the content.
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(s.search(&parse_query("needle"), 10).unwrap().hits.len(), 1);
}

#[test]
fn repeated_unchanged_builds_publish_nothing() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    write(root.path(), "b.py", "x = 1\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generation = current.trim().to_string();
    let generations = idx.path().join("generations");
    let count = fs::read_dir(&generations).unwrap().count();
    let manifest_path = generations.join(&generation).join("manifest.json");
    let manifest_before = fs::read(&manifest_path).unwrap();

    for _ in 0..100 {
        let r = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        assert!(r.noop, "an unchanged build must take the no-op path");
        assert_eq!(r.generation, generation);
        assert_eq!(r.parsed_files, 0);
        assert_eq!(r.symbols, 0);
        assert_eq!(r.refs, 0);
    }

    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current,
        "CURRENT must not change"
    );
    assert_eq!(
        fs::read_dir(&generations).unwrap().count(),
        count,
        "no generation directory may be added"
    );
    assert_eq!(
        fs::read(&manifest_path).unwrap(),
        manifest_before,
        "the manifest must not be rewritten"
    );
    // The untouched index still serves its content and keeps its materialized
    // postings marker (a no-op must not drop or invalidate it).
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_occurrence_postings_consistent(&s, "unchanged no-op build");
    assert_eq!(s.search(&parse_query("f"), 10).unwrap().hits.len(), 1);
}

#[test]
fn legacy_generation_without_postings_marker_is_materialized_once() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int needle(void) { return 1; }\n");
    write(
        root.path(),
        "b.c",
        "int caller(void) { return needle(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let before = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db = idx
        .path()
        .join("generations")
        .join(&before)
        .join("index.sqlite");
    {
        // Simulate a same-format generation written before the marker was
        // introduced: the keys table may exist, but the published metadata
        // does not prove it is current.
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("DELETE FROM meta WHERE key='ref_occurrence_keys'", [])
            .unwrap();
    }
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        s.search(&parse_query("needle"), 10).unwrap().hits.len(),
        2,
        "an unmarked generation is still readable through the fallback"
    );
    drop(s);

    // Unchanged input must not take the no-op path: one generation is
    // published to materialize the postings marker. Pretending it was a no-op
    // would leave the old snapshot permanently on the fallback path.
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        !report.noop,
        "missing marker must disable the no-op fast path"
    );
    assert_ne!(report.generation, before);
    let materialized = report.generation.clone();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_occurrence_postings_consistent(&s, "legacy marker materialization");
    drop(s);

    // Only after materialization can an unchanged input be a true no-op.
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(report.noop, "a second unchanged build is a true no-op");
    assert_eq!(report.generation, materialized);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim(),
        materialized
    );
}

#[test]
fn legacy_generation_without_origin_postings_marker_is_materialized_once() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int needle(void) { return 1; }\n");
    write(
        root.path(),
        "b.c",
        "int caller(void) { return needle(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let before = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db = idx
        .path()
        .join("generations")
        .join(&before)
        .join("index.sqlite");
    {
        // Simulate a format-22 snapshot written before explicit-origin
        // postings existed: no marker and no optional cache table.
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "DELETE FROM meta WHERE key='ref_origin_occurrence_keys'",
            [],
        )
        .unwrap();
        conn.execute("DROP TABLE ref_origin_occurrence_keys", [])
            .unwrap();
    }
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let needle: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='l1' AND name='needle' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        s.store()
            .refs_for_symbol_page_with_origin(needle, 10, 0, Some("l1"))
            .unwrap()
            .len(),
        1,
        "an old snapshot without origin postings is still readable via fallback"
    );
    drop(s);

    // One unchanged build must materialize both keysets instead of no-op.
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report.noop, "missing origin marker must disable no-op");
    assert_ne!(report.generation, before);
    let materialized = report.generation.clone();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_occurrence_postings_consistent(&s, "legacy origin marker materialization");
    assert_eq!(
        s.store()
            .refs_for_symbol_page_with_origin(needle, 10, 0, Some("l1"))
            .unwrap()
            .len(),
        1
    );
    drop(s);

    // Only after both markers exist can unchanged input true no-op.
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(report.noop, "second unchanged build is a true no-op");
    assert_eq!(report.generation, materialized);
}

#[test]
fn noop_requires_identical_inputs() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    write(root.path(), "b.c", "int g(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );

    // Content change.
    write(root.path(), "a.c", "int f(void) { return 1; }\n");
    assert!(
        !build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
    assert!(
        build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );

    // New file.
    write(root.path(), "c.c", "int h(void) { return 0; }\n");
    assert!(
        !build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
    assert!(
        build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );

    // Deleted file.
    fs::remove_file(root.path().join("c.c")).unwrap();
    assert!(
        !build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
    assert!(
        build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );

    // Rename (same bytes, different path).
    fs::rename(root.path().join("a.c"), root.path().join("d.c")).unwrap();
    assert!(
        !build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
    assert!(
        build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
}

#[test]
fn index_manifest_records_builder_identity() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a;\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let manifest = current_manifest(idx.path());
    assert_eq!(
        manifest["builder"]["index_format"].as_u64(),
        Some(xref_index::pipeline::INDEX_FORMAT as u64)
    );
    assert!(manifest["builder"]["commit"].as_str().is_some());
    assert!(manifest["builder"]["dirty"].as_str().is_some());
}

#[test]
fn build_info_is_explicit_about_unknown_metadata() {
    let info = xref_index::build_info();
    assert!(!info.version.is_empty());
    assert!(!info.commit.is_empty());
    assert!(matches!(info.dirty, "true" | "false" | "unknown"));
    assert_eq!(info.index_format, xref_index::pipeline::INDEX_FORMAT);
}

#[test]
fn noop_requires_current_semantic_versions() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let manifest_path = idx
        .path()
        .join("generations")
        .join(current.trim())
        .join("manifest.json");
    let mut v: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    v["extractor_version"] = serde_json::json!(1);
    fs::write(&manifest_path, serde_json::to_vec(&v).unwrap()).unwrap();

    // Old extraction semantics: a full rebuild, then no-op again.
    assert!(
        !build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
    assert!(
        build_index(&IndexOptions::new(root.path(), idx.path()))
            .unwrap()
            .noop
    );
    assert_eq!(
        current_manifest(idx.path())["extractor_version"],
        serde_json::json!(xref_index::facts::EXTRACTOR_VERSION)
    );
}

#[test]
fn missing_parent_content_pack_forces_a_full_rebuild() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    write(root.path(), "b.c", "int g(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let generation = current.trim().to_string();
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let default = manifest["content"]["default"].as_str().unwrap().to_string();
    fs::remove_file(
        idx.path()
            .join("generations")
            .join(&generation)
            .join(default),
    )
    .unwrap();

    // Capture must drop the parent before reusing its ranges, rebuild from
    // scratch, and leave a usable index (not a failed build).
    let r = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!r.noop);
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(s.search(&parse_query("f"), 10).unwrap().hits.len(), 1);
    assert_eq!(s.search(&parse_query("g"), 10).unwrap().hits.len(), 1);
}

#[test]
fn content_packs_are_reused_across_generations() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    write(root.path(), "b.c", "int b(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen1 = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();

    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen2 = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen1, gen2);

    fn pack_of(s: &Searcher, path: &str) -> String {
        s.store()
            .conn()
            .query_row(
                "SELECT content_pack FROM files WHERE path=?1",
                rusqlite::params![path],
                |r| r.get(0),
            )
            .unwrap()
    }
    {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(pack_of(&s, "a.c"), gen2, "changed file uses the new pack");
        assert_eq!(
            pack_of(&s, "b.c"),
            gen1,
            "unchanged file reuses the parent pack"
        );
        assert!(String::from_utf8(s.read_file("b.c").unwrap())
            .unwrap()
            .contains("int b"));
    }

    // Renaming rewrites the pack for the new path (no CAS promise).
    fs::rename(root.path().join("b.c"), root.path().join("d.c")).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen3 = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        assert_eq!(pack_of(&s, "d.c"), gen3);
    }

    // Deleting a file does not reclaim the old pack (M4 keeps generations).
    fs::remove_file(root.path().join("d.c")).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(idx
        .path()
        .join("generations")
        .join(&gen1)
        .join("content.bin")
        .exists());

    // Even after a compaction, older reused pack ranges stay readable.
    for i in 0..12 {
        write(
            root.path(),
            "a.c",
            &format!("int a(void) {{ return {}; }}\n", 10 + i),
        );
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    }
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(s.read_file("a.c").is_ok());
}

#[test]
fn reused_ranges_survive_compaction_and_old_snapshots() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    // c.c never changes again.
    write(root.path(), "c.c", "int c(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen1 = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    // Keep the old snapshot open across all later generations.
    let old = Searcher::open(root.path(), idx.path()).unwrap();

    let mut saw_compaction = false;
    for i in 0..12 {
        write(
            root.path(),
            "a.c",
            &format!("int a(void) {{ return {}; }}\n", 10 + i),
        );
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        if manifest_stats(idx.path()).0 == 1 {
            saw_compaction = true;
        }
    }
    assert!(saw_compaction, "the sequence must compact");

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let pack: String = s
        .store()
        .conn()
        .query_row("SELECT content_pack FROM files WHERE path='c.c'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(pack, gen1, "unchanged file must keep its gen1 pack");
    assert!(String::from_utf8(s.read_file("c.c").unwrap())
        .unwrap()
        .contains("int c"));

    // The old snapshot still serves reads and searches.
    assert_eq!(old.snapshot_id(), gen1);
    assert!(String::from_utf8(old.read_file("c.c").unwrap())
        .unwrap()
        .contains("int c"));
    assert!(!old.search(&parse_query("int"), 10).unwrap().hits.is_empty());
}

#[test]
fn corrupt_parent_content_range_fails_the_build() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db = idx
        .path()
        .join("generations")
        .join(&gen)
        .join("index.sqlite");
    let conn = rusqlite::Connection::open(db).unwrap();
    // a.c is unchanged next build, so its parent range is reused: make it
    // point past the end of the pack.
    conn.execute(
        "UPDATE files SET content_offset = content_offset + 999999",
        [],
    )
    .unwrap();
    drop(conn);
    let err = build_index(&IndexOptions::new(root.path(), idx.path()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("out of bounds"), "unexpected error: {err}");
}

#[test]
fn scip_local_keys_do_not_collide_across_project_roots() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    // Same relative path under two project roots; both files are indexed.
    write(root.path(), "proj1/src/a.c", "int one;\n");
    write(root.path(), "proj2/src/a.c", "int two;\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let import = |project: &str| {
        let doc = Document {
            relative_path: "src/a.c".into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![Occurrence {
                range: vec![0, 0, 0, 5],
                symbol: "local 1".into(),
                symbol_roles: 8,
                ..Default::default()
            }],
            ..Default::default()
        };
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root.path().join(project).display()),
                ..Default::default()
            })
            .into(),
            documents: vec![doc],
            ..Default::default()
        };
        let scip_path = root.path().join(format!("{project}.scip"));
        fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path,
            origin: format!("scip:{project}"),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    let first = import("proj1");
    assert_eq!(first.covered, 1);
    let second = import("proj2");
    assert_eq!(second.covered, 1);

    // The local symbol from each project keeps its own mapped path.
    let gen_dir = idx.path().join("generations").join(&second.generation);
    let db = rusqlite::Connection::open(gen_dir.join("index.sqlite")).unwrap();
    let keys: Vec<String> = db
        .prepare(
            "SELECT key FROM symbols WHERE scheme='scip' AND key LIKE '%|local 1' ORDER BY key",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(
        keys,
        vec![
            "scip|o10:scip:proj1|d13:proj1/src/a.c|local 1",
            "scip|o10:scip:proj2|d13:proj2/src/a.c|local 1",
        ]
    );
}

#[test]
fn scip_local_zero_is_isolated_in_xref_and_refs_per_origin() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content = "int main(void) { int x = 1; int y = 2; return x + y; }\n";
    write(root.path(), "a.c", content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let x_def = content.find("int x").unwrap() + 4;
    let y_def = content.find("int y").unwrap() + 4;
    let x_ref = content.rfind('x').unwrap();
    let y_ref = content.rfind('y').unwrap();
    let occurrence = |start: usize, definition: bool| Occurrence {
        range: vec![0, start as i32, 0, (start + 1) as i32],
        symbol: "local 0".into(),
        symbol_roles: if definition { 1 } else { 0 },
        ..Default::default()
    };
    let import = |origin: &str, def: usize, reference: usize| {
        let doc = Document {
            relative_path: "a.c".into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![occurrence(def, true), occurrence(reference, false)],
            ..Default::default()
        };
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root.path().display()),
                ..Default::default()
            })
            .into(),
            documents: vec![doc],
            ..Default::default()
        };
        let scip_path = root.path().join(format!("{origin}.scip"));
        fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path,
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import("ctx-a", x_def, x_ref);
    import("ctx-b", y_def, y_ref);

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let file_id = s.store().file_by_path("a.c").unwrap().unwrap().id;
    let x = s.store().xref_at(file_id, 1, x_def as u32 + 1).unwrap();
    let y = s.store().xref_at(file_id, 1, y_def as u32 + 1).unwrap();
    assert_eq!(x.status, "resolved");
    assert_eq!(y.status, "resolved");
    assert_ne!(x.primary_symbol_id, y.primary_symbol_id);
    assert_eq!(
        x.targets[0].location.as_ref().unwrap().start_byte as usize,
        x_def
    );
    assert_eq!(
        y.targets[0].location.as_ref().unwrap().start_byte as usize,
        y_def
    );

    let x_refs = s
        .store()
        .refs_for_symbol_page(x.primary_symbol_id.unwrap(), 100, 0)
        .unwrap();
    let y_refs = s
        .store()
        .refs_for_symbol_page(y.primary_symbol_id.unwrap(), 100, 0)
        .unwrap();
    assert!(x_refs.iter().any(|r| r.start_byte as usize == x_ref));
    assert!(y_refs.iter().any(|r| r.start_byte as usize == y_ref));
    assert!(!x_refs.iter().any(|r| r.start_byte as usize == y_ref));
    assert!(!y_refs.iter().any(|r| r.start_byte as usize == x_ref));

    let local_keys: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip' AND key LIKE '%|local 0'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(local_keys, 2, "each analysis context keeps its own local 0");
}

#[test]
fn scip_import_covers_documents_and_preserves_other_l1_refs() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    // a.c defines foo (covered by SCIP); b.c references it through L1.
    write(root.path(), "a.c", "int foo(void) { return 0; }\n");
    write(root.path(), "b.c", "int caller(void) { return foo(); }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();

    // SCIP covering only a.c: foo definition at 0:4..0:7, local reference.
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![
            Occurrence {
                range: vec![0, 4, 0, 7],
                symbol: "cxx . a.c/ foo#".into(),
                symbol_roles: 1,
                ..Default::default()
            },
            Occurrence {
                range: vec![0, 9, 0, 13],
                symbol: "local 1".into(),
                symbol_roles: 8,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();

    let report = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    assert_eq!(report.covered, 1);
    assert_ne!(before.trim(), report.generation);

    // Manifest, DB meta and the API all agree on the published generation.
    let gen_dir = idx.path().join("generations").join(&report.generation);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
    let db = rusqlite::Connection::open(gen_dir.join("index.sqlite")).unwrap();
    let meta_gen: String = db
        .query_row("SELECT value FROM meta WHERE key='generation'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(meta_gen, report.generation);
    let (db_files, db_symbols, db_refs): (i64, i64, i64) = db
        .query_row(
            "SELECT (SELECT COUNT(*) FROM files), (SELECT COUNT(*) FROM symbols),
                    (SELECT COUNT(*) FROM refs)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(manifest["generation"], report.generation);
    assert_eq!(manifest["files"], db_files);
    assert_eq!(manifest["symbols"], db_symbols);
    assert_eq!(manifest["refs"], db_refs);

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_occurrence_postings_consistent(&s, "SCIP import");
    // b.c's L1 reference still has a target: L1 locations were kept.
    let targets_from_b: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
             WHERE f.path='b.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        targets_from_b > 0,
        "uncovered file refs must keep their targets"
    );
    // a.c's refs are now L2.
    let l2: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' AND r.name='local 1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(l2, 1);

    // Default trust: L2 targets are heuristic, and a definition jump prefers
    // the L2 symbol even though L1 locations were kept.
    let conf: String = s
        .store()
        .conn()
        .query_row("SELECT t.confidence FROM ref_targets t              JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id              JOIN symbols sy ON sy.id=t.symbol_id              WHERE f.path='a.c' AND sy.scheme='scip' LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(conf, "heuristic");
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();
    let x = s.store().xref_at(a_id, 1, 5).unwrap();
    assert_eq!(
        x.targets[0].scheme, "scip",
        "L2 must win over L1 at the same site"
    );
    assert_eq!(
        x.targets[0].confidence, "heuristic",
        "default trust is heuristic for direct definition jumps too"
    );
    drop(s);

    // Explicit trust needs evidence: a matching source manifest. Without it
    // `trusted` alone stays heuristic (breaking correction).
    let hash = blake3::hash(b"int foo(void) { return 0; }\n")
        .to_hex()
        .to_string();
    fs::write(
        root.path().join("index.scip.source.json"),
        serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "test-rev",
            "build_inputs": "test-build-inputs",
            "documents": { "a.c": hash }
        })
        .to_string(),
    )
    .unwrap();
    let trusted = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: root.path().join("index.scip"),
        origin: "scip:test2".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();
    assert_eq!(trusted.manifest_source, "default");
    assert_eq!(trusted.matched, 1);
    assert_eq!(trusted.revision.as_deref(), Some("test-rev"));
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_occurrence_postings_consistent(&s, "second SCIP import");
    let ref_conf: String = s
        .store()
        .conn()
        .query_row("SELECT t.confidence FROM ref_targets t              JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id              JOIN symbols sy ON sy.id=t.symbol_id              WHERE f.path='a.c' AND sy.scheme='scip' AND t.origin='scip:test2' LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(ref_conf, "exact");
    // The earlier origin is kept with its own confidence (multi-context).
    let old_conf: String = s
        .store()
        .conn()
        .query_row("SELECT t.confidence FROM ref_targets t              JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id              JOIN symbols sy ON sy.id=t.symbol_id              WHERE f.path='a.c' AND sy.scheme='scip' AND t.origin='scip:test' LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(old_conf, "heuristic");
    // And the reference target is exact too.
    assert_eq!(ref_conf, "exact");
    // Both origins coexist; each keeps one coverage row and one location.
    assert_eq!(
        s.store().coverage_summary().unwrap(),
        vec![
            ("scip:test".to_string(), "covered".to_string(), 1),
            ("scip:test2".to_string(), "covered".to_string(), 1),
        ]
    );
    let l2_locs: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations WHERE file_id=?1
             AND symbol_id IN (SELECT id FROM symbols WHERE scheme='scip')",
            rusqlite::params![a_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(l2_locs, 2, "each origin keeps its own location");
    let md = s.import_metadata().unwrap();
    let origins: Vec<&str> = md["origins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(origins.contains(&"scip:test"));
    assert!(origins.contains(&"scip:test2"));
    // Direct definition jump target is exact too (not hardcoded heuristic).
    let x = s.store().xref_at(a_id, 1, 5).unwrap();
    assert_eq!(x.targets[0].confidence, "exact");
}

/// A minimal SCIP index with one definition and one reference of `foo`.
fn one_doc_scip(project_root: &Path, relative: &str) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let doc = Document {
        relative_path: relative.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![
            Occurrence {
                range: vec![0, 4, 0, 7],
                symbol: "cxx . a.c/ foo#".into(),
                symbol_roles: 1,
                ..Default::default()
            },
            Occurrence {
                range: vec![0, 9, 0, 13],
                symbol: "cxx . a.c/ foo#".into(),
                symbol_roles: 0,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", project_root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    }
    .write_to_bytes()
    .unwrap()
}

/// SCIP index with one definition in each listed document.
fn scip_for_docs(project_root: &Path, docs: &[(&str, &str)]) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let documents = docs
        .iter()
        .map(|(relative, symbol)| Document {
            relative_path: (*relative).into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![Occurrence {
                range: vec![0, 4, 0, 7],
                symbol: (*symbol).into(),
                symbol_roles: 1,
                ..Default::default()
            }],
            ..Default::default()
        })
        .collect();
    Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", project_root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        ..Default::default()
    }
    .write_to_bytes()
    .unwrap()
}

fn write_source_manifest(path: &Path, hash: Option<String>) {
    let documents = match hash {
        Some(h) => serde_json::json!({ "a.c": h }),
        None => serde_json::json!({}),
    };
    fs::write(
        path,
        serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "rev-1",
            "build_inputs": "test-build-inputs",
            "documents": documents,
        })
        .to_string(),
    )
    .unwrap();
}

fn write_manifest_documents(path: &Path, docs: &[(&str, &str)]) {
    let mut map = serde_json::Map::new();
    for (p, h) in docs {
        map.insert((*p).to_string(), serde_json::json!(h));
    }
    fs::write(
        path,
        serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "rev-2",
            "build_inputs": "test-build-inputs",
            "documents": map,
        })
        .to_string(),
    )
    .unwrap();
}

fn current_manifest(idx: &Path) -> serde_json::Value {
    let current = fs::read_to_string(idx.join("CURRENT")).unwrap();
    serde_json::from_slice(
        &fs::read(
            idx.join("generations")
                .join(current.trim())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn scip_source_manifest_controls_confidence() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    let manifest_path = root.path().join("index.scip.source.json");
    let good = blake3::hash(content.as_bytes()).to_hex().to_string();
    let import = |trusted: bool, manifest: Option<std::path::PathBuf>| {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: "scip:test".into(),
            strict: false,
            trusted,
            source_manifest: manifest,
        })
    };
    let scip_symbols = || -> i64 {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        s.store()
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM symbols WHERE scheme='scip'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let ref_confidence = || -> String {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        s.store()
            .conn()
            .query_row(
                "SELECT t.confidence FROM ref_targets t
                 JOIN symbols sy ON sy.id=t.symbol_id
                 WHERE sy.scheme='scip' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    // A mismatching fingerprint is not imported: L1 stays authoritative.
    write_source_manifest(&manifest_path, Some("0".repeat(64)));
    let r = import(false, None).unwrap();
    assert_eq!(
        (r.covered, r.matched, r.mismatched, r.unverified),
        (0, 0, 1, 0)
    );
    assert_eq!(scip_symbols(), 0, "mismatched documents keep only L1");

    // A document the manifest does not cover imports as heuristic.
    write_source_manifest(&manifest_path, None);
    let r = import(false, None).unwrap();
    assert_eq!(
        (r.covered, r.matched, r.mismatched, r.unverified),
        (1, 0, 0, 1)
    );
    assert_eq!(ref_confidence(), "heuristic");

    // Matching fingerprint + trusted indexer: exact.
    write_source_manifest(&manifest_path, Some(good));
    let r = import(true, None).unwrap();
    assert_eq!(
        (r.covered, r.matched, r.mismatched, r.unverified),
        (1, 1, 0, 0)
    );
    assert_eq!(r.manifest_source, "default");
    assert_eq!(r.revision.as_deref(), Some("rev-1"));
    assert_eq!(ref_confidence(), "exact");

    // The published generation records the source audit values, and does not
    // confuse the trust switch with an exact result.
    let gen_dir = idx.path().join("generations").join(&r.generation);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
    let import = &manifest["import"];
    assert_eq!(import["trusted_indexer"], true);
    assert_eq!(import["manifest_source"], "default");
    assert_eq!(import["manifest_revision"], "rev-1");
    assert_eq!(import["matched"], 1);
    assert_eq!(import["mismatched"], 0);
    assert_eq!(import["unverified"], 0);
    assert_eq!(import["exact_documents"], 1);
    assert!(import.get("trusted_exact").is_none());
}

#[test]
fn scip_exact_requires_build_input_evidence() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    let manifest_path = root.path().join("index.scip.source.json");
    let good = blake3::hash(content.as_bytes()).to_hex().to_string();
    let write_manifest = |with_build_inputs: bool| {
        let mut m = serde_json::json!({
            "format": 1,
            "algorithm": "blake3",
            "revision": "rev",
            "documents": { "a.c": good },
        });
        if with_build_inputs {
            m["build_inputs"] = serde_json::json!("cmake+cc:test");
        }
        fs::write(&manifest_path, m.to_string()).unwrap();
    };
    let import = || {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: "scip:test".into(),
            strict: false,
            trusted: true,
            source_manifest: None,
        })
        .unwrap()
    };
    let confidence = || -> String {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        s.store()
            .conn()
            .query_row(
                "SELECT t.confidence FROM ref_targets t
                 JOIN refs r ON r.id=t.ref_id WHERE r.origin='scip:test' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    write_manifest(false);
    import();
    assert_eq!(confidence(), "heuristic");

    write_manifest(true);
    import();
    assert_eq!(confidence(), "exact");
}

#[test]
fn scip_reimport_replaces_the_origin_document_set() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    let b = "int bar(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", b);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    let manifest = root.path().join("index.scip.source.json");
    let import = || {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: "scip:replace".into(),
            strict: false,
            trusted: true,
            source_manifest: None,
        })
        .unwrap()
    };

    fs::write(
        &scip_path,
        scip_for_docs(
            root.path(),
            &[("a.c", "cxx . a.c/ foo#"), ("b.c", "cxx . b.c/ bar#")],
        ),
    )
    .unwrap();
    write_manifest_documents(
        &manifest,
        &[
            ("a.c", blake3::hash(a.as_bytes()).to_hex().as_str()),
            ("b.c", blake3::hash(b.as_bytes()).to_hex().as_str()),
        ],
    );
    import();

    {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        let covered: i64 = s
            .store()
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM document_coverage WHERE origin='scip:replace'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(covered, 2);
    }

    // Replace with a smaller document set: b.c must not keep stale coverage,
    // locations or targets merely because the old generation still exists.
    fs::write(
        &scip_path,
        scip_for_docs(root.path(), &[("a.c", "cxx . a.c/ foo#")]),
    )
    .unwrap();
    write_manifest_documents(
        &manifest,
        &[("a.c", blake3::hash(a.as_bytes()).to_hex().as_str())],
    );
    import();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let b_covered: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM document_coverage dc JOIN files f ON f.id=dc.file_id
             WHERE dc.origin='scip:replace' AND f.path='b.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_covered, 0);
    let b_locs: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations l JOIN files f ON f.id=l.file_id
             WHERE l.origin='scip:replace' AND f.path='b.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_locs, 0);
    let a_covered: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM document_coverage dc JOIN files f ON f.id=dc.file_id
             WHERE dc.origin='scip:replace' AND f.path='a.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a_covered, 1);
    let b_symbols: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip' AND key='cxx . b.c/ bar#'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_symbols, 0, "stale descriptor must be reclaimed");
    let b_refs: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM refs r JOIN files f ON f.id=r.file_id
             WHERE r.origin='scip:replace' AND f.path='b.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_refs, 0, "stale refs must be reclaimed with the document");
}

#[test]
fn external_only_import_order_preserves_materialized_identity() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding, SymbolInformation};

    let key = "cxx . b/ K#";
    let metadata = |root: &Path| {
        Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into()
    };
    let doc = |relative: &str, start: i32, roles: i32| Document {
        relative_path: relative.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, start, 0, start + 1],
            symbol: key.into(),
            symbol_roles: roles,
            ..Default::default()
        }],
        ..Default::default()
    };
    let external_index = |root: &Path| Index {
        metadata: metadata(root),
        documents: vec![],
        external_symbols: vec![SymbolInformation {
            symbol: key.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let real_index = |root: &Path| Index {
        metadata: metadata(root),
        documents: vec![doc("def_b.c", 4, 1), doc("use_b.c", 25, 8)],
        external_symbols: vec![],
        ..Default::default()
    };

    let setup = || {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(root.path(), "def_b.c", "int K(void) { return 0; }\n");
        write(root.path(), "use_b.c", "int use_b(void) { return K(); }\n");
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let ext = root.path().join("ext.scip");
        fs::write(&ext, external_index(root.path()).write_to_bytes().unwrap()).unwrap();
        let real = root.path().join("real.scip");
        fs::write(&real, real_index(root.path()).write_to_bytes().unwrap()).unwrap();
        (root, idx, ext, real)
    };
    let import = |idx: &Path, scip: &Path, origin: &str| {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.to_path_buf(),
            scip_path: scip.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
    };
    let state = |root: &Path, idx: &Path| {
        let s = Searcher::open(root, idx).unwrap();
        let (id, name, kind, container): (i64, String, String, Option<String>) = s
            .store()
            .conn()
            .query_row(
                "SELECT id,name,kind,container FROM symbols
                 WHERE scheme='scip' AND key=?1",
                rusqlite::params![key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        let location: (String, u32, u32) = s
            .store()
            .conn()
            .query_row(
                "SELECT f.path,l.line,l.col FROM symbol_locations l
                 JOIN files f ON f.id=l.file_id
                 WHERE l.symbol_id=?1 ORDER BY f.path,l.line,l.col LIMIT 1",
                rusqlite::params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let mut stmt = s
            .store()
            .conn()
            .prepare(
                "SELECT f.path,r.line,r.col FROM ref_targets t
                 JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
                 WHERE t.symbol_id=?1 ORDER BY f.path,r.line,r.col",
            )
            .unwrap();
        let refs: Vec<(String, u32, u32)> = stmt
            .query_map(rusqlite::params![id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let confidence: String = s
            .store()
            .conn()
            .query_row(
                "SELECT confidence FROM symbols WHERE id=?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .unwrap();
        (name, kind, container, location, refs, confidence)
    };

    let (root1, idx1, ext1, real1) = setup();
    import(idx1.path(), &ext1, "A").unwrap();
    import(idx1.path(), &real1, "B").unwrap();
    let forward = state(root1.path(), idx1.path());

    let (root2, idx2, ext2, real2) = setup();
    import(idx2.path(), &real2, "B").unwrap();
    import(idx2.path(), &ext2, "A").unwrap();
    let reverse = state(root2.path(), idx2.path());
    assert_eq!(
        forward, reverse,
        "import order must not change final evidence"
    );

    // A real descriptor conflict across origins still fails and publishes
    // nothing, even though external placeholders may materialize.
    let before = fs::read_to_string(idx1.path().join("CURRENT")).unwrap();
    let db = idx1
        .path()
        .join("generations")
        .join(before.trim())
        .join("index.sqlite");
    {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "UPDATE symbols SET name='corrupt' WHERE scheme='scip' AND key=?1",
            rusqlite::params![key],
        )
        .unwrap();
    }
    let err = match import(idx1.path(), &real1, "C") {
        Ok(_) => panic!("expected metadata conflict"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("metadata conflict"), "unexpected error: {err}");
    assert_eq!(
        fs::read_to_string(idx1.path().join("CURRENT")).unwrap(),
        before,
        "failed import must not publish"
    );
}

#[test]
fn attribute_like_and_dunder_project_refs_resolve_end_to_end() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "defs.h",
        "int aligned(int x);\nint attribute_count(void);\n#define __MY_FEATURE__ 1\n",
    );
    write(
        root.path(),
        "a.c",
        "#include \"defs.h\"\nint aligned(int x) { return x; }\nint attribute_count(void) { return 1; }\n",
    );
    write(
        root.path(),
        "b.c",
        "#include \"defs.h\"\nint caller(void) { return aligned(attribute_count()) + __MY_FEATURE__; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (b_id, line, col) = ref_pos(&s, "b.c", "aligned");
    let x = s.store().xref_at(b_id, line, col).unwrap();
    assert_eq!(x.status, "resolved");
    assert_eq!(x.targets[0].location.as_ref().unwrap().path, "a.c");

    let spans = s
        .store()
        .spans_in_file(b_id, line - 1, line, None, 100)
        .unwrap();
    for name in ["aligned", "attribute_count", "__MY_FEATURE__"] {
        assert!(
            spans.spans.iter().any(|span| span.name == name),
            "missing span {name}: {:?}",
            spans.spans
        );
    }
}

#[test]
fn prototype_scope_tag_does_not_merge_into_a_file_scope_definition() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "api.h", "void inspect(struct Packet *p);\n");
    write(
        root.path(),
        "impl.c",
        "#include \"api.h\"\nstruct Packet { int n; };\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().search_symbols("Packet", 10, None).unwrap();
    assert_eq!(
        rows.len(),
        2,
        "prototype-local tag and file-scope tag must stay distinct: {rows:?}"
    );
}

#[test]
fn body_tag_use_resolves_to_the_file_scope_definition() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "struct S { int n; };\nvoid f(void) { struct S *p = 0; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (file_id, line, col) = ref_pos(&s, "a.c", "S");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    let definition = x.targets[0].location.as_ref().expect("definition");
    assert_eq!(definition.path, "a.c");
    assert_eq!(definition.line, 1);
}

#[test]
fn prototype_tag_after_a_file_scope_forward_is_a_use() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "api.h",
        "struct Packet;\nvoid inspect(struct Packet *p);\n",
    );
    write(
        root.path(),
        "impl.c",
        "#include \"api.h\"\nstruct Packet { int n; };\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().search_symbols("Packet", 10, None).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "forward merges into the definition: {rows:?}"
    );
    let (file_id, line, col) = ref_pos(&s, "api.h", "Packet");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    assert_eq!(x.targets[0].location.as_ref().unwrap().path, "impl.c");
}

#[test]
fn cpp_class_forward_merges_into_its_definition() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.cpp", "class C;\nclass C { int n; };\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().search_symbols("C", 10, None).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "forward class and definition merge: {rows:?}"
    );
}

#[test]
fn same_bytes_renamed_between_ts_and_tsx_reparse_incrementally_and_fresh() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content = "export function add(a: number) { return a; }\nconst x = <Foo>bar;\n";
    write(root.path(), "a.ts", content);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    std::fs::remove_file(root.path().join("a.ts")).unwrap();
    write(root.path(), "a.tsx", content);
    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report.noop, "a language-flavor rename is a real change");
    assert!(
        report.facts.misses >= 1,
        "same bytes under a different grammar must be a facts miss"
    );

    let fresh_idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), fresh_idx.path())).unwrap();
    let inc = Searcher::open(root.path(), idx.path()).unwrap();
    let fresh = Searcher::open(root.path(), fresh_idx.path()).unwrap();
    assert_eq!(
        inc.store().counts().unwrap(),
        fresh.store().counts().unwrap()
    );
    let lang = |s: &Searcher| -> String {
        s.store()
            .conn()
            .query_row("SELECT lang FROM files WHERE path='a.tsx'", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(lang(&inc), "tsx");
    assert_eq!(lang(&fresh), "tsx");
}

#[test]
fn typescript_and_tsx_use_distinct_grammars_in_the_index() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.ts",
        "interface Foo { n: number }\nconst x = <Foo>bar;\nexport function add(a: number) { return a; }\n",
    );
    write(
        root.path(),
        "a.tsx",
        "export function App() { return <div>hello</div>; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(!s
        .store()
        .search_symbols("add", 10, None)
        .unwrap()
        .is_empty());
    assert!(!s
        .store()
        .search_symbols("App", 10, None)
        .unwrap()
        .is_empty());
    let langs: Vec<String> = s
        .store()
        .conn()
        .prepare("SELECT lang FROM files ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(langs, vec!["typescript", "tsx"]);
}

#[test]
fn same_directory_evidence_is_case_sensitive() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "src/Foo/def.c",
        "int same(void) { return 1; }\n",
    );
    write(
        root.path(),
        "src/Foo/use.c",
        "int use(void) { return same(); }\n",
    );
    write(
        root.path(),
        "src/foo/def.c",
        "int same(void) { return 2; }\n",
    );
    write(
        root.path(),
        "src/foo/use.c",
        "int use2(void) { return same(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let dirs: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(DISTINCT substr(path, 1, length(path)-length('use.c')-1))
             FROM files WHERE path LIKE 'src/%/use.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if dirs < 2 {
        // Case-insensitive filesystems collapse src/Foo and src/foo; the
        // synthetic bucket unit test still covers the resolver key rule.
        return;
    }
    let (fid, line, col) = ref_pos(&s, "src/Foo/use.c", "same");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    assert_eq!(
        x.targets[0].location.as_ref().unwrap().path,
        "src/Foo/def.c",
        "src/Foo must not borrow src/foo proximity evidence"
    );
    let (fid, line, col) = ref_pos(&s, "src/foo/use.c", "same");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    assert_eq!(
        x.targets[0].location.as_ref().unwrap().path,
        "src/foo/def.c"
    );
}

#[test]
fn nested_function_tag_does_not_leak_across_namespace_functions() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.cpp",
        "namespace n {\nvoid f() { struct S { int x; }; S s; }\nvoid g() { struct S *p; }\n}\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let refs: Vec<(i64, u32, u32)> = s
        .store()
        .conn()
        .prepare(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.cpp' AND r.name='S' ORDER BY r.line, r.col",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(refs.len(), 2, "f's S and g's S use: {refs:?}");
    let f_use = s.store().xref_at(refs[0].0, refs[0].1, refs[0].2).unwrap();
    assert_eq!(f_use.status, "resolved", "{f_use:?}");
    assert_eq!(f_use.targets[0].location.as_ref().unwrap().line, 2);
    let g_use = s.store().xref_at(refs[1].0, refs[1].1, refs[1].2).unwrap();
    assert_eq!(
        g_use.status, "unresolved",
        "g must not borrow f's function-local tag: {g_use:?}"
    );
}

#[test]
fn cpp_class_field_tag_forward_merges_and_use_resolves() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.cpp",
        "class C {\n  struct Inner;\n  struct Inner { int x; };\n  struct Inner *p;\n};\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().search_symbols("Inner", 10, None).unwrap();
    assert_eq!(rows.len(), 1, "forward merges into definition: {rows:?}");
    let (file_id, line, col) = ref_pos(&s, "a.cpp", "Inner");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    assert_eq!(x.targets[0].location.as_ref().unwrap().line, 3);
    assert_eq!(x.targets[0].kind, "struct");
}

#[test]
fn c_typedef_and_inner_tag_use_resolve_to_their_own_namespaces() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "typedef int S;\nvoid f(void) {\n  struct S { double n; };\n  S x = 1;\n  struct S y = {2.0};\n  (void)x; (void)y;\n}\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows: Vec<(i64, u32, u32)> = s
        .store()
        .conn()
        .prepare(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' AND r.name='S' ORDER BY r.line, r.col",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "bare typedef use and explicit tag use: {rows:?}"
    );
    let bare = s.store().xref_at(rows[0].0, rows[0].1, rows[0].2).unwrap();
    assert_eq!(bare.status, "resolved", "{bare:?}");
    assert_eq!(bare.targets[0].location.as_ref().unwrap().line, 1);
    assert_eq!(bare.targets[0].kind, "type_alias");
    let explicit = s.store().xref_at(rows[1].0, rows[1].1, rows[1].2).unwrap();
    assert_eq!(explicit.status, "resolved", "{explicit:?}");
    assert_eq!(explicit.targets[0].location.as_ref().unwrap().line, 3);
    assert_eq!(explicit.targets[0].kind, "struct");
}

#[test]
fn block_tag_use_binds_to_the_inner_forward_not_the_outer_definition() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "struct S { int n; };\nvoid f(void) { struct S; struct S *p = 0; (void)p; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (file_id, line, col) = ref_pos(&s, "a.c", "S");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    let target = x.targets[0].location.as_ref().unwrap();
    assert_eq!(target.path, "a.c");
    assert_eq!(
        target.line, 2,
        "the pointer must bind to the inner forward, not the outer definition"
    );
}

#[test]
fn sibling_block_tags_stay_distinct_and_bind_per_block() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "void f(void) {\n  { struct S { int n; }; struct S *p = 0; (void)p; }\n  { struct S { int m; }; struct S *q = 0; (void)q; }\n}\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows: Vec<(i64, u32, u32)> = s
        .store()
        .conn()
        .prepare(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' AND r.name='S' ORDER BY r.line, r.col",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(rows.len(), 2, "one pointer use per sibling block: {rows:?}");
    let p = s.store().xref_at(rows[0].0, rows[0].1, rows[0].2).unwrap();
    let q = s.store().xref_at(rows[1].0, rows[1].1, rows[1].2).unwrap();
    assert_eq!(p.status, "resolved", "{p:?}");
    assert_eq!(q.status, "resolved", "{q:?}");
    assert_eq!(p.targets[0].location.as_ref().unwrap().line, 2);
    assert_eq!(q.targets[0].location.as_ref().unwrap().line, 3);
}

#[test]
fn same_block_forward_and_definition_merge_into_one_identity() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "void f(void) { struct S; struct S { double n; }; struct S *p = 0; (void)p; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = s.store().search_symbols("S", 10, None).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "forward and full definition share scope: {rows:?}"
    );
    assert_eq!(rows[0].role, "definition");
    let (file_id, line, col) = ref_pos(&s, "a.c", "S");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
}

#[test]
fn forward_struct_declaration_merges_into_the_source_definition() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "UNDTypes.h",
        "typedef struct UNDReply *UNDReplyRef;\n",
    );
    write(
        root.path(),
        "impl.c",
        "#include \"UNDTypes.h\"\nstruct UNDReply { int x; };\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let header_id = s.store().file_by_path("UNDTypes.h").unwrap().unwrap().id;
    let x = s.store().xref_at(header_id, 1, 16).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
    let definition = s
        .store()
        .definition_for_symbol(x.targets[0].symbol_id, None)
        .unwrap()
        .expect("definition");
    assert_eq!(definition.path, "impl.c");
    assert_eq!(definition.line, 2);
}

#[test]
fn decorated_member_fields_survive_the_index_pipeline() {
    let source = r#"
#define XNU_PTRAUTH_SIGNED_PTR(x)
#define CONFIG_CSR 1
struct ipc_port { int value; };
struct exception_action { int value; };
struct task {
#if CONFIG_CSR
    struct ipc_port * XNU_PTRAUTH_SIGNED_PTR("task.itk_settable_self") itk_settable_self;
#endif
    struct exception_action exc_actions[2];
};
struct ipc_port *probe(struct task *t) { return t->itk_settable_self; }
"#;
    let (_root, _idx, s) = indexed(&[("a.c", source)]);
    let meta = s.store().file_by_path("a.c").unwrap().unwrap();
    let symbols = s.store().symbols_in_file(meta.id, 100).unwrap();
    let names: HashSet<&str> = symbols
        .iter()
        .filter(|symbol| symbol.kind == "field")
        .map(|symbol| symbol.name.as_str())
        .collect();
    assert!(
        names.contains("itk_settable_self"),
        "decorated field must survive extraction: {names:?}"
    );
    assert!(names.contains("exc_actions"));
    // The tag forward/definition is still owned by the struct identity and
    // does not become a phantom field.
    let task_fields: Vec<_> = symbols
        .iter()
        .filter(|symbol| symbol.kind == "field" && symbol.name == "task")
        .collect();
    assert!(task_fields.is_empty(), "{task_fields:?}");
}

#[test]
fn cpp_attribute_decorated_field_survives_the_index_pipeline() {
    let source = r#"
struct T {
  int bpfp_type;
  void *__sized_by(bpfp_header_length) bpfp_header;
};
"#;
    let (_root, _idx, s) = indexed(&[("a.cpp", source)]);
    let meta = s.store().file_by_path("a.cpp").unwrap().unwrap();
    let symbols = s.store().symbols_in_file(meta.id, 100).unwrap();
    assert!(symbols
        .iter()
        .any(|symbol| symbol.kind == "field" && symbol.name == "bpfp_header"));
}

#[test]
fn decorated_member_fields_incremental_matches_fresh() {
    let root = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    let full = tempfile::tempdir().unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let source_v1 = r#"
#define XNU_PTRAUTH_SIGNED_PTR(x)
#define CONFIG_CSR 1
struct ipc_port { int value; };
struct exception_action { int value; };
struct task {
#if CONFIG_CSR
    struct ipc_port * XNU_PTRAUTH_SIGNED_PTR("task.itk_settable_self") itk_settable_self;
#endif
    struct exception_action exc_actions[2];
};
"#;
    let source_v2 = r#"
#define XNU_PTRAUTH_SIGNED_PTR(x)
#define CONFIG_CSR 1
struct ipc_port { int value; };
struct exception_action { int value; };
struct task {
#if CONFIG_CSR
    struct ipc_port * XNU_PTRAUTH_SIGNED_PTR("task.itk_settable_self") itk_settable_self;
    struct ipc_port * XNU_PTRAUTH_SIGNED_PTR("task.itk_second") itk_second;
#endif
    struct exception_action exc_actions[2];
};
"#;
    write(root.path(), "task.c", source_v1);
    build_index(&IndexOptions::new(root.path(), inc.path())).unwrap();
    build_index(&IndexOptions::new(root.path(), full.path())).unwrap();
    let dump = |index: &Path| {
        let s = Searcher::open(root.path(), index).unwrap();
        let conn = s.store().conn();
        let rows: Vec<(String, String, String, String, u32, u32, String)> = conn
            .prepare(
                "SELECT s.name, s.kind, COALESCE(s.scope,''), f.path,
                        l.start_byte, l.end_byte, l.role
                 FROM symbols s
                 JOIN symbol_locations l ON l.symbol_id=s.id
                 JOIN files f ON f.id=l.file_id
                 WHERE s.kind IN ('field','struct')
                 ORDER BY f.path, l.start_byte, l.end_byte, s.name, s.kind, l.role",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        rows
    };
    assert_eq!(dump(inc.path()), dump(full.path()));

    write(root.path(), "task.c", source_v2);
    build_index(&IndexOptions::new(root.path(), inc.path())).unwrap();
    build_index(&IndexOptions::new(root.path(), fresh.path())).unwrap();
    let incremental = dump(inc.path());
    assert_eq!(
        incremental,
        dump(fresh.path()),
        "incremental v2 must match a first build from an empty directory"
    );
    for expected in ["itk_settable_self", "itk_second", "exc_actions", "task"] {
        assert!(
            incremental.iter().any(|(name, ..)| name == expected),
            "missing {expected}: {incremental:?}"
        );
    }
    let mut task_fields = 0;
    for (name, kind, scope, path, start, end, role) in &incremental {
        if kind != "field" || !scope.ends_with(":task") {
            continue;
        }
        task_fields += 1;
        assert_eq!(path, "task.c");
        assert!(start < end, "invalid field range: {incremental:?}");
        assert_eq!(role, "definition");
        assert_eq!(
            &source_v2[*start as usize..*end as usize],
            name,
            "field range must hit the identifier: {incremental:?}"
        );
    }
    assert_eq!(task_fields, 3, "itk_settable_self, itk_second, exc_actions");
    assert!(
        !incremental
            .iter()
            .any(|(name, ..)| name == "XNU_PTRAUTH_SIGNED_PTR"),
        "decorated macro name must not be an extra field: {incremental:?}"
    );
}

#[test]
fn mig_defs_routine_resolves_c_callers() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "UNDReply.defs",
        "subsystem UNDReply 6200;\nsimpleroutine UNDAlertCompletedWithResult_rpc(\n    reply: UNDReplyRef;\n    in result: int);\n",
    );
    write(
        root.path(),
        "caller.c",
        "int call(void) { return UNDAlertCompletedWithResult_rpc(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let defs_meta = s.store().file_by_path("UNDReply.defs").unwrap().unwrap();
    assert_eq!(defs_meta.lang, "mig");
    let defs_symbols = s.store().symbols_in_file(defs_meta.id, 100).unwrap();
    let routine = defs_symbols
        .iter()
        .find(|symbol| symbol.name == "UNDAlertCompletedWithResult_rpc")
        .expect("MIG routine symbol");
    assert_eq!(routine.kind, "function");
    assert_eq!(routine.line, 2);

    let (caller_id, line, col) = ref_pos(&s, "caller.c", "UNDAlertCompletedWithResult_rpc");
    let x = s.store().xref_at(caller_id, line, col).unwrap();
    assert_eq!(x.status, "resolved");
    let target = x.targets[0].location.as_ref().unwrap();
    assert_eq!(target.path, "UNDReply.defs");
    assert_eq!(x.targets[0].kind, "function");
}

#[test]
fn cpp_inline_tag_initializers_survive_the_index_pipeline() {
    let source = r#"
namespace ns { struct Foo { int a; }; }
struct Foo { int n; };
struct T { struct Foo f{}; struct ns::Foo other; struct Foo *p{}; };
"#;
    let (_root, _idx, s) = indexed(&[("a.cpp", source)]);
    let meta = s.store().file_by_path("a.cpp").unwrap().unwrap();
    let symbols = s.store().symbols_in_file(meta.id, 100).unwrap();
    let names: HashSet<&str> = symbols
        .iter()
        .filter(|symbol| symbol.kind == "field")
        .map(|symbol| symbol.name.as_str())
        .collect();
    for expected in ["f", "other", "p", "n", "a"] {
        assert!(names.contains(expected), "missing {expected}: {names:?}");
    }
    assert!(!names.contains("Foo"), "tag names must not be fields");
}

#[test]
fn review_52_decorated_cpp_members_survive_index() {
    let source = r#"
#define __counted_by(x)
#define CONST const
#define OVERRIDE
struct S {
    unsigned char * __counted_by(len) data;
    int len;
    void f(int) CONST;
    void g(int) OVERRIDE;
    void c(int /* arg */) CONST;
};
struct P { int (*cb)(int); struct P *next; void (*hooks[2])(void); };
#define mf(...) 0
#undef mf
struct F { void mf(int) CONST; };
struct G { void mg(int) CONST; };
#define mg(...) 0
#ifdef STUBS
#define mh(...) 0
#else
struct H { void mh(int) CONST; };
#endif
#define nf(...) 0
# undef nf
struct NF { void nf(int) CONST; };
#define ng(...) 0
#undef ng/**/
struct NG { void ng(int) CONST; };
#define nh(...) 0
#  undef nh
struct NH { void nh(int) CONST; };
#define fc(...) 0
#if 1
#undef fc
#endif
struct FC { void fc(int) CONST; };
#define DEC(T)
#if 0
#undef DEC
#endif
struct Dead { int *DEC(int) dead_data; };
#if 1
#else
#undef DEC
#endif
struct DeadElse { int *DEC(int) dead_else; };
"#;
    let (_root, _idx, s) = indexed(&[("a.cpp", source)]);
    let conn = s.store().conn();
    let rows: Vec<(String, String, Option<String>, u32, u32, String)> = conn
        .prepare(
            "SELECT s.name, s.kind, s.params, l.start_byte, l.end_byte, l.role
             FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE f.path='a.cpp' AND s.kind IN ('field','function')
             ORDER BY l.start_byte, s.name",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let by_name = |name: &str| {
        rows.iter()
            .find(|(symbol, ..)| symbol == name)
            .unwrap_or_else(|| panic!("missing {name}: {rows:?}"))
    };

    let data = by_name("data");
    assert_eq!(data.1, "field");
    assert_eq!(data.2, None, "macro args must not become params");
    assert_eq!(data.5, "definition");
    assert_eq!(
        &source[data.3 as usize..data.4 as usize],
        "data",
        "field range must hit data"
    );

    for (name, params) in [("f", "(int)"), ("g", "(int)"), ("c", "(int /* arg */)")] {
        let method = by_name(name);
        assert_eq!(method.1, "function", "{name}: {method:?}");
        assert_eq!(method.2.as_deref(), Some(params), "{name}");
        assert_eq!(method.5, "declaration", "{name}");
        assert_eq!(
            &source[method.3 as usize..method.4 as usize],
            name,
            "method range must hit {name}"
        );
    }
    for name in ["cb", "next", "hooks"] {
        assert_eq!(by_name(name).1, "field", "{name} must stay a field");
    }
    for name in ["mf", "mg", "mh", "nf", "ng", "nh", "fc"] {
        let method = by_name(name);
        assert_eq!(method.1, "function", "{name}: {method:?}");
        assert_eq!(method.2.as_deref(), Some("(int)"), "{name}");
        assert_eq!(method.5, "declaration", "{name}");
    }
    for name in ["dead_data", "dead_else"] {
        let field = by_name(name);
        assert_eq!(field.1, "field", "{name}: {field:?}");
        assert_eq!(field.2, None, "{name}");
        assert_eq!(field.5, "definition", "{name}");
        assert_eq!(&source[field.3 as usize..field.4 as usize], name);
    }
    assert!(
        !rows
            .iter()
            .any(|(name, kind, ..)| name == "DEC" && kind == "function"),
        "dead-branch #undef must not turn DEC into a function: {rows:?}"
    );
    assert!(
        !rows.iter().any(|(name, kind, ..)| {
            (name == "CONST" || name == "OVERRIDE") && (kind == "field" || kind == "function")
        }),
        "decorator macro impersonated a Field/Function: {rows:?}"
    );

    let c_source = r#"
#define DECORATE()
#define DECORATOR(T)
struct Q { int val; };
struct C {
    int *DECORATE() a;
    struct Q *DECORATE() b;
    int *DECORATOR(int) c;
    struct Q *DECORATOR(int) d;
};
"#;
    let (_c_root, _c_idx, c_searcher) = indexed(&[("decorate.c", c_source)]);
    let c_conn = c_searcher.store().conn();
    let c_rows: Vec<(String, String, Option<String>, u32, u32, String)> = c_conn
        .prepare(
            "SELECT s.name, s.kind, s.params, l.start_byte, l.end_byte, l.role
             FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE f.path='decorate.c' AND s.kind IN ('field','function')
             ORDER BY l.start_byte, s.name",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for expected in ["a", "b", "c", "d"] {
        let field = c_rows
            .iter()
            .find(|(name, ..)| name == expected)
            .unwrap_or_else(|| panic!("missing C field {expected}: {c_rows:?}"));
        assert_eq!(field.1, "field", "{expected}: {field:?}");
        assert_eq!(field.2, None, "{expected} macro args must not be params");
        assert_eq!(field.5, "definition", "{expected}");
        assert_eq!(
            &c_source[field.3 as usize..field.4 as usize],
            expected,
            "C field range must hit {expected}"
        );
    }
    assert!(
        !c_rows
            .iter()
            .any(|(name, ..)| name == "DECORATE" || name == "DECORATOR"),
        "C decorator macro impersonated Field/Function: {c_rows:?}"
    );
}

#[test]
fn class_word_in_comment_does_not_make_header_cpp() {
    let header = "/* sfi_class (XXX) comment mentioning class words */\nstruct thread {\n    struct queue *sched_inheritor_queue;\n};\n";
    let use_c = "#include \"thread.h\"\nint f(struct thread *t) { return t->sched_inheritor_queue != 0; }\n";
    let (_root, _idx, s) = indexed(&[("thread.h", header), ("use.c", use_c)]);
    let meta = s.store().file_by_path("thread.h").unwrap().unwrap();
    assert_eq!(meta.lang, "c", "comment keyword must not select C++");
    let symbols = s.store().symbols_in_file(meta.id, 100).unwrap();
    let field = symbols
        .iter()
        .find(|symbol| symbol.name == "sched_inheritor_queue" && symbol.kind == "field")
        .unwrap_or_else(|| panic!("missing field: {symbols:?}"));
    let x = s.store().xref_at(meta.id, field.line, field.col).unwrap();
    assert_eq!(x.status, "resolved", "{x:?}");
}

#[test]
fn macro_identifier_condition_incremental_matches_fresh() {
    let root = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    let full = tempfile::tempdir().unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let v1 = "#define CONST const\n#define U 1\n#define DEC(T)\n#define f(...) 0\n#if 0\n#undef DEC\n#endif\n#if U\n#undef f\n#endif\nstruct S { int *DEC(int) data; void f(int) CONST; };\n";
    let v2 = "#define CONST const\n#define U 1\n#define DEC(T)\n#define g(...) 0\n#if 0\n#undef DEC\n#endif\n#if 0\n#elif U\n#undef g\n#endif\nstruct S { int *DEC(int) data; void f(int) CONST; void g(int) CONST; };\n";
    write(root.path(), "macro.cpp", v1);
    build_index(&IndexOptions::new(root.path(), inc.path())).unwrap();
    build_index(&IndexOptions::new(root.path(), full.path())).unwrap();
    let dump = |index: &Path| {
        type Row = (String, String, Option<String>, String, u32, u32, String);
        let s = Searcher::open(root.path(), index).unwrap();
        let conn = s.store().conn();
        let rows: Vec<Row> = conn
            .prepare(
                "SELECT s.name, s.kind, s.params, COALESCE(s.scope,''), l.start_byte, l.end_byte, l.role
                 FROM symbols s
                 JOIN symbol_locations l ON l.symbol_id=s.id
                 JOIN files f ON f.id=l.file_id
                 WHERE f.path='macro.cpp' AND s.kind IN ('field','function')
                 ORDER BY l.start_byte, l.end_byte, s.name, s.kind, l.role",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        rows
    };
    assert_eq!(dump(inc.path()), dump(full.path()));
    write(root.path(), "macro.cpp", v2);
    build_index(&IndexOptions::new(root.path(), inc.path())).unwrap();
    build_index(&IndexOptions::new(root.path(), fresh.path())).unwrap();
    let rows = dump(inc.path());
    assert_eq!(
        rows,
        dump(fresh.path()),
        "incremental v2 must match fresh v2"
    );
    let find = |name: &str| {
        rows.iter()
            .find(|(row, ..)| row == name)
            .unwrap_or_else(|| panic!("missing {name}: {rows:?}"))
    };
    let data = find("data");
    assert_eq!(data.1, "field");
    assert_eq!(data.2, None);
    assert_eq!(data.6, "definition");
    assert_eq!(&v2[data.4 as usize..data.5 as usize], "data");
    for name in ["f", "g"] {
        let method = find(name);
        assert_eq!(method.1, "function", "{name}: {method:?}");
        assert_eq!(method.2.as_deref(), Some("(int)"), "{name}");
        assert_eq!(method.6, "declaration", "{name}");
        assert_eq!(&v2[method.4 as usize..method.5 as usize], name);
    }
    assert!(
        !rows.iter().any(|(name, kind, ..)| {
            (name == "CONST" || name == "DEC") && (kind == "field" || kind == "function")
        }),
        "identifier condition produced phantom: {rows:?}"
    );
}

#[test]
fn digit_separator_header_detected_cpp_incremental_matches_fresh() {
    let root = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    let full = tempfile::tempdir().unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let v1 = "constexpr auto count = 0xAB'CD'EF;\nnamespace demo { int f(); }\n";
    let v2 = "constexpr auto count = 0x12'34'AF;\nnamespace demo { int f(); int g(); }\n";
    write(root.path(), "digit.h", v1);
    build_index(&IndexOptions::new(root.path(), inc.path())).unwrap();
    build_index(&IndexOptions::new(root.path(), full.path())).unwrap();
    let dump = |index: &Path| {
        type Row = (String, String, String, u32, u32, String);
        let s = Searcher::open(root.path(), index).unwrap();
        let rows: Vec<Row> = s
            .store()
            .conn()
            .prepare(
                "SELECT s.name, s.kind, COALESCE(s.scope,''), l.start_byte, l.end_byte, l.role
                 FROM symbols s
                 JOIN symbol_locations l ON l.symbol_id=s.id
                 JOIN files f ON f.id=l.file_id
                 WHERE f.path='digit.h'
                 ORDER BY l.start_byte, s.name, s.kind",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        rows
    };
    assert_eq!(dump(inc.path()), dump(full.path()));
    let s = Searcher::open(root.path(), inc.path()).unwrap();
    assert_eq!(
        s.store().file_by_path("digit.h").unwrap().unwrap().lang,
        "c++"
    );
    write(root.path(), "digit.h", v2);
    build_index(&IndexOptions::new(root.path(), inc.path())).unwrap();
    build_index(&IndexOptions::new(root.path(), fresh.path())).unwrap();
    let rows = dump(inc.path());
    assert_eq!(
        rows,
        dump(fresh.path()),
        "incremental v2 must match fresh v2"
    );
    let s = Searcher::open(root.path(), inc.path()).unwrap();
    assert_eq!(
        s.store().file_by_path("digit.h").unwrap().unwrap().lang,
        "c++"
    );
    for expected in ["demo", "f", "g"] {
        let row = rows
            .iter()
            .find(|(name, ..)| name == expected)
            .unwrap_or_else(|| panic!("missing {expected}: {rows:?}"));
        assert_eq!(&v2[row.3 as usize..row.4 as usize], expected);
    }
    for name in ["f", "g"] {
        let row = rows.iter().find(|(row, ..)| row == name).unwrap();
        assert_eq!(row.1, "function", "{name}: {row:?}");
        assert!(row.2.ends_with(":demo"), "{name} scope: {row:?}");
        assert_eq!(row.5, "declaration", "{name}");
    }
}

#[test]
fn attribute_argument_macro_resolves_and_attribute_name_is_unsupported() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "defs.h",
        "#define ALIGNMENT 16\n#define MAX_ALIGN(x) (x)\n",
    );
    write(
        root.path(),
        "a.c",
        "#include \"defs.h\"\nint x __attribute__((aligned(MAX_ALIGN(ALIGNMENT))));\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();

    let (file_id, line, col) = ref_pos(&s, "a.c", "ALIGNMENT");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved");
    let target = x.targets[0].location.as_ref().unwrap();
    assert_eq!(target.path, "defs.h");
    // Internal symbol locations are 1-based; the HTTP API converts to 0-based.
    assert_eq!(target.line, 1);

    let spans = s
        .store()
        .spans_in_file(file_id, line - 1, line, None, 100)
        .unwrap();
    let argument = spans
        .spans
        .iter()
        .find(|span| span.name == "ALIGNMENT")
        .expect("attribute argument span");
    assert_eq!(argument.status, "resolved");
    let attribute = spans
        .spans
        .iter()
        .find(|span| span.name == "aligned")
        .expect("attribute name span");
    // Point evidence is unsupported; a span with no resolved/ambiguous
    // segment preserves the more specific non-clickable status.
    let (attr_file, attr_line, attr_col) = ref_pos(&s, "a.c", "aligned");
    let attr_point = s.store().xref_at(attr_file, attr_line, attr_col).unwrap();
    assert_eq!(attr_point.status, "unsupported");
    assert_eq!(attribute.status, "unsupported");
    assert_eq!(attribute.symbol_id, None);

    let (nested_id, nested_line, nested_col) = ref_pos(&s, "a.c", "MAX_ALIGN");
    let nested = s
        .store()
        .xref_at(nested_id, nested_line, nested_col)
        .unwrap();
    assert_eq!(nested.status, "resolved");
    assert_eq!(nested.targets[0].location.as_ref().unwrap().path, "defs.h");

    let symbol_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT s.id FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id
             WHERE s.name='ALIGNMENT' AND l.role='definition'
             LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let reverse = s.store().refs_for_symbol(symbol_id).unwrap();
    assert!(
        reverse.iter().any(|r| r.path == "a.c" && r.line == 2),
        "attribute argument missing from reverse refs: {reverse:?}"
    );
}

#[test]
fn project_defined_builtin_like_name_wins_over_syntax_heuristic() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "defs.h", "int __builtin_project(int x);\n");
    write(
        root.path(),
        "a.c",
        "#include \"defs.h\"\nint use(void) { return __builtin_project(1) + __builtin_missing(); }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();

    let (file_id, line, col) = ref_pos(&s, "a.c", "__builtin_project");
    let x = s.store().xref_at(file_id, line, col).unwrap();
    assert_eq!(x.status, "resolved");
    assert_eq!(x.targets[0].location.as_ref().unwrap().path, "defs.h");

    let (missing_id, missing_line, missing_col) = ref_pos(&s, "a.c", "__builtin_missing");
    let missing = s
        .store()
        .xref_at(missing_id, missing_line, missing_col)
        .unwrap();
    assert_eq!(missing.status, "unsupported");
}

#[test]
fn scip_reimport_replaces_stale_descriptors_before_conflict_check() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    let b = "int bar(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", b);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let scip_a = root.path().join("a.scip");
    fs::write(&scip_a, one_doc_scip(root.path(), "a.c")).unwrap();
    let manifest_a = root.path().join("a.scip.source.json");
    write_source_manifest(
        &manifest_a,
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    let scip_b = root.path().join("b.scip");
    fs::write(
        &scip_b,
        scip_for_docs(root.path(), &[("b.c", "cxx . b.c/ bar#")]),
    )
    .unwrap();
    let manifest_b = root.path().join("b.scip.source.json");
    write_manifest_documents(
        &manifest_b,
        &[("b.c", blake3::hash(b.as_bytes()).to_hex().as_str())],
    );

    let import = |scip_path: &Path, origin: &str, trusted: bool| {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted,
            source_manifest: None,
        })
        .unwrap()
    };
    import(&scip_a, "ctx-a", true);
    import(&scip_b, "ctx-b", true);

    // Simulate a descriptor left by an older indexer for the same origin.
    // Pre-stream cleanup must reclaim it before the metadata conflict check,
    // otherwise a legitimate re-import fails against its own stale row.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let db = idx
        .path()
        .join("generations")
        .join(current.trim())
        .join("index.sqlite");
    {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "UPDATE symbols SET name='stale', kind='stale'
             WHERE scheme='scip' AND key='cxx . a.c/ foo#'",
            [],
        )
        .unwrap();
    }

    let report = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_a.clone(),
        origin: "ctx-a".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();
    assert_eq!(report.covered, 1);

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (name, kind, count): (String, String, i64) = s
        .store()
        .conn()
        .query_row(
            "SELECT name, kind, COUNT(*) FROM symbols
             WHERE scheme='scip' AND key='cxx . a.c/ foo#'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (name.as_str(), kind.as_str(), count),
        ("cxx . a.c/ foo#", "symbol", 1)
    );

    // The unrelated origin keeps its own coverage and locations.
    let b_locs: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations l JOIN files f ON f.id=l.file_id
             WHERE l.origin='ctx-b' AND f.path='b.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_locs, 1);
    let b_covered: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM document_coverage dc JOIN files f ON f.id=dc.file_id
             WHERE dc.origin='ctx-b' AND f.path='b.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_covered, 1);

    // Re-importing the same origin without a manifest must not inherit the
    // previous exact evidence.
    fs::remove_file(&manifest_a).unwrap();
    import(&scip_a, "ctx-a", true);
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let a_conf: String = s
        .store()
        .conn()
        .query_row(
            "SELECT confidence FROM symbol_locations
             WHERE origin='ctx-a' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a_conf, "heuristic", "old exact evidence must not survive");
}

#[test]
fn scip_source_manifest_strict_and_missing_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int foo(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    let manifest_path = root.path().join("index.scip.source.json");
    let current = || fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let import = |strict: bool, manifest: Option<std::path::PathBuf>| {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: "scip:test".into(),
            strict,
            trusted: false,
            source_manifest: manifest,
        })
    };
    let before = current();

    // Strict without any manifest: unverified documents fail the import.
    assert!(import(true, None).is_err());
    assert_eq!(current(), before);

    // Strict + mismatching fingerprint: the whole import fails, nothing is
    // published.
    write_source_manifest(&manifest_path, Some("1".repeat(64)));
    assert!(import(true, None).is_err());
    assert_eq!(current(), before);

    // Explicitly selected but missing: fails even without strict.
    assert!(import(false, Some(root.path().join("missing.json"))).is_err());
    assert_eq!(current(), before);

    // Present but malformed default manifest: fails.
    fs::write(&manifest_path, "{not json").unwrap();
    assert!(import(false, None).is_err());
    assert_eq!(current(), before);

    // A valid matching manifest lets a strict import through.
    let good = blake3::hash(b"int foo(void) { return 0; }\n")
        .to_hex()
        .to_string();
    write_source_manifest(&manifest_path, Some(good));
    let r = import(true, None).unwrap();
    assert_eq!(r.covered, 1);
    assert_eq!(r.matched, 1);
}

#[test]
fn scip_trusted_without_manifest_stays_heuristic() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int foo(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();

    // No manifest exists: there is no source evidence, so trusting the
    // indexer alone must not produce `exact` (intentional correction).
    let r = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();
    assert_eq!(r.manifest_source, "none");
    assert_eq!(
        (r.covered, r.matched, r.unverified),
        (1, 0, 1),
        "no manifest means every imported document is unverified"
    );

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let conf: String = s
        .store()
        .conn()
        .query_row(
            "SELECT t.confidence FROM ref_targets t
             JOIN symbols sy ON sy.id=t.symbol_id
             WHERE sy.scheme='scip' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(conf, "heuristic");
}

#[test]
fn build_inherits_l2_for_unchanged_documents_only() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int bar(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    // Unrelated file change: a.c is untouched and keeps its SCIP facts.
    write(root.path(), "b.c", "int bar(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let conf: String = s
        .store()
        .conn()
        .query_row(
            "SELECT t.confidence FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
             JOIN symbols sy ON sy.id=t.symbol_id
             WHERE f.path='a.c' AND sy.scheme='scip' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        conf, "heuristic",
        "inherited L2 is conservatively heuristic without current build inputs"
    );
    let manifest = current_manifest(idx.path());
    assert_eq!(manifest["import"]["inherited_documents"], 1);
    assert_eq!(manifest["import"]["invalidated_documents"], 0);
    assert_eq!(manifest["import"]["origin"], "scip:test");
    let sources = manifest["import"]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["origin"], "scip:test");
    assert_eq!(sources[0]["manifest_source"], "default");
    assert_eq!(sources[0]["manifest_revision"], "rev-1");
    drop(s);

    // A second unchanged build carries the same L2 forward again.
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let manifest = current_manifest(idx.path());
    assert_eq!(manifest["import"]["inherited_documents"], 1);
    assert_eq!(manifest["import"]["invalidated_documents"], 0);
    // Source evidence is preserved and never duplicated.
    let sources = manifest["import"]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["origin"], "scip:test");
    assert_eq!(sources[0]["manifest_source"], "default");
    assert_eq!(sources[0]["manifest_revision"], "rev-1");

    // Changing a.c invalidates its own L2 facts: back to L1 only.
    write(root.path(), "a.c", "int foo(void) { return 2; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let scip: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 0, "a changed document must not carry old SCIP facts");
    let manifest = current_manifest(idx.path());
    assert_eq!(manifest["import"]["inherited_documents"], 0);
    assert_eq!(manifest["import"]["invalidated_documents"], 1);
}

#[test]
fn build_invalidates_l2_when_a_target_definition_changes() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int use(void) { return foo(); }\n";
    let b = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", b);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let doc = |path: &str, range: Vec<i32>, roles: i32| Document {
        relative_path: path.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range,
            symbol: "cxx . b.c/ foo#".into(),
            symbol_roles: roles,
            ..Default::default()
        }],
        ..Default::default()
    };
    // a.c references foo; b.c defines it.
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![
            doc("a.c", vec![0, 23, 0, 26], 0),
            doc("b.c", vec![0, 4, 0, 7], 1),
        ],
        ..Default::default()
    };
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    write_manifest_documents(
        &root.path().join("index.scip.source.json"),
        &[
            ("a.c", blake3::hash(a.as_bytes()).to_hex().as_str()),
            ("b.c", blake3::hash(b.as_bytes()).to_hex().as_str()),
        ],
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();
    {
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        let conf: String = s
            .store()
            .conn()
            .query_row(
                "SELECT t.confidence FROM ref_targets t
                 JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
                 WHERE f.path='a.c' AND r.origin='scip:test' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(conf, "exact");
    }

    // b.c changes: a.c's target no longer has an inherited location, so the
    // whole a.c L2 view must fall back to L1 (transitive dependency rule).
    write(root.path(), "b.c", "int foo(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let scip: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 0, "a stale cross-document target must invalidate a.c");
    let target_scheme: String = s
        .store()
        .conn()
        .query_row(
            "SELECT sy.scheme FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
             JOIN symbols sy ON sy.id=t.symbol_id
             WHERE f.path='a.c' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(target_scheme, "l1", "a.c is served by L1 again");
    let manifest = current_manifest(idx.path());
    assert_eq!(manifest["import"]["inherited_documents"], 0);
    assert_eq!(manifest["import"]["invalidated_documents"], 2);
}

#[test]
fn build_inherits_external_l2_placeholders() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int use(void) { return ext(); }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int bar(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 23, 0, 26],
            symbol: "cxx . external/ ext#".into(),
            symbol_roles: 0,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    // Unrelated change: the external placeholder has no location to go stale.
    write(root.path(), "b.c", "int bar(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (conf, locs): (String, i64) = s
        .store()
        .conn()
        .query_row(
            "SELECT t.confidence,
                    (SELECT COUNT(*) FROM symbol_locations l WHERE l.symbol_id=sy.id)
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id JOIN files f ON f.id=r.file_id
             JOIN symbols sy ON sy.id=t.symbol_id
             WHERE f.path='a.c' AND sy.key='cxx . external/ ext#'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(conf, "heuristic");
    assert_eq!(locs, 0, "external placeholder stays location-less");
    assert_eq!(
        current_manifest(idx.path())["import"]["inherited_documents"],
        1
    );
}

#[test]
fn build_does_not_inherit_l2_across_rename_or_delete() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int bar(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    fs::write(
        root.path().join("index.scip"),
        one_doc_scip(root.path(), "a.c"),
    )
    .unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: root.path().join("index.scip"),
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    // Rename keeps the bytes but changes the path: SCIP local keys are
    // path-bound, so nothing may be carried over.
    fs::rename(root.path().join("a.c"), root.path().join("c.c")).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let scip: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 0, "renamed document must not inherit SCIP facts");
    assert_eq!(
        current_manifest(idx.path())["import"]["invalidated_documents"],
        1
    );

    // Deletion is invalid too.
    let root2 = tempfile::tempdir().unwrap();
    let idx2 = tempfile::tempdir().unwrap();
    write(root2.path(), "a.c", a);
    build_index(&IndexOptions::new(root2.path(), idx2.path())).unwrap();
    fs::write(
        root2.path().join("index.scip"),
        one_doc_scip(root2.path(), "a.c"),
    )
    .unwrap();
    write_source_manifest(
        &root2.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx2.path().to_path_buf(),
        scip_path: root2.path().join("index.scip"),
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();
    fs::remove_file(root2.path().join("a.c")).unwrap();
    build_index(&IndexOptions::new(root2.path(), idx2.path())).unwrap();
    let s = Searcher::open(root2.path(), idx2.path()).unwrap();
    let scip: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 0, "deleted document must not inherit SCIP facts");
    assert_eq!(
        current_manifest(idx2.path())["import"]["invalidated_documents"],
        1
    );
}

#[test]
fn build_does_not_inherit_l2_from_an_incompatible_parent() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int bar(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    fs::write(
        root.path().join("index.scip"),
        one_doc_scip(root.path(), "a.c"),
    )
    .unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: root.path().join("index.scip"),
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    // Pretend the parent was written by an older format: it must not be
    // reused for L2 (or segments), but the build still succeeds on L1.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let parent_manifest = idx
        .path()
        .join("generations")
        .join(current.trim())
        .join("manifest.json");
    let mut v: serde_json::Value =
        serde_json::from_slice(&fs::read(&parent_manifest).unwrap()).unwrap();
    v["format"] = serde_json::json!(14);
    fs::write(&parent_manifest, serde_json::to_vec(&v).unwrap()).unwrap();

    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let manifest = current_manifest(idx.path());
    assert!(
        manifest.get("import").is_none(),
        "incompatible parent must not contribute L2 facts"
    );
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let scip: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE scheme='scip'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 0);
}

#[test]
fn uncovered_origin_refs_keep_navigable_l1_identity() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int use(void) { return foo(); }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (b_id, line, col) = ref_pos(&s, "b.c", "foo");
    let x = s.store().xref_at(b_id, line, col).unwrap();
    assert_eq!(x.status, "resolved");
    assert_eq!(x.targets.len(), 1);
    let t = &x.targets[0];
    // b.c is not covered by scip:test, so the point query falls back to L1.
    // The alias target exists in another evidence context and is not
    // navigable from this one; the L1 identity must be kept instead.
    assert_eq!(t.scheme, "l1");
    assert_eq!(t.via, None);
    assert_eq!(
        t.location.as_ref().unwrap().path,
        "a.c",
        "the L1 definition stays navigable"
    );
    assert_eq!(t.confidence, "heuristic");

    // Spans must use the same canonical identity as the point query.
    let page = s.store().spans_in_file(b_id, 0, 1, None, 100).unwrap();
    let ref_span = page
        .spans
        .iter()
        .find(|span| span.role == "reference")
        .unwrap();
    assert_eq!(ref_span.symbol_id, Some(t.symbol_id));
    assert_eq!(ref_span.scheme.as_deref(), Some("l1"));
    assert_eq!(ref_span.confidence.as_deref(), Some("heuristic"));
    assert_eq!(ref_span.status, "resolved");

    // A reference list for either identity contains both layers' refs.
    let scip_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND key='cxx . a.c/ foo#'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let l1_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='l1' AND name='foo'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let refs_from_scip = s.store().refs_for_symbol_page(scip_id, 10, 0).unwrap();
    let refs_from_l1 = s.store().refs_for_symbol_page(l1_id, 10, 0).unwrap();
    assert_eq!(
        refs_from_scip.len(),
        2,
        "one L2 ref in a.c, one L1 ref in b.c"
    );
    assert_eq!(refs_from_scip.len(), refs_from_l1.len());
    for r in refs_from_scip.iter() {
        match r.path.as_str() {
            "a.c" => assert_eq!(r.confidence.as_deref(), Some("exact")),
            "b.c" => assert_eq!(r.confidence.as_deref(), Some("heuristic")),
            other => panic!("unexpected ref path {other}"),
        }
    }
    // Stable paging over the merged list: no duplicates, same set.
    let p0 = s.store().refs_for_symbol_page(scip_id, 1, 0).unwrap();
    let p1 = s.store().refs_for_symbol_page(scip_id, 1, 1).unwrap();
    assert_eq!(p0.len(), 1);
    assert_eq!(p1.len(), 1);
    assert_ne!(
        (p0[0].path.clone(), p0[0].line, p0[0].col),
        (p1[0].path.clone(), p1[0].line, p1[0].col)
    );
}

#[test]
fn uncovered_origin_keeps_navigable_l1_target_over_alias() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let b = "int foo(void) { return 0; }\nint use(void) { return foo(); }\n";
    write(root.path(), "b.c", b);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    // Origin A covers b.c and defines foo at exactly the same bytes as L1.
    // Origin B does not cover b.c, so a B-scoped query falls back to L1.
    let doc = Document {
        relative_path: "b.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![
            Occurrence {
                range: vec![0, 4, 0, 7],
                symbol: "cxx . b.c/ foo#".into(),
                symbol_roles: 1,
                ..Default::default()
            },
            Occurrence {
                range: vec![1, 23, 1, 26],
                symbol: "cxx . b.c/ foo#".into(),
                symbol_roles: 8,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("b.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "A".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (b_id, line, col) = ref_pos(&s, "b.c", "foo");
    let x = s
        .store()
        .xref_at_with_origin(b_id, line, col, Some("B"))
        .unwrap();
    assert_eq!(x.status, "resolved");
    assert_eq!(x.targets.len(), 1, "alias must not duplicate the target");
    assert_eq!(x.targets[0].scheme, "l1");
    assert_eq!(
        x.targets[0].location.as_ref().unwrap().path,
        "b.c",
        "the uncovered-origin fallback must stay navigable"
    );

    let l1_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='l1' AND name='foo'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let page = s.store().spans_in_file(b_id, 1, 2, Some("B"), 100).unwrap();
    let span = page
        .spans
        .iter()
        .find(|span| span.role == "reference")
        .unwrap();
    assert_eq!(span.symbol_id, Some(l1_id));
    assert_eq!(span.scheme.as_deref(), Some("l1"));

    // The default view sees A's SCIP evidence only, still one navigable target.
    let default = s.store().xref_at(b_id, line, col).unwrap();
    assert_eq!(default.targets.len(), 1);
    assert_eq!(default.targets[0].scheme, "scip");
    assert!(default.targets[0].location.is_some());
}

#[test]
fn alias_requires_exact_location_overlap() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int use(void) { return foo(); }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    // The SCIP definition does not overlap the L1 definition token.
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 9, 0, 12],
            symbol: "cxx . a.c/ foo#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (b_id, line, col) = ref_pos(&s, "b.c", "foo");
    let x = s.store().xref_at(b_id, line, col).unwrap();
    assert_eq!(x.targets.len(), 1);
    assert_eq!(
        x.targets[0].scheme, "l1",
        "no overlap means no identity merge"
    );
    assert_eq!(x.targets[0].via, None);

    let scip_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND key='cxx . a.c/ foo#'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(s
        .store()
        .refs_for_symbol_page(scip_id, 10, 0)
        .unwrap()
        .is_empty());
}

#[test]
fn uncovered_alias_does_not_collapse_ambiguity() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "c.h", "int foo(void);\n");
    write(root.path(), "b.c", "int use(void) { return foo(); }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    // Two independent module-level foo symbols: b.c's ref is ambiguous.
    let s0 = Searcher::open(root.path(), idx.path()).unwrap();
    let (b_id, line, col) = ref_pos(&s0, "b.c", "foo");
    assert_eq!(
        s0.store().xref_at(b_id, line, col).unwrap().status,
        "ambiguous"
    );
    drop(s0);

    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let x = s.store().xref_at(b_id, line, col).unwrap();
    assert_eq!(
        x.status, "ambiguous",
        "an alias must not collapse ambiguity"
    );
    assert_eq!(x.candidate_count, Some(2));
    assert_eq!(x.targets.len(), 2, "both candidates are kept");
    let scip = x.targets.iter().filter(|t| t.scheme == "scip").count();
    let l1 = x.targets.iter().filter(|t| t.scheme == "l1").count();
    // b.c is uncovered, so both candidates stay L1 and navigable.
    assert_eq!((scip, l1), (0, 2));
    assert!(x.targets.iter().all(|t| t.location.is_some()));
    assert!(x.targets.iter().all(|t| t.via.is_none()));
}

#[test]
fn alias_rejects_incompatible_kinds() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int use(void) { return foo(); }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    // Force an incompatible kind: exact overlap alone must not merge.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let db = idx
        .path()
        .join("generations")
        .join(current.trim())
        .join("index.sqlite");
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute("UPDATE symbols SET kind='variable' WHERE scheme='scip'", [])
        .unwrap();
    drop(conn);

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let (b_id, line, col) = ref_pos(&s, "b.c", "foo");
    let x = s.store().xref_at(b_id, line, col).unwrap();
    assert_eq!(x.targets.len(), 1);
    assert_eq!(
        x.targets[0].scheme, "l1",
        "function vs variable must not be treated as the same identity"
    );
}

#[test]
fn multiple_origins_keep_per_origin_confidence() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, one_doc_scip(root.path(), "a.c")).unwrap();

    let import = |origin: &str, trusted: bool| {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: origin.into(),
            strict: false,
            trusted,
            source_manifest: None,
        })
        .unwrap()
    };
    import("scip-a", false);
    write_source_manifest(
        &root.path().join("index.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    import("scip-b", true);

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();

    // Explicit origin: never borrow another origin's exact confidence.
    let x = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-a"))
        .unwrap();
    assert_eq!(x.targets[0].confidence, "heuristic");
    assert!(x.targets[0].origins.iter().any(|o| o == "scip-a"));
    let x = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-b"))
        .unwrap();
    assert_eq!(x.targets[0].confidence, "exact");

    // Default merge: highest proven confidence among the supporting origins.
    let x = s.store().xref_at(a_id, 1, 5).unwrap();
    assert_eq!(x.targets[0].confidence, "exact");
    assert!(x.targets[0].origins.iter().any(|o| o == "scip-a"));
    assert!(x.targets[0].origins.iter().any(|o| o == "scip-b"));

    // Ref lists follow the same per-origin confidence rule.
    let scip_id: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND key='cxx . a.c/ foo#'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let refs_a = s
        .store()
        .refs_for_symbol_page_with_origin(scip_id, 10, 0, Some("scip-a"))
        .unwrap();
    assert_eq!(refs_a[0].confidence.as_deref(), Some("heuristic"));
    let refs_b = s
        .store()
        .refs_for_symbol_page_with_origin(scip_id, 10, 0, Some("scip-b"))
        .unwrap();
    assert_eq!(refs_b[0].confidence.as_deref(), Some("exact"));
    drop(s);

    // Both origins invalidated on the same document: documents count once,
    // contexts count both.
    write(root.path(), "a.c", "int foo(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let manifest = current_manifest(idx.path());
    assert_eq!(manifest["import"]["invalidated_documents"], 1);
    assert_eq!(manifest["import"]["invalidated_contexts"], 2);
}

#[test]
fn default_merge_resolves_when_one_origin_resolves() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int foo(void) { return foo(); }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![Document {
            relative_path: "a.c".into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![
                Occurrence {
                    range: vec![0, 4, 0, 7],
                    symbol: "cxx . a.c/ foo#".into(),
                    symbol_roles: 1,
                    ..Default::default()
                },
                Occurrence {
                    range: vec![0, 23, 0, 26],
                    symbol: "cxx . a.c/ foo#".into(),
                    symbol_roles: 0,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    let import = |origin: &str| {
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip_path.clone(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import("scip-a");
    import("scip-b");

    // Make the second origin unresolved at the same occurrence.
    {
        let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
        let db = idx
            .path()
            .join("generations")
            .join(current.trim())
            .join("index.sqlite");
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "UPDATE refs SET resolution_status='unresolved', candidate_count=NULL
             WHERE origin='scip-b'",
            [],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM ref_targets WHERE ref_id IN
             (SELECT id FROM refs WHERE origin='scip-b')",
            [],
        )
        .unwrap();
    }

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();
    let x = s.store().xref_at(a_id, 1, 24).unwrap();
    assert_eq!(
        x.status, "resolved",
        "one resolved origin must not be downgraded by another unresolved one"
    );
    assert_eq!(x.targets.len(), 1);
    assert!(x.targets[0].origins.iter().any(|o| o == "scip-a"));
    let explicit = s
        .store()
        .xref_at_with_origin(a_id, 1, 24, Some("scip-b"))
        .unwrap();
    assert_eq!(explicit.status, "unresolved");
    assert!(explicit.targets.is_empty());
}

#[test]
fn inherited_l2_invalidates_per_origin() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    write(root.path(), "b.c", "int bar(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let doc = |path: &str, symbol: &str| Document {
        relative_path: path.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 7],
            symbol: symbol.into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let two = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc("a.c", "cxx . a.c/ foo#"), doc("b.c", "cxx . b.c/ bar#")],
        ..Default::default()
    };
    let scip_all = root.path().join("all.scip");
    fs::write(&scip_all, two.write_to_bytes().unwrap()).unwrap();
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: scip_all,
        origin: "scip-a".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();

    let one = root.path().join("one.scip");
    fs::write(&one, one_doc_scip(root.path(), "a.c")).unwrap();
    write_source_manifest(
        &root.path().join("one.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path: one,
        origin: "scip-b".into(),
        strict: false,
        trusted: true,
        source_manifest: None,
    })
    .unwrap();

    // b.c changes: only scip-a's coverage of b.c may be invalidated. a.c's
    // two origins are untouched and keep their own confidence.
    write(root.path(), "b.c", "int bar(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        s.store().coverage_summary().unwrap(),
        vec![
            ("scip-a".to_string(), "covered".to_string(), 1),
            ("scip-b".to_string(), "covered".to_string(), 1),
        ],
        "only a.c keeps its two origins; b.c falls back to L1"
    );
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();
    let xa = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-a"))
        .unwrap();
    assert_eq!(xa.targets[0].confidence, "heuristic");
    let xb = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-b"))
        .unwrap();
    assert_eq!(xb.targets[0].confidence, "heuristic");
    let md = s.import_metadata().unwrap();
    let origins: Vec<&str> = md["origins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(origins.contains(&"scip-a"));
    assert!(origins.contains(&"scip-b"));
    assert_eq!(md["inherited_contexts"], 2);
    // Inherited confidence is conservatively heuristic without current build
    // inputs, even if the parent had exact evidence.
    let conf: String = s
        .store()
        .conn()
        .query_row(
            "SELECT confidence FROM symbols WHERE scheme='scip' AND key='cxx . a.c/ foo#'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(conf, "heuristic");
}

#[test]
fn definition_conflict_across_origins_is_ambiguous() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int foo(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let import = |origin: &str, symbol: &str| {
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root.path().display()),
                ..Default::default()
            })
            .into(),
            documents: vec![Document {
                relative_path: "a.c".into(),
                position_encoding: EnumOrUnknown::new(
                    PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
                ),
                occurrences: vec![Occurrence {
                    range: vec![0, 4, 0, 7],
                    symbol: symbol.into(),
                    symbol_roles: 1,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let path = root.path().join(format!("{origin}.scip"));
        fs::write(&path, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: path,
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    };
    import("scip-a", "cxx . a.c/ alpha#");
    import("scip-b", "cxx . a.c/ beta#");

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();

    // Different identities at the same definition span: ambiguous by default.
    let x = s.store().xref_at(a_id, 1, 5).unwrap();
    assert_eq!(x.status, "ambiguous");
    assert_eq!(x.targets.len(), 2);
    assert_eq!(x.candidate_count, Some(2));

    // Explicit origins see only their own definition.
    let a = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-a"))
        .unwrap();
    assert_eq!(a.status, "resolved");
    assert_eq!(a.targets.len(), 1);
    assert_eq!(a.targets[0].raw_symbol, "cxx . a.c/ alpha#");
    assert!(a.targets[0].origins.iter().any(|o| o == "scip-a"));
    let b = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-b"))
        .unwrap();
    assert_eq!(b.targets[0].raw_symbol, "cxx . a.c/ beta#");
}

#[test]
fn explicit_origin_does_not_fall_back_to_l1_definition() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int foo(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    // The origin covers a.c but its only definition is at a different span.
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![Document {
            relative_path: "a.c".into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![Occurrence {
                range: vec![0, 9, 0, 12],
                symbol: "cxx . a.c/ bar#".into(),
                symbol_roles: 1,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let scip_path = root.path().join("index.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip-a".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();
    // The origin *covers* the document, so its view has no definition here;
    // L1 must not be re-added just because a same-span L1 location exists.
    let x = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-a"))
        .unwrap();
    assert_eq!(x.status, "unresolved");
    assert!(x.targets.is_empty());
    // The default L2 view hides L1 for a covered document too.
    let x = s.store().xref_at(a_id, 1, 5).unwrap();
    assert_eq!(x.status, "unresolved");
    assert!(x.targets.is_empty());
}

#[test]
fn shorter_span_merges_origins_and_keeps_exact() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let a = "int foo(void) { return 0; }\n";
    write(root.path(), "a.c", a);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let import = |origin: &str, range: Vec<i32>, trusted: bool, scip: &Path| {
        let index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", root.path().display()),
                ..Default::default()
            })
            .into(),
            documents: vec![Document {
                relative_path: "a.c".into(),
                position_encoding: EnumOrUnknown::new(
                    PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
                ),
                occurrences: vec![Occurrence {
                    range,
                    symbol: "cxx . a.c/ foo#".into(),
                    symbol_roles: 1,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        fs::write(scip, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path: scip.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted,
            source_manifest: None,
        })
        .unwrap();
    };

    // Origin A: exact on the wider span [0,7].
    let wide = root.path().join("wide.scip");
    write_source_manifest(
        &root.path().join("wide.scip.source.json"),
        Some(blake3::hash(a.as_bytes()).to_hex().to_string()),
    );
    import("scip-wide", vec![0, 0, 0, 7], true, &wide);
    // Origin B: heuristic on the shorter span [4,7].
    let narrow = root.path().join("narrow.scip");
    import("scip-narrow", vec![0, 4, 0, 7], false, &narrow);

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let a_id: i64 = s
        .store()
        .conn()
        .query_row("SELECT id FROM files WHERE path='a.c'", [], |r| r.get(0))
        .unwrap();
    let x = s.store().xref_at(a_id, 1, 5).unwrap();
    assert_eq!(x.targets.len(), 1, "same identity across spans");
    let t = &x.targets[0];
    assert_eq!(
        t.location.as_ref().map(|l| l.start_byte),
        Some(4),
        "the shorter span is the representative location"
    );
    assert_eq!(
        t.confidence, "exact",
        "exact from the wider span must survive the shorter-span replacement"
    );
    assert!(t.origins.iter().any(|o| o == "scip-wide"));
    assert!(t.origins.iter().any(|o| o == "scip-narrow"));

    // The explicit narrow origin keeps only its heuristic confidence.
    let x = s
        .store()
        .xref_at_with_origin(a_id, 1, 5, Some("scip-narrow"))
        .unwrap();
    assert_eq!(x.targets[0].confidence, "heuristic");
}

#[test]
fn failed_scip_import_does_not_publish() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int foo(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();

    // A range past the end of the file must fail the whole import.
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![99, 0, 99, 3],
            symbol: "cxx . a.c/ foo#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("bad.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();

    let err = xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap_err()
    .to_string();
    assert!(!err.is_empty());
    // Nothing was published and the old snapshot still serves.
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        before
    );
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(!s.search(&parse_query("foo"), 10).unwrap().hits.is_empty());
}

#[test]
fn scip_import_maps_documents_through_project_root() {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    // Same file name in two directories.
    write(root.path(), "a.c", "int top(void) { return 0; }\n");
    write(root.path(), "sub/a.c", "int sub(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let sub = root.path().join("sub");
    // Standard URI form: file:///C:/... on Windows, file:///tmp/... elsewhere.
    let sub_uri = sub.display().to_string().replace('\\', "/");
    let project_root = if cfg!(windows) {
        format!("file:///{sub_uri}")
    } else {
        format!("file://{sub_uri}")
    };
    let doc = Document {
        relative_path: "a.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 7],
            symbol: "cxx . a.c/ sub#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root,
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("sub.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();

    xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "scip:test".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap_or_else(|e| panic!("import failed: {e:#}"));

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let covered: String = s
        .store()
        .conn()
        .query_row(
            "SELECT f.path FROM document_coverage dc JOIN files f ON f.id=dc.file_id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        covered, "sub/a.c",
        "project_root must select the subdirectory file"
    );
}

#[test]
fn scip_import_rejects_missing_or_outside_project_root() {
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let import = |index: Index, name: &str| {
        let scip_path = root.path().join(name);
        fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path,
            origin: "scip:test".into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
    };

    // Missing project_root.
    let index = Index {
        metadata: Some(Metadata::default()).into(),
        documents: vec![Document::default()],
        ..Default::default()
    };
    assert!(import(index, "missing.scip").is_err());

    // project_root outside the source tree.
    let other = tempfile::tempdir().unwrap();
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", other.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![Document::default()],
        ..Default::default()
    };
    let err = import(index, "outside.scip").unwrap_err().to_string();
    assert!(
        err.contains("outside the source root"),
        "unexpected error: {err}"
    );
}

#[test]
fn duplicate_scip_documents_are_rejected() {
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata};

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int f(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();

    let doc = Document {
        relative_path: "a.c".into(),
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc.clone(), doc],
        ..Default::default()
    };
    let scip_path = root.path().join("dup.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    assert!(
        xref_index::pipeline::import_scip(&xref_index::pipeline::ScipImportOptions {
            index_dir: idx.path().to_path_buf(),
            scip_path,
            origin: "scip:test".into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .is_err()
    );
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        before
    );
}

#[test]
fn cpp_type_reference_prefers_the_type_over_constructor() {
    // Real failure from the LevelDB sample: a `Status` return type resolved
    // to the constructor instead of the class.
    let src = "class Status {\npublic:\n  Status();\n  Status(const Status&);\n};\nStatus make(void) { return Status(); }\n";
    let (_root, _idx, s) = indexed(&[("s.cpp", src)]);
    let (fid, line, col): (i64, u32, u32) = s
        .store()
        .conn()
        .query_row(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='s.cpp' AND r.name='Status' AND r.line=6 ORDER BY r.col LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
    assert_eq!(
        x.targets[0].kind, "class",
        "a type reference must prefer the type, not a constructor: {:?}",
        x.targets
    );
}

#[test]
fn cpp_type_reference_prefers_type_across_include() {
    // Same failure shape as the sampled repo, but the candidates come from
    // the include (reachable) layer instead of the same file.
    let files = [
        ("status.h", "class Status { public: Status(); };\n"),
        ("a.cpp", "#include \"status.h\"\nStatus make(void);\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col): (i64, u32, u32) = s
        .store()
        .conn()
        .query_row(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.cpp' AND r.name='Status' AND r.line=2 ORDER BY r.col LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
    assert_eq!(x.targets[0].kind, "class", "targets: {:?}", x.targets);
}

#[test]
fn kind_bonus_does_not_override_evidence_layers() {
    // A call to helper defined in an included header must resolve through the
    // include layer; the kind bonus only orders within that layer.
    let files = [
        ("h.h", "int helper(void);\n"),
        (
            "a.c",
            "#include \"h.h\"\nint use(void) { return helper(); }\n",
        ),
        ("unrelated/x.c", "int helper(void) { return 0; }\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col) = ref_pos(&s, "a.c", "helper");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
    assert_eq!(
        x.targets[0].location.as_ref().map(|l| l.path.as_str()),
        Some("h.h"),
        "targets: {:?}",
        x.targets
    );
}

#[test]
fn same_directory_does_not_link_locals_across_files() {
    // `i` is not local to f, but it is a *local* of g in another file. The
    // same-directory evidence must not link two unrelated function locals.
    let files = [
        ("a.py", "def f():\n    return i\n"),
        ("b.py", "def g():\n    i = 1\n    return i\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col) = ref_pos(&s, "a.py", "i");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_ne!(x.status, "resolved", "targets: {:?}", x.targets);
    assert!(
        x.targets
            .iter()
            .all(|t| t.location.as_ref().map(|l| l.path.as_str()) != Some("b.py")),
        "must not link to another function's local: {:?}",
        x.targets
    );
}

#[test]
fn locals_do_not_leak_within_a_file() {
    let files = [(
        "a.py",
        "def f():\n    return i\n\ndef g():\n    i = 1\n    return i\n",
    )];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col) = ref_pos(&s, "a.py", "i");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert!(
        x.targets.iter().all(|t| !t.raw_symbol.contains("|g|")),
        "must not link to another function's local: {:?}",
        x.targets
    );
}

#[test]
fn locals_do_not_leak_through_reachable_imports() {
    let files = [
        ("a.py", "from b import helper\ndef f():\n    return i\n"),
        ("b.py", "def g():\n    i = 1\n    return i\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col) = ref_pos(&s, "a.py", "i");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert!(
        x.targets.iter().all(|t| !t.raw_symbol.contains("b.py|g|")),
        "must not link through an import to another function's local: {:?}",
        x.targets
    );
}

#[test]
fn visible_locals_and_module_symbols_still_resolve() {
    let files = [("a.py", "G = 1\ndef f(x):\n    y = x\n    return y + G\n")];
    let (_root, _idx, s) = indexed(&files);
    let check = |name: &str, want: &str| {
        let (fid, line, col) = ref_pos(&s, "a.py", name);
        let x = s.store().xref_at(fid, line, col).unwrap();
        assert_eq!(x.status, "resolved", "{name}: {:?}", x.targets);
        assert!(
            x.targets[0].raw_symbol.contains(want),
            "{name}: {:?}",
            x.targets
        );
    };
    check("y", "|f|"); // same-function local
    check("x", "|f|"); // parameter
    check("G", "a.py||"); // module level (empty scope)
}

#[test]
fn nested_function_locals_are_not_visible_by_prefix() {
    // scope_path has no block scopes; a prefix rule would leak f's local into
    // the nested g. Only an exact named scope may match.
    let files = [(
        "a.py",
        "def f():\n    i = 1\n    def g():\n        return i\n    return g()\n",
    )];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col) = ref_pos(&s, "a.py", "i");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert!(
        x.targets.iter().all(|t| !t.raw_symbol.contains("|f|")),
        "outer local must not leak into a nested function: {:?}",
        x.targets
    );
}

#[test]
fn global_uniqueness_ignores_function_locals() {
    // A module-level G plus a function-local G must still count as globally
    // unique, so the cross-directory reference resolves to the module one.
    let files = [
        ("a/x.py", "def f():\n    return G\n"),
        ("b/y.py", "G = 1\ndef h():\n    G = 2\n    return G\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let (fid, line, col) = ref_pos(&s, "a/x.py", "G");
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "targets: {:?}", x.targets);
    assert_eq!(
        x.targets[0].location.as_ref().map(|l| l.path.as_str()),
        Some("b/y.py")
    );
}

#[test]
fn macro_decorated_definition_is_not_guessed() {
    // The macro is parsed as the function name and the real name as a call.
    // We must not invent a function symbol or an enclosing scope for it.
    let src = "#define A(x) x\nvoid * A(1)\nf(void) {\n    int v = 1;\n    return v;\n}\nint g(void) {\n    int v = 2;\n    return v;\n}\n";
    let (_root, _idx, s) = indexed(&[("a.c", src)]);
    let fake: i64 = s
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE name='A' AND kind='function'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fake, 0, "the macro must not become a function");

    let (fid, line, col): (i64, u32, u32) = s
        .store()
        .conn()
        .query_row(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' AND r.name='v' ORDER BY r.line LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert!(
        x.targets.iter().all(|t| !t.raw_symbol.contains("|g|")),
        "must not link f's v to g's v: {:?}",
        x.targets
    );

    // Positive control: g's own v still resolves to g's local.
    let (fid, line, col): (i64, u32, u32) = s
        .store()
        .conn()
        .query_row(
            "SELECT r.file_id, r.line, r.col FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' AND r.name='v' ORDER BY r.line DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{:?}", x.targets);
    assert!(x.targets[0].raw_symbol.contains("|g|"), "{:?}", x.targets);
}

#[test]
fn macro_decorated_definition_keeps_a_scoped_local() {
    // The original ATTR shape parses with a provable name.
    let src = "#define ATTR(x) __attribute__((x))\nATTR(malloc) int f(void) {\n    int v = 1;\n    return v;\n}\nint g(void) {\n    int v = 2;\n    return v;\n}\n";
    let (_root, _idx, s) = indexed(&[("a.c", src)]);
    let conn = s.store().conn();
    let (scope, is_local): (String, i64) = conn
        .query_row(
            "SELECT scope, is_local FROM symbols WHERE name='v' ORDER BY id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(is_local, 1);
    let enc: String = conn
        .query_row(
            "SELECT enclosing_key FROM refs WHERE name='v' ORDER BY line LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        enc, scope,
        "reference enclosing must equal the symbol scope"
    );
    let (fid, line, col): (i64, u32, u32) = conn
        .query_row(
            "SELECT file_id, line, col FROM refs WHERE name='v' ORDER BY line LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{:?}", x.targets);
    assert!(x.targets[0].raw_symbol.contains("|f|"), "{:?}", x.targets);
}

#[test]
fn unprovable_function_name_uses_an_anonymous_scope() {
    let src = "#define A(x) x\nvoid * A(1)\nf(void) {\n    int v = 1;\n    return v;\n}\nint g(void) {\n    int v = 2;\n    return v;\n}\n";
    let (_root, _idx, s) = indexed(&[("a.c", src)]);
    let conn = s.store().conn();
    let (scope, is_local): (String, i64) = conn
        .query_row(
            "SELECT scope, is_local FROM symbols WHERE name='v' ORDER BY id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(is_local, 1, "the AST node is still a function scope");
    assert!(scope.contains("anon@"), "anonymous identity: {scope}");
    let enc: String = conn
        .query_row(
            "SELECT enclosing_key FROM refs WHERE name='v' ORDER BY line LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(enc, scope);
    let (fid, line, col): (i64, u32, u32) = conn
        .query_row(
            "SELECT file_id, line, col FROM refs WHERE name='v' ORDER BY line LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{:?}", x.targets);
    assert!(x.targets[0].raw_symbol.contains("anon@"), "{:?}", x.targets);
}

#[test]
fn qualified_out_of_class_definitions_still_extract() {
    let src = "struct S { void f(); };\nint S::f() { int v = 1; return v; }\n";
    let (_root, _idx, s) = indexed(&[("s.cpp", src)]);
    let conn = s.store().conn();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM symbols WHERE name='f'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(n >= 1, "out-of-class definition must still be extracted");
    let (fid, line, col): (i64, u32, u32) = conn
        .query_row(
            "SELECT file_id, line, col FROM refs WHERE name='v' ORDER BY line LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let x = s.store().xref_at(fid, line, col).unwrap();
    assert_eq!(x.status, "resolved", "{:?}", x.targets);
}

#[test]
fn destructor_and_operator_names_are_kept() {
    let src = "struct S { ~S(); int operator+(int); };\nS::~S() { int d = 1; }\nint S::operator+(int v) { return v; }\n";
    let (_root, _idx, s) = indexed(&[("s.cpp", src)]);
    let conn = s.store().conn();
    let dtors: i64 = conn
        .query_row("SELECT COUNT(*) FROM symbols WHERE name='~S'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let ops: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE name LIKE 'operator%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(dtors >= 1, "destructor symbol missing");
    assert!(ops >= 1, "operator symbol missing");
}

#[test]
fn ref_chunk_boundary_keeps_all_rows() {
    // 201 references cross the 200-row multi-row insert boundary.
    let src: String = (0..201).map(|_| "g();\n".to_string()).collect();
    let files = [
        ("a.c", src.as_str()),
        ("def.c", "int g(void) { return 0; }\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let conn = s.store().conn();
    let rows: Vec<(i64, u32)> = conn
        .prepare(
            "SELECT r.id, r.line FROM refs r JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' ORDER BY r.line",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(rows.len(), 201, "every row across the chunk boundary");
    // Source order and no duplicates.
    let lines: Vec<u32> = rows.iter().map(|(_, l)| *l).collect();
    assert_eq!(lines, (1..=201).collect::<Vec<u32>>());
    let ids: Vec<i64> = rows.iter().map(|(i, _)| *i).collect();
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "rowids follow the source"
    );
    // All resolve, none lost or duplicated in xref.
    let g: i64 = conn
        .query_row("SELECT id FROM symbols WHERE name='g' LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(s.store().refs_for_symbol(g).unwrap().len(), 201);
}

#[test]
fn symbol_batch_boundaries_keep_ids_aligned() {
    // 501 distinct declarations plus a duplicate f0: this crosses the
    // 100-row upsert, 500-key id lookup and 200-row location boundaries.
    let mut src = String::new();
    for i in 0..501 {
        src.push_str(&format!("int f{i}(void);\n"));
    }
    src.push_str("int f0(void);\n");
    let (_root, _idx, s) = indexed(&[("a.c", src.as_str())]);
    let conn = s.store().conn();

    let unique: i64 = conn
        .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get(0))
        .unwrap();
    assert_eq!(unique, 501, "one symbol per distinct name");
    let locs: i64 = conn
        .query_row("SELECT COUNT(*) FROM symbol_locations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(locs, 502, "the duplicate declaration is a second location");

    // Every location maps back to the symbol named on its line.
    let src_lines: Vec<&str> = src.lines().collect();
    let mut stmt = conn
        .prepare(
            "SELECT l.line, s.name FROM symbol_locations l
             JOIN symbols s ON s.id=l.symbol_id ORDER BY l.line",
        )
        .unwrap();
    let rows: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(rows.len(), 502);
    for (line, name) in &rows {
        let text = src_lines[*line as usize - 1];
        assert!(
            text.contains(&format!("int {name}(")),
            "line {line}: {name:?} does not match {text:?}"
        );
    }

    // Both f0 declarations share one symbol id.
    let f0_ids: Vec<i64> = rows
        .iter()
        .filter(|(_, n)| n == "f0")
        .map(|(line, _)| {
            conn.query_row(
                "SELECT symbol_id FROM symbol_locations WHERE line=?1",
                rusqlite::params![line],
                |r| r.get(0),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(f0_ids.len(), 2);
    assert_eq!(f0_ids[0], f0_ids[1]);
}

#[test]
fn old_format_parent_is_rebuilt_not_extended() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    // Simulate an old-format parent: an older format value in DB and manifest.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let gen_dir = idx.path().join("generations").join(current.trim());
    let conn = rusqlite::Connection::open(gen_dir.join("index.sqlite")).unwrap();
    conn.execute("UPDATE meta SET value='12' WHERE key='format'", [])
        .unwrap();
    drop(conn);
    let manifest_path = gen_dir.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["format"] = serde_json::json!(12);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // A source change: the parent must be discarded and a pure v2 snapshot
    // published (not an append onto v1 segments).
    write(root.path(), "b.c", "int b(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let new_current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let new_manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(new_current.trim())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let segs = new_manifest["segments"].as_array().unwrap();
    assert_eq!(segs.len(), 1, "a fresh full build has one base segment");
    assert!(new_manifest["doc_states"].as_array().unwrap().is_empty());
    // The old generation is kept untouched.
    assert!(idx.path().join("generations").join(current.trim()).exists());
    // And the new snapshot serves both files.
    let s = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(s.read_file("a.c").is_ok());
    assert!(s.read_file("b.c").is_ok());
}

#[test]
fn corrupt_posting_aborts_snapshot_open() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let gen_dir = idx.path().join("generations").join(current.trim());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
    let seg = manifest["segments"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();

    // Unconsumed trailing byte: total length stays plausible, postings don't
    // consume the whole segment.
    let seg_path = gen_dir.join(&seg);
    let original = fs::read(&seg_path).unwrap();

    // (a) Unconsumed trailing byte: length stays plausible but postings do
    // not consume the whole segment.
    let mut data = original.clone();
    data.push(0);
    fs::write(&seg_path, &data).unwrap();
    let err = match Searcher::open(root.path(), idx.path()) {
        Ok(_) => panic!("corrupt segment must abort the snapshot"),
        Err(e) => format!("{e:#}"),
    };
    assert!(err.contains("corrupt") || err.contains("rebuild"), "{err}");

    // (b) Malformed varint inside the payload: from the ORIGINAL bytes, set
    // the continuation bit on the last payload byte (no appended byte).
    let mut data = original.clone();
    let last = data.len() - 1;
    data[last] |= 0x80;
    fs::write(&seg_path, &data).unwrap();
    assert!(Searcher::open(root.path(), idx.path()).is_err());
}

#[test]
fn manifest_new_but_segment_v1_forces_rebuild() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let gen_dir = idx.path().join("generations").join(current.trim());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
    let seg = manifest["segments"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    // Manifest claims the current format, but the segment header says v1.
    let seg_path = gen_dir.join(&seg);
    let mut data = fs::read(&seg_path).unwrap();
    data[4..8].copy_from_slice(&1u32.to_le_bytes());
    fs::write(&seg_path, &data).unwrap();

    write(root.path(), "b.c", "int b(void) { return 1; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let new_current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    assert_ne!(new_current.trim(), current.trim());
    let new_manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(new_current.trim())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(new_manifest["segments"].as_array().unwrap().len(), 1);
    assert!(new_manifest["doc_states"].as_array().unwrap().is_empty());
}

#[test]
fn chunk_size_does_not_change_results() {
    // Different bounded working sets must produce identical indexes.
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int needle(void) { return 1; }\n");
    write(
        root.path(),
        "b.c",
        "int caller(void) { return needle(); }\n",
    );
    write(
        root.path(),
        "c.java",
        "class C { int f(int x) { return x; } int g() { return f(1); } }\n",
    );
    let mut dumps = Vec::new();
    for chunk in [1usize, 64, 256] {
        let idx = tempfile::tempdir().unwrap();
        let opts = IndexOptions {
            parse_chunk: chunk,
            ..IndexOptions::new(root.path(), idx.path())
        };
        build_index(&opts).unwrap();
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        dumps.push((search_dump(&s), xref_dump(&s), db_dump(&s)));
    }
    assert_eq!(dumps[0], dumps[1], "chunk 1 vs 64");
    assert_eq!(dumps[1], dumps[2], "chunk 64 vs 256");
}

#[test]
fn resolution_flush_boundary_keeps_every_target() {
    // More references than one 100k flush batch.
    let src: String = (0..100_001).map(|_| "g();\n".to_string()).collect();
    let files = [
        ("a.c", src.as_str()),
        ("def.c", "int g(void) { return 0; }\n"),
    ];
    let (_root, _idx, s) = indexed(&files);
    let conn = s.store().conn();
    let refs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM refs r JOIN files f ON f.id=r.file_id WHERE f.path='a.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(refs, 100_001);
    let targets: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ref_targets t JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id WHERE f.path='a.c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        targets, 100_001,
        "no target may be lost at the flush boundary"
    );
    let bad: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ref_targets t JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE f.path='a.c' AND (t.rank<>0 OR r.resolution_status<>'resolved'
                                     OR r.candidate_count<>1)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        bad, 0,
        "rank0/status/candidate_count must survive the flush"
    );
}

#[test]
fn ref_batch_size_does_not_change_results() {
    // Cursor pagination must preserve order and counters for any batch size,
    // including tiny ones that hit the boundary many times.
    let src: String = (0..60)
        .map(|i| format!("int f{i}(void);\nint u{i}(void) {{ return f{i}(); }}\n"))
        .collect();
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", &src);
    let mut dumps = Vec::new();
    let mut counts = Vec::new();
    for batch in [1usize, 7, 100_000] {
        let idx = tempfile::tempdir().unwrap();
        let opts = IndexOptions {
            ref_batch: batch,
            ..IndexOptions::new(root.path(), idx.path())
        };
        let report = build_index(&opts).unwrap();
        counts.push((
            report.resolve.resolved,
            report.resolve.ambiguous,
            report.resolve.unresolved,
        ));
        let s = Searcher::open(root.path(), idx.path()).unwrap();
        dumps.push((search_dump(&s), xref_dump(&s), db_dump(&s)));
    }
    assert_eq!(dumps[0], dumps[1], "batch 1 vs 7");
    assert_eq!(dumps[1], dumps[2], "batch 7 vs all");
    assert_eq!(counts[0], counts[2], "resolved/ambiguous/unresolved counts");
}

#[test]
fn doc_ids_must_match_the_allocator_before_reusing_parent() {
    // Removing a file and losing docids.sqlite must not renumber the rest:
    // old postings would then point at different files and silently miss hits.
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int alpha_fn(void) { return 0; }\n");
    write(root.path(), "b.c", "int binder_fn(void) { return 1; }\n");
    write(root.path(), "c.c", "int gamma_fn(void) { return 2; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    std::fs::remove_file(root.path().join("a.c")).unwrap();
    std::fs::rename(
        idx.path().join("docids.sqlite"),
        idx.path().join("docids.hidden"),
    )
    .unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();

    let s = Searcher::open(root.path(), idx.path()).unwrap();
    let hits = s.search(&parse_query("binder_fn"), 10).unwrap().hits;
    assert_eq!(hits.len(), 1, "binder_fn must still be found in b.c");
    assert_eq!(hits[0].path, "b.c");
    assert_eq!(
        s.search(&parse_query("gamma_fn"), 10).unwrap().hits[0].path,
        "c.c"
    );

    // A real full rebuild, not a lucky search: one base, no doc states.
    let current = std::fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            idx.path()
                .join("generations")
                .join(current.trim())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["segments"].as_array().unwrap().len(),
        1,
        "single base"
    );
    assert!(manifest["doc_states"].as_array().unwrap().is_empty());
}

#[test]
fn pagination_prefix_is_stable() {
    let (_root, _idx, s) = indexed(&[("page.txt", "bar\nfoo\n")]);
    let all = s.search(&parse_query("foo bar"), 100).unwrap().hits;
    let one = s.search(&parse_query("foo bar"), 1).unwrap().hits;
    let two = s.search(&parse_query("foo bar"), 2).unwrap().hits;
    assert_eq!(one.len(), 1);
    assert_eq!((one[0].line, one[0].col), (two[0].line, two[0].col));
    let mut paged = one;
    paged.extend(two.into_iter().skip(1));
    assert_eq!(paged.len(), all.len());
    for (a, b) in paged.iter().zip(&all) {
        assert_eq!((a.line, a.col), (b.line, b.col));
    }
}

#[test]
fn stored_hash_matches_content_pack() {
    let (_root, _idx, s) = indexed(&[("a.txt", "hello\n")]);
    let content = s.read_file("a.txt").unwrap();
    let hash: String = s
        .store()
        .conn()
        .query_row("SELECT hash FROM files WHERE path='a.txt'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(hash, blake3::hash(&content).to_hex().to_string());
}

#[test]
fn truncated_content_pack_fails_to_open() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "hello\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let gen = idx.path().join("generations").join(current.trim());
    let pack = gen.join("content.bin");
    let data = fs::read(&pack).unwrap();
    assert!(data.len() > 1);
    // One byte short: recorded ranges no longer fit.
    fs::write(&pack, &data[..data.len() - 1]).unwrap();
    assert!(Searcher::open(root.path(), idx.path()).is_err());
}

#[test]
fn corrupt_generation_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "hello\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let gen = idx.path().join("generations").join(current.trim());
    // Segment names are generation-dependent; read the real one.
    let manifest = fs::read_to_string(gen.join("manifest.json")).unwrap();
    let start = manifest.find("\"name\": \"").unwrap() + "\"name\": \"".len();
    let end = manifest[start..].find('"').unwrap();
    let seg = &manifest[start..start + end];
    fs::write(gen.join(seg), b"XTG1").unwrap();
    assert!(Searcher::open(root.path(), idx.path()).is_err());
}

#[test]
fn outdated_index_format_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.txt", "hello\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let gen = idx.path().join("generations").join(current.trim());
    let conn = rusqlite::Connection::open(gen.join("index.sqlite")).unwrap();
    conn.execute("UPDATE meta SET value='1' WHERE key='format'", [])
        .unwrap();
    drop(conn);
    let err = match Searcher::open(root.path(), idx.path()) {
        Ok(_) => panic!("outdated format must be rejected"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("rebuild"), "unexpected error: {err}");
}

#[test]
fn index_is_deterministic_and_paths_are_relative() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a/b.c", "int f(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let files = searcher.store().all_files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "a/b.c");
}

#[test]
fn index_diagnostics_classify_real_discovered_files_and_stay_bounded() {
    use xref_index::pipeline::SKIP_EXAMPLES_LIMIT;

    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "ok.c", "int needle(void) { return 0; }\n");
    write(root.path(), "notes.txt", "l0marker only\n");
    write(
        root.path(),
        "oversize.c",
        &format!(
            "// {}\nint hidden_by_size(void) {{ return 0; }}\n",
            "x".repeat(120)
        ),
    );
    // Two skip reasons at once: size wins over NUL / invalid UTF-8.
    write(
        root.path(),
        "both_size_nul.dat",
        &format!("{}\0", "x".repeat(120)),
    );
    let mut oversize_bad = vec![b'x'; 120];
    oversize_bad.extend_from_slice(&[0xff, 0xfe]);
    fs::write(root.path().join("both_size_encoding.dat"), oversize_bad).unwrap();
    // NUL wins over invalid UTF-8 (binary sniff precedes UTF-8 validation).
    fs::write(root.path().join("nul_and_bad.dat"), [0xff, 0xfe, 0, b'a']).unwrap();
    // Five encoding skips exceed the bounded example cap.
    for i in 0..5 {
        fs::write(
            root.path().join(format!("bad-{i}.dat")),
            [0xff, 0xfe, b'0' + i as u8],
        )
        .unwrap();
    }
    // Walker pre-exclusions: hidden, .git, node_modules, target, out.
    write(root.path(), ".hidden.c", "int hidden(void) { return 0; }\n");
    write(root.path(), ".git/config", "ignored\n");
    write(
        root.path(),
        "node_modules/dep.c",
        "int dep(void) { return 0; }\n",
    );
    write(root.path(), "target/gen.c", "int gen(void) { return 0; }\n");
    write(root.path(), "out/gen.c", "int gen(void) { return 0; }\n");

    let mut opts = IndexOptions::new(root.path(), idx.path());
    opts.max_file_size = 64;
    let report = build_index(&opts).unwrap();
    let d = &report.diagnostics;
    // Discovered = ok.c, notes.txt, oversize.c, both_* (2), nul_and_bad.dat,
    // bad-0..4.dat = 11 regular files after walker pre-exclusions.
    assert_eq!(d.discovered_files, 11);
    assert_eq!(d.captured_files, 2);
    assert_eq!(d.skipped_files_total, 9);
    assert_eq!(d.legacy_skipped_files, 6);
    assert_eq!(d.parsed_files, 1);
    assert_eq!(d.captured_l0_only_files, 1, "notes.txt is captured L0-only");
    assert_eq!(d.skip_by_reason.size, 3);
    assert_eq!(d.skip_by_reason.nul, 1);
    assert_eq!(d.skip_by_reason.encoding, 5);
    assert_eq!(d.skip_by_reason.other, 0);
    assert_eq!(d.skip_by_reason.total(), d.skipped_files_total);
    assert_eq!(d.captured_files + d.skipped_files_total, d.discovered_files);
    assert_eq!(
        d.skip_by_reason.size + d.skip_by_reason.nul + d.skip_by_reason.encoding,
        9
    );

    // Existing report fields remain compatible: files is captured count and
    // skipped_files keeps the pre-change non-size skip basis.
    assert_eq!(report.files, 2);
    assert_eq!(report.parsed_files, 1);
    assert_eq!(report.skipped_files, 6);

    // Bounded examples never list all paths and contain only discovered files.
    assert_eq!(SKIP_EXAMPLES_LIMIT, 3);
    assert_eq!(d.skip_examples.encoding.len(), SKIP_EXAMPLES_LIMIT);
    assert_eq!(d.skip_examples.size.len(), 3);
    assert_eq!(d.skip_examples.nul, vec!["nul_and_bad.dat".to_string()]);
    let all_examples: Vec<&str> = d
        .skip_examples
        .size
        .iter()
        .chain(&d.skip_examples.nul)
        .chain(&d.skip_examples.encoding)
        .chain(&d.skip_examples.other)
        .map(String::as_str)
        .collect();
    assert!(all_examples.contains(&"oversize.c"));
    assert!(all_examples.contains(&"both_size_nul.dat"));
    assert!(all_examples.contains(&"both_size_encoding.dat"));
    for excluded in [
        ".hidden.c",
        ".git/config",
        "node_modules/dep.c",
        "target/gen.c",
        "out/gen.c",
    ] {
        assert!(
            !all_examples.contains(&excluded),
            "{excluded} leaked into examples"
        );
    }

    let json = report.to_json();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["kind"], "openxref-index-summary");
    assert_eq!(json["noop"], false);
    assert_eq!(json["files"], 2);
    assert_eq!(json["parsed_files"], 1);
    assert_eq!(json["skipped_files"], 6);
    let dj = &json["diagnostics"];
    assert_eq!(
        dj["denominator"],
        "walker_yielded_regular_files_after_pre_exclusions"
    );
    assert_eq!(dj["discovered_files"], 11);
    assert_eq!(dj["captured_files"], 2);
    assert_eq!(dj["skipped_files_total"], 9);
    assert_eq!(dj["legacy_skipped_files"], 6);
    assert_eq!(dj["parsed_files"], 1);
    assert_eq!(dj["captured_l0_only_files"], 1);
    assert_eq!(dj["counts_consistent"], true);
    assert_eq!(dj["skip_priority"][0], "size");
    assert_eq!(dj["skip_by_reason"]["size"], 3);
    assert_eq!(dj["skip_by_reason"]["nul"], 1);
    assert_eq!(dj["skip_by_reason"]["encoding"], 5);
    assert_eq!(dj["skip_examples"]["encoding"].as_array().unwrap().len(), 3);
    assert_eq!(dj["walker_pre_excluded"]["counted"], false);

    // L0 success and skipped files are actually indexed/absent as expected.
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let l0 = searcher.search(&parse_query("l0marker"), 10).unwrap();
    assert_eq!(l0.hits.len(), 1);
    assert_eq!(l0.hits[0].path, "notes.txt");
    assert!(searcher
        .search(&parse_query("hidden_by_size"), 10)
        .unwrap()
        .hits
        .is_empty());

    // No-op: same diagnostics, no new generation, parsed_files stays 0.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let again = build_index(&opts).unwrap();
    assert!(again.noop);
    assert_eq!(again.generation, report.generation);
    assert_eq!(again.files, 2);
    assert_eq!(again.parsed_files, 0);
    assert_eq!(again.skipped_files, 6);
    assert_eq!(again.diagnostics.discovered_files, 11);
    assert_eq!(again.diagnostics.captured_files, 2);
    assert_eq!(again.diagnostics.skipped_files_total, 9);
    assert_eq!(again.diagnostics.legacy_skipped_files, 6);
    assert_eq!(again.diagnostics.parsed_files, 0);
    assert_eq!(again.diagnostics.captured_l0_only_files, 1);
    assert_eq!(again.diagnostics.skip_by_reason.size, 3);
    assert_eq!(again.diagnostics.skip_by_reason.nul, 1);
    assert_eq!(again.diagnostics.skip_by_reason.encoding, 5);
    assert_eq!(again.to_json()["diagnostics"]["counts_consistent"], true);
    assert_eq!(again.to_json()["noop"], true);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current
    );
    let gens = fs::read_dir(idx.path().join("generations"))
        .unwrap()
        .count();
    assert_eq!(gens, 1, "no-op must not publish a new generation");
}

#[test]
fn index_diagnostics_distinguish_parse_outcomes_and_noop_scope() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "normal.c", "int normal(void) { return 0; }\n");
    write(root.path(), "empty.c", "/* comment only */\n");
    // Tree-sitter returns a recoverable ERROR tree for the missing brace;
    // extraction still runs, so this is degraded, not a whole-file failure.
    write(root.path(), "broken.c", "int broken(void) { return 0;\n");
    write(root.path(), "notes.txt", "l0 only marker\n");

    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let d = &report.diagnostics;
    assert_eq!(d.discovered_files, 4);
    assert_eq!(d.captured_files, 4);
    assert_eq!(d.skipped_files_total, 0);
    assert_eq!(d.captured_l0_only_files, 1);
    assert_eq!(d.captured_l1_files, 3);
    assert_eq!(d.parsed_files, 3);
    assert_eq!(d.parse_failed_files, 0);
    assert_eq!(d.parse_degraded_files, 1);
    assert_eq!(d.parse_zero_symbols_files, 1);
    assert_eq!(d.parse_with_symbols_files, 1);

    let json = report.to_json();
    let dj = &json["diagnostics"];
    assert_eq!(dj["captured_l0_only_files"], 1);
    assert_eq!(dj["captured_l1_files"], 3);
    assert_eq!(dj["parse_failed_files"], 0);
    assert_eq!(dj["parse_degraded_files"], 1);
    assert_eq!(dj["parse_zero_symbols_files"], 1);
    assert_eq!(dj["parse_with_symbols_files"], 1);
    assert_eq!(dj["counts_consistent"], true);
    assert_eq!(dj["parse_outcome"]["counts_consistent"], true);
    assert_eq!(dj["parse_outcome"]["total"], 3);
    assert_eq!(
        dj["parse_outcome"]["priority"],
        serde_json::json!([
            "parse_failed",
            "parse_degraded",
            "zero_symbols",
            "with_symbols"
        ])
    );
    assert_eq!(
        dj["parse_outcome"]["scope"],
        "non_noop_build_l1_facts_including_cache_reuse"
    );
    assert_eq!(
        dj["parse_outcome"]["denominator"],
        "parsed_files (L1 facts classified in this non-noop build, including facts-cache hits; 0 on no-op); captured_l1_files = captured_files - captured_l0_only_files"
    );
    assert!(dj["parse_outcome"]["notes"]["cache_reuse"]
        .as_str()
        .unwrap()
        .contains("facts-cache hits"));
    let parse_json = dj["parse_outcome"].to_string();
    for leaked in ["normal.c", "empty.c", "broken.c", "notes.txt"] {
        assert!(
            !parse_json.contains(leaked),
            "parse outcome diagnostics must not expose file paths: {parse_json}"
        );
    }

    // Change only an L0 file: the build is non-noop, all three L1 facts come
    // from the facts cache (hits=3/misses=0), yet parse outcome classification
    // still covers those L1 facts and must not be described as re-parsing.
    write(root.path(), "notes.txt", "l0 only marker changed\n");
    let l0_changed = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!l0_changed.noop);
    assert_eq!(l0_changed.facts.hits, 3);
    assert_eq!(l0_changed.facts.misses, 0);
    assert_eq!(l0_changed.diagnostics.captured_l1_files, 3);
    assert_eq!(l0_changed.diagnostics.parsed_files, 3);
    assert_eq!(l0_changed.diagnostics.parse_failed_files, 0);
    assert_eq!(l0_changed.diagnostics.parse_degraded_files, 1);
    assert_eq!(l0_changed.diagnostics.parse_zero_symbols_files, 1);
    assert_eq!(l0_changed.diagnostics.parse_with_symbols_files, 1);
    let changed_json = l0_changed.to_json();
    assert_eq!(changed_json["noop"], false);
    assert_eq!(
        changed_json["diagnostics"]["parse_outcome"]["scope"],
        "non_noop_build_l1_facts_including_cache_reuse"
    );
    assert!(
        changed_json["diagnostics"]["parse_outcome"]["notes"]["cache_reuse"]
            .as_str()
            .unwrap()
            .contains("facts-cache hits")
    );
    assert_eq!(changed_json["diagnostics"]["counts_consistent"], true);
    assert_eq!(
        changed_json["diagnostics"]["parse_outcome"]["counts_consistent"],
        true
    );

    // No-op runs no analysis: outcome counts are 0 while captured denominator
    // stays stable and consistency still reconciles captured files.
    let current = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let again = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(again.noop);
    assert_eq!(again.diagnostics.parsed_files, 0);
    assert_eq!(again.diagnostics.captured_l0_only_files, 1);
    assert_eq!(again.diagnostics.captured_l1_files, 3);
    assert_eq!(again.diagnostics.parse_failed_files, 0);
    assert_eq!(again.diagnostics.parse_degraded_files, 0);
    assert_eq!(again.diagnostics.parse_zero_symbols_files, 0);
    assert_eq!(again.diagnostics.parse_with_symbols_files, 0);
    let again_json = again.to_json();
    assert_eq!(again_json["noop"], true);
    assert_eq!(again_json["diagnostics"]["counts_consistent"], true);
    assert_eq!(
        again_json["diagnostics"]["parse_outcome"]["counts_consistent"],
        true
    );
    assert_eq!(again_json["diagnostics"]["parse_outcome"]["total"], 0);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current
    );
}
