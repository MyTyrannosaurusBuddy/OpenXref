//! Fixed-snapshot bounded symbol details and multi-location tests (#284).
//!
//! Real temporary Git repository + existing L1/SCIP importers produce C, C++,
//! Java and SCIP-origin evidence. Results are compared item-by-item against an
//! independent SQLite raw-row + pinned-content oracle.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use protobuf::EnumOrUnknown;
use protobuf::Message;
use rusqlite::{params, Connection, OptionalExtension};
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::{SearchReadBudget, SearchReadBudgetError, Searcher};
use xref_index::symbol_details::{
    SymbolDetails, SymbolDetailsLocation, SymbolDetailsOptions, SymbolDetailsPartialReason,
    SymbolDetailsQueryError, SymbolLocationsStatus, DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT,
    DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES, MAX_SYMBOL_DETAILS_LOCATION_LIMIT,
    MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES, MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
};

const ORIGIN_A: &str = "producer-a@1";
const ORIGIN_B: &str = "producer-b@1";
const HEADER_PATH: &str = "include/api.h";
const IMPL_PATH: &str = "src/api_impl.c";
const CPP_PATH: &str = "src/overload.cpp";
const UNICODE_PATH: &str = "src/中文 😀 空格.c";
const JAVA_PATH: &str = "src/App.java";
const RAW_API_FN: &str = "cxx . api/ api_fn#";
const RAW_DECLARED_ONLY: &str = "cxx . api/ declared_only#";
const RAW_CPP_PICK: &str = "cxx . overload/ pick#";
const RAW_EMOJI: &str = "cxx . unicode/ emoji_fn#";
const RAW_JAVA_APP: &str = "scip-java maven . . app/App#";
const RAW_JAVA_SUM1: &str = "scip-java maven . . app/App#sum(int).";
const RAW_JAVA_SUM2: &str = "scip-java maven . . app/App#sum(int,int).";
const RAW_EXTERNAL: &str = "cxx . external/ Missing#";
const COMMIT_SHA: &str = "4975811d77db2806b434f8c56dfbc6f908536614";

const HEADER_CONTENT: &str = "int api_fn(int x);\nint declared_only(int x);\n";
const IMPL_CONTENT: &str = "#include \"api.h\"\nint api_fn(int x) { return x + 1; }\nstatic int file_local(int y) { return y; }\n";
const CPP_CONTENT: &str = "int pick(int x) { return x; }\nint pick(double x) { return (int)x; }\n";
const UNICODE_CONTENT: &str =
    "/* 😀 */ int emoji_fn(void) { return 1; }\r\n// 中文 é\r\nstatic int crlf_local(void) { return 2; }\r\n";
const JAVA_CONTENT: &str =
    "class App {\n  int sum(int a, int b) { return a + b; }\n  int sum(int a) { return a; }\n}\n";

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.name", "Symbol Details Fixture"]);
    run_git(
        root,
        &["config", "user.email", "symbol-details@example.test"],
    );
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "core.safecrlf", "false"]);
    run_git(root, &["config", "core.precomposeunicode", "false"]);
    run_git(root, &["config", "core.ignorecase", "false"]);
    run_git(root, &["config", "core.quotepath", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
    run_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_fixture(root: &Path) -> String {
    write_bytes(root, HEADER_PATH, HEADER_CONTENT.as_bytes());
    write_bytes(root, IMPL_PATH, IMPL_CONTENT.as_bytes());
    write_bytes(root, CPP_PATH, CPP_CONTENT.as_bytes());
    write_bytes(root, UNICODE_PATH, UNICODE_CONTENT.as_bytes());
    write_bytes(root, JAVA_PATH, JAVA_CONTENT.as_bytes());
    run_git(root, &["add", "-A"]);
    let date = "1700020000 +0000";
    git_with_env(
        root,
        &["commit", "-q", "-m", "fixed #284 symbol details fixture"],
        &[
            ("GIT_AUTHOR_DATE", date),
            ("GIT_COMMITTER_DATE", date),
            ("GIT_AUTHOR_NAME", "Symbol Details Fixture"),
            ("GIT_AUTHOR_EMAIL", "symbol-details@example.test"),
            ("GIT_COMMITTER_NAME", "Symbol Details Fixture"),
            ("GIT_COMMITTER_EMAIL", "symbol-details@example.test"),
        ],
    );
    run_git(root, &["rev-parse", "HEAD"])
}

fn line_occurrence(
    content: &str,
    line: usize,
    needle: &str,
    symbol: &str,
    roles: i32,
) -> Occurrence {
    let line_text = content.split('\n').nth(line).expect("fixture line");
    let start = line_text.find(needle).expect("fixture needle");
    let end = start + needle.len();
    Occurrence {
        range: vec![line as i32, start as i32, line as i32, end as i32],
        symbol: symbol.into(),
        symbol_roles: roles,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum GraphVariant {
    A,
    B,
    ACleared,
}

fn scip_doc(path: &str, occurrences: Vec<Occurrence>) -> Document {
    Document {
        relative_path: path.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences,
        ..Default::default()
    }
}

fn scip_index_bytes(root: &Path, variant: GraphVariant) -> Vec<u8> {
    let cleared = matches!(variant, GraphVariant::ACleared);
    let mut documents = Vec::new();
    if !cleared {
        documents.push(scip_doc(
            HEADER_PATH,
            vec![
                // Declaration in the header; imported under A and B at the
                // same coordinates with the same raw symbol.
                line_occurrence(HEADER_CONTENT, 0, "api_fn", RAW_API_FN, 64),
                line_occurrence(HEADER_CONTENT, 1, "declared_only", RAW_DECLARED_ONLY, 64),
            ],
        ));
        let mut impl_doc = scip_doc(
            IMPL_PATH,
            vec![
                // Definition and declaration at the exact same span; both
                // roles are real raw rows (dedup key includes role).
                line_occurrence(IMPL_CONTENT, 1, "api_fn", RAW_API_FN, 1),
                line_occurrence(IMPL_CONTENT, 1, "api_fn", RAW_API_FN, 64),
                // Origin-scoped local symbol (same raw name in A and B).
                line_occurrence(IMPL_CONTENT, 2, "y", "local 0", 1),
            ],
        );
        impl_doc.symbols = vec![SymbolInformation {
            symbol: RAW_API_FN.into(),
            relationships: vec![Relationship {
                symbol: RAW_EXTERNAL.into(),
                is_reference: true,
                ..Default::default()
            }],
            ..Default::default()
        }];
        documents.push(impl_doc);
        documents.push(scip_doc(
            CPP_PATH,
            vec![line_occurrence(CPP_CONTENT, 0, "pick", RAW_CPP_PICK, 1)],
        ));
        documents.push(scip_doc(
            UNICODE_PATH,
            vec![
                // Position encoding is UTF-8 byte offset; the emoji before
                // the identifier makes byte columns differ from UTF-16.
                line_occurrence(UNICODE_CONTENT, 0, "emoji_fn", RAW_EMOJI, 1),
            ],
        ));
        documents.push(scip_doc(
            JAVA_PATH,
            vec![
                line_occurrence(JAVA_CONTENT, 0, "App", RAW_JAVA_APP, 1),
                line_occurrence(JAVA_CONTENT, 1, "sum", RAW_JAVA_SUM1, 1),
                line_occurrence(JAVA_CONTENT, 2, "sum", RAW_JAVA_SUM2, 1),
            ],
        ));
    } else {
        for path in [HEADER_PATH, IMPL_PATH, CPP_PATH, UNICODE_PATH, JAVA_PATH] {
            documents.push(scip_doc(path, Vec::new()));
        }
    }
    let external_symbols = if cleared {
        Vec::new()
    } else {
        vec![SymbolInformation {
            symbol: RAW_EXTERNAL.into(),
            ..Default::default()
        }]
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        external_symbols,
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn generation_db(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    commit: String,
    generation_ab: String,
    generation_current: String,
}

fn build_fixture(replace_a: bool) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_git_repo(&repo);
    let commit = commit_fixture(&repo);
    assert_eq!(commit, COMMIT_SHA, "fixed Git fixture commit SHA");
    assert_eq!(
        fs::read(repo.join(UNICODE_PATH)).unwrap(),
        UNICODE_CONTENT.as_bytes()
    );
    build_index(&IndexOptions::new(&repo, &index)).unwrap();

    let scip_a = tmp.path().join("a.scip");
    let scip_b = tmp.path().join("b.scip");
    fs::write(&scip_a, scip_index_bytes(&repo, GraphVariant::A)).unwrap();
    fs::write(&scip_b, scip_index_bytes(&repo, GraphVariant::B)).unwrap();
    let import = |path: &Path, origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: index.clone(),
            scip_path: path.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import(&scip_a, ORIGIN_A);
    let report_b = import(&scip_b, ORIGIN_B);
    let generation_ab = report_b.generation;
    let generation_current = if replace_a {
        let cleared = tmp.path().join("a-cleared.scip");
        fs::write(&cleared, scip_index_bytes(&repo, GraphVariant::ACleared)).unwrap();
        let report = import(&cleared, ORIGIN_A);
        assert_ne!(report.generation, generation_ab);
        report.generation
    } else {
        generation_ab.clone()
    };
    Fixture {
        _tmp: tmp,
        repo,
        index,
        commit,
        generation_ab,
        generation_current,
    }
}

#[derive(Debug, Clone)]
struct OracleFile {
    path: String,
    hash: String,
    size: u64,
    content_pack: String,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleSymbol {
    id: i64,
    scheme: String,
    key: String,
    raw_symbol: Option<String>,
    lang: String,
    name: String,
    kind: String,
    container: Option<String>,
    signature: Option<String>,
    params: Option<String>,
    scope: Option<String>,
    origin: String,
    confidence: String,
    is_local: bool,
    internal_linkage: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleLocation {
    location_id: i64,
    file_id: i64,
    path: String,
    role: String,
    origin: String,
    confidence: String,
    start_byte: u32,
    end_byte: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

fn oracle_safe_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || path.chars().any(char::is_control)
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
    {
        return false;
    }
    path.split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn oracle_boundary(bytes: &[u8], position: usize) -> bool {
    position <= bytes.len() && (position == bytes.len() || (bytes[position] & 0xC0) != 0x80)
}

fn oracle_line_col(bytes: &[u8], offset: usize) -> (u32, u32) {
    let mut line = 1u32;
    let mut line_start = 0usize;
    for (index, byte) in bytes.iter().enumerate().take(offset) {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    (line, (offset - line_start + 1) as u32)
}

fn load_oracle_files(index: &Path, gen: &str) -> HashMap<i64, OracleFile> {
    let gen_dir = index.join("generations").join(gen);
    let manifest: Value =
        serde_json::from_slice(&fs::read(gen_dir.join("manifest.json")).unwrap()).unwrap();
    let mut packs: HashMap<String, Vec<u8>> = HashMap::new();
    for pack in manifest["content"]["packs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let id = pack["id"].as_str().unwrap().to_string();
        let file = pack["file"].as_str().unwrap();
        let pack_gen = pack["generation"].as_str().unwrap_or(gen);
        let bytes = fs::read(index.join("generations").join(pack_gen).join(file)).unwrap();
        packs.insert(id, bytes);
    }
    let conn = Connection::open(gen_dir.join("index.sqlite")).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT id,path,hash,size,content_pack,content_offset,content_length
             FROM files ORDER BY id",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })
        .unwrap();
    let mut files = HashMap::new();
    for row in rows {
        let (id, path, hash, size, pack_id, offset, length) = row.unwrap();
        let pack = packs.get(&pack_id).unwrap();
        let start = offset as usize;
        let end = start + length as usize;
        files.insert(
            id,
            OracleFile {
                path,
                hash,
                size: u64::try_from(size).unwrap(),
                content_pack: pack_id,
                bytes: pack[start..end].to_vec(),
            },
        );
    }
    files
}

fn manifest_root(index: &Path, gen: &str) -> Option<PathBuf> {
    let manifest: Value = serde_json::from_slice(
        &fs::read(index.join("generations").join(gen).join("manifest.json")).unwrap(),
    )
    .unwrap();
    manifest["root"]
        .as_str()
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}

fn oracle_symbol(conn: &Connection, symbol_id: i64) -> Option<OracleSymbol> {
    conn.query_row(
        "SELECT id,scheme,key,raw_symbol,lang,name,kind,container,signature,params,scope,
                origin,confidence,is_local,internal_linkage
         FROM symbols WHERE id=?1",
        params![symbol_id],
        |row| {
            Ok(OracleSymbol {
                id: row.get(0)?,
                scheme: row.get(1)?,
                key: row.get(2)?,
                raw_symbol: row.get(3)?,
                lang: row.get(4)?,
                name: row.get(5)?,
                kind: row.get(6)?,
                container: row.get(7)?,
                signature: row.get(8)?,
                params: row.get(9)?,
                scope: row.get(10)?,
                origin: row.get(11)?,
                confidence: row.get(12)?,
                is_local: row.get::<_, i64>(13)? != 0,
                internal_linkage: row.get::<_, i64>(14)? != 0,
            })
        },
    )
    .optional()
    .unwrap()
}

fn oracle_locations(
    conn: &Connection,
    files: &HashMap<i64, OracleFile>,
    root: Option<&Path>,
    symbol_id: i64,
) -> Vec<OracleLocation> {
    let mut stmt = conn
        .prepare(
            "SELECT l.id,l.file_id,l.role,l.origin,l.confidence,
                    l.start_byte,l.end_byte,l.line,l.col,l.end_line,l.end_col,
                    f.path,f.hash,f.size,f.content_pack
             FROM symbol_locations l LEFT JOIN files f ON f.id=l.file_id
             WHERE l.symbol_id=?1 ORDER BY l.id ASC",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![symbol_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get::<_, Option<i64>>(13)?,
                row.get::<_, Option<String>>(14)?,
            ))
        })
        .unwrap();
    let mut out = Vec::new();
    for row in rows {
        let (
            location_id,
            file_id,
            role,
            origin,
            confidence,
            start_byte,
            end_byte,
            line,
            col,
            end_line,
            end_col,
            db_path,
            db_hash,
            db_size,
            db_pack,
        ) = row.unwrap();
        if role.is_empty() || role.contains('\0') || role.chars().any(char::is_control) {
            continue;
        }
        let (Some(db_path), Some(db_hash), Some(db_size), Some(db_pack)) =
            (db_path, db_hash, db_size, db_pack)
        else {
            continue;
        };
        if db_size < 0 {
            continue;
        }
        let (Ok(start_byte), Ok(end_byte), Ok(line), Ok(col), Ok(end_line), Ok(end_col)) = (
            u32::try_from(start_byte),
            u32::try_from(end_byte),
            u32::try_from(line),
            u32::try_from(col),
            u32::try_from(end_line),
            u32::try_from(end_col),
        ) else {
            continue;
        };
        if start_byte >= end_byte
            || line == 0
            || col == 0
            || end_line == 0
            || end_col == 0
            || end_line < line
            || (end_line == line && end_col <= col)
        {
            continue;
        }
        let Some(file) = files.get(&file_id) else {
            continue;
        };
        if file.path != db_path
            || file.hash != db_hash
            || file.size != db_size as u64
            || file.content_pack != db_pack
        {
            continue;
        }
        if !oracle_safe_path(&file.path) {
            continue;
        }
        if let Some(root) = root {
            if !root.join(&file.path).starts_with(root) {
                continue;
            }
        }
        let start = start_byte as usize;
        let end = end_byte as usize;
        if end > file.bytes.len()
            || !oracle_boundary(&file.bytes, start)
            || !oracle_boundary(&file.bytes, end)
        {
            continue;
        }
        if oracle_line_col(&file.bytes, start) != (line, col)
            || oracle_line_col(&file.bytes, end) != (end_line, end_col)
        {
            continue;
        }
        out.push(OracleLocation {
            location_id,
            file_id,
            path: file.path.clone(),
            role,
            origin,
            confidence,
            start_byte,
            end_byte,
            line,
            col,
            end_line,
            end_col,
        });
    }
    out
}

fn location_json(location: &SymbolDetailsLocation) -> Value {
    json!({
        "location_id": location.location_id,
        "file_id": location.file_id,
        "path": location.path,
        "role": location.role,
        "origin": location.origin,
        "confidence": location.confidence,
        "start_byte": location.start_byte,
        "end_byte": location.end_byte,
        "line": location.line,
        "col": location.col,
        "end_line": location.end_line,
        "end_col": location.end_col,
    })
}

fn projection_bytes(details: &SymbolDetails, locations: &[Value]) -> usize {
    let value = json!({
        "snapshot_id": details.snapshot_id,
        "symbol_id": details.symbol_id,
        "scheme": details.scheme,
        "key": details.key,
        "raw_symbol": details.raw_symbol,
        "lang": details.lang,
        "name": details.name,
        "kind": details.kind,
        "container": details.container,
        "signature": details.signature,
        "params": details.params,
        "scope": details.scope,
        "origin": details.origin,
        "confidence": details.confidence,
        "is_local": details.is_local,
        "internal_linkage": details.internal_linkage,
        "locations": locations,
    });
    serde_json::to_vec(&value).unwrap().len()
}

fn result_projection_bytes(details: &SymbolDetails) -> usize {
    let locations: Vec<Value> = details.locations.iter().map(location_json).collect();
    projection_bytes(details, &locations)
}

fn assert_details_invariants(details: &SymbolDetails) {
    assert_eq!(details.output_bytes, result_projection_bytes(details));
    assert!(details.output_bytes <= details.max_output_bytes);
    assert_eq!(details.work.output_bytes, details.output_bytes);
    assert_eq!(details.work.locations_returned, details.locations.len());
    assert!(details.locations.len() <= details.location_limit);
    assert!(details.work.location_rows_accessed <= details.location_limit);
    assert!(details.work.invalid_location_rows_skipped <= details.work.location_rows_accessed);
    assert!(details.work.candidate_rows_read >= details.work.location_rows_accessed);
    assert_eq!(details.work.symbol_rows_accessed, 1);
    let mut ids = std::collections::BTreeSet::new();
    for location in &details.locations {
        assert!(ids.insert(location.location_id));
        assert!(!location.path.is_empty());
        assert!(!location.role.is_empty());
        assert!(location.start_byte < location.end_byte);
        assert!(location.line > 0 && location.col > 0);
        assert!(location.end_line > 0 && location.end_col > 0);
    }
    let status_matches = match details.locations_status {
        SymbolLocationsStatus::Located => !details.locations.is_empty(),
        SymbolLocationsStatus::NoReadableLocation => {
            details.locations.is_empty() && details.work.location_rows_accessed > 0
        }
        SymbolLocationsStatus::NoStoredLocations => {
            details.locations.is_empty()
                && details.work.location_rows_accessed == 0
                && details.work.candidate_rows_read == 0
                && details.partial.is_none()
        }
    };
    assert!(status_matches, "{details:?}");
    if let Some(partial) = &details.partial {
        assert_eq!(
            partial.location_rows_accessed,
            details.work.location_rows_accessed
        );
        assert_eq!(
            partial.invalid_location_rows_skipped,
            details.work.invalid_location_rows_skipped
        );
        assert_eq!(partial.locations_returned, details.work.locations_returned);
        assert_eq!(
            partial.has_more_location_rows,
            details.work.has_more_location_rows
        );
    } else {
        assert_eq!(details.work.invalid_location_rows_skipped, 0);
        assert!(!details.work.has_more_location_rows);
    }
}

fn symbol_id_by_raw(conn: &Connection, origin: Option<&str>, raw: &str) -> i64 {
    match origin {
        Some(origin) => conn
            .query_row(
                "SELECT DISTINCT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
                 WHERE s.scheme='scip' AND s.raw_symbol=?1 AND l.origin=?2
                 ORDER BY s.id LIMIT 1",
                params![raw, origin],
                |row| row.get(0),
            )
            .unwrap(),
        None => conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
                params![raw],
                |row| row.get(0),
            )
            .unwrap(),
    }
}

fn assert_generation_oracle(searcher: &Searcher, index: &Path, gen: &str) -> usize {
    let conn = Connection::open(generation_db(index, gen)).unwrap();
    let files = load_oracle_files(index, gen);
    let root = manifest_root(index, gen);
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM symbols ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert!(!ids.is_empty());
    for id in &ids {
        let expected_symbol = oracle_symbol(&conn, *id).unwrap();
        let expected_locations = oracle_locations(&conn, &files, root.as_deref(), *id);
        assert!(expected_locations.len() <= DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT);
        let details = searcher
            .symbol_details(gen, *id, SymbolDetailsOptions::default())
            .unwrap();
        assert_eq!(details.snapshot_id, gen);
        assert_eq!(details.symbol_id, expected_symbol.id);
        assert_eq!(details.scheme, expected_symbol.scheme);
        assert_eq!(details.key, expected_symbol.key);
        assert_eq!(details.raw_symbol, expected_symbol.raw_symbol);
        assert_eq!(details.lang, expected_symbol.lang);
        assert_eq!(details.name, expected_symbol.name);
        assert_eq!(details.kind, expected_symbol.kind);
        assert_eq!(details.container, expected_symbol.container);
        assert_eq!(details.signature, expected_symbol.signature);
        assert_eq!(details.params, expected_symbol.params);
        assert_eq!(details.scope, expected_symbol.scope);
        assert_eq!(details.origin, expected_symbol.origin);
        assert_eq!(details.confidence, expected_symbol.confidence);
        assert_eq!(details.is_local, expected_symbol.is_local);
        assert_eq!(details.internal_linkage, expected_symbol.internal_linkage);
        let got_locations: Vec<OracleLocation> = details
            .locations
            .iter()
            .map(|location| OracleLocation {
                location_id: location.location_id,
                file_id: location.file_id,
                path: location.path.clone(),
                role: location.role.clone(),
                origin: location.origin.clone(),
                confidence: location.confidence.clone(),
                start_byte: location.start_byte,
                end_byte: location.end_byte,
                line: location.line,
                col: location.col,
                end_line: location.end_line,
                end_col: location.end_col,
            })
            .collect();
        assert_eq!(
            got_locations, expected_locations,
            "locations for symbol {id}"
        );
        if expected_locations.is_empty() {
            assert_eq!(
                details.locations_status,
                SymbolLocationsStatus::NoStoredLocations
            );
            assert_eq!(details.partial, None);
        } else {
            assert_eq!(details.locations_status, SymbolLocationsStatus::Located);
            assert_eq!(details.partial, None);
        }
        assert_eq!(details.work.location_rows_accessed, details.locations.len());
        assert_eq!(details.work.candidate_rows_read, details.locations.len());
        assert_eq!(details.work.invalid_location_rows_skipped, 0);
        let distinct_files: std::collections::BTreeSet<i64> = details
            .locations
            .iter()
            .map(|location| location.file_id)
            .collect();
        assert_eq!(details.work.line_indexes_built, distinct_files.len());
        let expected_scanned: usize = distinct_files
            .iter()
            .map(|fid| files[fid].bytes.len())
            .sum();
        assert_eq!(details.work.line_index_bytes_scanned, expected_scanned);
        assert_details_invariants(&details);
    }
    ids.len()
}

#[test]
fn symbol_details_two_origin_git_scip_oracle_metadata_locations_and_replace() {
    let fx = build_fixture(true);
    assert_eq!(fx.commit, COMMIT_SHA);
    // Fixed Git blob bytes oracle: pinned snapshot content must match the
    // exact committed blobs (including CRLF and Unicode/emoji path).
    for (path, expected) in [
        (HEADER_PATH, HEADER_CONTENT.as_bytes()),
        (IMPL_PATH, IMPL_CONTENT.as_bytes()),
        (CPP_PATH, CPP_CONTENT.as_bytes()),
        (UNICODE_PATH, UNICODE_CONTENT.as_bytes()),
        (JAVA_PATH, JAVA_CONTENT.as_bytes()),
    ] {
        let output = Command::new("git")
            .current_dir(&fx.repo)
            .args(["show", &format!("{}:{path}", fx.commit)])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git show blob {path}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected, "fixed Git blob bytes for {path}");
    }
    let old = Searcher::open_generation(&fx.repo, &fx.index, &fx.generation_ab).unwrap();
    let current = Searcher::open(&fx.repo, &fx.index).unwrap();
    assert_eq!(current.snapshot_id(), fx.generation_current);
    assert_ne!(fx.generation_ab, fx.generation_current);

    let old_count = assert_generation_oracle(&old, &fx.index, &fx.generation_ab);
    let current_count = assert_generation_oracle(&current, &fx.index, &fx.generation_current);
    assert!(old_count >= 15, "real C/C++/Java+SCIP symbols: {old_count}");
    assert!(current_count >= 12, "current symbols: {current_count}");

    let conn_old = Connection::open(generation_db(&fx.index, &fx.generation_ab)).unwrap();

    // L1 C declaration + definition merge into one symbol with both roles and
    // real persisted tree-sitter metadata; symbol origin is "tree-sitter"
    // while each location row origin is "l1" (row metadata != location origin).
    let l1_api_ids: Vec<i64> = conn_old
        .prepare(
            "SELECT id FROM symbols WHERE scheme='l1' AND lang='c' AND name='api_fn' ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert_eq!(l1_api_ids.len(), 1, "L1 declaration/definition merged");
    let l1_api = old
        .symbol_details(
            &fx.generation_ab,
            l1_api_ids[0],
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert_eq!(l1_api.origin, "tree-sitter");
    assert_eq!(l1_api.confidence, "heuristic");
    assert!(l1_api.raw_symbol.is_none());
    assert!(l1_api.signature.is_some());
    assert!(l1_api.params.as_deref().is_some_and(|p| p.contains("int")));
    assert!(l1_api.locations.iter().all(|l| l.origin == "l1"));
    assert!(l1_api
        .locations
        .iter()
        .any(|l| l.path == HEADER_PATH && l.role == "declaration"));
    assert!(l1_api
        .locations
        .iter()
        .any(|l| l.path == IMPL_PATH && l.role == "definition"));
    assert_details_invariants(&l1_api);

    // C static internal linkage and local-variable metadata are real L1 fields.
    let local_static_id: i64 = conn_old
        .query_row(
            "SELECT id FROM symbols WHERE scheme='l1' AND lang='c' AND name='file_local'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let local_static = old
        .symbol_details(
            &fx.generation_ab,
            local_static_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert!(local_static.internal_linkage);
    assert!(!local_static.is_local);
    assert_eq!(local_static.kind, "function");
    let local_y_id: i64 = conn_old
        .query_row(
            "SELECT id FROM symbols WHERE scheme='l1' AND lang='c' AND name='y' AND is_local=1 LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let local_y = old
        .symbol_details(
            &fx.generation_ab,
            local_y_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert!(local_y.is_local);
    assert!(!local_y.internal_linkage);

    // C++ overloads and Java overloads remain distinct exact-id identities;
    // metadata is read from each selected row and never merged by name.
    for (lang, name) in [("c++", "pick"), ("java", "sum")] {
        let ids: Vec<i64> = conn_old
            .prepare("SELECT id FROM symbols WHERE scheme='l1' AND lang=?1 AND name=?2 ORDER BY id")
            .unwrap()
            .query_map(params![lang, name], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        assert_eq!(ids.len(), 2, "{lang} overload identities");
        let one = old
            .symbol_details(&fx.generation_ab, ids[0], SymbolDetailsOptions::default())
            .unwrap();
        let two = old
            .symbol_details(&fx.generation_ab, ids[1], SymbolDetailsOptions::default())
            .unwrap();
        assert_eq!(one.name, name);
        assert_eq!(two.name, name);
        assert_eq!(one.scheme, "l1");
        assert_ne!(one.symbol_id, two.symbol_id);
        assert!(one.params.is_some() && two.params.is_some());
        assert_ne!(one.params, two.params, "{lang} overload params distinct");
        assert!(one.signature.is_some() && two.signature.is_some());
        assert_ne!(one.key, two.key);
        if lang == "java" {
            assert_eq!(one.container.as_deref(), Some("App"));
            assert_eq!(two.container.as_deref(), Some("App"));
        }
        assert_details_invariants(&one);
        assert_details_invariants(&two);
    }

    // SCIP api_fn: same global symbol row shared by two origins; six raw
    // location rows in ascending location_id order (declaration/definition
    // duplicates at identical spans across origins and roles are not folded).
    let api_a_id = symbol_id_by_raw(&conn_old, Some(ORIGIN_A), RAW_API_FN);
    let api_b_id = symbol_id_by_raw(&conn_old, Some(ORIGIN_B), RAW_API_FN);
    assert_eq!(api_a_id, api_b_id, "non-local SCIP symbol key is global");
    let scip_api = old
        .symbol_details(&fx.generation_ab, api_a_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(scip_api.scheme, "scip");
    assert_eq!(scip_api.raw_symbol.as_deref(), Some(RAW_API_FN));
    assert_eq!(scip_api.signature, None);
    assert_eq!(scip_api.params, None);
    assert_eq!(scip_api.scope, None);
    assert_eq!(scip_api.container, None);
    assert_eq!(scip_api.key, RAW_API_FN);
    assert_eq!(
        scip_api.locations.len(),
        6,
        "A+B declaration/definition rows"
    );
    assert!(scip_api
        .locations
        .windows(2)
        .all(|pair| pair[0].location_id < pair[1].location_id));
    assert_eq!(
        scip_api
            .locations
            .iter()
            .filter(|l| l.origin == ORIGIN_A)
            .count(),
        3
    );
    assert_eq!(
        scip_api
            .locations
            .iter()
            .filter(|l| l.origin == ORIGIN_B)
            .count(),
        3
    );
    assert_eq!(
        scip_api
            .locations
            .iter()
            .filter(|l| l.role == "definition")
            .count(),
        2
    );
    assert_eq!(
        scip_api
            .locations
            .iter()
            .filter(|l| l.role == "declaration")
            .count(),
        4
    );
    assert!(scip_api
        .locations
        .iter()
        .all(|l| l.confidence == "heuristic"));
    assert_details_invariants(&scip_api);

    // Same raw local name in A and B stays two origin-scoped symbol ids, each
    // with its own persisted origin metadata and one raw location row.
    let local_a_id = symbol_id_by_raw(&conn_old, Some(ORIGIN_A), "local 0");
    let local_b_id = symbol_id_by_raw(&conn_old, Some(ORIGIN_B), "local 0");
    assert_ne!(local_a_id, local_b_id);
    let local_a = old
        .symbol_details(
            &fx.generation_ab,
            local_a_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    let local_b = old
        .symbol_details(
            &fx.generation_ab,
            local_b_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert_eq!(local_a.name, "local 0");
    assert_eq!(local_b.name, "local 0");
    assert_eq!(local_a.origin, ORIGIN_A);
    assert_eq!(local_b.origin, ORIGIN_B);
    assert_eq!(local_a.locations.len(), 1);
    assert_eq!(local_b.locations.len(), 1);
    assert_eq!(local_a.locations[0].origin, ORIGIN_A);
    assert_eq!(local_b.locations[0].origin, ORIGIN_B);

    // Unicode + emoji + CRLF: raw byte offsets and raw 1-based byte columns
    // are checked against pinned bytes, not UTF-16 columns.
    let emoji_id = symbol_id_by_raw(&conn_old, None, RAW_EMOJI);
    let emoji = old
        .symbol_details(&fx.generation_ab, emoji_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(emoji.locations.len(), 2);
    let unicode_bytes = UNICODE_CONTENT.as_bytes();
    let needle = "emoji_fn";
    let start = UNICODE_CONTENT.find(needle).unwrap();
    let end = start + needle.len();
    let line_prefix = &UNICODE_CONTENT[..start];
    let byte_col = (UNICODE_CONTENT[..start].rsplit('\n').next().unwrap().len() + 1) as u32;
    let utf16_col = (UNICODE_CONTENT[..start]
        .rsplit('\n')
        .next()
        .unwrap()
        .encode_utf16()
        .count()
        + 1) as u32;
    assert_ne!(
        byte_col, utf16_col,
        "emoji makes byte col differ from UTF-16"
    );
    assert!(line_prefix.contains("😀"));
    for location in &emoji.locations {
        assert_eq!(location.path, UNICODE_PATH);
        assert_eq!(location.role, "definition");
        assert_eq!(location.start_byte as usize, start);
        assert_eq!(location.end_byte as usize, end);
        assert_eq!(&unicode_bytes[start..end], needle.as_bytes());
        assert_eq!((location.line, location.col), (1, byte_col));
        assert_eq!(
            (location.end_line, location.end_col),
            (1, byte_col + needle.len() as u32)
        );
    }
    assert_details_invariants(&emoji);

    // External placeholder: known handle, stored metadata, zero stored
    // locations; distinct from unknown handle.
    let external_id = symbol_id_by_raw(&conn_old, None, RAW_EXTERNAL);
    let external = old
        .symbol_details(
            &fx.generation_ab,
            external_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert_eq!(external.scheme, "scip");
    assert_eq!(external.kind, "external");
    assert_eq!(external.lang, "");
    assert_eq!(external.name, RAW_EXTERNAL);
    assert_eq!(external.raw_symbol.as_deref(), Some(RAW_EXTERNAL));
    assert_eq!(external.signature, None);
    assert_eq!(external.params, None);
    assert_eq!(external.scope, None);
    assert_eq!(external.container, None);
    assert!(external.locations.is_empty());
    assert_eq!(
        external.locations_status,
        SymbolLocationsStatus::NoStoredLocations
    );
    assert_eq!(external.partial, None);
    assert_eq!(external.work.location_rows_accessed, 0);
    assert_eq!(external.work.candidate_rows_read, 0);
    assert_eq!(external.work.line_indexes_built, 0);
    assert_eq!(external.work.line_index_bytes_scanned, 0);
    assert!(external.work.sqlite_vm_steps > 0);
    assert_details_invariants(&external);
    for unknown in [-1i64, 0, i64::MAX / 2] {
        match old.symbol_details(&fx.generation_ab, unknown, SymbolDetailsOptions::default()) {
            Err(SymbolDetailsQueryError::UnknownSymbol {
                snapshot_id,
                symbol_id,
            }) => {
                assert_eq!(snapshot_id, fx.generation_ab);
                assert_eq!(symbol_id, unknown);
            }
            other => panic!("expected UnknownSymbol for {unknown}, got {other:?}"),
        }
    }

    // Origin A replacement removes A SCIP rows in the new generation; B rows
    // and old pinned generation remain exact and unchanged.
    let cur_api = current
        .symbol_details(
            &fx.generation_current,
            api_a_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert_eq!(cur_api.locations.len(), 3);
    assert!(cur_api.locations.iter().all(|l| l.origin == ORIGIN_B));
    let old_api_after = old
        .symbol_details(&fx.generation_ab, api_a_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(old_api_after.locations, scip_api.locations);
    assert!(old_api_after.locations.iter().any(|l| l.origin == ORIGIN_A));

    // Wrong pins never fall back across generations or CURRENT.
    for (searcher, requested, loaded) in [
        (
            &current,
            fx.generation_ab.as_str(),
            fx.generation_current.as_str(),
        ),
        (
            &old,
            fx.generation_current.as_str(),
            fx.generation_ab.as_str(),
        ),
    ] {
        match searcher.symbol_details(requested, api_a_id, SymbolDetailsOptions::default()) {
            Err(SymbolDetailsQueryError::SnapshotMismatch {
                requested: got_requested,
                loaded: got_loaded,
            }) => {
                assert_eq!(got_requested, requested);
                assert_eq!(got_loaded, loaded);
            }
            other => panic!("expected SnapshotMismatch, got {other:?}"),
        }
    }

    // Live worktree edits never affect either fixed generation.
    fs::write(
        fx.repo.join(IMPL_PATH),
        "int dirty_live_edit(void) { return 99; }\r\n",
    )
    .unwrap();
    let old_after_dirty = old
        .symbol_details(&fx.generation_ab, api_a_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(old_after_dirty.locations, scip_api.locations);
    let cur_after_dirty = current
        .symbol_details(
            &fx.generation_current,
            api_a_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert_eq!(cur_after_dirty.locations, cur_api.locations);
}

#[derive(Debug, Clone, Copy)]
struct Span {
    start: u32,
    end: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

fn span_of(content: &str, needle: &str) -> Span {
    let start = content.find(needle).unwrap();
    let end = start + needle.len();
    let bytes = content.as_bytes();
    let (line, col) = oracle_line_col(bytes, start);
    let (end_line, end_col) = oracle_line_col(bytes, end);
    Span {
        start: start as u32,
        end: end as u32,
        line,
        col,
        end_line,
        end_col,
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_symbol_row(
    conn: &Connection,
    scheme: &str,
    key: &str,
    raw_symbol: Option<&str>,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
    signature: Option<&str>,
    params: Option<&str>,
    scope: Option<&str>,
    origin: &str,
    confidence: &str,
    is_local: bool,
    internal_linkage: bool,
) -> i64 {
    conn.execute(
        "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,signature,params,
                           scope,origin,confidence,is_local,internal_linkage)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            scheme,
            key,
            raw_symbol,
            lang,
            name,
            kind,
            container,
            signature,
            params,
            scope,
            origin,
            confidence,
            is_local as i32,
            internal_linkage as i32
        ],
    )
    .unwrap();
    conn.last_insert_rowid()
}

#[allow(clippy::too_many_arguments)]
fn insert_location_row(
    conn: &Connection,
    symbol_id: i64,
    file_id: i64,
    span: Span,
    role: &str,
    origin: &str,
    confidence: &str,
) -> i64 {
    conn.execute(
        "INSERT INTO symbol_locations(
            symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            symbol_id,
            file_id,
            span.start,
            span.end,
            span.line,
            span.col,
            span.end_line,
            span.end_col,
            role,
            origin,
            confidence
        ],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn file_id_by_path(conn: &Connection, path: &str) -> i64 {
    conn.query_row("SELECT id FROM files WHERE path=?1", params![path], |row| {
        row.get(0)
    })
    .unwrap()
}

fn metadata_only_bytes(details: &SymbolDetails) -> usize {
    projection_bytes(details, &[])
}

#[test]
fn symbol_details_budgets_partial_offsets_and_untruncated_raw_values() {
    let fx = build_fixture(false);
    let db = generation_db(&fx.index, &fx.generation_ab);
    let header_span = span_of(HEADER_CONTENT, "api_fn");
    let impl_span = span_of(IMPL_CONTENT, "api_fn");
    let cpp_span = span_of(CPP_CONTENT, "pick");
    let limit_target_id;
    let invalid_target_id;
    let all_bad_target_id;
    let malformed_target_id;
    let malformed_all_target_id;
    let malformed_first_id;
    let malformed_bad_id;
    let malformed_last_id;
    let malformed_all_bad1_id: i64;
    let malformed_all_bad2_id: i64;
    let utf8_target_id;
    let utf8_all_target_id;
    let utf8_first_id;
    let utf8_bad_id;
    let utf8_last_id;
    let utf8_metadata_symbol_id;
    let long_signature_id;
    let medium_signature_id;
    let long_role_id;
    {
        let conn = Connection::open(&db).unwrap();
        let header_file = file_id_by_path(&conn, HEADER_PATH);
        let impl_file = file_id_by_path(&conn, IMPL_PATH);
        let cpp_file = file_id_by_path(&conn, CPP_PATH);

        limit_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::limit_target",
            Some("fixture::limit_target"),
            "c",
            "limit_target",
            "function",
            Some("Limit"),
            Some("int limit_target(void)"),
            Some("(void)"),
            None,
            "fixture-row-origin",
            "exact",
            false,
            true,
        );
        // Five valid raw rows: duplicate coordinates across roles/origins and
        // a raw non-definition role that must not be renamed.
        insert_location_row(
            &conn,
            limit_target_id,
            header_file,
            header_span,
            "definition",
            "o1",
            "exact",
        );
        insert_location_row(
            &conn,
            limit_target_id,
            header_file,
            header_span,
            "declaration",
            "o1",
            "heuristic",
        );
        insert_location_row(
            &conn,
            limit_target_id,
            header_file,
            header_span,
            "definition",
            "o2",
            "exact",
        );
        insert_location_row(
            &conn,
            limit_target_id,
            impl_file,
            impl_span,
            "definition",
            "o2",
            "exact",
        );
        insert_location_row(
            &conn,
            limit_target_id,
            cpp_file,
            cpp_span,
            "reference",
            "o3",
            "heuristic",
        );

        invalid_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::invalid_target",
            None,
            "c",
            "invalid_target",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        insert_location_row(
            &conn,
            invalid_target_id,
            header_file,
            header_span,
            "definition",
            "o1",
            "exact",
        );
        // Bad cached coordinates on the same file: uses cached line index.
        insert_location_row(
            &conn,
            invalid_target_id,
            header_file,
            Span {
                line: 999,
                col: 1,
                end_line: 999,
                end_col: 4,
                ..header_span
            },
            "declaration",
            "o1",
            "exact",
        );
        // Wrong file id: no file row.
        conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        insert_location_row(
            &conn,
            invalid_target_id,
            999_999_999,
            header_span,
            "definition",
            "o1",
            "exact",
        );
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        insert_location_row(
            &conn,
            invalid_target_id,
            impl_file,
            impl_span,
            "reference",
            "o2",
            "heuristic",
        );

        all_bad_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::all_bad_target",
            None,
            "c",
            "all_bad_target",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        insert_location_row(
            &conn,
            all_bad_target_id,
            header_file,
            header_span,
            "",
            "o1",
            "exact",
        );
        insert_location_row(
            &conn,
            all_bad_target_id,
            header_file,
            Span {
                start: 0,
                end: (HEADER_CONTENT.len() as u32) + 50,
                ..header_span
            },
            "definition",
            "o1",
            "exact",
        );

        // Row-local SQLite column-type corruption (non-STRICT table): valid ->
        // malformed -> valid rows must keep neighbors and report invalid work.
        malformed_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::malformed_target",
            None,
            "c",
            "malformed_target",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        malformed_first_id = insert_location_row(
            &conn,
            malformed_target_id,
            header_file,
            header_span,
            "definition",
            "o1",
            "exact",
        );
        conn.execute(
            "INSERT INTO symbol_locations(
                symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                malformed_target_id,
                header_file,
                header_span.start,
                header_span.end,
                header_span.line,
                "not-an-integer",
                header_span.end_line,
                header_span.end_col,
                "declaration",
                "o1",
                "exact",
            ],
        )
        .unwrap();
        malformed_bad_id = conn.last_insert_rowid();
        malformed_last_id = insert_location_row(
            &conn,
            malformed_target_id,
            header_file,
            header_span,
            "definition",
            "o2",
            "exact",
        );
        malformed_all_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::malformed_all_target",
            None,
            "c",
            "malformed_all_target",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        for role in ["definition", "declaration"] {
            conn.execute(
                "INSERT INTO symbol_locations(
                    symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    malformed_all_target_id,
                    header_file,
                    header_span.start,
                    header_span.end,
                    header_span.line,
                    "not-an-integer",
                    header_span.end_line,
                    header_span.end_col,
                    role,
                    "o1",
                    "exact",
                ],
            )
            .unwrap();
        }
        malformed_all_bad1_id = conn
            .query_row(
                "SELECT MIN(id) FROM symbol_locations WHERE symbol_id=?1",
                params![malformed_all_target_id],
                |row| row.get(0),
            )
            .unwrap();
        malformed_all_bad2_id = conn
            .query_row(
                "SELECT MAX(id) FROM symbol_locations WHERE symbol_id=?1",
                params![malformed_all_target_id],
                |row| row.get(0),
            )
            .unwrap();

        // Row-local invalid UTF-8 TEXT (rusqlite Error::Utf8Error), distinct
        // from BLOB storage and numeric column-type mismatches.
        utf8_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::utf8_target",
            None,
            "c",
            "utf8_target",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        utf8_first_id = insert_location_row(
            &conn,
            utf8_target_id,
            header_file,
            header_span,
            "definition",
            "o1",
            "exact",
        );
        utf8_bad_id = insert_location_row(
            &conn,
            utf8_target_id,
            header_file,
            header_span,
            "declaration",
            "o1",
            "exact",
        );
        conn.execute(
            "UPDATE symbol_locations SET role=CAST(X'FF' AS TEXT) WHERE id=?1",
            params![utf8_bad_id],
        )
        .unwrap();
        let bad_role_type: String = conn
            .query_row(
                "SELECT typeof(role) FROM symbol_locations WHERE id=?1",
                params![utf8_bad_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bad_role_type, "text");
        utf8_last_id = insert_location_row(
            &conn,
            utf8_target_id,
            header_file,
            header_span,
            "definition",
            "o2",
            "exact",
        );
        utf8_all_target_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::utf8_all_target",
            None,
            "c",
            "utf8_all_target",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        for role in ["definition", "declaration"] {
            insert_location_row(
                &conn,
                utf8_all_target_id,
                header_file,
                header_span,
                role,
                "o1",
                "exact",
            );
        }
        conn.execute(
            "UPDATE symbol_locations SET role=CAST(X'FF' AS TEXT) WHERE symbol_id=?1",
            params![utf8_all_target_id],
        )
        .unwrap();
        utf8_metadata_symbol_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::utf8_metadata_symbol",
            None,
            "c",
            "utf8_metadata_symbol",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        conn.execute(
            "UPDATE symbols SET name=CAST(X'FF' AS TEXT) WHERE id=?1",
            params![utf8_metadata_symbol_id],
        )
        .unwrap();

        let huge_signature = "S".repeat(300_000);
        long_signature_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::long_signature",
            None,
            "c",
            "long_signature",
            "function",
            None,
            Some(&huge_signature),
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        let medium_signature = format!("M{}M", "x".repeat(5_000));
        medium_signature_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::medium_signature",
            None,
            "c",
            "medium_signature",
            "function",
            None,
            Some(&medium_signature),
            Some("(void)"),
            Some("0:"),
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        long_role_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::long_role",
            None,
            "c",
            "long_role",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        let long_role = format!("role-{}", "r".repeat(5_000));
        insert_location_row(
            &conn,
            long_role_id,
            header_file,
            header_span,
            &long_role,
            "o1",
            "exact",
        );
    }
    let pin = fx.generation_ab.clone();
    let searcher = Searcher::open_generation(&fx.repo, &fx.index, &pin).unwrap();

    // Defaults and option validation boundaries.
    let defaults = SymbolDetailsOptions::default();
    assert_eq!(
        defaults.location_limit,
        DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT
    );
    assert_eq!(defaults.location_limit, 20);
    assert_eq!(defaults.max_output_bytes, MAX_SYMBOL_DETAILS_OUTPUT_BYTES);
    assert_eq!(defaults.max_output_bytes, 256 * 1024);
    assert_eq!(
        defaults.max_source_read_bytes,
        DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES
    );
    assert_eq!(MAX_SYMBOL_DETAILS_LOCATION_LIMIT, 100);
    assert_eq!(MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES, 64 * 1024 * 1024);
    for value in [0usize, MAX_SYMBOL_DETAILS_LOCATION_LIMIT + 1] {
        match searcher.symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                location_limit: value,
                ..Default::default()
            },
        ) {
            Err(SymbolDetailsQueryError::InvalidLocationLimit { value: got, max }) => {
                assert_eq!(got, value);
                assert_eq!(max, MAX_SYMBOL_DETAILS_LOCATION_LIMIT);
            }
            other => panic!("expected InvalidLocationLimit for {value}, got {other:?}"),
        }
    }
    for value in [0usize, MAX_SYMBOL_DETAILS_OUTPUT_BYTES + 1] {
        match searcher.symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                max_output_bytes: value,
                ..Default::default()
            },
        ) {
            Err(SymbolDetailsQueryError::InvalidMaxOutputBytes { value: got, max }) => {
                assert_eq!(got, value);
                assert_eq!(max, MAX_SYMBOL_DETAILS_OUTPUT_BYTES);
            }
            other => panic!("expected InvalidMaxOutputBytes for {value}, got {other:?}"),
        }
    }
    for value in [0u64, MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES + 1] {
        match searcher.symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                max_source_read_bytes: value,
                ..Default::default()
            },
        ) {
            Err(SymbolDetailsQueryError::InvalidMaxSourceReadBytes { value: got, max }) => {
                assert_eq!(got, value);
                assert_eq!(max, MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES);
            }
            other => panic!("expected InvalidMaxSourceReadBytes for {value}, got {other:?}"),
        }
    }
    // Pin check precedes option validation and never falls back.
    match searcher.symbol_details(
        "wrong-pin",
        i64::MAX,
        SymbolDetailsOptions {
            location_limit: 0,
            max_output_bytes: 0,
            max_source_read_bytes: 0,
        },
    ) {
        Err(SymbolDetailsQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, "wrong-pin");
            assert_eq!(loaded, pin);
        }
        other => panic!("expected SnapshotMismatch, got {other:?}"),
    }

    // Full bounded list: duplicates at the same coordinates are not folded.
    let full = searcher
        .symbol_details(&pin, limit_target_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(full.locations.len(), 5);
    assert_eq!(full.locations_status, SymbolLocationsStatus::Located);
    assert_eq!(full.partial, None);
    assert_eq!(full.name, "limit_target");
    assert_eq!(full.container.as_deref(), Some("Limit"));
    assert_eq!(full.origin, "fixture-row-origin");
    assert_eq!(full.confidence, "exact");
    assert!(full.internal_linkage);
    assert_eq!(full.locations[0].start_byte, full.locations[1].start_byte);
    assert_eq!(full.locations[1].start_byte, full.locations[2].start_byte);
    assert_eq!(full.locations[0].role, "definition");
    assert_eq!(full.locations[1].role, "declaration");
    assert_eq!(full.locations[1].origin, "o1");
    assert_eq!(full.locations[2].origin, "o2");
    assert_eq!(full.locations[4].role, "reference");
    assert_detail_work_shape(&full);
    assert_details_invariants(&full);

    // Location budget exact K and K+1 lookahead.
    let exact_five = searcher
        .symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                location_limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(exact_five.partial, None);
    assert_eq!(exact_five.locations, full.locations);
    assert_eq!(exact_five.work.location_rows_accessed, 5);
    assert_eq!(exact_five.work.candidate_rows_read, 5);
    assert!(!exact_five.work.has_more_location_rows);
    let four = searcher
        .symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                location_limit: 4,
                ..Default::default()
            },
        )
        .unwrap();
    let partial = four.partial.expect("location limit partial");
    assert_eq!(partial.reason, SymbolDetailsPartialReason::LocationLimit);
    assert_eq!(four.locations, full.locations[..4]);
    assert_eq!(four.work.location_rows_accessed, 4);
    assert_eq!(four.work.candidate_rows_read, 5);
    assert!(four.work.has_more_location_rows);
    assert_eq!(partial.location_rows_accessed, 4);
    assert_eq!(partial.locations_returned, 4);
    assert!(partial.has_more_location_rows);
    assert_eq!(four.locations_status, SymbolLocationsStatus::Located);
    assert_details_invariants(&four);
    let one = searcher
        .symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                location_limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(one.locations, full.locations[..1]);
    assert_eq!(
        one.partial.unwrap().reason,
        SymbolDetailsPartialReason::LocationLimit
    );
    assert_eq!(one.work.location_rows_accessed, 1);
    assert_eq!(one.work.candidate_rows_read, 2);
    assert!(one.work.has_more_location_rows);

    // Invalid rows are counted, never silently treated as a complete empty
    // list; cheap rejects scan no file bytes.
    let invalid = searcher
        .symbol_details(&pin, invalid_target_id, SymbolDetailsOptions::default())
        .unwrap();
    let partial = invalid.partial.expect("invalid rows partial");
    assert_eq!(
        partial.reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert_eq!(invalid.locations.len(), 2);
    assert_eq!(invalid.work.location_rows_accessed, 4);
    assert_eq!(invalid.work.candidate_rows_read, 4);
    assert_eq!(invalid.work.invalid_location_rows_skipped, 2);
    assert!(!invalid.work.has_more_location_rows);
    assert_eq!(invalid.locations_status, SymbolLocationsStatus::Located);
    assert_eq!(invalid.work.line_indexes_built, 2);
    assert_eq!(
        invalid.work.line_index_bytes_scanned,
        HEADER_CONTENT.len() + IMPL_CONTENT.len()
    );
    assert_details_invariants(&invalid);
    let invalid_one = searcher
        .symbol_details(
            &pin,
            invalid_target_id,
            SymbolDetailsOptions {
                location_limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(invalid_one.locations, invalid.locations[..1]);
    assert_eq!(
        invalid_one.partial.unwrap().reason,
        SymbolDetailsPartialReason::LocationLimit
    );
    assert_eq!(invalid_one.work.location_rows_accessed, 1);
    assert_eq!(invalid_one.work.candidate_rows_read, 2);
    assert!(invalid_one.work.has_more_location_rows);

    let all_bad = searcher
        .symbol_details(&pin, all_bad_target_id, SymbolDetailsOptions::default())
        .unwrap();
    let partial = all_bad.partial.expect("all invalid partial");
    assert_eq!(
        partial.reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert!(all_bad.locations.is_empty());
    assert_eq!(
        all_bad.locations_status,
        SymbolLocationsStatus::NoReadableLocation
    );
    assert_eq!(all_bad.work.location_rows_accessed, 2);
    assert_eq!(all_bad.work.invalid_location_rows_skipped, 2);
    assert_eq!(all_bad.work.line_indexes_built, 0);
    assert_eq!(all_bad.work.line_index_bytes_scanned, 0);
    assert_details_invariants(&all_bad);

    // Row-local SQLite column-type decode corruption is skipped as invalid
    // evidence within the same raw-row K window; valid neighbors survive and
    // the shared line-index cache scans their common file once.
    assert!(malformed_first_id < malformed_bad_id && malformed_bad_id < malformed_last_id);
    let malformed = searcher
        .symbol_details(&pin, malformed_target_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(
        malformed
            .locations
            .iter()
            .map(|loc| loc.location_id)
            .collect::<Vec<_>>(),
        vec![malformed_first_id, malformed_last_id]
    );
    let partial = malformed.partial.expect("malformed row partial");
    assert_eq!(
        partial.reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert_eq!(malformed.locations_status, SymbolLocationsStatus::Located);
    assert_eq!(malformed.work.location_rows_accessed, 3);
    assert_eq!(malformed.work.candidate_rows_read, 3);
    assert_eq!(malformed.work.invalid_location_rows_skipped, 1);
    assert_eq!(malformed.work.locations_returned, 2);
    assert!(!malformed.work.has_more_location_rows);
    assert_eq!(malformed.work.line_indexes_built, 1);
    assert_eq!(
        malformed.work.line_index_bytes_scanned,
        HEADER_CONTENT.len()
    );
    assert_details_invariants(&malformed);

    // K boundary: raw row limit=2 stops after [valid, malformed] with LocationLimit
    // lookahead (the third raw row exists but is not read); K=3 scans all rows.
    let malformed_k2 = searcher
        .symbol_details(
            &pin,
            malformed_target_id,
            SymbolDetailsOptions {
                location_limit: 2,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        malformed_k2
            .locations
            .iter()
            .map(|loc| loc.location_id)
            .collect::<Vec<_>>(),
        vec![malformed_first_id]
    );
    let partial = malformed_k2.partial.expect("K boundary partial");
    assert_eq!(partial.reason, SymbolDetailsPartialReason::LocationLimit);
    assert_eq!(malformed_k2.work.location_rows_accessed, 2);
    assert_eq!(malformed_k2.work.candidate_rows_read, 3);
    assert_eq!(malformed_k2.work.invalid_location_rows_skipped, 1);
    assert!(malformed_k2.work.has_more_location_rows);
    assert_details_invariants(&malformed_k2);
    let malformed_k3 = searcher
        .symbol_details(
            &pin,
            malformed_target_id,
            SymbolDetailsOptions {
                location_limit: 3,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(malformed_k3.locations, malformed.locations);
    assert_eq!(malformed_k3.work.location_rows_accessed, 3);
    assert_eq!(malformed_k3.work.candidate_rows_read, 3);
    assert_eq!(malformed_k3.work.invalid_location_rows_skipped, 1);
    assert!(!malformed_k3.work.has_more_location_rows);
    assert_details_invariants(&malformed_k3);

    let malformed_all = searcher
        .symbol_details(
            &pin,
            malformed_all_target_id,
            SymbolDetailsOptions::default(),
        )
        .unwrap();
    assert!(malformed_all.locations.is_empty());
    assert_eq!(
        malformed_all.locations_status,
        SymbolLocationsStatus::NoReadableLocation
    );
    let partial = malformed_all.partial.expect("all malformed partial");
    assert_eq!(
        partial.reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert_eq!(malformed_all.work.location_rows_accessed, 2);
    assert_eq!(malformed_all.work.candidate_rows_read, 2);
    assert_eq!(malformed_all.work.invalid_location_rows_skipped, 2);
    assert_eq!(malformed_all.work.line_indexes_built, 0);
    assert_eq!(malformed_all.work.line_index_bytes_scanned, 0);
    assert!(malformed_all_bad1_id < malformed_all_bad2_id);
    assert_details_invariants(&malformed_all);

    // Invalid UTF-8 TEXT in a row-local column surfaces as rusqlite
    // Error::Utf8Error and must follow the same invalid-row K-window path.
    assert!(utf8_first_id < utf8_bad_id && utf8_bad_id < utf8_last_id);
    let utf8 = searcher
        .symbol_details(&pin, utf8_target_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(
        utf8.locations
            .iter()
            .map(|loc| loc.location_id)
            .collect::<Vec<_>>(),
        vec![utf8_first_id, utf8_last_id]
    );
    let partial = utf8.partial.expect("invalid utf8 row partial");
    assert_eq!(
        partial.reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert_eq!(utf8.locations_status, SymbolLocationsStatus::Located);
    assert_eq!(utf8.work.location_rows_accessed, 3);
    assert_eq!(utf8.work.candidate_rows_read, 3);
    assert_eq!(utf8.work.invalid_location_rows_skipped, 1);
    assert_eq!(utf8.work.locations_returned, 2);
    assert!(!utf8.work.has_more_location_rows);
    assert_eq!(utf8.work.line_indexes_built, 1);
    assert_eq!(utf8.work.line_index_bytes_scanned, HEADER_CONTENT.len());
    assert_details_invariants(&utf8);
    let utf8_k2 = searcher
        .symbol_details(
            &pin,
            utf8_target_id,
            SymbolDetailsOptions {
                location_limit: 2,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        utf8_k2
            .locations
            .iter()
            .map(|loc| loc.location_id)
            .collect::<Vec<_>>(),
        vec![utf8_first_id]
    );
    assert_eq!(
        utf8_k2.partial.unwrap().reason,
        SymbolDetailsPartialReason::LocationLimit
    );
    assert_eq!(utf8_k2.work.location_rows_accessed, 2);
    assert_eq!(utf8_k2.work.candidate_rows_read, 3);
    assert_eq!(utf8_k2.work.invalid_location_rows_skipped, 1);
    assert!(utf8_k2.work.has_more_location_rows);
    assert_details_invariants(&utf8_k2);
    let utf8_k3 = searcher
        .symbol_details(
            &pin,
            utf8_target_id,
            SymbolDetailsOptions {
                location_limit: 3,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(utf8_k3.locations, utf8.locations);
    assert_eq!(utf8_k3.work.location_rows_accessed, 3);
    assert_eq!(utf8_k3.work.candidate_rows_read, 3);
    assert_eq!(utf8_k3.work.invalid_location_rows_skipped, 1);
    assert!(!utf8_k3.work.has_more_location_rows);
    assert_details_invariants(&utf8_k3);
    let utf8_all = searcher
        .symbol_details(&pin, utf8_all_target_id, SymbolDetailsOptions::default())
        .unwrap();
    assert!(utf8_all.locations.is_empty());
    assert_eq!(
        utf8_all.locations_status,
        SymbolLocationsStatus::NoReadableLocation
    );
    assert_eq!(
        utf8_all.partial.unwrap().reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert_eq!(utf8_all.work.location_rows_accessed, 2);
    assert_eq!(utf8_all.work.invalid_location_rows_skipped, 2);
    assert_eq!(utf8_all.work.line_indexes_built, 0);
    assert_details_invariants(&utf8_all);
    // Symbol metadata UTF-8 failure remains a global typed Storage error.
    match searcher.symbol_details(
        &pin,
        utf8_metadata_symbol_id,
        SymbolDetailsOptions::default(),
    ) {
        Err(SymbolDetailsQueryError::Storage { .. }) => {}
        other => panic!("expected metadata Storage error, got {other:?}"),
    }

    // Compact output bytes exact boundary, one byte under, metadata-only
    // boundary and below-minimum typed error.
    let full_bytes = full.output_bytes;
    let exact_bytes = searcher
        .symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                max_output_bytes: full_bytes,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(exact_bytes.partial, None);
    assert_eq!(exact_bytes.locations, full.locations);
    assert_eq!(exact_bytes.output_bytes, full_bytes);
    let one_byte_under = searcher
        .symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                max_output_bytes: full_bytes - 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        one_byte_under.partial.unwrap().reason,
        SymbolDetailsPartialReason::OutputByteBudget
    );
    assert_eq!(one_byte_under.locations, full.locations[..4]);
    assert!(one_byte_under.output_bytes <= one_byte_under.max_output_bytes);
    assert_eq!(
        one_byte_under.output_bytes,
        result_projection_bytes(&one_byte_under)
    );
    assert_details_invariants(&one_byte_under);

    let metadata_bytes = metadata_only_bytes(&full);
    let metadata_boundary = searcher
        .symbol_details(
            &pin,
            limit_target_id,
            SymbolDetailsOptions {
                max_output_bytes: metadata_bytes,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        metadata_boundary.partial.unwrap().reason,
        SymbolDetailsPartialReason::OutputByteBudget
    );
    assert!(metadata_boundary.locations.is_empty());
    assert_eq!(metadata_boundary.output_bytes, metadata_bytes);
    assert_eq!(
        metadata_boundary.locations_status,
        SymbolLocationsStatus::NoReadableLocation
    );
    assert_eq!(metadata_boundary.work.location_rows_accessed, 1);
    assert_eq!(metadata_boundary.work.invalid_location_rows_skipped, 0);
    assert_details_invariants(&metadata_boundary);
    match searcher.symbol_details(
        &pin,
        limit_target_id,
        SymbolDetailsOptions {
            max_output_bytes: metadata_bytes - 1,
            ..Default::default()
        },
    ) {
        Err(SymbolDetailsQueryError::OutputByteBudgetTooSmall {
            required_bytes,
            limit,
        }) => {
            assert_eq!(required_bytes, metadata_bytes);
            assert_eq!(limit, metadata_bytes - 1);
        }
        other => panic!("expected OutputByteBudgetTooSmall, got {other:?}"),
    }

    // Synthetic long raw signature: never truncated; too-large metadata is a
    // typed budget error and a fitting budget returns the exact full string.
    match searcher.symbol_details(&pin, long_signature_id, SymbolDetailsOptions::default()) {
        Err(SymbolDetailsQueryError::OutputByteBudgetTooSmall {
            required_bytes,
            limit,
        }) => {
            assert!(required_bytes > 300_000);
            assert_eq!(limit, MAX_SYMBOL_DETAILS_OUTPUT_BYTES);
        }
        other => panic!("expected OutputByteBudgetTooSmall for long signature, got {other:?}"),
    }
    let medium = searcher
        .symbol_details(&pin, medium_signature_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(medium.signature.as_deref().map(str::len), Some(5_002));
    assert!(medium.signature.as_deref().unwrap().starts_with("Mxxx"));
    assert_eq!(
        medium.locations_status,
        SymbolLocationsStatus::NoStoredLocations
    );
    let medium_bytes = medium.output_bytes;
    match searcher.symbol_details(
        &pin,
        medium_signature_id,
        SymbolDetailsOptions {
            max_output_bytes: medium_bytes - 1,
            ..Default::default()
        },
    ) {
        Err(SymbolDetailsQueryError::OutputByteBudgetTooSmall {
            required_bytes,
            limit,
        }) => {
            assert_eq!(required_bytes, medium_bytes);
            assert_eq!(limit, medium_bytes - 1);
        }
        other => panic!("expected exact medium signature budget error, got {other:?}"),
    }
    let medium_exact = searcher
        .symbol_details(
            &pin,
            medium_signature_id,
            SymbolDetailsOptions {
                max_output_bytes: medium_bytes,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(medium_exact.signature, medium.signature);
    assert_eq!(medium_exact.output_bytes, medium_bytes);

    // Synthetic long raw location role: the single raw location value cannot
    // fit a metadata-only-plus-small budget; it is omitted whole (partial),
    // never truncated, and returned intact when it fits.
    let long_role = searcher
        .symbol_details(&pin, long_role_id, SymbolDetailsOptions::default())
        .unwrap();
    assert_eq!(long_role.locations.len(), 1);
    assert_eq!(long_role.locations[0].role.len(), 5_005);
    assert!(long_role.locations[0].role.ends_with("rrrr"));
    let long_meta = metadata_only_bytes(&long_role);
    let long_partial = searcher
        .symbol_details(
            &pin,
            long_role_id,
            SymbolDetailsOptions {
                max_output_bytes: long_meta + 100,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        long_partial.partial.unwrap().reason,
        SymbolDetailsPartialReason::OutputByteBudget
    );
    assert!(long_partial.locations.is_empty());
    assert_eq!(long_partial.output_bytes, long_meta);
    assert_details_invariants(&long_partial);
}

fn assert_detail_work_shape(details: &SymbolDetails) {
    assert_eq!(details.work.symbol_rows_accessed, 1);
    assert_eq!(details.work.locations_returned, details.locations.len());
    assert_eq!(details.work.output_bytes, details.output_bytes);
    assert_eq!(
        details.work.algorithm,
        "sqlite_symbol_details_locations_index"
    );
    assert_eq!(details.max_output_bytes, MAX_SYMBOL_DETAILS_OUTPUT_BYTES);
}

#[derive(Default)]
struct SpyBudget {
    before: Vec<u64>,
    after: Vec<u64>,
    deadline_checks: usize,
    reject_before: Option<usize>,
    reject_after: Option<usize>,
    reject_deadline_at: Option<usize>,
}

impl SearchReadBudget for SpyBudget {
    fn before_content_read(&mut self, content_length: u64) -> Result<(), SearchReadBudgetError> {
        let index = self.before.len();
        self.before.push(content_length);
        if self.reject_before == Some(index) {
            Err(SearchReadBudgetError::WorkLimit {
                used: self.after.iter().sum(),
            })
        } else {
            Ok(())
        }
    }

    fn after_content_read(&mut self, actual_bytes: u64) -> Result<(), SearchReadBudgetError> {
        let index = self.after.len();
        self.after.push(actual_bytes);
        if self.reject_after == Some(index) {
            Err(SearchReadBudgetError::DeadlineExceeded)
        } else {
            Ok(())
        }
    }

    fn check_budget_deadline(&mut self) -> Result<(), SearchReadBudgetError> {
        self.deadline_checks += 1;
        if self.reject_deadline_at == Some(self.deadline_checks) {
            Err(SearchReadBudgetError::DeadlineExceeded)
        } else {
            Ok(())
        }
    }
}

#[test]
fn symbol_details_read_budget_line_index_cache_cross_file_charge_and_deadlines() {
    let fx = build_fixture(false);
    let db = generation_db(&fx.index, &fx.generation_ab);
    let cheap_id;
    {
        let conn = Connection::open(&db).unwrap();
        let header_file = file_id_by_path(&conn, HEADER_PATH);
        let impl_file = file_id_by_path(&conn, IMPL_PATH);
        let header_span = span_of(HEADER_CONTENT, "api_fn");
        let impl_span = span_of(IMPL_CONTENT, "api_fn");
        cheap_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::cheap_invalid",
            None,
            "c",
            "cheap_invalid",
            "function",
            None,
            None,
            None,
            None,
            "fixture-row-origin",
            "heuristic",
            false,
            false,
        );
        insert_location_row(&conn, cheap_id, header_file, header_span, "", "o1", "exact");
        insert_location_row(
            &conn,
            cheap_id,
            header_file,
            Span {
                start: 0,
                end: (HEADER_CONTENT.len() as u32) + 10,
                ..header_span
            },
            "definition",
            "o1",
            "exact",
        );
        insert_location_row(
            &conn,
            cheap_id,
            impl_file,
            impl_span,
            "definition",
            "o1",
            "exact",
        );
    }
    let pin = fx.generation_ab.clone();
    let searcher = Searcher::open_generation(&fx.repo, &fx.index, &pin).unwrap();
    let header_len = HEADER_CONTENT.len() as u64;
    let impl_len = IMPL_CONTENT.len() as u64;
    let conn = Connection::open(&db).unwrap();
    let api_id = symbol_id_by_raw(&conn, None, RAW_API_FN);
    drop(conn);

    // Same-file cache reuse and cross-file actual-byte charging: api_fn has
    // six rows across exactly two files/origins/roles.
    let mut spy = SpyBudget::default();
    let full = searcher
        .symbol_details_with_budget(
            &pin,
            api_id,
            SymbolDetailsOptions::default(),
            Some(&mut spy),
        )
        .unwrap();
    assert_eq!(full.locations.len(), 6);
    assert_eq!(full.partial, None);
    assert_eq!(full.work.line_indexes_built, 2);
    assert_eq!(
        full.work.line_index_bytes_scanned as u64,
        header_len + impl_len
    );
    assert_eq!(spy.before, vec![header_len, impl_len]);
    assert_eq!(spy.after, vec![header_len, impl_len]);
    assert!(spy.deadline_checks >= 3, "{}", spy.deadline_checks);
    assert_details_invariants(&full);

    // Internal source-budget exact boundary: header only fits, second file
    // is rejected before scanning and before the external hook admits it.
    let only_header = searcher
        .symbol_details(
            &pin,
            api_id,
            SymbolDetailsOptions {
                max_source_read_bytes: header_len,
                ..Default::default()
            },
        )
        .unwrap();
    let partial = only_header.partial.expect("source budget partial");
    assert_eq!(partial.reason, SymbolDetailsPartialReason::SourceReadBudget);
    assert_eq!(only_header.locations.len(), 1);
    assert_eq!(only_header.locations[0].path, HEADER_PATH);
    assert_eq!(only_header.work.location_rows_accessed, 2);
    assert_eq!(only_header.work.candidate_rows_read, 2);
    assert_eq!(only_header.work.invalid_location_rows_skipped, 0);
    assert_eq!(only_header.work.line_indexes_built, 1);
    assert_eq!(only_header.work.line_index_bytes_scanned as u64, header_len);
    assert!(!only_header.work.has_more_location_rows);
    assert_eq!(only_header.locations_status, SymbolLocationsStatus::Located);
    assert_details_invariants(&only_header);
    let mut spy = SpyBudget::default();
    let hook_with_internal_limit = searcher
        .symbol_details_with_budget(
            &pin,
            api_id,
            SymbolDetailsOptions {
                max_source_read_bytes: header_len + impl_len - 1,
                ..Default::default()
            },
            Some(&mut spy),
        )
        .unwrap();
    assert_eq!(
        hook_with_internal_limit.partial.unwrap().reason,
        SymbolDetailsPartialReason::SourceReadBudget
    );
    assert_eq!(spy.before, vec![header_len]);
    assert_eq!(spy.after, vec![header_len]);
    let exact_source = searcher
        .symbol_details(
            &pin,
            api_id,
            SymbolDetailsOptions {
                max_source_read_bytes: header_len + impl_len,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(exact_source.partial, None);
    assert_eq!(exact_source.locations, full.locations);
    assert_eq!(exact_source.work.line_indexes_built, 2);
    assert_eq!(
        exact_source.work.line_index_bytes_scanned as u64,
        header_len + impl_len
    );

    // External hook before/after/deadline semantics mirror #104; internal
    // budget rejection never calls the hook.
    let mut spy = SpyBudget {
        reject_before: Some(0),
        ..Default::default()
    };
    let err = searcher
        .symbol_details_with_budget(
            &pin,
            api_id,
            SymbolDetailsOptions::default(),
            Some(&mut spy),
        )
        .unwrap_err();
    assert_eq!(
        err,
        SymbolDetailsQueryError::Budget(SearchReadBudgetError::WorkLimit { used: 0 })
    );
    assert_eq!(spy.before, vec![header_len]);
    assert!(spy.after.is_empty());

    let mut spy = SpyBudget {
        reject_after: Some(0),
        ..Default::default()
    };
    let err = searcher
        .symbol_details_with_budget(
            &pin,
            api_id,
            SymbolDetailsOptions::default(),
            Some(&mut spy),
        )
        .unwrap_err();
    assert_eq!(
        err,
        SymbolDetailsQueryError::Budget(SearchReadBudgetError::DeadlineExceeded)
    );
    assert_eq!(spy.before, vec![header_len]);
    assert_eq!(spy.after, vec![header_len]);

    let mut spy = SpyBudget {
        reject_deadline_at: Some(3),
        ..Default::default()
    };
    let err = searcher
        .symbol_details_with_budget(
            &pin,
            api_id,
            SymbolDetailsOptions::default(),
            Some(&mut spy),
        )
        .unwrap_err();
    assert_eq!(
        err,
        SymbolDetailsQueryError::Budget(SearchReadBudgetError::DeadlineExceeded)
    );
    assert_eq!(spy.deadline_checks, 3);
    assert_eq!(spy.before, vec![header_len]);
    assert_eq!(spy.after, vec![header_len]);

    // Unknown handle performs no content read or charge.
    let mut spy = SpyBudget::default();
    match searcher.symbol_details_with_budget(
        &pin,
        i64::MAX / 2,
        SymbolDetailsOptions::default(),
        Some(&mut spy),
    ) {
        Err(SymbolDetailsQueryError::UnknownSymbol { symbol_id, .. }) => {
            assert_eq!(symbol_id, i64::MAX / 2);
        }
        other => panic!("expected UnknownSymbol, got {other:?}"),
    }
    assert!(spy.before.is_empty() && spy.after.is_empty());

    // Cheaply rejected invalid rows never scan/charge; only the valid row's
    // file builds a line index.
    let mut spy = SpyBudget::default();
    let cheap = searcher
        .symbol_details_with_budget(
            &pin,
            cheap_id,
            SymbolDetailsOptions::default(),
            Some(&mut spy),
        )
        .unwrap();
    assert_eq!(cheap.locations.len(), 1);
    assert_eq!(cheap.locations[0].path, IMPL_PATH);
    assert_eq!(cheap.work.location_rows_accessed, 3);
    assert_eq!(cheap.work.invalid_location_rows_skipped, 2);
    assert_eq!(cheap.work.line_indexes_built, 1);
    assert_eq!(cheap.work.line_index_bytes_scanned as u64, impl_len);
    assert_eq!(spy.before, vec![impl_len]);
    assert_eq!(spy.after, vec![impl_len]);
    assert_eq!(
        cheap.partial.unwrap().reason,
        SymbolDetailsPartialReason::InvalidLocationRows
    );
    assert_details_invariants(&cheap);
}

#[test]
fn symbol_details_ten_k_to_hundred_k_unrelated_symbols_and_locations_stay_bounded() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let content = "int seed_symbol(void) { return 0; }\n";
    fs::write(root.path().join("seed.c"), content).unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db = generation_db(idx.path(), &gen);
    let target_id = {
        let conn = Connection::open(&db).unwrap();
        conn.query_row(
            "SELECT id FROM symbols WHERE scheme='l1' AND name='seed_symbol'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let file_id: i64 = {
        let conn = Connection::open(&db).unwrap();
        conn.query_row("SELECT id FROM files WHERE path='seed.c'", [], |row| {
            row.get(0)
        })
        .unwrap()
    };
    let measure = |label: &str| {
        let searcher = Searcher::open_generation(Path::new(""), idx.path(), &gen).unwrap();
        let details = searcher
            .symbol_details(&gen, target_id, SymbolDetailsOptions::default())
            .unwrap();
        assert_eq!(details.name, "seed_symbol");
        assert_eq!(details.locations.len(), 1);
        assert_eq!(details.partial, None);
        assert_eq!(details.work.location_rows_accessed, 1);
        assert_eq!(details.work.candidate_rows_read, 1);
        assert_eq!(details.work.invalid_location_rows_skipped, 0);
        assert_eq!(details.work.line_indexes_built, 1);
        assert_eq!(details.work.line_index_bytes_scanned, content.len());
        assert_eq!(details.locations[0].path, "seed.c");
        assert_eq!(details.locations[0].origin, "l1");
        assert_eq!(details.locations[0].confidence, "heuristic");
        assert_detail_work_shape(&details);
        assert_details_invariants(&details);
        assert!(details.work.sqlite_vm_steps > 0);
        eprintln!(
            "[symbol-details-scale] {label} vm_steps={} rows_read={} line_indexes={} bytes_scanned={}",
            details.work.sqlite_vm_steps,
            details.work.candidate_rows_read,
            details.work.line_indexes_built,
            details.work.line_index_bytes_scanned
        );
        details.work
    };

    let insert_many = |start: usize, count: usize| {
        let conn = Connection::open(&db).unwrap();
        {
            let tx = conn.unchecked_transaction().unwrap();
            {
                let mut sym = tx
                    .prepare(
                        "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,
                            signature,params,scope,origin,confidence,is_local,internal_linkage)
                         VALUES('l1',?1,NULL,'c',?2,'function',NULL,NULL,NULL,'',
                                'tree-sitter','heuristic',0,0)",
                    )
                    .unwrap();
                let mut loc = tx
                    .prepare(
                        "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,
                            line,col,end_line,end_col,role,origin,confidence)
                         VALUES(?1,?2,0,3,1,1,1,4,'declaration','l1','heuristic')",
                    )
                    .unwrap();
                for index in start..start + count {
                    let key = format!("unrelated::{index:06}");
                    let name = format!("unrelated_{index:06}");
                    sym.execute(params![key, name]).unwrap();
                    let id = tx.last_insert_rowid();
                    loc.execute(params![id, file_id]).unwrap();
                }
            }
            tx.commit().unwrap();
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
    };

    insert_many(0, 10_000);
    let small = measure("10k");
    insert_many(10_000, 90_000);
    let large = measure("100k");
    assert_eq!(large.candidate_rows_read, small.candidate_rows_read);
    assert_eq!(large.location_rows_accessed, small.location_rows_accessed);
    assert_eq!(large.line_indexes_built, small.line_indexes_built);
    assert_eq!(
        large.line_index_bytes_scanned,
        small.line_index_bytes_scanned
    );
    assert!(
        large.sqlite_vm_steps <= small.sqlite_vm_steps + 100,
        "10k->100k unrelated symbols/locations must not grow VM steps: {} -> {}",
        small.sqlite_vm_steps,
        large.sqlite_vm_steps
    );
    assert!(
        large.sqlite_vm_steps < 2_000,
        "bounded VM steps: {}",
        large.sqlite_vm_steps
    );
    // Exact target location row count did not change in the bounded query.
    assert_eq!(large.locations_returned, 1);
}
