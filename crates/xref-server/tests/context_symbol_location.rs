//! Real TCP/Git/SCIP contract tests for the bounded context
//! `symbol_location` item (#270).
//!
//! Uses real temporary Git A/B generations, real SCIP imports, real loaded
//! generation SQLite databases and a real loopback HTTP server. The independent
//! oracle reads raw SQLite rows plus raw `git show <commit>:<path>` blobs; no
//! query goes through the worktree or another generation.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::SearcherPool;
use xref_index::store::Store;
use xref_index::MAX_SYMBOL_LOCATION_ROWS;

const CRLF_A: &str =
    "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";
const CRLF_B: &str =
    "// B é\r\n// é\r\n/* é */ int alpha(void) { return 2; }\r\nint beta(void) { return 3; }\r\n";
const NONBMP_A: &str = "/* 😀 */ int emoji_fn(void) { return 1; }\r\n";
const NONBMP_B: &str = "// B 😀\r\n/* 😀 */ int emoji_fn(void) { return 2; }\r\n";
const DEMO_A: &str =
    "int gen_symbol(void) { return 0; }\nint caller(void) { return gen_symbol(); }\n";
const DEMO_B: &str = "// generation B shifted header\nint gen_symbol(void) { return 1; }\nint caller(void) { return gen_symbol(); }\n";
const DUAL_A_A: &str = "int same_name(void) { return 11; }\n";
const DUAL_A_B: &str = "/* B */\nint same_name(void) { return 21; }\n";
const DUAL_B_A: &str = "int same_name(void) { return 12; }\n";
const DUAL_B_B: &str = "/* B */\nint same_name(void) { return 22; }\n";
const ORIGIN_A: &str = "origin-A";
const ORIGIN_B: &str = "origin-B";
const EXTERNAL_RAW: &str = "cxx . external/ CtxMissing#";

fn git(root: &Path, args: &[&str]) -> String {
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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &[
            "config",
            "user.email",
            "context-symbol-location@example.test",
        ],
    );
    git(
        root,
        &["config", "user.name", "Context Symbol Location Test"],
    );
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn scip_bytes(repo: &Path, origin: &str) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };
    let source = format!("cxx . demo/ CtxSource{origin}#");
    let doc = Document {
        relative_path: "src/demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 3],
            symbol: source.clone(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: source,
            relationships: vec![Relationship {
                symbol: EXTERNAL_RAW.into(),
                is_reference: true,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", repo.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn import_scip_origin(repo: &Path, index: &Path, scip_dir: &Path, variant: &str, origin: &str) {
    let scip_path = scip_dir.join(format!("ctx-{variant}-{origin}.scip"));
    fs::write(&scip_path, scip_bytes(repo, origin)).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path,
        origin: origin.to_string(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
}

fn build_generation(repo: &Path, index: &Path, scip_dir: &Path, variant: &str) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published base generation");
    import_scip_origin(repo, index, scip_dir, variant, ORIGIN_A);
    import_scip_origin(repo, index, scip_dir, variant, ORIGIN_B);
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn db_path(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn symbol_id_for(index: &Path, generation: &str, name: &str, path: &str) -> i64 {
    let conn =
        Connection::open_with_flags(db_path(index, generation), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    conn.query_row(
        "SELECT s.id FROM symbols s
         JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name=?1 AND f.path=?2
         ORDER BY s.id ASC LIMIT 1",
        params![name, path],
        |row| row.get(0),
    )
    .unwrap_or_else(|error| panic!("missing {name} in {path}: {error}"))
}

fn external_symbol_id(index: &Path, generation: &str) -> i64 {
    let conn =
        Connection::open_with_flags(db_path(index, generation), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    conn.query_row(
        "SELECT id FROM symbols WHERE scheme='scip' AND kind='external' ORDER BY id ASC LIMIT 1",
        [],
        |row| row.get(0),
    )
    .expect("SCIP external identity")
}

fn fingerprint_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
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
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let name_string = name.to_string_lossy();
            if name_string.ends_with("-wal") || name_string.ends_with("-shm") {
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

fn tree_snapshot_excluding(root: &Path, excluded: &[&str]) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, excluded: &[&str], out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read_dir {}: {error}", dir.display()))
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if excluded
                .iter()
                .any(|ex| name_text == *ex || name_text.ends_with(ex))
            {
                continue;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, excluded, out);
            } else {
                out.insert(rel, fs::read(path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, excluded, &mut out);
    out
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

async fn start_router(app: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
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

async fn start_default_http(index: &Path, generation: &str) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    start_router(app).await
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subsequence(data, b"\r\n").expect("chunk size line");
        let line = std::str::from_utf8(&data[..line_end]).expect("chunk size UTF-8");
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .expect("hex chunk size");
        data = &data[line_end + 2..];
        if size == 0 {
            return out;
        }
        assert!(data.len() >= size + 2, "chunk body truncated");
        out.extend_from_slice(&data[..size]);
        assert_eq!(&data[size..size + 2], b"\r\n");
        data = &data[size + 2..];
    }
}

async fn http_raw(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
) -> (u16, Vec<u8>, Value) {
    let headers = match body {
        Some(bytes) => format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        ),
        None => format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        ),
    };
    let (status, body_bytes) = tokio::time::timeout(Duration::from_secs(30), async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(headers.as_bytes()).await.unwrap();
        if let Some(bytes) = body {
            stream.write_all(bytes).await.unwrap();
        }
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP header end");
        let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
        let status = headers_text
            .split("\r\n")
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .expect("HTTP status");
        let mut chunked = false;
        let mut content_length = None;
        for line in headers_text.split("\r\n").skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim();
                if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                    chunked = true;
                }
                if name == "content-length" {
                    content_length = value.parse::<usize>().ok();
                }
            }
        }
        let mut body_bytes = raw[header_end + 4..].to_vec();
        if chunked {
            body_bytes = decode_chunked(&body_bytes);
        } else if let Some(length) = content_length {
            assert!(body_bytes.len() >= length, "HTTP body truncated");
            body_bytes.truncate(length);
        }
        (status, body_bytes)
    })
    .await
    .expect("HTTP request timed out");
    let value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
    (status, body_bytes, value)
}

async fn http_get(port: u16, target: &str) -> (u16, Value) {
    let (status, _raw, value) = http_raw(port, "GET", target, None).await;
    (status, value)
}

async fn http_post_raw(port: u16, raw: &[u8]) -> (u16, Vec<u8>, Value) {
    http_raw(port, "POST", "/api/v1/context", Some(raw)).await
}

async fn http_post(port: u16, body: &Value) -> (u16, Vec<u8>, Value) {
    http_post_raw(port, &serde_json::to_vec(body).unwrap()).await
}

fn location_uri(snapshot: &str, symbol_id: i64) -> String {
    format!(
        "/api/v1/symbols/location?snapshot_id={}&symbol_id={symbol_id}",
        query_encode(snapshot)
    )
}

fn raw_git_blob(
    cache: &mut HashMap<(String, String), Option<Vec<u8>>>,
    repo: &Path,
    commit: &str,
    path: &str,
) -> Option<Vec<u8>> {
    let key = (commit.to_string(), path.to_string());
    if let Some(value) = cache.get(&key) {
        return value.clone();
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .ok()?;
    let value = output.status.success().then_some(output.stdout);
    cache.insert(key, value.clone());
    value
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

fn oracle_utf16_col(bytes: &[u8], offset: usize) -> u32 {
    let text = std::str::from_utf8(bytes).unwrap();
    let prefix = &text[..offset];
    let line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    text[line_start..offset].encode_utf16().count() as u32 + 1
}

#[derive(Debug, PartialEq, Eq)]
struct OracleLocation {
    location_id: i64,
    path: String,
    role: String,
    start_byte: u32,
    end_byte: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct OracleIdentity {
    snapshot_id: String,
    symbol_id: i64,
    name: String,
    scheme: String,
    kind: String,
    lang: String,
    container: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum OracleResolution {
    Unknown,
    NoReadable(OracleIdentity),
    Located(OracleIdentity, OracleLocation),
    LimitExceeded { snapshot_id: String, symbol_id: i64 },
}

fn oracle_resolution(
    repo: &Path,
    index: &Path,
    generation: &str,
    commit: &str,
    symbol_id: i64,
) -> OracleResolution {
    let conn =
        Connection::open_with_flags(db_path(index, generation), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let identity_row: Option<(i64, String, String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT id,name,scheme,kind,lang,container FROM symbols WHERE id=?1",
            params![symbol_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .unwrap();
    let Some((id, name, scheme, kind, lang, container)) = identity_row else {
        return OracleResolution::Unknown;
    };
    let identity = OracleIdentity {
        snapshot_id: generation.to_string(),
        symbol_id: id,
        name,
        scheme,
        kind,
        lang,
        container,
    };
    let mut stmt = conn
        .prepare(
            "SELECT l.id,l.file_id,l.role,l.start_byte,l.end_byte,l.line,l.col,l.end_line,l.end_col, \
                    f.path,f.size \
             FROM symbol_locations l LEFT JOIN files f ON f.id=l.file_id \
             WHERE l.symbol_id=?1 ORDER BY l.id ASC LIMIT 4097",
        )
        .unwrap();
    let mut rows = stmt.query(params![symbol_id]).unwrap();
    let mut accessed = 0usize;
    let mut chosen: Option<OracleLocation> = None;
    let mut cache: HashMap<(String, String), Option<Vec<u8>>> = HashMap::new();
    while let Some(row) = rows.next().unwrap() {
        if accessed == MAX_SYMBOL_LOCATION_ROWS {
            return OracleResolution::LimitExceeded {
                snapshot_id: generation.to_string(),
                symbol_id,
            };
        }
        accessed += 1;
        let location_id: i64 = row.get(0).unwrap();
        let role: String = row.get(2).unwrap();
        let start_i: i64 = row.get(3).unwrap();
        let end_i: i64 = row.get(4).unwrap();
        let line_i: i64 = row.get(5).unwrap();
        let col_i: i64 = row.get(6).unwrap();
        let end_line_i: i64 = row.get(7).unwrap();
        let end_col_i: i64 = row.get(8).unwrap();
        let db_path: Option<String> = row.get(9).unwrap();
        let db_size: Option<i64> = row.get(10).unwrap();
        let valid = (|| -> Option<OracleLocation> {
            if role.is_empty() || role.contains('\0') || role.chars().any(char::is_control) {
                return None;
            }
            let start = u32::try_from(start_i).ok()?;
            let end = u32::try_from(end_i).ok()?;
            let line = u32::try_from(line_i).ok()?;
            let col = u32::try_from(col_i).ok()?;
            let end_line = u32::try_from(end_line_i).ok()?;
            let end_col = u32::try_from(end_col_i).ok()?;
            if start >= end
                || line == 0
                || col == 0
                || end_line == 0
                || end_col == 0
                || end_line < line
            {
                return None;
            }
            if end_line == line && end_col <= col {
                return None;
            }
            let path = db_path?;
            let size_i = db_size?;
            if size_i < 0 || !oracle_safe_path(&path) {
                return None;
            }
            let blob = raw_git_blob(&mut cache, repo, commit, &path)?;
            if blob.len() as i64 != size_i {
                return None;
            }
            let start_u = start as usize;
            let end_u = end as usize;
            if end_u > blob.len()
                || !oracle_boundary(&blob, start_u)
                || !oracle_boundary(&blob, end_u)
            {
                return None;
            }
            if oracle_line_col(&blob, start_u) != (line, col)
                || oracle_line_col(&blob, end_u) != (end_line, end_col)
            {
                return None;
            }
            Some(OracleLocation {
                location_id,
                path,
                role: role.clone(),
                start_byte: start,
                end_byte: end,
                line,
                col,
                end_line,
                end_col,
            })
        })();
        let Some(location) = valid else {
            continue;
        };
        if location.role == "definition" {
            return OracleResolution::Located(identity, location);
        }
        let replace = match &chosen {
            None => true,
            Some(current) => {
                let new_priority = if location.role == "declaration" {
                    1u8
                } else {
                    2u8
                };
                let current_priority = if current.role == "declaration" {
                    1u8
                } else {
                    2u8
                };
                (new_priority, location.location_id) < (current_priority, current.location_id)
            }
        };
        if replace {
            chosen = Some(location);
        }
    }
    match chosen {
        Some(location) => OracleResolution::Located(identity, location),
        None => OracleResolution::NoReadable(identity),
    }
}

fn oracle_identity_json(identity: &OracleIdentity) -> Value {
    json!({
        "snapshot_id": &identity.snapshot_id,
        "symbol_id": identity.symbol_id,
        "name": &identity.name,
        "scheme": &identity.scheme,
        "kind": &identity.kind,
        "lang": &identity.lang,
        "container": &identity.container,
    })
}

fn oracle_body(resolution: &OracleResolution) -> Value {
    match resolution {
        OracleResolution::Located(identity, location) => {
            let mut body = oracle_identity_json(identity);
            let object = body.as_object_mut().unwrap();
            object.insert("status".to_string(), json!("located"));
            object.insert(
                "location".to_string(),
                json!({
                    "location_id": location.location_id,
                    "path": &location.path,
                    "role": &location.role,
                    "start_byte": location.start_byte,
                    "end_byte": location.end_byte,
                    "line": location.line,
                    "col": location.col,
                    "end_line": location.end_line,
                    "end_col": location.end_col,
                }),
            );
            body
        }
        OracleResolution::NoReadable(identity) => {
            let mut body = oracle_identity_json(identity);
            body.as_object_mut()
                .unwrap()
                .insert("status".to_string(), json!("no_readable_location"));
            body
        }
        _ => panic!("no 200 oracle body for {resolution:?}"),
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    commit_a: String,
    commit_b: String,
    gen_symbol_id: i64,
    same_a_id: i64,
    same_b_id: i64,
    alpha_id: i64,
    emoji_id: i64,
    external_id: i64,
    cap_4096_id: i64,
    cap_4097_id: i64,
    big_identity_id: i64,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, Vec<u8>>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        let scip_dir = root.join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);
        write(&repo, "src/demo.c", DEMO_A.as_bytes());
        write(&repo, "src/dual_a.c", DUAL_A_A.as_bytes());
        write(&repo, "src/dual_b.c", DUAL_B_A.as_bytes());
        write(&repo, "src/crlf_utf8.c", CRLF_A.as_bytes());
        write(&repo, "src/nonbmp.c", NONBMP_A.as_bytes());
        let commit_a = commit_all(&repo, "generation A");
        let gen_a = build_generation(&repo, &index, &scip_dir, "A");

        write(&repo, "src/demo.c", DEMO_B.as_bytes());
        write(&repo, "src/dual_a.c", DUAL_A_B.as_bytes());
        write(&repo, "src/dual_b.c", DUAL_B_B.as_bytes());
        write(&repo, "src/crlf_utf8.c", CRLF_B.as_bytes());
        write(&repo, "src/nonbmp.c", NONBMP_B.as_bytes());
        let commit_b = commit_all(&repo, "generation B");
        let gen_b = build_generation(&repo, &index, &scip_dir, "B");
        assert_ne!(gen_a, gen_b);

        let gen_symbol_a = symbol_id_for(&index, &gen_a, "gen_symbol", "src/demo.c");
        let gen_symbol_b = symbol_id_for(&index, &gen_b, "gen_symbol", "src/demo.c");
        assert_eq!(
            gen_symbol_a, gen_symbol_b,
            "fixture expects the same bare symbol_id across A/B generations"
        );
        let same_a_a = symbol_id_for(&index, &gen_a, "same_name", "src/dual_a.c");
        let same_b_a = symbol_id_for(&index, &gen_a, "same_name", "src/dual_b.c");
        assert_eq!(
            same_a_a,
            symbol_id_for(&index, &gen_b, "same_name", "src/dual_a.c")
        );
        assert_eq!(
            same_b_a,
            symbol_id_for(&index, &gen_b, "same_name", "src/dual_b.c")
        );
        assert_ne!(same_a_a, same_b_a);
        let alpha_a = symbol_id_for(&index, &gen_a, "alpha", "src/crlf_utf8.c");
        assert_eq!(
            alpha_a,
            symbol_id_for(&index, &gen_b, "alpha", "src/crlf_utf8.c")
        );
        let emoji_a = symbol_id_for(&index, &gen_a, "emoji_fn", "src/nonbmp.c");
        assert_eq!(
            emoji_a,
            symbol_id_for(&index, &gen_b, "emoji_fn", "src/nonbmp.c")
        );
        let external_a = external_symbol_id(&index, &gen_a);
        let external_b = external_symbol_id(&index, &gen_b);
        assert_eq!(external_a, external_b, "SCIP external identity id stable");

        // Controlled 4096/4097 candidate rows and a large-identity symbol are
        // injected only into the copied fixture SQLite B generation (read-only
        // requests must not modify anything).
        let db_b = db_path(&index, &gen_b);
        let (cap_4096_id, cap_4097_id, big_identity_id) = {
            let mut store = Store::open_rw(&db_b).unwrap();
            let valid: (i64, i64, i64, i64, i64, i64, i64) = store
                .conn()
                .query_row(
                    "SELECT file_id,start_byte,end_byte,line,col,end_line,end_col
                     FROM symbol_locations WHERE symbol_id=?1 ORDER BY id ASC LIMIT 1",
                    params![gen_symbol_b],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .unwrap();
            let add_symbol = |store: &mut Store, key: &str, container: Option<&str>| -> i64 {
                store
                    .upsert_symbol(
                        "l1", key, None, "c", key, "function", container, None, None, None, false,
                        "l1",
                    )
                    .unwrap()
            };
            let cap_4096_id = add_symbol(&mut store, "ctx_cap_4096", None);
            let cap_4097_id = add_symbol(&mut store, "ctx_cap_4097", None);
            let big_container = "c".repeat(160_000);
            let big_identity_id = add_symbol(&mut store, "ctx_big_identity", Some(&big_container));
            let conn = store.conn();
            conn.execute_batch("BEGIN").unwrap();
            {
                let mut invalid = conn
                    .prepare(
                        "INSERT INTO symbol_locations
                         (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                         VALUES(?1,?2,0,3,1,1,1,4,'','l1')",
                    )
                    .unwrap();
                for _ in 0..MAX_SYMBOL_LOCATION_ROWS - 1 {
                    invalid.execute(params![cap_4096_id, valid.0]).unwrap();
                }
                for _ in 0..MAX_SYMBOL_LOCATION_ROWS {
                    invalid.execute(params![cap_4097_id, valid.0]).unwrap();
                }
                let mut valid_decl = conn
                    .prepare(
                        "INSERT INTO symbol_locations
                         (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'declaration','l1')",
                    )
                    .unwrap();
                // 4095 invalid + 1 valid declaration == exactly 4096 rows.
                valid_decl
                    .execute(params![
                        cap_4096_id,
                        valid.0,
                        valid.1,
                        valid.2,
                        valid.3,
                        valid.4,
                        valid.5,
                        valid.6
                    ])
                    .unwrap();
                // 4096 invalid + 1 valid declaration == 4097 rows; the 4097th
                // valid row must not be silently skipped.
                valid_decl
                    .execute(params![
                        cap_4097_id,
                        valid.0,
                        valid.1,
                        valid.2,
                        valid.3,
                        valid.4,
                        valid.5,
                        valid.6
                    ])
                    .unwrap();
                let mut valid_def = conn
                    .prepare(
                        "INSERT INTO symbol_locations
                         (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'definition','l1')",
                    )
                    .unwrap();
                valid_def
                    .execute(params![
                        big_identity_id,
                        valid.0,
                        valid.1,
                        valid.2,
                        valid.3,
                        valid.4,
                        valid.5,
                        valid.6
                    ])
                    .unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
            (cap_4096_id, cap_4097_id, big_identity_id)
        };

        // Dirty/untracked live worktree content after fixed B build; never read.
        write(
            &repo,
            "src/demo.c",
            b"int dirty_only_marker(void) { return 99; }\n",
        );
        write(
            &repo,
            "src/dirty_untracked.c",
            b"int dirty_untracked(void) { return 98; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot_excluding(&repo, &[".git"]);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            commit_a,
            commit_b,
            gen_symbol_id: gen_symbol_b,
            same_a_id: same_a_a,
            same_b_id: same_b_a,
            alpha_id: alpha_a,
            emoji_id: emoji_a,
            external_id: external_b,
            cap_4096_id,
            cap_4097_id,
            big_identity_id,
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
        assert_eq!(
            tree_snapshot_excluding(&self.repo, &[".git"]),
            self.repo_baseline
        );
        assert!(!self.repo.join(".git").join("index.lock").exists());
    }
}

async fn assert_direct_get_and_context_match_oracle(
    fx: &Fixture,
    port: u16,
    snapshot: &str,
    commit: &str,
    symbol_id: i64,
) -> Value {
    let resolution = oracle_resolution(&fx.repo, &fx.index, snapshot, commit, symbol_id);
    let expected_bytes_read = match &resolution {
        OracleResolution::Located(identity, location) => {
            assert_eq!(identity.snapshot_id, snapshot);
            assert_eq!(identity.symbol_id, symbol_id);
            assert!(oracle_safe_path(&location.path));
            let mut cache = HashMap::new();
            raw_git_blob(&mut cache, &fx.repo, commit, &location.path)
                .unwrap_or_else(|| panic!("missing raw blob {}", location.path))
                .len() as u64
        }
        OracleResolution::NoReadable(identity) => {
            assert_eq!(identity.snapshot_id, snapshot);
            assert_eq!(identity.symbol_id, symbol_id);
            0
        }
        other => panic!("unexpected oracle resolution for 200 symbol_location: {other:?}"),
    };
    let expected = oracle_body(&resolution);
    let (get_status, get_body) = http_get(port, &location_uri(snapshot, symbol_id)).await;
    assert_eq!(get_status, 200, "GET location {symbol_id}: {get_body}");
    assert_eq!(
        get_body, expected,
        "GET vs raw SQLite/Git oracle for {symbol_id}"
    );
    let (status, raw, batch) = http_post(
        port,
        &json!({
            "snapshot_id": snapshot,
            "items": [
                {"kind": "symbol_location", "symbol_id": symbol_id}
            ]
        }),
    )
    .await;
    assert_eq!(
        status,
        200,
        "context {}: {batch}",
        String::from_utf8_lossy(&raw)
    );
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len(),
        "{batch}"
    );
    assert_eq!(batch["items"][0]["ok"], true, "{batch}");
    assert_eq!(batch["items"][0]["kind"], "symbol_location", "{batch}");
    assert_eq!(
        batch["items"][0]["data"], get_body,
        "context data must be field-equal to GET for {symbol_id}"
    );
    assert_eq!(batch["items"][0]["data"], expected, "{batch}");
    assert_eq!(batch["work"]["symbol_location_items_ok"], 1, "{batch}");
    assert_eq!(batch["work"]["successful_items"], 1, "{batch}");
    assert_eq!(
        batch["work"]["file_bytes_read"], expected_bytes_read,
        "context symbol_location must charge the real line-index scan bytes: {batch}"
    );
    get_body
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_symbol_location_large_file_repeated_items_shared_budget_and_early_no_read() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let make_large = |value: u8| {
        let mut bytes = Vec::with_capacity(1024 * 1024 + 128);
        bytes.extend_from_slice(b"/* ");
        bytes.extend(std::iter::repeat_n(b'x', 1024 * 1024));
        bytes.extend_from_slice(b" */\n");
        bytes.extend_from_slice(
            format!("int large_symbol(void) {{ return {value}; }}\n").as_bytes(),
        );
        bytes
    };
    let large_a = make_large(1);
    write(&repo, "src/large.c", &large_a);
    let _a = commit_all(&repo, "large generation A");
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen_a = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let large_b = make_large(2);
    write(&repo, "src/large.c", &large_b);
    let _b = commit_all(&repo, "large generation B");
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen_b = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let file_size = large_b.len() as u64;
    let symbol_a = symbol_id_for(&index, &gen_a, "large_symbol", "src/large.c");
    let symbol_b = symbol_id_for(&index, &gen_b, "large_symbol", "src/large.c");
    let (port_a, server_a) = start_default_http(&index, &gen_a).await;
    let (port_b, server_b) = start_default_http(&index, &gen_b).await;

    // Direct GET remains un-budgeted and returns the same data as context;
    // each context located item really scans the ~1 MiB pinned file to build
    // its line index, so 7 items fit and the 8th is rejected before scanning.
    for (port, pin, symbol_id) in [
        (port_a, gen_a.as_str(), symbol_a),
        (port_b, gen_b.as_str(), symbol_b),
    ] {
        let (get_status, direct) = http_get(port, &location_uri(pin, symbol_id)).await;
        assert_eq!(get_status, 200, "{direct}");
        let items: Vec<Value> = (0..10)
            .map(|_| json!({"kind": "symbol_location", "symbol_id": symbol_id}))
            .collect();
        let (status, raw, batch) =
            http_post(port, &json!({"snapshot_id": pin, "items": items})).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(batch["complete"], false, "{batch}");
        assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
        assert_eq!(
            batch["limit_status"]["kind"], "request_work_bytes",
            "{batch}"
        );
        assert_eq!(batch["limit_status"]["limit"], 8 * 1024 * 1024);
        assert_eq!(batch["limit_status"]["used"], 7 * file_size);
        let out = batch["items"].as_array().unwrap();
        assert_eq!(out.len(), 10, "{batch}");
        for item in &out[..7] {
            assert_eq!(item["ok"], true, "{item}");
            assert_eq!(item["kind"], "symbol_location", "{item}");
            assert_eq!(item["data"], direct, "{item}");
        }
        assert_eq!(out[7]["ok"], false, "{}", out[7]);
        assert_eq!(
            out[7]["error"]["code"], "batch_limit_exceeded",
            "{}",
            out[7]
        );
        assert_eq!(
            out[7]["error"]["limit"],
            json!({"kind": "request_work_bytes", "limit": 8 * 1024 * 1024, "used": 7 * file_size}),
            "{}",
            out[7]
        );
        assert!(out[7].get("data").is_none(), "{}", out[7]);
        for item in &out[8..] {
            assert_eq!(item["ok"], false, "{item}");
            assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
            assert!(item["error"]["error"]
                .as_str()
                .unwrap()
                .contains("not processed"));
        }
        assert_eq!(batch["work"]["file_bytes_read"], 7 * file_size, "{batch}");
        assert_eq!(batch["work"]["symbol_location_items_ok"], 7, "{batch}");
        assert_eq!(batch["work"]["successful_items"], 7, "{batch}");
        assert_eq!(batch["work"]["failed_items"], 1, "{batch}");
        assert_eq!(batch["work"]["skipped_items"], 2, "{batch}");
        assert_eq!(batch["work"]["items_processed"], 8, "{batch}");
    }

    // A search sibling in the same batch uses 2x file bytes (candidate scan +
    // render reread), leaving room for exactly 5 located symbol_location items
    // (search 2 + symbols 5 = 7 file lengths); the next symbol is rejected
    // before scanning.
    let mut search_items = vec![json!({"kind": "search", "q": "large_symbol", "limit": 1})];
    search_items.extend((0..6).map(|_| json!({"kind": "symbol_location", "symbol_id": symbol_b})));
    let (status, raw, search_batch) = http_post(
        port_b,
        &json!({"snapshot_id": gen_b, "items": search_items}),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(search_batch["complete"], false, "{search_batch}");
    assert_eq!(
        search_batch["limit_status"]["kind"], "request_work_bytes",
        "{search_batch}"
    );
    assert_eq!(search_batch["limit_status"]["used"], 7 * file_size);
    let search_out = search_batch["items"].as_array().unwrap();
    assert_eq!(search_out.len(), 7, "{search_batch}");
    assert_eq!(search_out[0]["ok"], true, "{}", search_out[0]);
    assert_eq!(search_out[0]["kind"], "search", "{}", search_out[0]);
    for item in &search_out[1..6] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "symbol_location", "{item}");
    }
    assert_eq!(search_out[6]["ok"], false, "{}", search_out[6]);
    assert_eq!(
        search_out[6]["error"]["code"], "batch_limit_exceeded",
        "{}",
        search_out[6]
    );
    assert_eq!(
        search_out[6]["error"]["limit"]["used"],
        7 * file_size,
        "{}",
        search_out[6]
    );
    assert_eq!(
        search_batch["work"]["file_bytes_read"],
        7 * file_size,
        "{search_batch}"
    );
    assert_eq!(search_batch["work"]["search_items_ok"], 1, "{search_batch}");
    assert_eq!(
        search_batch["work"]["symbol_location_items_ok"], 5,
        "{search_batch}"
    );

    // A file sibling uses 1x file bytes; 6 located symbol_location items then
    // fill the shared 7x window and the next symbol is rejected before scan.
    let mut file_items = vec![json!({
        "kind": "file",
        "path": "src/large.c",
        "start_line": 0,
        "end_line": 1
    })];
    file_items.extend((0..7).map(|_| json!({"kind": "symbol_location", "symbol_id": symbol_b})));
    let (status, raw, file_batch) =
        http_post(port_b, &json!({"snapshot_id": gen_b, "items": file_items})).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(file_batch["complete"], false, "{file_batch}");
    assert_eq!(
        file_batch["limit_status"]["kind"], "request_work_bytes",
        "{file_batch}"
    );
    assert_eq!(file_batch["limit_status"]["used"], 7 * file_size);
    let file_out = file_batch["items"].as_array().unwrap();
    assert_eq!(file_out.len(), 8, "{file_batch}");
    assert_eq!(file_out[0]["ok"], true, "{}", file_out[0]);
    assert_eq!(file_out[0]["kind"], "file", "{}", file_out[0]);
    for item in &file_out[1..7] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "symbol_location", "{item}");
    }
    assert_eq!(file_out[7]["ok"], false, "{}", file_out[7]);
    assert_eq!(
        file_out[7]["error"]["code"], "batch_limit_exceeded",
        "{}",
        file_out[7]
    );
    assert_eq!(
        file_out[7]["error"]["limit"]["used"],
        7 * file_size,
        "{}",
        file_out[7]
    );
    assert_eq!(
        file_batch["work"]["file_bytes_read"],
        7 * file_size,
        "{file_batch}"
    );
    assert_eq!(file_batch["work"]["file_items_ok"], 1, "{file_batch}");
    assert_eq!(
        file_batch["work"]["symbol_location_items_ok"], 6,
        "{file_batch}"
    );

    // Unknown positive and legal <=0 items perform no content scan/charge at
    // all (early rejection does not fabricate source bytes).
    let early_items = vec![
        json!({"kind": "symbol_location", "symbol_id": i64::MAX}),
        json!({"kind": "symbol_location", "symbol_id": 0}),
        json!({"kind": "symbol_location", "symbol_id": -1}),
    ];
    let (status, raw, early_batch) =
        http_post(port_b, &json!({"snapshot_id": gen_b, "items": early_items})).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(early_batch["complete"], true, "{early_batch}");
    assert_eq!(early_batch["work"]["file_bytes_read"], 0, "{early_batch}");
    assert_eq!(
        early_batch["work"]["symbol_location_items_ok"], 0,
        "{early_batch}"
    );
    assert_eq!(early_batch["items"][0]["error"]["code"], "not_found");
    assert_eq!(early_batch["items"][1]["error"]["code"], "bad_request");
    assert_eq!(early_batch["items"][2]["error"]["code"], "bad_request");

    stop_router(server_a).await;
    stop_router(server_b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_symbol_location_invalid_candidates_charge_actual_scan_before_no_readable() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let content = b"int invalid_cache_symbol(void) { return 0; }\n\
int no_candidate_symbol(void) { return 1; }\n";
    write(&repo, "src/candidates.c", content);
    let _commit = commit_all(&repo, "known identities for no-readable charge contrast");
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let scanned_id = symbol_id_for(&index, &gen, "invalid_cache_symbol", "src/candidates.c");
    let no_rows_id = symbol_id_for(&index, &gen, "no_candidate_symbol", "src/candidates.c");

    // Synthetic copy of this test generation: the first known symbol keeps a
    // valid byte range and internally consistent nonzero line bounds, but
    // shifts both line and end_line by 100 so cheap checks pass and only the
    // post-scan line-index validation rejects it (resolving to successful
    // no_readable_location). The second known symbol loses every location row
    // and needs no candidate scan at all.
    {
        let conn = Connection::open(db_path(&index, &gen)).unwrap();
        let updated = conn
            .execute(
                "UPDATE symbol_locations SET line=line+100, end_line=end_line+100 WHERE symbol_id=?1",
                params![scanned_id],
            )
            .unwrap();
        assert!(updated >= 1, "expected at least one candidate row");
        let deleted = conn
            .execute(
                "DELETE FROM symbol_locations WHERE symbol_id=?1",
                params![no_rows_id],
            )
            .unwrap();
        assert!(deleted >= 1, "expected at least one location row");
    }

    let (port, server) = start_default_http(&index, &gen).await;
    let (status_scanned, direct_scanned) = http_get(port, &location_uri(&gen, scanned_id)).await;
    assert_eq!(status_scanned, 200, "{direct_scanned}");
    assert_eq!(direct_scanned["status"], "no_readable_location");
    assert!(direct_scanned.get("location").is_none());
    let (status_no_rows, direct_no_rows) = http_get(port, &location_uri(&gen, no_rows_id)).await;
    assert_eq!(status_no_rows, 200, "{direct_no_rows}");
    assert_eq!(direct_no_rows["status"], "no_readable_location");
    assert!(direct_no_rows.get("location").is_none());

    let items = vec![
        json!({"kind": "symbol_location", "symbol_id": scanned_id}),
        json!({"kind": "symbol_location", "symbol_id": no_rows_id}),
    ];
    let (status, raw, batch) = http_post(port, &json!({"snapshot_id": gen, "items": items})).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(batch["complete"], true, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 2, "{batch}");
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["kind"], "symbol_location", "{}", out[0]);
    assert_eq!(out[0]["data"], direct_scanned, "{}", out[0]);
    assert_eq!(out[0]["data"]["status"], "no_readable_location");
    assert!(out[0]["data"].get("location").is_none());
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["kind"], "symbol_location", "{}", out[1]);
    assert_eq!(out[1]["data"], direct_no_rows, "{}", out[1]);
    assert_eq!(out[1]["data"]["status"], "no_readable_location");
    assert!(out[1]["data"].get("location").is_none());
    assert_eq!(batch["work"]["symbol_location_items_ok"], 2, "{batch}");
    // Only the first item actually scans the pinned file; the second has no
    // candidate rows (never charged), and both still succeed as no_readable.
    assert_eq!(
        batch["work"]["file_bytes_read"],
        content.len() as u64,
        "{batch}"
    );
    stop_router(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_symbol_location_real_tcp_git_scip_ab_oracle_errors_and_hard_cap() {
    let fx = Fixture::new();
    let (port_a, server_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (port_b, server_b) = start_default_http(&fx.index, &fx.gen_b).await;

    // Same bare ID resolves differently per generation, matching each
    // generation's independent SQLite + raw Git blob oracle.
    let body_a = assert_direct_get_and_context_match_oracle(
        &fx,
        port_a,
        &fx.gen_a,
        &fx.commit_a,
        fx.gen_symbol_id,
    )
    .await;
    let body_b = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.gen_symbol_id,
    )
    .await;
    assert_eq!(body_a["symbol_id"], fx.gen_symbol_id);
    assert_eq!(body_b["symbol_id"], fx.gen_symbol_id);
    assert_eq!(body_a["status"], "located");
    assert_eq!(body_b["status"], "located");
    assert_eq!(body_a["location"]["path"], "src/demo.c");
    assert_eq!(body_b["location"]["path"], "src/demo.c");
    assert_ne!(
        body_a["location"]["start_byte"], body_b["location"]["start_byte"],
        "same bare ID must resolve to different generation location"
    );
    assert_ne!(body_a["location"]["line"], body_b["location"]["line"]);
    // Dirty live worktree must match neither generation.
    let dirty_direct = http_get(port_b, &location_uri(&fx.gen_b, fx.gen_symbol_id)).await;
    assert_eq!(dirty_direct.0, 200);
    assert_eq!(dirty_direct.1, body_b);
    assert_ne!(dirty_direct.1["name"], "dirty_only_marker");

    // Same-name distinct identities resolve to their own file, never merged.
    let same_a = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.same_a_id,
    )
    .await;
    let same_b = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.same_b_id,
    )
    .await;
    assert_eq!(same_a["name"], "same_name");
    assert_eq!(same_b["name"], "same_name");
    assert_eq!(same_a["location"]["path"], "src/dual_a.c");
    assert_eq!(same_b["location"]["path"], "src/dual_b.c");
    assert_ne!(same_a["symbol_id"], same_b["symbol_id"]);

    // CRLF + multibyte UTF-8 and non-BMP raw byte coordinates (not UTF-16).
    let alpha_body = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.alpha_id,
    )
    .await;
    assert_eq!(alpha_body["location"]["path"], "src/crlf_utf8.c");
    let mut blob_cache = HashMap::new();
    let alpha_blob = raw_git_blob(&mut blob_cache, &fx.repo, &fx.commit_b, "src/crlf_utf8.c")
        .expect("raw Git CRLF blob");
    assert_eq!(alpha_blob, CRLF_B.as_bytes());
    let alpha_start = alpha_body["location"]["start_byte"].as_u64().unwrap() as usize;
    let alpha_end = alpha_body["location"]["end_byte"].as_u64().unwrap() as usize;
    assert!(oracle_boundary(&alpha_blob, alpha_start) && oracle_boundary(&alpha_blob, alpha_end));
    let alpha_slice = std::str::from_utf8(&alpha_blob[alpha_start..alpha_end]).unwrap();
    assert!(alpha_slice.contains("alpha"), "{alpha_slice:?}");
    assert_eq!(
        (
            alpha_body["location"]["line"].as_u64().unwrap() as u32,
            alpha_body["location"]["col"].as_u64().unwrap() as u32
        ),
        oracle_line_col(&alpha_blob, alpha_start)
    );
    assert_eq!(
        (
            alpha_body["location"]["end_line"].as_u64().unwrap() as u32,
            alpha_body["location"]["end_col"].as_u64().unwrap() as u32
        ),
        oracle_line_col(&alpha_blob, alpha_end)
    );
    let alpha_utf16_col = oracle_utf16_col(&alpha_blob, alpha_start);
    assert_ne!(
        alpha_body["location"]["col"].as_u64().unwrap() as u32,
        alpha_utf16_col,
        "raw CRLF/é column must be byte-based, not UTF-16"
    );

    let emoji_body = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.emoji_id,
    )
    .await;
    assert_eq!(emoji_body["location"]["path"], "src/nonbmp.c");
    let emoji_blob = raw_git_blob(&mut blob_cache, &fx.repo, &fx.commit_b, "src/nonbmp.c")
        .expect("raw Git non-BMP blob");
    assert_eq!(emoji_blob, NONBMP_B.as_bytes());
    let emoji_start = emoji_body["location"]["start_byte"].as_u64().unwrap() as usize;
    let emoji_end = emoji_body["location"]["end_byte"].as_u64().unwrap() as usize;
    assert!(oracle_boundary(&emoji_blob, emoji_start) && oracle_boundary(&emoji_blob, emoji_end));
    let emoji_slice = std::str::from_utf8(&emoji_blob[emoji_start..emoji_end]).unwrap();
    assert!(emoji_slice.contains("emoji_fn"), "{emoji_slice:?}");
    assert_eq!(
        (
            emoji_body["location"]["line"].as_u64().unwrap() as u32,
            emoji_body["location"]["col"].as_u64().unwrap() as u32
        ),
        oracle_line_col(&emoji_blob, emoji_start)
    );
    let emoji_utf16_col = oracle_utf16_col(&emoji_blob, emoji_start);
    assert_ne!(
        emoji_body["location"]["col"].as_u64().unwrap() as u32,
        emoji_utf16_col,
        "raw non-BMP column must be byte-based, not UTF-16"
    );

    // Known external SCIP identity -> success no_readable_location, no location.
    let resolution =
        oracle_resolution(&fx.repo, &fx.index, &fx.gen_b, &fx.commit_b, fx.external_id);
    assert!(
        matches!(resolution, OracleResolution::NoReadable(_)),
        "{resolution:?}"
    );
    let external_body = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.external_id,
    )
    .await;
    assert_eq!(external_body["status"], "no_readable_location");
    assert_eq!(external_body["scheme"], "scip");
    assert_eq!(external_body["kind"], "external");
    assert!(external_body.get("location").is_none());

    // 4096 rows exactly selects the last valid declaration; 4097 rows fails
    // closed with typed symbol_location_limit_exceeded (never no_readable).
    let cap_4096 = assert_direct_get_and_context_match_oracle(
        &fx,
        port_b,
        &fx.gen_b,
        &fx.commit_b,
        fx.cap_4096_id,
    )
    .await;
    assert_eq!(cap_4096["status"], "located");
    assert_eq!(cap_4096["location"]["role"], "declaration");
    assert_eq!(cap_4096["location"]["path"], "src/demo.c");
    assert!(matches!(
        oracle_resolution(&fx.repo, &fx.index, &fx.gen_b, &fx.commit_b, fx.cap_4097_id),
        OracleResolution::LimitExceeded { .. }
    ));
    let (get_cap_status, get_cap_err) =
        http_get(port_b, &location_uri(&fx.gen_b, fx.cap_4097_id)).await;
    assert_eq!(get_cap_status, 500, "{get_cap_err}");
    assert_eq!(get_cap_err["code"], "symbol_location_limit_exceeded");
    assert_eq!(get_cap_err["retryable"], false);
    assert!(get_cap_err.get("location").is_none());
    assert!(get_cap_err.get("status").is_none());

    // Mixed batch: valid located / valid no_readable / <=0 item-local bad_request
    // / unknown positive not_found / 4097 limit item-local / sibling success.
    let mixed_items = vec![
        json!({"kind": "symbol_location", "symbol_id": fx.alpha_id}),
        json!({"kind": "symbol_location", "symbol_id": fx.external_id}),
        json!({"kind": "symbol_location", "symbol_id": 0}),
        json!({"kind": "symbol_location", "symbol_id": -1}),
        json!({"kind": "symbol_location", "symbol_id": i64::MIN}),
        json!({"kind": "symbol_location", "symbol_id": i64::MAX}),
        json!({"kind": "symbol_location", "symbol_id": fx.cap_4097_id}),
        json!({"kind": "symbol_location", "symbol_id": fx.emoji_id}),
        json!({"kind": "symbol_location", "symbol_id": fx.cap_4096_id}),
    ];
    assert_eq!(mixed_items.len(), 9);
    let (status, raw, batch) = http_post(
        port_b,
        &json!({"snapshot_id": fx.gen_b, "items": mixed_items}),
    )
    .await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], false, "{batch}");
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len(),
        "{batch}"
    );
    let items = batch["items"].as_array().unwrap();
    assert_eq!(items.len(), 9);
    assert_eq!(items[0]["data"], alpha_body);
    assert_eq!(items[1]["data"], external_body);
    for (index, code) in [
        (2usize, "bad_request"),
        (3, "bad_request"),
        (4, "bad_request"),
    ] {
        assert_eq!(items[index]["ok"], false, "{index}: {}", items[index]);
        assert_eq!(
            items[index]["error"]["code"], code,
            "{index}: {}",
            items[index]
        );
        assert_eq!(items[index]["error"]["retryable"], false);
        assert!(items[index].get("data").is_none());
    }
    for index in [5usize, 6] {
        assert_eq!(items[index]["ok"], false, "{index}: {}", items[index]);
        assert_eq!(
            items[index]["error"]["code"],
            if index == 5 {
                "not_found"
            } else {
                "symbol_location_limit_exceeded"
            },
            "{index}: {}",
            items[index]
        );
        assert_eq!(items[index]["error"]["retryable"], false);
        assert!(items[index].get("data").is_none());
    }
    assert_eq!(items[7]["data"], emoji_body);
    assert_eq!(items[8]["data"], cap_4096);
    assert_eq!(batch["work"]["symbol_location_items_ok"], 4, "{batch}");
    assert_eq!(batch["work"]["successful_items"], 4, "{batch}");
    assert_eq!(batch["work"]["failed_items"], 5, "{batch}");
    assert_eq!(batch["work"]["skipped_items"], 0, "{batch}");
    assert_eq!(batch["work"]["items_processed"], 9, "{batch}");
    // Only the located items (alpha/crlf_utf8.c, emoji/nonbmp.c, cap_4096/
    // demo.c) build line indexes; external/no-such/<=0/4097-cheap-reject
    // items scan/charge no content bytes.
    assert_eq!(
        batch["work"]["file_bytes_read"],
        (CRLF_B.len() + NONBMP_B.len() + DEMO_B.len()) as u64,
        "{batch}"
    );
    // Repeated request deterministic.
    let (_, _, repeated) = http_post(
        port_b,
        &json!({"snapshot_id": fx.gen_b, "items": mixed_items}),
    )
    .await;
    assert_eq!(repeated, batch);

    // Top-level wrong pin wins over item-local <=0/unknown items (409, no items).
    let (wrong_status, _wrong_raw, wrong) = http_post(
        port_b,
        &json!({
            "snapshot_id": fx.gen_a,
            "items": [
                {"kind": "symbol_location", "symbol_id": 0},
                {"kind": "symbol_location", "symbol_id": i64::MAX}
            ]
        }),
    )
    .await;
    assert_eq!(wrong_status, 409, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert_eq!(wrong["retryable"], false);
    assert!(wrong.get("items").is_none());
    let (direct_wrong_status, direct_wrong) =
        http_get(port_b, &location_uri(&fx.gen_a, fx.gen_symbol_id)).await;
    assert_eq!(direct_wrong_status, 409, "{direct_wrong}");
    assert_eq!(direct_wrong["code"], "snapshot_mismatch");

    // Request-level structural 400 (no item work): non-integer/out-of-i64/
    // missing/extra fields (pin/root/path/origin/offset/cursor/extra).
    for (label, raw_template) in [
        ("missing symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location"}]}"#.as_slice()),
        ("string symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":"1"}]}"#.as_slice()),
        ("float symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1.5}]}"#.as_slice()),
        ("float whole symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1.0}]}"#.as_slice()),
        ("exponent symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1e2}]}"#.as_slice()),
        ("bool symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":true}]}"#.as_slice()),
        ("null symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":null}]}"#.as_slice()),
        ("array symbol_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":[1]}]}"#.as_slice()),
        ("over i64", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":9223372036854775808}]}"#.as_slice()),
        ("under i64", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":-9223372036854775809}]}"#.as_slice()),
        ("extra snapshot_id", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"snapshot_id":"S"}]}"#.as_slice()),
        ("extra root", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"root":"/tmp"}]}"#.as_slice()),
        ("extra path", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"path":"a.c"}]}"#.as_slice()),
        ("extra origin", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"origin":"l1"}]}"#.as_slice()),
        ("extra offset", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"offset":0}]}"#.as_slice()),
        ("extra cursor", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"cursor":"x"}]}"#.as_slice()),
        ("extra field", br#"{"snapshot_id":"S","items":[{"kind":"symbol_location","symbol_id":1,"extra":1}]}"#.as_slice()),
    ] {
        let raw_body = String::from_utf8(raw_template.to_vec())
            .unwrap()
            .replace("S", &fx.gen_b)
            .into_bytes();
        let (status, raw, error) = http_post_raw(port_b, &raw_body).await;
        assert_eq!(status, 400, "{label}: {error}");
        assert_eq!(error["code"], "bad_request", "{label}: {error}");
        assert_eq!(error["retryable"], false, "{label}: {error}");
        assert!(error.get("items").is_none(), "{label}: {error}");
        assert!(raw.len() < 2048, "{label}: {raw:?}");
    }

    // Output budget: large identity metadata in successful item data enters
    // the shared 2 MiB response budget; triggering item is typed, no data.
    let big_items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "symbol_location", "symbol_id": fx.big_identity_id}))
        .collect();
    assert_eq!(big_items.len(), 16);
    let (status, raw, capped) = http_post(
        port_b,
        &json!({"snapshot_id": fx.gen_b, "items": big_items}),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(capped["complete"], false, "{capped}");
    assert_eq!(capped["limit_status"]["hit"], true, "{capped}");
    assert_eq!(capped["limit_status"]["kind"], "response_bytes", "{capped}");
    assert_eq!(capped["limit_status"]["limit"], 2 * 1024 * 1024);
    assert!(
        capped["response_bytes"].as_u64().unwrap() as usize <= 2 * 1024 * 1024,
        "{capped}"
    );
    assert_eq!(
        capped["response_bytes"].as_u64().unwrap() as usize,
        raw.len(),
        "{capped}"
    );
    let capped_items = capped["items"].as_array().unwrap();
    assert_eq!(capped_items.len(), 16);
    let first_limit = capped_items
        .iter()
        .position(|item| item["ok"] == false)
        .expect("output budget must trigger");
    assert!(first_limit > 0, "{capped}");
    for item in &capped_items[..first_limit] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "symbol_location", "{item}");
        assert_eq!(
            item["data"]["container"].as_str().unwrap().len(),
            160_000,
            "{item}"
        );
    }
    let limit_item = &capped_items[first_limit];
    assert!(limit_item.get("data").is_none(), "{limit_item}");
    assert_eq!(
        limit_item["error"]["code"], "batch_limit_exceeded",
        "{limit_item}"
    );
    assert_eq!(
        limit_item["error"]["limit"]["kind"], "response_bytes",
        "{limit_item}"
    );
    for item in &capped_items[first_limit + 1..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(
        capped["work"]["symbol_location_items_ok"], first_limit as u64,
        "{capped}"
    );
    assert_eq!(capped["work"]["successful_items"], first_limit as u64);
    assert_eq!(capped["work"]["failed_items"], 1);
    assert_eq!(capped["work"]["skipped_items"], 16 - first_limit as u64 - 1);
    // The response-budget item is processed and its line-index scan is
    // actually charged before its output is rejected; later items are skipped
    // and perform no reads.
    assert_eq!(
        capped["work"]["file_bytes_read"],
        (first_limit as u64 + 1) * DEMO_B.len() as u64
    );

    // Capabilities unchanged: no new feature/limit field is added.
    let (status, caps) = http_get(port_b, "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["context_batch"], true);
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert!(caps["features"].get("context_symbol_location").is_none());
    assert!(caps["limits"]
        .get("context_symbol_location_rows_max")
        .is_none());
    assert_eq!(caps["limits"]["context_items_max"], 16);
    assert_eq!(caps["limits"]["context_request_bytes_max"], 256 * 1024);
    assert_eq!(
        caps["limits"]["context_response_bytes_max"],
        2 * 1024 * 1024
    );
    assert_eq!(
        caps["limits"]["context_work_file_bytes_max"],
        8 * 1024 * 1024
    );
    assert_eq!(caps["limits"]["context_batch_deadline_ms"], 5000);

    stop_router(server_a).await;
    stop_router(server_b).await;
    fx.assert_readonly_unchanged();
}
