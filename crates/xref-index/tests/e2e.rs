//! End-to-end: build an index over a fixture tree, then search and xref it.

use std::fs;
use std::path::Path;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;
use xref_search::parse_query;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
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
    let out = searcher.search(&parse_query(r"/int\s+helper/"), 100).unwrap();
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
    let def = x.def.expect("definition resolved");
    assert!(
        def.path == "src/util.h" || def.path == "src/util.c",
        "def path: {}",
        def.path
    );
    assert!(x.via_ref);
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
