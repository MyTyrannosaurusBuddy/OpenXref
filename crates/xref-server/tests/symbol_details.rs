//! HTTP contract tests for default `GET /api/v1/symbols/details` (#286).
//!
//! Real temporary Git + L1/SCIP two-origin fixtures, fixed A/B generations and
//! a dirty working tree, raw SQLite/content-pack/Git-blob independent oracle,
//! strict query/HEAD/budget/admission checks and real loopback TCP JSON.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use protobuf::EnumOrUnknown;
use protobuf::Message;
use rusqlite::{params, Connection, OptionalExtension};
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::SearcherPool;
use xref_index::symbol_details::{
    DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT, MAX_SYMBOL_DETAILS_LOCATION_LIMIT,
    MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
};

const ORIGIN_A: &str = "producer-a@1";
const ORIGIN_B: &str = "producer-b@1";
const HEADER_PATH: &str = "include/api.h";
const IMPL_PATH: &str = "src/api_impl.c";
const CPP_PATH: &str = "src/overload.cpp";
const UNICODE_PATH: &str = "src/中文 😀 空格.c";
const JAVA_PATH: &str = "src/App.java";
const EXTRA_PATH: &str = "src/extra.txt";
const RAW_API_FN: &str = "cxx . api/ api_fn#";
const RAW_DECLARED_ONLY: &str = "cxx . api/ declared_only#";
const RAW_CPP_PICK: &str = "cxx . overload/ pick#";
const RAW_EMOJI: &str = "cxx . unicode/ emoji_fn#";
const RAW_JAVA_APP: &str = "scip-java maven . . app/App#";
const RAW_JAVA_SUM1: &str = "scip-java maven . . app/App#sum(int).";
const RAW_JAVA_SUM2: &str = "scip-java maven . . app/App#sum(int,int).";
const RAW_EXTERNAL: &str = "cxx . external/ Missing#";
const COMMIT_A_SHA: &str = "f6fef6912b21729f6dd0eef1e84066bfbd2e7c9f";
const COMMIT_B_SHA: &str = "a1a873174c3b96e3cf8b9ac68e19f35183d4e3e1";

const HEADER_CONTENT: &str = "int api_fn(int x);\nint declared_only(int x);\n";
const IMPL_CONTENT: &str = "#include \"api.h\"\nint api_fn(int x) { return x + 1; }\nstatic int file_local(int y) { return y; }\n";
const CPP_CONTENT: &str = "int pick(int x) { return x; }\nint pick(double x) { return (int)x; }\n";
const UNICODE_CONTENT: &str =
    "/* 😀 */ int emoji_fn(void) { return 1; }\r\n// 中文 é\r\nstatic int crlf_local(void) { return 2; }\r\n";
const JAVA_CONTENT: &str =
    "class App {\n  int sum(int a, int b) { return a + b; }\n  int sum(int a) { return a; }\n}\n";
const EXTRA_A: &str = "extra A\n";
const EXTRA_B: &str = "extra B 😀\n";

const ROUTE: &str = "/api/v1/symbols/details";

fn run_git(root: &std::path::Path, args: &[&str]) -> String {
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

fn git_with_env(root: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> String {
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

fn init_git_repo(root: &std::path::Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(
        root,
        &["config", "user.name", "Symbol Details Http Fixture"],
    );
    run_git(
        root,
        &["config", "user.email", "symbol-details-http@example.test"],
    );
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "core.safecrlf", "false"]);
    run_git(root, &["config", "core.precomposeunicode", "false"]);
    run_git(root, &["config", "core.ignorecase", "false"]);
    run_git(root, &["config", "core.quotepath", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
    run_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
}

fn write_bytes(root: &std::path::Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_fixture(root: &std::path::Path, message: &str, date: &str) -> String {
    run_git(root, &["add", "-A"]);
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[
            ("GIT_AUTHOR_DATE", date),
            ("GIT_COMMITTER_DATE", date),
            ("GIT_AUTHOR_NAME", "Symbol Details Http Fixture"),
            ("GIT_AUTHOR_EMAIL", "symbol-details-http@example.test"),
            ("GIT_COMMITTER_NAME", "Symbol Details Http Fixture"),
            ("GIT_COMMITTER_EMAIL", "symbol-details-http@example.test"),
        ],
    );
    run_git(root, &["rev-parse", "HEAD"])
}

fn write_common_files(root: &std::path::Path, extra: &str) {
    write_bytes(root, HEADER_PATH, HEADER_CONTENT.as_bytes());
    write_bytes(root, IMPL_PATH, IMPL_CONTENT.as_bytes());
    write_bytes(root, CPP_PATH, CPP_CONTENT.as_bytes());
    write_bytes(root, UNICODE_PATH, UNICODE_CONTENT.as_bytes());
    write_bytes(root, JAVA_PATH, JAVA_CONTENT.as_bytes());
    write_bytes(root, EXTRA_PATH, extra.as_bytes());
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

fn scip_doc(path: &str, occurrences: Vec<Occurrence>) -> Document {
    Document {
        relative_path: path.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences,
        ..Default::default()
    }
}

fn scip_index_bytes(root: &std::path::Path) -> Vec<u8> {
    let documents = vec![
        scip_doc(
            HEADER_PATH,
            vec![
                line_occurrence(HEADER_CONTENT, 0, "api_fn", RAW_API_FN, 64),
                line_occurrence(HEADER_CONTENT, 1, "declared_only", RAW_DECLARED_ONLY, 64),
            ],
        ),
        {
            let mut impl_doc = scip_doc(
                IMPL_PATH,
                vec![
                    line_occurrence(IMPL_CONTENT, 1, "api_fn", RAW_API_FN, 1),
                    line_occurrence(IMPL_CONTENT, 1, "api_fn", RAW_API_FN, 64),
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
            impl_doc
        },
        scip_doc(
            CPP_PATH,
            vec![line_occurrence(CPP_CONTENT, 0, "pick", RAW_CPP_PICK, 1)],
        ),
        scip_doc(
            UNICODE_PATH,
            vec![line_occurrence(
                UNICODE_CONTENT,
                0,
                "emoji_fn",
                RAW_EMOJI,
                1,
            )],
        ),
        scip_doc(
            JAVA_PATH,
            vec![
                line_occurrence(JAVA_CONTENT, 0, "App", RAW_JAVA_APP, 1),
                line_occurrence(JAVA_CONTENT, 1, "sum", RAW_JAVA_SUM1, 1),
                line_occurrence(JAVA_CONTENT, 2, "sum", RAW_JAVA_SUM2, 1),
            ],
        ),
    ];
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        external_symbols: vec![SymbolInformation {
            symbol: RAW_EXTERNAL.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn generation_db(index: &std::path::Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn import_fixture_scip(index: &std::path::Path, root: &std::path::Path) {
    let scip_a = root.parent().unwrap().join("a.scip");
    let scip_b = root.parent().unwrap().join("b.scip");
    fs::write(&scip_a, scip_index_bytes(root)).unwrap();
    fs::write(&scip_b, scip_index_bytes(root)).unwrap();
    for (path, origin) in [(&scip_a, ORIGIN_A), (&scip_b, ORIGIN_B)] {
        import_scip(&ScipImportOptions {
            index_dir: index.to_path_buf(),
            scip_path: path.clone(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    commit_a: String,
    commit_b: String,
    gen_a: String,
    gen_b: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

fn fingerprint_tree(root: &std::path::Path) -> BTreeMap<String, String> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == ".reader-leases" {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let name = name.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") || name == ".lock.sqlite" {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).unwrap();
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_git_repo(&repo);
        write_common_files(&repo, EXTRA_A);
        let commit_a = commit_fixture(&repo, "fixed #286 details fixture A", "1700020000 +0000");
        assert_eq!(commit_a, COMMIT_A_SHA, "fixed Git fixture A commit SHA");
        let report = build_index(&IndexOptions::new(&repo, &index)).unwrap();
        assert!(!report.noop);
        import_fixture_scip(&index, &repo);
        let gen_a = fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();

        write_common_files(&repo, EXTRA_B);
        let commit_b = commit_fixture(&repo, "fixed #286 details fixture B", "1700020100 +0000");
        assert_eq!(commit_b, COMMIT_B_SHA, "fixed Git fixture B commit SHA");
        assert_ne!(commit_a, commit_b);
        let report = build_index(&IndexOptions::new(&repo, &index)).unwrap();
        assert!(!report.noop);
        let gen_b = fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(gen_a, gen_b);
        // The unchanged SCIP-covered documents are inherited into B; both
        // origins must remain present without re-importing.
        let conn_b = Connection::open(generation_db(&index, &gen_b)).unwrap();
        for origin in [ORIGIN_A, ORIGIN_B] {
            let count: i64 = conn_b
                .query_row(
                    "SELECT COUNT(*) FROM symbol_locations WHERE origin=?1",
                    params![origin],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(count > 0, "origin {origin} inherited into generation B");
        }
        drop(conn_b);

        // Dirty live worktree C (not committed, not indexed) must never leak
        // into either fixed generation.
        write_bytes(
            &repo,
            IMPL_PATH,
            b"int dirty_live_symbol(void) { return 99; }\r\n",
        );
        write_bytes(&repo, EXTRA_PATH, "dirty untracked C 😀\n".as_bytes());
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_b.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = fingerprint_tree(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            commit_a,
            commit_b,
            gen_a,
            gen_b,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(fingerprint_tree(&self.repo), self.repo_baseline);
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ExpectedLocation {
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

#[derive(Debug, Clone, Serialize)]
struct ExpectedCore {
    snapshot_id: String,
    symbol_id: i64,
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
    locations: Vec<ExpectedLocation>,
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

fn load_oracle_files(index: &std::path::Path, gen: &str) -> HashMap<i64, OracleFile> {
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

fn manifest_root(index: &std::path::Path, gen: &str) -> Option<PathBuf> {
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
    root: Option<&std::path::Path>,
    symbol_id: i64,
) -> Vec<ExpectedLocation> {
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
        out.push(ExpectedLocation {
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

fn expected_core_bytes(details: &ExpectedCore) -> usize {
    serde_json::to_vec(details).unwrap().len()
}

fn expected_success_value(
    snapshot_id: &str,
    oracle: &OracleSymbol,
    locations: &[ExpectedLocation],
    files: &HashMap<i64, OracleFile>,
    options: (usize, usize, u64),
) -> (Value, usize) {
    let core = ExpectedCore {
        snapshot_id: snapshot_id.to_string(),
        symbol_id: oracle.id,
        scheme: oracle.scheme.clone(),
        key: oracle.key.clone(),
        raw_symbol: oracle.raw_symbol.clone(),
        lang: oracle.lang.clone(),
        name: oracle.name.clone(),
        kind: oracle.kind.clone(),
        container: oracle.container.clone(),
        signature: oracle.signature.clone(),
        params: oracle.params.clone(),
        scope: oracle.scope.clone(),
        origin: oracle.origin.clone(),
        confidence: oracle.confidence.clone(),
        is_local: oracle.is_local,
        internal_linkage: oracle.internal_linkage,
        locations: locations.to_vec(),
    };
    let output_bytes = expected_core_bytes(&core);
    let distinct_files: BTreeSet<i64> = locations.iter().map(|l| l.file_id).collect();
    let line_index_bytes_scanned: usize = distinct_files
        .iter()
        .map(|fid| files[fid].bytes.len())
        .sum();
    let status = if !locations.is_empty() {
        "located"
    } else {
        "no_stored_locations"
    };
    let value = json!({
        "snapshot_id": snapshot_id,
        "symbol_id": oracle.id,
        "scheme": oracle.scheme,
        "key": oracle.key,
        "raw_symbol": oracle.raw_symbol,
        "lang": oracle.lang,
        "name": oracle.name,
        "kind": oracle.kind,
        "container": oracle.container,
        "signature": oracle.signature,
        "params": oracle.params,
        "scope": oracle.scope,
        "origin": oracle.origin,
        "confidence": oracle.confidence,
        "is_local": oracle.is_local,
        "internal_linkage": oracle.internal_linkage,
        "locations": locations,
        "locations_status": status,
        "partial": Value::Null,
        "work": {
            "algorithm": "sqlite_symbol_details_locations_index",
            "symbol_rows_accessed": 1,
            "location_rows_accessed": locations.len(),
            "candidate_rows_read": locations.len(),
            "invalid_location_rows_skipped": 0,
            "locations_returned": locations.len(),
            "has_more_location_rows": false,
            "line_indexes_built": distinct_files.len(),
            "line_index_bytes_scanned": line_index_bytes_scanned,
            "sqlite_vm_steps": 0,
            "output_bytes": output_bytes,
        },
        "output_bytes": output_bytes,
        "location_limit": options.0,
        "max_output_bytes": options.1,
        "max_source_read_bytes": options.2,
    });
    (value, output_bytes)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = find_subsequence(data, b"\r\n") else {
            return out;
        };
        let line = std::str::from_utf8(&data[..line_end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return out;
        };
        data = &data[line_end + 2..];
        if size == 0 || data.len() < size + 2 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn parse_http(
    headers_text: &str,
    raw_body: &[u8],
    method: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
    let mut headers = Vec::new();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
            headers.push((name, value));
        }
    }
    let mut body = raw_body.to_vec();
    if method != "HEAD" {
        if chunked {
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

async fn http_raw(port: u16, method: &str, target: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
        let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
        parse_http(headers_text, &raw[header_end + 4..], method)
    })
    .await
    .expect("HTTP request timed out")
}

async fn http_json(
    port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!(
                "invalid JSON ({error}) for {target}: {}",
                String::from_utf8_lossy(&body)
            )
        })
    };
    (status, headers, value, body)
}

async fn get_json(port: u16, target: &str) -> (u16, Value) {
    let (status, _headers, value, _raw) = http_json(port, "GET", target).await;
    (status, value)
}

async fn http_post_raw(
    port: u16,
    target: &str,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
        let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
        parse_http(headers_text, &raw[header_end + 4..], "POST")
    })
    .await
    .expect("HTTP POST timed out")
}

async fn post_context(port: u16, body: &Value) -> (u16, Value, usize) {
    let raw = serde_json::to_vec(body).unwrap();
    post_context_raw(port, &raw).await
}

async fn post_context_raw(port: u16, raw: &[u8]) -> (u16, Value, usize) {
    let (status, _headers, body) = http_post_raw(port, "/api/v1/context", raw).await;
    let value: Value = serde_json::from_slice(&body).unwrap_or_else(|error| {
        panic!(
            "invalid context JSON ({error}): {}",
            String::from_utf8_lossy(&body)
        )
    });
    (status, value, body.len())
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

async fn assert_error(port: u16, target: &str, expected_status: u16, expected_code: &str) -> Value {
    let (status, _headers, body, _raw) = http_json(port, "GET", target).await;
    assert_eq!(status, expected_status, "{target}: {body}");
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("error not object for {target}: {body}"));
    assert_eq!(object.len(), 3, "{target}: {body}");
    assert!(
        body["error"].as_str().is_some_and(|text| !text.is_empty()),
        "{body}"
    );
    assert_eq!(body["code"], expected_code, "{target}: {body}");
    assert_eq!(body["retryable"], false, "{target}: {body}");
    body
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn percent_encode_all(raw: &str) -> String {
    raw.bytes().map(|byte| format!("%{byte:02X}")).collect()
}

fn details_uri(snapshot_id: &str, symbol_id: impl std::fmt::Display, extra: &str) -> String {
    format!(
        "{ROUTE}?snapshot_id={}&symbol_id={}{extra}",
        query_encode(snapshot_id),
        symbol_id
    )
}

async fn start_router(
    index: &std::path::Path,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, handle)
}

async fn stop_router(handle: tokio::task::JoinHandle<()>) {
    handle.abort();
    let _ = handle.await;
}

fn git_blob(repo: &std::path::Path, commit: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git show {commit}:{path}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

async fn assert_generation_http_oracle(
    port: u16,
    index: &std::path::Path,
    repo: &std::path::Path,
    generation: &str,
    commit: &str,
) -> usize {
    let conn = Connection::open(generation_db(index, generation)).unwrap();
    let files = load_oracle_files(index, generation);
    let root = manifest_root(index, generation);
    // Fixed Git blob oracle for every fixture file in this pinned generation.
    for (path, expected) in [
        (HEADER_PATH, HEADER_CONTENT.as_bytes().to_vec()),
        (IMPL_PATH, IMPL_CONTENT.as_bytes().to_vec()),
        (CPP_PATH, CPP_CONTENT.as_bytes().to_vec()),
        (UNICODE_PATH, UNICODE_CONTENT.as_bytes().to_vec()),
        (JAVA_PATH, JAVA_CONTENT.as_bytes().to_vec()),
        (
            EXTRA_PATH,
            if commit == COMMIT_A_SHA {
                EXTRA_A.as_bytes().to_vec()
            } else {
                EXTRA_B.as_bytes().to_vec()
            },
        ),
    ] {
        let blob = git_blob(repo, commit, path);
        assert_eq!(blob, expected, "git blob {commit}:{path}");
        let file = files
            .values()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("content pack file for {path}"));
        assert_eq!(file.bytes, blob, "content pack vs git blob {commit}:{path}");
    }
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM symbols ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert!(
        ids.len() >= 15,
        "real C/C++/Java + SCIP symbols: {}",
        ids.len()
    );
    let mut located = 0usize;
    for id in &ids {
        let oracle = oracle_symbol(&conn, *id).unwrap();
        let locations = oracle_locations(&conn, &files, root.as_deref(), *id);
        assert!(locations.len() <= DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT);
        if !locations.is_empty() {
            located += 1;
        }
        let (expected, output_bytes) = expected_success_value(
            generation,
            &oracle,
            &locations,
            &files,
            (
                DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT,
                MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
                8 * 1024 * 1024,
            ),
        );
        let (status, body) = get_json(port, &details_uri(generation, id, "")).await;
        assert_eq!(status, 200, "symbol {id}: {body}");
        assert_eq!(
            body.as_object().unwrap().len(),
            24,
            "closed 24 fields: {body}"
        );
        let vm_steps = body["work"]["sqlite_vm_steps"].as_u64().unwrap();
        assert!(vm_steps > 0, "measured vm steps for {id}");
        let mut expected = expected;
        expected["work"]["sqlite_vm_steps"] = json!(vm_steps);
        assert_eq!(
            body, expected,
            "HTTP vs raw SQLite/pack/Git oracle for generation {generation} symbol {id}"
        );
        assert_eq!(body["output_bytes"], output_bytes);
        assert_eq!(body["work"]["output_bytes"], output_bytes);
        let expected_status = if locations.is_empty() {
            "no_stored_locations"
        } else {
            "located"
        };
        assert_eq!(body["locations_status"], expected_status);
        assert!(body["partial"].is_null());
    }
    assert!(located >= 5);
    ids.len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_details_http_real_git_scip_two_origins_ab_oracle_and_tcp() {
    let fx = Fixture::new();
    let conn_b = Connection::open(generation_db(&fx.index, &fx.gen_b)).unwrap();
    let files_b = load_oracle_files(&fx.index, &fx.gen_b);
    let root_b = manifest_root(&fx.index, &fx.gen_b);

    // Real L1 metadata vs row metadata and per-location origin distinctions.
    let l1_api_ids: Vec<i64> = conn_b
        .prepare(
            "SELECT id FROM symbols WHERE scheme='l1' AND lang='c' AND name='api_fn' ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert_eq!(l1_api_ids.len(), 1, "L1 declaration/definition merge");
    // Two SCIP origins share one global symbol row with six raw location rows.
    let scip_api_id: i64 = conn_b
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
            params![RAW_API_FN],
            |row| row.get(0),
        )
        .unwrap();
    let scip_locs = oracle_locations(&conn_b, &files_b, root_b.as_deref(), scip_api_id);
    assert_eq!(scip_locs.len(), 6, "A+B declaration/definition rows");
    assert_eq!(scip_locs.iter().filter(|l| l.origin == ORIGIN_A).count(), 3);
    assert_eq!(scip_locs.iter().filter(|l| l.origin == ORIGIN_B).count(), 3);
    assert_eq!(
        scip_locs.iter().filter(|l| l.role == "definition").count(),
        2
    );
    assert_eq!(
        scip_locs.iter().filter(|l| l.role == "declaration").count(),
        4
    );
    assert!(scip_locs
        .windows(2)
        .all(|p| p[0].location_id < p[1].location_id));

    // Same raw local name at the same source location in A/B stays two exact
    // origin-scoped handles.
    let local_id = |origin: &str| -> i64 {
        conn_b
            .query_row(
                "SELECT DISTINCT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
                 WHERE s.scheme='scip' AND s.raw_symbol=?1 AND l.origin=?2
                 ORDER BY s.id LIMIT 1",
                params!["local 0", origin],
                |row| row.get(0),
            )
            .unwrap()
    };
    let local_a = local_id(ORIGIN_A);
    let local_b = local_id(ORIGIN_B);
    assert_ne!(local_a, local_b);
    let local_name = |id: i64| -> String {
        conn_b
            .query_row("SELECT name FROM symbols WHERE id=?1", params![id], |row| {
                row.get(0)
            })
            .unwrap()
    };
    assert_eq!(local_name(local_a), "local 0");
    assert_eq!(local_name(local_b), "local 0");

    // Unicode + CRLF + emoji: raw 1-based byte column differs from UTF-16.
    let emoji_id: i64 = conn_b
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
            params![RAW_EMOJI],
            |row| row.get(0),
        )
        .unwrap();
    let emoji_locs = oracle_locations(&conn_b, &files_b, root_b.as_deref(), emoji_id);
    assert_eq!(emoji_locs.len(), 2);
    let needle = "emoji_fn";
    let start = UNICODE_CONTENT.find(needle).unwrap();
    let byte_col = (UNICODE_CONTENT[..start].rsplit('\n').next().unwrap().len() + 1) as u32;
    let utf16_col = (UNICODE_CONTENT[..start]
        .rsplit('\n')
        .next()
        .unwrap()
        .encode_utf16()
        .count()
        + 1) as u32;
    assert_ne!(byte_col, utf16_col);
    for loc in &emoji_locs {
        assert_eq!(loc.path, UNICODE_PATH);
        assert_eq!(loc.line, 1);
        assert_eq!(loc.col, byte_col);
        assert_eq!(loc.start_byte as usize, start);
        assert_eq!(loc.end_byte as usize, start + needle.len());
    }
    let external_id: i64 = conn_b
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
            params![RAW_EXTERNAL],
            |row| row.get(0),
        )
        .unwrap();
    assert!(oracle_locations(&conn_b, &files_b, root_b.as_deref(), external_id).is_empty());
    drop(conn_b);

    let (port_b, handle_b) = start_router(&fx.index, &fx.gen_b).await;
    let (port_a, handle_a) = start_router(&fx.index, &fx.gen_a).await;

    let count_b =
        assert_generation_http_oracle(port_b, &fx.index, &fx.repo, &fx.gen_b, &fx.commit_b).await;
    let count_a =
        assert_generation_http_oracle(port_a, &fx.index, &fx.repo, &fx.gen_a, &fx.commit_a).await;
    assert!(count_b >= 15 && count_a >= 15);

    // A/B fixed generations stay pinned: each server rejects the other's pin
    // as typed 409 before symbol_id/options; dirty worktree C never leaks.
    assert_error(
        port_b,
        &details_uri(&fx.gen_a, scip_api_id, ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert_error(
        port_a,
        &details_uri(&fx.gen_b, scip_api_id, ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    let (status_a, body_a) = get_json(port_a, &details_uri(&fx.gen_a, scip_api_id, "")).await;
    assert_eq!(status_a, 200, "{body_a}");
    assert_eq!(body_a["locations"].as_array().unwrap().len(), 6);
    let (status_b, body_b) = get_json(port_b, &details_uri(&fx.gen_b, scip_api_id, "")).await;
    assert_eq!(status_b, 200, "{body_b}");
    assert_eq!(body_b["locations"].as_array().unwrap().len(), 6);
    assert_eq!(body_a["snapshot_id"], fx.gen_a);
    assert_eq!(body_b["snapshot_id"], fx.gen_b);
    // Known external handle has zero stored locations distinct from 404.
    let (status_ext, ext) = get_json(port_b, &details_uri(&fx.gen_b, external_id, "")).await;
    assert_eq!(status_ext, 200, "{ext}");
    assert_eq!(ext["locations_status"], "no_stored_locations");
    assert!(ext["partial"].is_null());
    assert!(ext["locations"].as_array().unwrap().is_empty());
    assert_eq!(ext["work"]["location_rows_accessed"], 0);
    assert_eq!(ext["work"]["candidate_rows_read"], 0);
    assert_eq!(ext["work"]["line_indexes_built"], 0);
    assert_eq!(ext["work"]["line_index_bytes_scanned"], 0);
    let unknown = assert_error(
        port_b,
        &details_uri(&fx.gen_b, i64::MAX, ""),
        404,
        "not_found",
    )
    .await;
    assert!(unknown["error"]
        .as_str()
        .unwrap()
        .contains("does not exist"));

    // Explicit HEAD 405 Allow GET empty body zero work; POST 405; capabilities
    // add only the new endpoint; old #105/refs/relationships routes still work.
    for (method, expected) in [("HEAD", 405), ("POST", 405)] {
        let (status, headers, body) =
            http_raw(port_b, method, &details_uri(&fx.gen_b, scip_api_id, "")).await;
        assert_eq!(status, expected, "{method} details");
        if method == "HEAD" {
            assert_eq!(header_value(&headers, "allow"), Some("GET"));
        }
        assert!(body.is_empty(), "{method} body must be empty");
    }
    let (status, caps) = get_json(port_b, "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert_eq!(endpoints.len(), 36);
    assert!(endpoints.iter().any(|e| e == ROUTE));
    assert!(endpoints.iter().any(|e| e == "/api/v1/symbols/location"));
    assert_eq!(caps["features"].as_object().unwrap().len(), 34);
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    // Old #105 location route result unchanged and independently useful.
    let (status, loc) = get_json(
        port_b,
        &format!(
            "/api/v1/symbols/location?snapshot_id={}&symbol_id={scip_api_id}",
            query_encode(&fx.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{loc}");
    assert_eq!(loc["status"], "located");
    let (status, refs) = get_json(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={scip_api_id}&limit=10",
            query_encode(&fx.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{refs}");
    assert!(refs.get("references").is_some());
    let (status, rels) = get_json(
        port_b,
        &format!(
            "/api/v1/relationships?snapshot_id={}&symbol_id={scip_api_id}&direction=outgoing",
            query_encode(&fx.gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200, "{rels}");
    assert!(rels.get("edges").is_some());

    stop_router(handle_b).await;
    stop_router(handle_a).await;
    fx.assert_readonly_unchanged();
    let generation_dirs: BTreeSet<String> = fs::read_dir(fx.index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(generation_dirs.contains(&fx.gen_a));
    assert!(generation_dirs.contains(&fx.gen_b));
    assert!(!fx.gen_a.is_empty());
}

#[derive(Clone, Copy)]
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
    span: &Span,
    role: &str,
    origin: &str,
    confidence: &str,
) -> i64 {
    conn.execute(
        "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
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

#[derive(Debug)]
struct Controlled {
    limit_five: i64,
    metadata_exact: i64,
    malformed_mixed: i64,
    malformed_all: i64,
    long_signature: i64,
    long_role: i64,
    invalid_metadata: i64,
    empty_known: i64,
    exact_metadata_bytes: usize,
}

fn inject_controlled(index: &std::path::Path, generation: &str) -> Controlled {
    let db = generation_db(index, generation);
    let conn = Connection::open(&db).unwrap();
    let header_file = file_id_by_path(&conn, HEADER_PATH);
    let impl_file = file_id_by_path(&conn, IMPL_PATH);
    let cpp_file = file_id_by_path(&conn, CPP_PATH);
    let header_span = span_of(HEADER_CONTENT, "api_fn");
    let impl_span = span_of(IMPL_CONTENT, "api_fn");
    let cpp_span = span_of(CPP_CONTENT, "pick");

    let limit_five = insert_symbol_row(
        &conn,
        "scip",
        "fixture::limit_five",
        Some("fixture::limit_five"),
        "c",
        "limit_five",
        "function",
        Some("Limit"),
        Some("int limit_five(void)"),
        Some("(void)"),
        None,
        "fixture-row-origin",
        "exact",
        false,
        true,
    );
    for (file, span, role, origin, confidence) in [
        (header_file, header_span, "definition", "o1", "exact"),
        (header_file, header_span, "declaration", "o1", "heuristic"),
        (header_file, header_span, "definition", "o2", "exact"),
        (impl_file, impl_span, "definition", "o2", "exact"),
        (cpp_file, cpp_span, "reference", "o3", "heuristic"),
    ] {
        insert_location_row(&conn, limit_five, file, &span, role, origin, confidence);
    }

    let metadata_exact = insert_symbol_row(
        &conn,
        "scip",
        "fixture::metadata_exact",
        None,
        "c",
        "metadata_exact",
        "function",
        None,
        Some("int metadata_exact(void)"),
        Some("(void)"),
        None,
        "fixture-row-origin",
        "heuristic",
        false,
        false,
    );
    let exact_metadata_bytes = {
        // Compute exact metadata core bytes from known serializable shape.
        let oracle = oracle_symbol(&conn, metadata_exact).unwrap();
        let files = load_oracle_files(index, generation);
        let (_, bytes) = expected_success_value(
            generation,
            &oracle,
            &[],
            &files,
            (
                DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT,
                MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
                8 * 1024 * 1024,
            ),
        );
        bytes
    };

    let malformed_mixed = insert_symbol_row(
        &conn,
        "scip",
        "fixture::malformed_mixed",
        None,
        "c",
        "malformed_mixed",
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
        malformed_mixed,
        header_file,
        &header_span,
        "definition",
        "o1",
        "exact",
    );
    // Row-local numeric TEXT decode corruption in col, between valid rows.
    conn.execute(
        "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
         VALUES(?1,?2,?3,?4,?5,'not-an-integer',?6,?7,'declaration','o1','exact')",
        params![
            malformed_mixed,
            header_file,
            header_span.start,
            header_span.end,
            header_span.line,
            header_span.end_line,
            header_span.end_col,
        ],
    )
    .unwrap();
    // Row-local invalid UTF-8 TEXT role, also between valid rows.
    let utf8_bad = insert_location_row(
        &conn,
        malformed_mixed,
        header_file,
        &header_span,
        "declaration",
        "o1",
        "exact",
    );
    conn.execute(
        "UPDATE symbol_locations SET role=CAST(X'FF' AS TEXT) WHERE id=?1",
        params![utf8_bad],
    )
    .unwrap();
    insert_location_row(
        &conn,
        malformed_mixed,
        impl_file,
        &impl_span,
        "definition",
        "o2",
        "exact",
    );

    let malformed_all = insert_symbol_row(
        &conn,
        "scip",
        "fixture::malformed_all",
        None,
        "c",
        "malformed_all",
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
            "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'o1','exact')",
            params![
                malformed_all,
                header_file,
                header_span.start,
                header_span.end,
                header_span.line,
                "not-an-integer",
                header_span.end_line,
                header_span.end_col,
                role,
            ],
        )
        .unwrap();
    }

    let huge_signature = "S".repeat(300_000);
    let long_signature = insert_symbol_row(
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

    let long_role_id = insert_symbol_row(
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
        &header_span,
        &long_role,
        "o1",
        "exact",
    );

    let invalid_metadata = insert_symbol_row(
        &conn,
        "scip",
        "fixture::invalid_metadata",
        None,
        "c",
        "invalid_metadata",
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
        params![invalid_metadata],
    )
    .unwrap();

    let empty_known = insert_symbol_row(
        &conn,
        "l1",
        "fixture::empty_known",
        None,
        "c",
        "empty_known",
        "function",
        None,
        None,
        None,
        None,
        "tree-sitter",
        "heuristic",
        false,
        false,
    );

    Controlled {
        limit_five,
        metadata_exact,
        malformed_mixed,
        malformed_all,
        long_signature,
        long_role: long_role_id,
        invalid_metadata,
        empty_known,
        exact_metadata_bytes,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_details_http_budgets_invalid_rows_metadata_and_strict_query_contract() {
    let mut fx = Fixture::new();
    let ctrl = inject_controlled(&fx.index, &fx.gen_b);
    fx.index_baseline = fingerprint_tree(&fx.index);
    let (port, handle) = start_router(&fx.index, &fx.gen_b).await;
    let pin = fx.gen_b.clone();

    // Full 5-location symbol: verify exact oracle parity, ordering, statuses.
    let full_uri = details_uri(&pin, ctrl.limit_five, "");
    let (status, full) = get_json(port, &full_uri).await;
    assert_eq!(status, 200, "{full}");
    assert_eq!(full["locations"].as_array().unwrap().len(), 5);
    assert_eq!(full["locations_status"], "located");
    assert!(full["partial"].is_null());
    assert_eq!(full["work"]["location_rows_accessed"], 5);
    assert_eq!(full["work"]["candidate_rows_read"], 5);
    assert_eq!(full["work"]["invalid_location_rows_skipped"], 0);
    assert_eq!(full["work"]["locations_returned"], 5);
    assert_eq!(full["work"]["has_more_location_rows"], false);
    assert_eq!(
        full["location_limit"],
        DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT
    );
    assert_eq!(full["max_output_bytes"], MAX_SYMBOL_DETAILS_OUTPUT_BYTES);
    assert_eq!(full["max_source_read_bytes"], 8 * 1024 * 1024);
    let ids: Vec<i64> = full["locations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["location_id"].as_i64().unwrap())
        .collect();
    assert!(ids.windows(2).all(|p| p[0] < p[1]));
    let roles: Vec<&str> = full["locations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        vec![
            "definition",
            "declaration",
            "definition",
            "definition",
            "reference"
        ]
    );
    let full_output_bytes = full["output_bytes"].as_u64().unwrap() as usize;
    assert_eq!(full["work"]["output_bytes"], full_output_bytes);
    assert_eq!(full["locations"][0]["origin"], "o1");
    assert_eq!(full["locations"][2]["origin"], "o2");
    assert_eq!(full["locations"][1]["origin"], "o1");

    // Location limit K=1, exact K=5, max=100 and invalid max+1/0.
    let (status, one) = get_json(
        port,
        &details_uri(&pin, ctrl.limit_five, "&location_limit=1"),
    )
    .await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["locations"].as_array().unwrap().len(), 1);
    assert_eq!(one["partial"]["reason"], "location_limit");
    assert_eq!(one["partial"]["location_rows_accessed"], 1);
    assert_eq!(one["partial"]["locations_returned"], 1);
    assert_eq!(one["partial"]["has_more_location_rows"], true);
    assert_eq!(one["work"]["candidate_rows_read"], 2);
    assert_eq!(one["work"]["has_more_location_rows"], true);
    assert_eq!(one["locations_status"], "located");
    assert_eq!(one["location_limit"], 1);
    let (status, exact_k) = get_json(
        port,
        &details_uri(&pin, ctrl.limit_five, "&location_limit=5"),
    )
    .await;
    assert_eq!(status, 200, "{exact_k}");
    assert_eq!(exact_k["partial"], Value::Null);
    assert_eq!(exact_k["locations"].as_array().unwrap().len(), 5);
    assert_eq!(exact_k["work"]["candidate_rows_read"], 5);
    let (status, max_k) = get_json(
        port,
        &details_uri(&pin, ctrl.limit_five, "&location_limit=100"),
    )
    .await;
    assert_eq!(status, 200, "{max_k}");
    assert_eq!(max_k["partial"], Value::Null);
    assert_eq!(max_k["locations"].as_array().unwrap().len(), 5);
    assert_eq!(max_k["location_limit"], MAX_SYMBOL_DETAILS_LOCATION_LIMIT);
    let (status, four) = get_json(
        port,
        &details_uri(&pin, ctrl.limit_five, "&location_limit=4"),
    )
    .await;
    assert_eq!(status, 200, "{four}");
    assert_eq!(four["locations"].as_array().unwrap().len(), 4);
    assert_eq!(four["partial"]["reason"], "location_limit");
    assert_eq!(four["partial"]["has_more_location_rows"], true);
    assert_eq!(four["work"]["candidate_rows_read"], 5);

    // Exact compact core output bytes boundary: full bytes complete, -1 byte
    // yields whole-location output_byte_budget partial (never truncation).
    let (status, exact_out) = get_json(
        port,
        &details_uri(
            &pin,
            ctrl.limit_five,
            &format!("&max_output_bytes={full_output_bytes}"),
        ),
    )
    .await;
    assert_eq!(status, 200, "{exact_out}");
    assert_eq!(exact_out["partial"], Value::Null);
    assert_eq!(
        exact_out["output_bytes"].as_u64().unwrap() as usize,
        full_output_bytes
    );
    assert_eq!(exact_out["work"]["output_bytes"], exact_out["output_bytes"]);
    let (status, under_out) = get_json(
        port,
        &details_uri(
            &pin,
            ctrl.limit_five,
            &format!("&max_output_bytes={}", full_output_bytes - 1),
        ),
    )
    .await;
    assert_eq!(status, 200, "{under_out}");
    assert_eq!(under_out["partial"]["reason"], "output_byte_budget");
    assert_eq!(under_out["partial"]["has_more_location_rows"], false);
    assert_eq!(under_out["locations"].as_array().unwrap().len(), 4);
    assert_eq!(under_out["work"]["locations_returned"], 4);
    assert_eq!(
        under_out["output_bytes"].as_u64().unwrap() as usize,
        under_out["work"]["output_bytes"].as_u64().unwrap() as usize
    );
    assert!((under_out["output_bytes"].as_u64().unwrap() as usize) < full_output_bytes);
    assert_eq!(under_out["max_output_bytes"], full_output_bytes - 1);
    // Recompute compact core bytes independently from returned HTTP JSON.
    let core_bytes = {
        let core = json!({
            "snapshot_id": under_out["snapshot_id"],
            "symbol_id": under_out["symbol_id"],
            "scheme": under_out["scheme"],
            "key": under_out["key"],
            "raw_symbol": under_out["raw_symbol"],
            "lang": under_out["lang"],
            "name": under_out["name"],
            "kind": under_out["kind"],
            "container": under_out["container"],
            "signature": under_out["signature"],
            "params": under_out["params"],
            "scope": under_out["scope"],
            "origin": under_out["origin"],
            "confidence": under_out["confidence"],
            "is_local": under_out["is_local"],
            "internal_linkage": under_out["internal_linkage"],
            "locations": under_out["locations"],
        });
        serde_json::to_vec(&core).unwrap().len()
    };
    assert_eq!(
        under_out["output_bytes"].as_u64().unwrap() as usize,
        core_bytes
    );

    // Metadata-only exact boundary and one byte under (typed 500 metadata).
    let meta_uri = details_uri(&pin, ctrl.metadata_exact, "");
    let (status, meta_body) = get_json(port, &meta_uri).await;
    assert_eq!(status, 200, "{meta_body}");
    assert_eq!(meta_body["locations_status"], "no_stored_locations");
    let meta_bytes = meta_body["output_bytes"].as_u64().unwrap() as usize;
    assert_eq!(meta_bytes, ctrl.exact_metadata_bytes);
    let (status, meta_exact) = get_json(
        port,
        &details_uri(
            &pin,
            ctrl.metadata_exact,
            &format!("&max_output_bytes={meta_bytes}"),
        ),
    )
    .await;
    assert_eq!(status, 200, "{meta_exact}");
    let mut expected_meta = meta_body.clone();
    expected_meta["max_output_bytes"] = json!(meta_bytes);
    expected_meta["work"]["sqlite_vm_steps"] = meta_exact["work"]["sqlite_vm_steps"].clone();
    assert_eq!(meta_exact, expected_meta);
    let too_small = assert_error(
        port,
        &details_uri(
            &pin,
            ctrl.metadata_exact,
            &format!("&max_output_bytes={}", meta_bytes - 1),
        ),
        500,
        "symbol_details_output_byte_budget_too_small",
    )
    .await;
    assert!(!too_small["error"].as_str().unwrap().contains("SELECT"));
    let long_sig = assert_error(
        port,
        &details_uri(&pin, ctrl.long_signature, ""),
        500,
        "symbol_details_output_byte_budget_too_small",
    )
    .await;
    assert!(!long_sig["error"].as_str().unwrap().contains("SSS"));
    for path in [HEADER_PATH, IMPL_PATH, "SELECT", "index.sqlite"] {
        assert!(!long_sig.to_string().contains(path), "{long_sig}");
    }

    // Metadata-only output_bytes boundary uses metadata projection, and the
    // long raw location role is returned intact when it fits but omitted whole
    // (never truncated) when it does not.
    let (status, long_role_full) = get_json(port, &details_uri(&pin, ctrl.long_role, "")).await;
    assert_eq!(status, 200, "{long_role_full}");
    assert_eq!(long_role_full["locations"].as_array().unwrap().len(), 1);
    let long_role_text = long_role_full["locations"][0]["role"].as_str().unwrap();
    assert_eq!(long_role_text.len(), 5_005);
    let metadata_only = {
        let core = json!({
            "snapshot_id": long_role_full["snapshot_id"],
            "symbol_id": long_role_full["symbol_id"],
            "scheme": long_role_full["scheme"],
            "key": long_role_full["key"],
            "raw_symbol": long_role_full["raw_symbol"],
            "lang": long_role_full["lang"],
            "name": long_role_full["name"],
            "kind": long_role_full["kind"],
            "container": long_role_full["container"],
            "signature": long_role_full["signature"],
            "params": long_role_full["params"],
            "scope": long_role_full["scope"],
            "origin": long_role_full["origin"],
            "confidence": long_role_full["confidence"],
            "is_local": long_role_full["is_local"],
            "internal_linkage": long_role_full["internal_linkage"],
            "locations": [],
        });
        serde_json::to_vec(&core).unwrap().len()
    };
    let (status, long_role_partial) = get_json(
        port,
        &details_uri(
            &pin,
            ctrl.long_role,
            &format!("&max_output_bytes={}", metadata_only + 100),
        ),
    )
    .await;
    assert_eq!(status, 200, "{long_role_partial}");
    assert_eq!(long_role_partial["partial"]["reason"], "output_byte_budget");
    assert!(long_role_partial["locations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        long_role_partial["locations_status"],
        "no_readable_location"
    );
    assert_eq!(
        long_role_partial["output_bytes"].as_u64().unwrap() as usize,
        metadata_only
    );
    assert!(!long_role_partial
        .to_string()
        .contains("rrrrrrrrrrrrrrrrrrrr"));

    // Source read budget and same-file cache reuse on SCIP api_fn (6 rows
    // across header and impl files; duplicates across origins/roles reuse one
    // line index per file).
    let conn = Connection::open(generation_db(&fx.index, &fx.gen_b)).unwrap();
    let api_id: i64 = conn
        .query_row(
            "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
            params![RAW_API_FN],
            |row| row.get(0),
        )
        .unwrap();
    drop(conn);
    let (status, api_full) = get_json(port, &details_uri(&pin, api_id, "")).await;
    assert_eq!(status, 200, "{api_full}");
    assert_eq!(api_full["locations"].as_array().unwrap().len(), 6);
    assert_eq!(api_full["work"]["line_indexes_built"], 2);
    let header_len = HEADER_CONTENT.len() as u64;
    let impl_len = IMPL_CONTENT.len() as u64;
    assert_eq!(
        api_full["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap(),
        header_len + impl_len
    );
    let (status, source_exact) = get_json(
        port,
        &details_uri(
            &pin,
            api_id,
            &format!("&max_source_read_bytes={}", header_len + impl_len),
        ),
    )
    .await;
    assert_eq!(status, 200, "{source_exact}");
    assert_eq!(source_exact["partial"], Value::Null);
    assert_eq!(source_exact["locations"].as_array().unwrap().len(), 6);
    assert_eq!(
        source_exact["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap(),
        header_len + impl_len
    );
    let (status, source_partial) = get_json(
        port,
        &details_uri(
            &pin,
            api_id,
            &format!("&max_source_read_bytes={}", header_len),
        ),
    )
    .await;
    assert_eq!(status, 200, "{source_partial}");
    assert_eq!(source_partial["partial"]["reason"], "source_read_budget");
    assert_eq!(source_partial["partial"]["has_more_location_rows"], false);
    assert_eq!(source_partial["locations"].as_array().unwrap().len(), 1);
    assert_eq!(source_partial["locations"][0]["path"], HEADER_PATH);
    assert_eq!(source_partial["work"]["location_rows_accessed"], 2);
    assert_eq!(source_partial["work"]["candidate_rows_read"], 2);
    assert_eq!(source_partial["work"]["invalid_location_rows_skipped"], 0);
    assert_eq!(source_partial["work"]["line_indexes_built"], 1);
    assert_eq!(
        source_partial["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap(),
        header_len
    );
    let (status, source_one) =
        get_json(port, &details_uri(&pin, api_id, "&max_source_read_bytes=1")).await;
    assert_eq!(status, 200, "{source_one}");
    assert_eq!(source_one["partial"]["reason"], "source_read_budget");
    assert!(source_one["locations"].as_array().unwrap().is_empty());
    assert_eq!(source_one["locations_status"], "no_readable_location");
    assert_eq!(source_one["work"]["location_rows_accessed"], 1);
    assert_eq!(source_one["work"]["line_indexes_built"], 0);
    assert_eq!(source_one["work"]["line_index_bytes_scanned"], 0);
    assert_eq!(source_one["work"]["candidate_rows_read"], 1);

    // Malformed/malformed-neighbor rows (numeric TEXT col + invalid UTF-8
    // TEXT role) keep valid neighbors and report InvalidLocationRows.
    let (status, mixed) = get_json(port, &details_uri(&pin, ctrl.malformed_mixed, "")).await;
    assert_eq!(status, 200, "{mixed}");
    assert_eq!(mixed["locations"].as_array().unwrap().len(), 2);
    assert_eq!(mixed["partial"]["reason"], "invalid_location_rows");
    assert_eq!(mixed["partial"]["invalid_location_rows_skipped"], 2);
    assert_eq!(mixed["partial"]["has_more_location_rows"], false);
    assert_eq!(mixed["work"]["location_rows_accessed"], 4);
    assert_eq!(mixed["work"]["candidate_rows_read"], 4);
    assert_eq!(mixed["work"]["invalid_location_rows_skipped"], 2);
    assert_eq!(mixed["work"]["locations_returned"], 2);
    assert_eq!(mixed["work"]["line_indexes_built"], 2);
    assert_eq!(
        mixed["work"]["line_index_bytes_scanned"].as_u64().unwrap(),
        header_len + impl_len
    );
    let (status, all_bad) = get_json(port, &details_uri(&pin, ctrl.malformed_all, "")).await;
    assert_eq!(status, 200, "{all_bad}");
    assert!(all_bad["locations"].as_array().unwrap().is_empty());
    assert_eq!(all_bad["locations_status"], "no_readable_location");
    assert_eq!(all_bad["partial"]["reason"], "invalid_location_rows");
    assert_eq!(all_bad["partial"]["invalid_location_rows_skipped"], 2);
    assert_eq!(all_bad["work"]["location_rows_accessed"], 2);
    assert_eq!(all_bad["work"]["line_indexes_built"], 0);
    assert_eq!(all_bad["work"]["line_index_bytes_scanned"], 0);

    // Empty known handle vs unknown; metadata UTF-8 corruption -> sanitized
    // typed 500 internal with no SQL/host path leakage.
    let (status, empty) = get_json(port, &details_uri(&pin, ctrl.empty_known, "")).await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty["locations_status"], "no_stored_locations");
    assert!(empty["partial"].is_null());
    assert!(empty["locations"].as_array().unwrap().is_empty());
    let storage = assert_error(
        port,
        &details_uri(&pin, ctrl.invalid_metadata, ""),
        500,
        "internal",
    )
    .await;
    let storage_text = storage.to_string();
    for forbidden in ["SELECT", "symbols", "index.sqlite", "UTF-8", "\\", "/"] {
        assert!(!storage_text.contains(forbidden), "{storage}");
    }

    // Strict query contract: missing/empty snapshot -> 400; wrong/old/padded
    // pin -> 409 before symbol_id/options; invalid symbol_id/options -> 400;
    // unknown/duplicate/encoded/malformed query keys -> 400; encoded once ->
    // 200; HEAD/POST -> 405.
    for uri in [
        format!("{ROUTE}?symbol_id={}", ctrl.limit_five),
        format!("{ROUTE}?snapshot_id=&symbol_id={}", ctrl.limit_five),
    ] {
        assert_error(port, &uri, 400, "bad_request").await;
    }
    for uri in [
        format!(
            "{ROUTE}?snapshot_id=not-loaded&symbol_id={}",
            ctrl.limit_five
        ),
        format!("{ROUTE}?snapshot_id=not-loaded"),
        format!("{ROUTE}?snapshot_id=not-loaded&symbol_id=bad"),
        format!(
            "{ROUTE}?snapshot_id=not-loaded&symbol_id={}&location_limit=0",
            ctrl.limit_five
        ),
        details_uri(" not-loaded", ctrl.limit_five, ""),
        details_uri(" ", ctrl.limit_five, ""),
        details_uri(&format!("{}\n", fx.gen_a), ctrl.limit_five, ""),
    ] {
        let error = assert_error(port, &uri, 409, "snapshot_mismatch").await;
        assert!(error["error"]
            .as_str()
            .is_some_and(|m| !m.contains("SELECT")));
    }
    for extra in [
        "".to_string(),
        "&symbol_id=".to_string(),
        "&symbol_id=0".to_string(),
        "&symbol_id=-1".to_string(),
        "&symbol_id=+1".to_string(),
        "&symbol_id=%2B1".to_string(),
        "&symbol_id=1.0".to_string(),
        "&symbol_id=0x10".to_string(),
        "&symbol_id=1e2".to_string(),
        "&symbol_id=%201".to_string(),
        "&symbol_id=1%20".to_string(),
        "&symbol_id=%00".to_string(),
        "&symbol_id=999999999999999999999999999999".to_string(),
        "&symbol_id=1%ZZ".to_string(),
        "&symbol_id=%FF".to_string(),
        "&symbol_id=%E4%B8".to_string(),
    ] {
        let uri = if extra.starts_with("&symbol_id=") {
            format!("{ROUTE}?snapshot_id={}{}", query_encode(&pin), extra)
        } else {
            format!("{ROUTE}?snapshot_id={}", query_encode(&pin))
        };
        assert_error(port, &uri, 400, "bad_request").await;
    }
    for option in [
        (
            "location_limit",
            vec![
                "",
                "0",
                "-1",
                "+1",
                "1.5",
                "0x10",
                "1e2",
                "%201",
                "1%20",
                "%00",
                "101",
                "999999999999999999999999999999",
            ],
        ),
        (
            "max_output_bytes",
            vec![
                "",
                "0",
                "-1",
                "+1",
                "1.5",
                "0x10",
                "1e2",
                "%201",
                "1%20",
                "%00",
                "262145",
                "999999999999999999999999999999",
            ],
        ),
        (
            "max_source_read_bytes",
            vec![
                "",
                "0",
                "-1",
                "+1",
                "1.5",
                "0x10",
                "1e2",
                "%201",
                "1%20",
                "%00",
                "67108865",
                "999999999999999999999999999999",
            ],
        ),
    ] {
        for value in option.1 {
            let uri = details_uri(&pin, ctrl.limit_five, &format!("&{}={}", option.0, value));
            assert_error(port, &uri, 400, "bad_request").await;
        }
    }
    for uri in [
        details_uri(&pin, ctrl.limit_five, "&limit=1"),
        details_uri(&pin, ctrl.limit_five, "&origin=l1"),
        details_uri(&pin, ctrl.limit_five, "&role=definition"),
        details_uri(&pin, ctrl.limit_five, "&path=a.c"),
        details_uri(&pin, ctrl.limit_five, "&cursor=x"),
        details_uri(&pin, ctrl.limit_five, "&session=x"),
        details_uri(&pin, ctrl.limit_five, "&%6Cimit=1"),
        format!("{ROUTE}?snapshot_id={pin}&symbol_id=%FF"),
        format!("{ROUTE}?snapshot_id={pin}&%FF=1"),
        format!("{ROUTE}?snapshot_id={pin}&%ZZ=1"),
        format!("{ROUTE}?snapshot_id={pin}&symbol_id=1&symbol_id=2"),
        format!("{ROUTE}?snapshot_id={pin}&%73ymbol_id=1&symbol_id=2"),
        format!("{ROUTE}?snapshot_id={pin}&%73napshot_id={pin}&symbol_id=1"),
    ] {
        let error = assert_error(port, &uri, 400, "bad_request").await;
        let message = error["error"].as_str().unwrap_or("");
        assert!(
            message.contains("percent-encoding")
                || message.contains("not accepted")
                || message.contains("duplicate")
                || message.contains("positive decimal")
                || message.contains("between 1 and")
                || message.contains("invalid")
                || message.contains("query"),
            "unexpected strict query error for {uri}: {error}"
        );
    }
    let encoded_uri = format!(
        "{ROUTE}?%73napshot_id={}&%73ymbol_id={}&location_limit=%32",
        percent_encode_all(&pin),
        percent_encode_all(&ctrl.limit_five.to_string()),
    );
    let (status, encoded) = get_json(port, &encoded_uri).await;
    assert_eq!(status, 200, "{encoded}");
    assert_eq!(encoded["symbol_id"], ctrl.limit_five);
    assert_eq!(encoded["location_limit"], 2);

    for uri in [
        full_uri.clone(),
        format!("{ROUTE}?snapshot_id=x&symbol_id=%ZZ"),
        format!(
            "{ROUTE}?snapshot_id={pin}&symbol_id={}&location_limit=0",
            ctrl.limit_five
        ),
    ] {
        let (status, headers, body) = http_raw(port, "HEAD", &uri).await;
        assert_eq!(status, 405, "HEAD {uri}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty());
    }
    let (status, _headers, body) = http_raw(port, "POST", &full_uri).await;
    assert_eq!(status, 405);
    assert!(body.is_empty());

    // Read-only fingerprint: CURRENT/generations/index/repo all unchanged.
    stop_router(handle).await;
    fx.assert_readonly_unchanged();
    let generation_dirs: BTreeSet<String> = fs::read_dir(fx.index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(generation_dirs.contains(&fx.gen_a));
    assert!(generation_dirs.contains(&fx.gen_b));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_details_context_batch_real_git_scip_shared_work_and_parity() {
    let mut fx = Fixture::new();
    let ctrl = inject_controlled(&fx.index, &fx.gen_b);
    let high_id: i64 = 9_007_199_254_740_995;
    let (
        invalid_scan_id,
        scip_api_id,
        l1_api_id,
        external_id,
        file_local_id,
        local_a,
        local_b,
        emoji_id,
    ) = {
        let conn = Connection::open(generation_db(&fx.index, &fx.gen_b)).unwrap();
        let header_file = file_id_by_path(&conn, HEADER_PATH);
        let header_span = span_of(HEADER_CONTENT, "api_fn");
        conn.execute(
            "INSERT INTO symbols(id,scheme,key,raw_symbol,lang,name,kind,container,signature,params,scope,origin,confidence,is_local,internal_linkage)
             VALUES(?1,'scip','fixture::high_id',NULL,'c','high_id','function',NULL,NULL,NULL,NULL,'fixture','heuristic',0,0)",
            params![high_id],
        )
        .unwrap();
        insert_location_row(
            &conn,
            high_id,
            header_file,
            &header_span,
            "definition",
            "o1",
            "exact",
        );
        let invalid_scan_id = insert_symbol_row(
            &conn,
            "scip",
            "fixture::invalid_scan",
            None,
            "c",
            "invalid_scan",
            "function",
            None,
            None,
            None,
            None,
            "fixture",
            "heuristic",
            false,
            false,
        );
        conn.execute(
            "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
             VALUES(?1,?2,?3,?4,999,999,1000,1,'definition','fixture','exact')",
            params![
                invalid_scan_id,
                header_file,
                header_span.start,
                header_span.end
            ],
        )
        .unwrap();
        let scip_api_id: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
                params![RAW_API_FN],
                |row| row.get(0),
            )
            .unwrap();
        let l1_api_id: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='api_fn' ORDER BY id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let external_id: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
                params![RAW_EXTERNAL],
                |row| row.get(0),
            )
            .unwrap();
        let file_local_id: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='file_local' ORDER BY id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let local_id = |origin: &str| -> i64 {
            conn.query_row(
                "SELECT DISTINCT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
                 WHERE s.scheme='scip' AND s.raw_symbol=?1 AND l.origin=?2
                 ORDER BY s.id LIMIT 1",
                params!["local 0", origin],
                |row| row.get(0),
            )
            .unwrap()
        };
        let local_a = local_id(ORIGIN_A);
        let local_b = local_id(ORIGIN_B);
        assert_ne!(local_a, local_b);
        let emoji_id: i64 = conn
            .query_row(
                "SELECT id FROM symbols WHERE scheme='scip' AND raw_symbol=?1",
                params![RAW_EMOJI],
                |row| row.get(0),
            )
            .unwrap();
        (
            invalid_scan_id,
            scip_api_id,
            l1_api_id,
            external_id,
            file_local_id,
            local_a,
            local_b,
            emoji_id,
        )
    };
    fx.index_baseline = fingerprint_tree(&fx.index);
    let (port, handle) = start_router(&fx.index, &fx.gen_b).await;
    let pin = fx.gen_b.clone();
    let header_len = HEADER_CONTENT.len() as u64;
    let impl_len = IMPL_CONTENT.len() as u64;

    let default_args = json!({
        "snapshot_id": pin,
        "items": [{"kind": "symbol_details", "symbol_id": scip_api_id}]
    });
    let (status, default_batch, raw_len) = post_context(port, &default_args).await;
    assert_eq!(status, 200, "{default_batch}");
    assert_eq!(
        default_batch["response_bytes"].as_u64().unwrap() as usize,
        raw_len
    );
    assert_eq!(default_batch["complete"], true);
    assert_eq!(default_batch["work"]["symbol_details_items_ok"], 1);
    assert_eq!(default_batch["work"]["successful_items"], 1);
    assert_eq!(
        default_batch["work"]["file_bytes_read"].as_u64().unwrap(),
        header_len + impl_len,
        "actual pinned-content scans across the two located files must be charged"
    );
    let get_default = get_json(port, &details_uri(&pin, scip_api_id, "")).await;
    assert_eq!(get_default.0, 200, "{}", get_default.1);
    assert_eq!(default_batch["items"][0]["data"], get_default.1);
    assert_eq!(
        default_batch["items"][0]["data"]["locations"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        default_batch["items"][0]["data"]["work"]["line_indexes_built"],
        2
    );
    assert_eq!(
        default_batch["items"][0]["data"]["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap(),
        header_len + impl_len
    );

    // Explicit options are echoed and data equals the same-option GET.
    let options_item = json!({
        "kind": "symbol_details",
        "symbol_id": ctrl.limit_five,
        "location_limit": 1,
        "max_output_bytes": 262144,
        "max_source_read_bytes": 8 * 1024 * 1024
    });
    let (status, options_batch, _) =
        post_context(port, &json!({"snapshot_id": pin, "items": [options_item]})).await;
    assert_eq!(status, 200, "{options_batch}");
    let get_options = get_json(
        port,
        &details_uri(
            &pin,
            ctrl.limit_five,
            "&location_limit=1&max_output_bytes=262144&max_source_read_bytes=8388608",
        ),
    )
    .await;
    assert_eq!(get_options.0, 200, "{}", get_options.1);
    assert_eq!(
        options_batch["items"][0]["data"], get_options.1,
        "context item data must equal same-option GET"
    );
    assert_eq!(options_batch["items"][0]["data"]["location_limit"], 1);
    assert_eq!(
        options_batch["items"][0]["data"]["partial"]["reason"],
        "location_limit"
    );
    assert_eq!(
        options_batch["work"]["file_bytes_read"].as_u64().unwrap(),
        header_len,
        "location_limit=1 only scans the first candidate file"
    );

    // K/K+1 location_limit, compact output byte boundary, metadata-too-small
    // item-local error with sibling preserved, high exact ID and zero source
    // metadata-only paths in one batch.
    let full_five = get_json(port, &details_uri(&pin, ctrl.limit_five, "")).await;
    assert_eq!(full_five.0, 200, "{}", full_five.1);
    let full_five_bytes = full_five.1["output_bytes"].as_u64().unwrap() as usize;
    let meta_only = get_json(port, &details_uri(&pin, ctrl.metadata_exact, "")).await;
    assert_eq!(meta_only.0, 200, "{}", meta_only.1);
    let meta_bytes = meta_only.1["output_bytes"].as_u64().unwrap() as usize;
    let complex_items = json!([
        {"kind": "symbol_details", "symbol_id": ctrl.limit_five, "location_limit": 5},
        {"kind": "symbol_details", "symbol_id": ctrl.limit_five, "location_limit": 4},
        {"kind": "symbol_details", "symbol_id": ctrl.limit_five, "max_output_bytes": full_five_bytes},
        {"kind": "symbol_details", "symbol_id": ctrl.limit_five, "max_output_bytes": full_five_bytes - 1},
        {"kind": "symbol_details", "symbol_id": ctrl.metadata_exact, "max_output_bytes": meta_bytes},
        {"kind": "symbol_details", "symbol_id": ctrl.metadata_exact, "max_output_bytes": meta_bytes - 1},
        {"kind": "symbol_details", "symbol_id": high_id},
        {"kind": "symbol_details", "symbol_id": 9_007_199_254_740_993i64},
        {"kind": "symbol_details", "symbol_id": external_id},
        {"kind": "symbol_details", "symbol_id": ctrl.empty_known},
        {"kind": "symbol_details", "symbol_id": 0},
        {"kind": "symbol_details", "symbol_id": -1},
        {"kind": "symbol_details", "symbol_id": i64::MIN},
        {"kind": "symbol_details", "symbol_id": scip_api_id, "location_limit": 0},
        {"kind": "symbol_details", "symbol_id": scip_api_id, "max_output_bytes": 262145},
        {"kind": "symbol_details", "symbol_id": scip_api_id, "max_source_read_bytes": 67108865}
    ]);
    let (status, complex_batch, _) =
        post_context(port, &json!({"snapshot_id": pin, "items": complex_items})).await;
    assert_eq!(status, 200, "{complex_batch}");
    let complex_out = complex_batch["items"].as_array().unwrap();
    assert_eq!(complex_out.len(), 16);
    for index in [0usize, 1, 2, 3, 4, 6, 8, 9] {
        assert_eq!(complex_out[index]["ok"], true, "{}", complex_out[index]);
    }
    let get_limit_five = get_json(
        port,
        &details_uri(&pin, ctrl.limit_five, "&location_limit=5"),
    )
    .await;
    assert_eq!(get_limit_five.0, 200, "{}", get_limit_five.1);
    assert_eq!(complex_out[0]["data"], get_limit_five.1);
    assert!(complex_out[0]["data"]["partial"].is_null());
    assert_eq!(
        complex_out[1]["data"]["partial"]["reason"],
        "location_limit"
    );
    assert_eq!(
        complex_out[1]["data"]["locations"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert!(complex_out[2]["data"]["partial"].is_null());
    assert_eq!(
        complex_out[2]["data"]["output_bytes"].as_u64().unwrap() as usize,
        full_five_bytes
    );
    assert_eq!(
        complex_out[3]["data"]["partial"]["reason"],
        "output_byte_budget"
    );
    assert_eq!(
        complex_out[3]["data"]["locations"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let get_meta_exact = get_json(
        port,
        &details_uri(
            &pin,
            ctrl.metadata_exact,
            &format!("&max_output_bytes={meta_bytes}"),
        ),
    )
    .await;
    assert_eq!(get_meta_exact.0, 200, "{}", get_meta_exact.1);
    assert_eq!(complex_out[4]["data"], get_meta_exact.1);
    assert!(complex_out[4]["data"]["raw_symbol"].is_null());
    assert!(complex_out[4]["data"]["container"].is_null());
    assert!(complex_out[4]["data"]["scope"].is_null());
    assert_eq!(complex_out[5]["ok"], false, "{}", complex_out[5]);
    assert_eq!(
        complex_out[5]["error"]["code"],
        "symbol_details_output_byte_budget_too_small"
    );
    assert!(complex_out[5].get("data").is_none());
    let get_high = get_json(port, &details_uri(&pin, high_id, "")).await;
    assert_eq!(get_high.0, 200, "{}", get_high.1);
    assert_eq!(complex_out[6]["data"], get_high.1);
    assert_eq!(complex_out[6]["data"]["symbol_id"], high_id);
    assert_eq!(complex_out[6]["data"]["symbol_id"].as_i64(), Some(high_id));
    assert_eq!(complex_out[7]["ok"], false);
    assert_eq!(complex_out[7]["error"]["code"], "not_found");
    assert_eq!(
        complex_out[8]["data"]["locations_status"],
        "no_stored_locations"
    );
    assert_eq!(
        complex_out[8]["data"]["work"]["line_index_bytes_scanned"],
        0
    );
    assert_eq!(
        complex_out[9]["data"]["locations_status"],
        "no_stored_locations"
    );
    assert_eq!(
        complex_out[9]["data"]["work"]["line_index_bytes_scanned"],
        0
    );
    for index in [10usize, 11, 12, 13, 14, 15] {
        assert_eq!(complex_out[index]["ok"], false, "{}", complex_out[index]);
        assert_eq!(complex_out[index]["error"]["code"], "bad_request");
        assert!(complex_out[index].get("data").is_none());
    }
    assert_eq!(complex_batch["work"]["symbol_details_items_ok"], 8);
    // Every successful item's independently reported internal scan bytes must
    // sum exactly to the shared batch source-work accounting.
    let expected_complex_bytes: u64 = {
        let mut total = 0u64;
        for index in [0usize, 1, 2, 3, 4, 6, 8, 9] {
            total += complex_out[index]["data"]["work"]["line_index_bytes_scanned"]
                .as_u64()
                .unwrap();
        }
        total
    };
    assert_eq!(
        complex_batch["work"]["file_bytes_read"].as_u64().unwrap(),
        expected_complex_bytes,
        "each successful item charged exactly its actual internal line-index scans"
    );

    // Real same-name distinct identities (L1/SCIP api_fn and A/B `local 0`),
    // raw UTF-8 byte-column emoji location and an invalid row between valid
    // rows all stay context-item GET field-equal within one batch.
    let extra_ids = [
        ("l1_api", l1_api_id),
        ("local_a", local_a),
        ("local_b", local_b),
        ("emoji", emoji_id),
        ("malformed_mixed", ctrl.malformed_mixed),
    ];
    let extra_items: Vec<Value> = extra_ids
        .iter()
        .map(|(_, id)| json!({"kind": "symbol_details", "symbol_id": id}))
        .collect();
    let (status, extra_batch, _) =
        post_context(port, &json!({"snapshot_id": pin, "items": extra_items})).await;
    assert_eq!(status, 200, "{extra_batch}");
    let mut extra_scanned = 0u64;
    for (index, (label, id)) in extra_ids.iter().enumerate() {
        let item = &extra_batch["items"][index];
        assert_eq!(item["ok"], true, "{label}: {item}");
        let get = get_json(port, &details_uri(&pin, id, "")).await;
        assert_eq!(get.0, 200, "{label}: {}", get.1);
        assert_eq!(item["data"], get.1, "{label} context item equals GET");
        extra_scanned += item["data"]["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap();
    }
    assert_eq!(
        extra_batch["work"]["file_bytes_read"].as_u64().unwrap(),
        extra_scanned
    );
    assert_ne!(l1_api_id, scip_api_id);
    assert_eq!(extra_batch["items"][0]["data"]["name"], "api_fn");
    assert_eq!(extra_batch["items"][1]["data"]["name"], "local 0");
    assert_eq!(extra_batch["items"][2]["data"]["name"], "local 0");
    assert_eq!(extra_batch["items"][1]["data"]["symbol_id"], local_a);
    assert_eq!(extra_batch["items"][2]["data"]["symbol_id"], local_b);
    assert_ne!(
        extra_batch["items"][1]["data"]["locations"][0]["origin"],
        extra_batch["items"][2]["data"]["locations"][0]["origin"]
    );
    let emoji_needle = "emoji_fn";
    let emoji_start = UNICODE_CONTENT.find(emoji_needle).unwrap();
    let emoji_byte_col = (UNICODE_CONTENT[..emoji_start]
        .rsplit('\n')
        .next()
        .unwrap()
        .len()
        + 1) as u64;
    let emoji_utf16_col = (UNICODE_CONTENT[..emoji_start]
        .rsplit('\n')
        .next()
        .unwrap()
        .encode_utf16()
        .count()
        + 1) as u64;
    assert_ne!(emoji_byte_col, emoji_utf16_col);
    assert_eq!(
        extra_batch["items"][3]["data"]["locations"][0]["col"],
        emoji_byte_col
    );
    assert_eq!(
        extra_batch["items"][4]["data"]["partial"]["reason"],
        "invalid_location_rows"
    );
    assert_eq!(
        extra_batch["items"][4]["data"]["locations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        extra_batch["items"][4]["data"]["work"]["invalid_location_rows_skipped"],
        2
    );

    // Invalid candidate that scanned still charges actual source bytes.
    let (status, invalid_batch, _) = post_context(
        port,
        &json!({
            "snapshot_id": pin,
            "items": [{"kind": "symbol_details", "symbol_id": invalid_scan_id}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{invalid_batch}");
    let invalid_item = &invalid_batch["items"][0];
    assert_eq!(invalid_item["ok"], true, "{invalid_item}");
    assert_eq!(
        invalid_item["data"]["locations_status"],
        "no_readable_location"
    );
    assert_eq!(
        invalid_item["data"]["partial"]["reason"],
        "invalid_location_rows"
    );
    assert_eq!(invalid_item["data"]["work"]["line_indexes_built"], 1);
    assert_eq!(
        invalid_item["data"]["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap(),
        header_len
    );
    assert_eq!(
        invalid_batch["work"]["file_bytes_read"].as_u64().unwrap(),
        header_len,
        "scanned invalid candidate must still charge actual source scan bytes"
    );

    // Same-item duplicate rows reuse one file line index; two cross items do
    // not share a fake cache and each re-scan/charge their files independently.
    let (status, two_items, _) = post_context(
        port,
        &json!({
            "snapshot_id": pin,
            "items": [
                {"kind": "symbol_details", "symbol_id": scip_api_id},
                {"kind": "symbol_details", "symbol_id": scip_api_id}
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "{two_items}");
    assert_eq!(two_items["work"]["symbol_details_items_ok"], 2);
    assert_eq!(
        two_items["work"]["file_bytes_read"].as_u64().unwrap(),
        2 * (header_len + impl_len),
        "cross-item same-file work must be charged per item, not shared"
    );
    assert_eq!(two_items["items"][0]["data"], get_default.1);
    assert_eq!(two_items["items"][1]["data"], get_default.1);

    // Smaller item internal source cap returns successful source_read_budget
    // partial without swallowing the following valid sibling.
    let (status, partial_sibling, _) = post_context(
        port,
        &json!({
            "snapshot_id": pin,
            "items": [
                {"kind": "symbol_details", "symbol_id": ctrl.limit_five, "max_source_read_bytes": 1},
                {"kind": "symbol_details", "symbol_id": scip_api_id}
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "{partial_sibling}");
    assert_eq!(partial_sibling["items"][0]["ok"], true);
    assert_eq!(
        partial_sibling["items"][0]["data"]["partial"]["reason"],
        "source_read_budget"
    );
    assert!(partial_sibling["items"][0]["data"]["locations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(partial_sibling["items"][1]["ok"], true);
    assert_eq!(partial_sibling["items"][1]["data"], get_default.1);
    assert_eq!(partial_sibling["work"]["symbol_details_items_ok"], 2);
    assert_eq!(
        partial_sibling["work"]["file_bytes_read"].as_u64().unwrap(),
        header_len + impl_len
    );

    // Mixed batch source-byte conservation across the seven old kinds plus
    // symbol_details: combined work.file_bytes_read equals the exact sum of
    // isolated-item actual bytes.
    let mixed_items = vec![
        json!({"kind": "file", "path": HEADER_PATH, "start_line": 0, "end_line": 1}),
        json!({"kind": "search", "q": "api_fn", "limit": 5}),
        json!({"kind": "symbol_location", "symbol_id": l1_api_id}),
        json!({"kind": "refs", "symbol_id": scip_api_id, "limit": 10}),
        json!({"kind": "relationships", "symbol_id": scip_api_id, "direction": "outgoing"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": scip_api_id, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"kind": "symbol_details", "symbol_id": scip_api_id}),
    ];
    let mut isolated_total = 0u64;
    for item in &mixed_items {
        let (status, isolated, _) =
            post_context(port, &json!({"snapshot_id": pin, "items": [item]})).await;
        assert_eq!(status, 200, "{isolated}");
        assert_eq!(isolated["items"][0]["ok"], true, "{isolated}");
        isolated_total += isolated["work"]["file_bytes_read"].as_u64().unwrap();
    }
    let mixed_args = json!({"snapshot_id": pin, "items": mixed_items});
    let (status, mixed_batch, mixed_raw_len) = post_context(port, &mixed_args).await;
    assert_eq!(status, 200, "{mixed_batch}");
    assert_eq!(
        mixed_batch["response_bytes"].as_u64().unwrap() as usize,
        mixed_raw_len
    );
    assert_eq!(mixed_batch["complete"], true);
    assert_eq!(mixed_batch["work"]["successful_items"], 7);
    assert_eq!(mixed_batch["work"]["symbol_details_items_ok"], 1);
    assert_eq!(
        mixed_batch["work"]["file_bytes_read"].as_u64().unwrap(),
        isolated_total,
        "mixed batch source bytes must equal the sum of isolated items"
    );
    assert_eq!(mixed_batch["items"][6]["data"], get_default.1);

    // Wrong pin is batch-level 409 before item work (even with semantic invalid
    // items); structurally invalid requests are request-level 400 before any
    // item work and never return 200 partial data.
    let wrong_args = json!({
        "snapshot_id": fx.gen_a,
        "items": [{"kind": "symbol_details", "symbol_id": 0, "location_limit": 0}]
    });
    let (status, wrong, _) = post_context(port, &wrong_args).await;
    assert_eq!(status, 409, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert_eq!(wrong["retryable"], false);
    assert!(!wrong.to_string().contains("symbol_details_items_ok"));
    let structural_cases = vec![
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": null}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": "1"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": true}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1.5}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1.0}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 9223372036854775808u64}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": serde_json::from_str::<Value>("-9223372036854775809").unwrap()}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": null}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": -1}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": 1.5}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": "1"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": true}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "max_output_bytes": null}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "max_source_read_bytes": null}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "max_source_read_bytes": {}}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "snapshot_id": pin}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "root": "/tmp"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "path": HEADER_PATH}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "origin": "o1"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "cursor": "x"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "extra": 1}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": 1}, {"kind": "symbol_details"}]}),
        json!({"snapshot_id": pin, "items": [{"kind": "symbol_details_v2", "symbol_id": 1}]}),
    ];
    for bad in structural_cases {
        let (status, error, _) = post_context(port, &bad).await;
        assert_eq!(status, 400, "{bad}: {error}");
        assert_eq!(error["code"], "bad_request", "{bad}: {error}");
        assert_eq!(error["retryable"], false);
        assert!(error.get("items").is_none(), "{bad}: {error}");
    }
    for (label, raw_item) in [
        (
            "float lexeme",
            r#"{"snapshot_id":"S","items":[{"kind":"symbol_details","symbol_id":1.0}]}"#,
        ),
        (
            "exponent lexeme",
            r#"{"snapshot_id":"S","items":[{"kind":"symbol_details","symbol_id":1e2}]}"#,
        ),
        (
            "option float lexeme",
            r#"{"snapshot_id":"S","items":[{"kind":"symbol_details","symbol_id":1,"location_limit":1.0}]}"#,
        ),
        (
            "option exponent lexeme",
            r#"{"snapshot_id":"S","items":[{"kind":"symbol_details","symbol_id":1,"max_source_read_bytes":1e2}]}"#,
        ),
        (
            "option out-of-usize",
            r#"{"snapshot_id":"S","items":[{"kind":"symbol_details","symbol_id":1,"location_limit":18446744073709551616}]}"#,
        ),
    ] {
        let raw = raw_item.replace("\"S\"", &format!("\"{}\"", query_encode(&pin)));
        let (status, error, _) = post_context_raw(port, raw.as_bytes()).await;
        assert_eq!(status, 400, "{label}: {error}");
        assert_eq!(error["code"], "bad_request", "{label}: {error}");
        assert_eq!(error["retryable"], false);
        assert!(error.get("items").is_none(), "{label}: {error}");
    }

    stop_router(handle).await;
    fx.assert_readonly_unchanged();
    let _ = (file_local_id, ctrl.long_signature, ctrl.long_role);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_details_context_batch_response_cap_typed_error_and_skipped() {
    let mut fx = Fixture::new();
    let ctrl = inject_controlled(&fx.index, &fx.gen_b);
    {
        let conn = Connection::open(generation_db(&fx.index, &fx.gen_b)).unwrap();
        let big_signature = "S".repeat(180_000);
        conn.execute(
            "UPDATE symbols SET signature=?1 WHERE id=?2",
            params![big_signature, ctrl.long_signature],
        )
        .unwrap();
    }
    fx.index_baseline = fingerprint_tree(&fx.index);
    let (port, handle) = start_router(&fx.index, &fx.gen_b).await;
    let pin = fx.gen_b.clone();
    let (status, single) = get_json(port, &details_uri(&pin, ctrl.long_signature, "")).await;
    assert_eq!(status, 200, "{single}");
    let single_core = single["output_bytes"].as_u64().unwrap();
    assert!(single_core > 180_000, "{single_core}");
    assert!(single_core <= 262_144, "{single_core}");
    assert_eq!(single["work"]["line_index_bytes_scanned"], 0);
    let items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "symbol_details", "symbol_id": ctrl.long_signature}))
        .collect();
    let (status, batch, raw_len) =
        post_context(port, &json!({"snapshot_id": pin, "items": items})).await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["response_bytes"].as_u64().unwrap() as usize, raw_len);
    assert!(raw_len <= 2 * 1024 * 1024, "raw_len={raw_len}");
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true);
    assert_eq!(batch["limit_status"]["kind"], "response_bytes");
    assert_eq!(batch["limit_status"]["limit"], 2 * 1024 * 1024);
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    let mut ok_count = 0usize;
    let mut saw_limit_error = false;
    for (index, item) in out.iter().enumerate() {
        assert_eq!(item["index"], index);
        if item["ok"] == true {
            assert!(
                item["data"]["output_bytes"].as_u64().unwrap() > 180_000,
                "{item}"
            );
            assert_eq!(item["data"], single);
            ok_count += 1;
        } else {
            assert!(item.get("data").is_none(), "{item}");
            assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
            assert_eq!(item["error"]["limit"]["kind"], "response_bytes", "{item}");
            assert_eq!(
                item["error"]["limit"]["limit"],
                2 * 1024 * 1024u64,
                "{item}"
            );
            saw_limit_error = true;
        }
    }
    assert!((1..16).contains(&ok_count), "ok_count={ok_count}");
    assert!(saw_limit_error);
    assert_eq!(batch["work"]["successful_items"], ok_count);
    assert_eq!(batch["work"]["symbol_details_items_ok"], ok_count);
    assert_eq!(batch["work"]["file_bytes_read"], 0);
    assert_eq!(
        batch["work"]["successful_items"].as_u64().unwrap()
            + batch["work"]["failed_items"].as_u64().unwrap()
            + batch["work"]["skipped_items"].as_u64().unwrap(),
        16
    );
    stop_router(handle).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symbol_details_context_large_item_cap_cannot_bypass_batch_8m_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_git_repo(&repo);
    let mut content = String::from("int big_symbol(void) { return 1; }\n");
    const FILE_LEN: usize = 4 * 1024 * 1024;
    while content.len() < FILE_LEN - 1 {
        content.push_str("// padding for exact source work budget exercise\n");
    }
    content.truncate(FILE_LEN - 1);
    content.push('\n');
    assert_eq!(content.len(), FILE_LEN);
    write_bytes(&repo, "src/big.c", content.as_bytes());
    commit_fixture(&repo, "fixture big source", "1700030000 +0000");
    let report = build_index(&IndexOptions::new(&repo, &index)).unwrap();
    assert!(!report.noop);
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let big_symbol_id: i64 = {
        let conn = Connection::open(generation_db(&index, &generation)).unwrap();
        conn.query_row(
            "SELECT id FROM symbols WHERE name='big_symbol' ORDER BY id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let (port, handle) = start_router(&index, &generation).await;
    let args = json!({
        "snapshot_id": generation,
        "items": [
            {"kind": "file", "path": "src/big.c", "start_line": 0, "end_line": 1},
            {"kind": "symbol_details", "symbol_id": big_symbol_id, "max_source_read_bytes": 67108864},
            {"kind": "symbol_details", "symbol_id": big_symbol_id, "max_source_read_bytes": 67108864},
            {"kind": "symbol_details", "symbol_id": big_symbol_id}
        ]
    });
    let (status, batch, _) = post_context(port, &args).await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true);
    assert_eq!(batch["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(batch["limit_status"]["limit"], 8 * 1024 * 1024u64);
    assert_eq!(batch["limit_status"]["used"], 8 * 1024 * 1024u64);
    let items = batch["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["ok"], true, "{}", items[0]);
    assert_eq!(items[1]["ok"], true, "{}", items[1]);
    assert_eq!(items[1]["data"]["max_source_read_bytes"], 67108864);
    assert_eq!(
        items[1]["data"]["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap(),
        FILE_LEN as u64
    );
    assert_eq!(items[2]["ok"], false, "{}", items[2]);
    assert_eq!(items[2]["error"]["code"], "batch_limit_exceeded");
    assert_eq!(items[2]["error"]["limit"]["kind"], "request_work_bytes");
    assert_eq!(items[2]["error"]["limit"]["used"], 8 * 1024 * 1024u64);
    assert!(items[2].get("data").is_none());
    for item in &items[2..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item.get("data").is_none(), "{item}");
    }
    assert_eq!(batch["work"]["successful_items"], 2);
    assert_eq!(batch["work"]["failed_items"], 1);
    assert_eq!(batch["work"]["skipped_items"], 1);
    assert_eq!(batch["work"]["symbol_details_items_ok"], 1);
    assert_eq!(
        batch["work"]["file_bytes_read"].as_u64().unwrap(),
        8 * 1024 * 1024u64,
        "large 64 MiB item cap must not bypass the outer 8 MiB batch work cap"
    );
    assert_eq!(items[0]["index"], 0);
    assert_eq!(items[1]["index"], 1);
    assert_eq!(items[2]["index"], 2);
    assert_eq!(items[3]["index"], 3);
    // Direct GET of this symbol works independently (no shared batch budget)
    // and scans the full file under its own default 8 MiB cap.
    let (status, direct) = get_json(port, &details_uri(&generation, big_symbol_id, "")).await;
    assert_eq!(status, 200, "{direct}");
    assert_eq!(direct["locations_status"], "located");
    assert!(direct["work"]["line_index_bytes_scanned"].as_u64().unwrap() >= FILE_LEN as u64);
    // A single item with 64 MiB cap succeeds alone within the 8 MiB batch cap.
    let (status, alone, _) = post_context(
        port,
        &json!({
            "snapshot_id": generation,
            "items": [{"kind": "symbol_details", "symbol_id": big_symbol_id, "max_source_read_bytes": 67108864}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{alone}");
    assert_eq!(alone["complete"], true, "{alone}");
    assert_eq!(alone["items"][0]["ok"], true);
    assert_eq!(
        alone["work"]["file_bytes_read"].as_u64().unwrap(),
        FILE_LEN as u64
    );

    stop_router(handle).await;
}
