//! Real MCP stdio + loopback recording proxy + real Git/SCIP A/B fixture
//! acceptance for #274: the existing `openxref_context` tool thinly maps the
//! sixth `symbol_location` item kind.
//!
//! Synthetic public fixture only. Every structurally valid MCP call is
//! captured at the proxy as one fixed loopback `POST /api/v1/context`; the
//! MCP response is compared field-for-field with the direct same-pin HTTP
//! POST response, each `symbol_location` item data is compared with the
//! direct `GET /api/v1/symbols/location` oracle, and raw byte/line/column
//! coordinates are checked against raw `git show <commit>:<path>` blobs.
//! Local structural errors are asserted to make zero backend requests.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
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
const MANY_A: &str = "int many_target(void) { return 0; }\n\
int m1(void) { return many_target(); }\n\
int m2(void) { return many_target(); }\n\
int m3(void) { return many_target(); }\n\
int m4(void) { return many_target(); }\n";
const MANY_B: &str = "// generation B many header\n\
int many_target(void) { return 1; }\n\
int m1(void) { return many_target(); }\n\
int m2(void) { return many_target(); }\n\
int m3(void) { return many_target(); }\n\
int m4(void) { return many_target(); }\n";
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
            "mcp-context-symbol-location@example.test",
        ],
    );
    git(
        root,
        &["config", "user.name", "MCP Context Symbol Location Test"],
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

fn copy_dir_all(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_all(&source_path, &target_path);
        } else {
            fs::copy(&source_path, &target_path).unwrap();
        }
    }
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

fn db_path(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn build_generation(repo: &Path, index: &Path, scip_dir: &Path, variant: &str) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published base generation");
    import_scip_origin(repo, index, scip_dir, variant, ORIGIN_A);
    import_scip_origin(repo, index, scip_dir, variant, ORIGIN_B);
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    // SCIP import adds refs after the base build; rebuild exact-path posting
    // keys so the mixed exact_path refs cursor + symbol_location batch has a
    // real materialized v2 continuation cursor.
    {
        let mut store = Store::open_rw(&db_path(index, &generation)).unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
    }
    generation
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

fn assert_raw_blob_coordinates(
    cache: &mut HashMap<(String, String), Option<Vec<u8>>>,
    repo: &Path,
    commit: &str,
    data: &Value,
    expected_path: &str,
    expected_blob: &[u8],
    check_not_utf16: bool,
) {
    assert_eq!(data["status"], "located", "{data}");
    assert_eq!(data["location"]["path"], expected_path, "{data}");
    let blob = raw_git_blob(cache, repo, commit, expected_path)
        .unwrap_or_else(|| panic!("missing raw Git blob {expected_path}"));
    assert_eq!(blob, expected_blob, "raw blob mismatch for {expected_path}");
    let start = data["location"]["start_byte"].as_u64().unwrap() as usize;
    let end = data["location"]["end_byte"].as_u64().unwrap() as usize;
    assert!(start < end && end <= blob.len(), "{data}");
    let (line, col) = oracle_line_col(&blob, start);
    let (end_line, end_col) = oracle_line_col(&blob, end);
    assert_eq!(data["location"]["line"], json!(line), "{data}");
    assert_eq!(data["location"]["col"], json!(col), "{data}");
    assert_eq!(data["location"]["end_line"], json!(end_line), "{data}");
    assert_eq!(data["location"]["end_col"], json!(end_col), "{data}");
    if check_not_utf16 {
        assert_ne!(
            data["location"]["col"].as_u64().unwrap() as u32,
            oracle_utf16_col(&blob, start),
            "raw column must be byte-based, not UTF-16: {data}"
        );
    }
    let slice = std::str::from_utf8(&blob[start..end]).unwrap();
    assert!(
        !slice.is_empty() && !slice.contains('\n'),
        "unexpected raw location slice {slice:?}"
    );
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    index_a: PathBuf,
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
    many_id: i64,
    cap_4096_id: i64,
    cap_4097_id: i64,
    big_identity_id: i64,
    current_before: Vec<u8>,
    current_a_before: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        let index_a = root.join("index-a");
        let scip_dir = root.join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);
        write(&repo, "src/demo.c", DEMO_A.as_bytes());
        write(&repo, "src/dual_a.c", DUAL_A_A.as_bytes());
        write(&repo, "src/dual_b.c", DUAL_B_A.as_bytes());
        write(&repo, "src/crlf_utf8.c", CRLF_A.as_bytes());
        write(&repo, "src/nonbmp.c", NONBMP_A.as_bytes());
        write(&repo, "src/many.c", MANY_A.as_bytes());
        let commit_a = commit_all(&repo, "generation A");
        let gen_a = build_generation(&repo, &index, &scip_dir, "A");
        copy_dir_all(&index, &index_a);
        let current_a_before = fs::read(index_a.join("CURRENT")).unwrap();

        write(&repo, "src/demo.c", DEMO_B.as_bytes());
        write(&repo, "src/dual_a.c", DUAL_A_B.as_bytes());
        write(&repo, "src/dual_b.c", DUAL_B_B.as_bytes());
        write(&repo, "src/crlf_utf8.c", CRLF_B.as_bytes());
        write(&repo, "src/nonbmp.c", NONBMP_B.as_bytes());
        write(&repo, "src/many.c", MANY_B.as_bytes());
        let commit_b = commit_all(&repo, "generation B");
        let gen_b = build_generation(&repo, &index, &scip_dir, "B");
        assert_ne!(gen_a, gen_b);

        let gen_symbol_a = symbol_id_for(&index_a, &gen_a, "gen_symbol", "src/demo.c");
        let gen_symbol_b = symbol_id_for(&index, &gen_b, "gen_symbol", "src/demo.c");
        assert_eq!(
            gen_symbol_a, gen_symbol_b,
            "fixture expects the same bare symbol_id across A/B generations"
        );
        let same_a_a = symbol_id_for(&index_a, &gen_a, "same_name", "src/dual_a.c");
        let same_b_a = symbol_id_for(&index_a, &gen_a, "same_name", "src/dual_b.c");
        assert_eq!(
            same_a_a,
            symbol_id_for(&index, &gen_b, "same_name", "src/dual_a.c")
        );
        assert_eq!(
            same_b_a,
            symbol_id_for(&index, &gen_b, "same_name", "src/dual_b.c")
        );
        assert_ne!(same_a_a, same_b_a);
        let alpha_a = symbol_id_for(&index_a, &gen_a, "alpha", "src/crlf_utf8.c");
        assert_eq!(
            alpha_a,
            symbol_id_for(&index_a, &gen_a, "alpha", "src/crlf_utf8.c")
        );
        assert_eq!(
            alpha_a,
            symbol_id_for(&index, &gen_b, "alpha", "src/crlf_utf8.c")
        );
        let emoji_a = symbol_id_for(&index_a, &gen_a, "emoji_fn", "src/nonbmp.c");
        assert_eq!(
            emoji_a,
            symbol_id_for(&index, &gen_b, "emoji_fn", "src/nonbmp.c")
        );
        let many_a = symbol_id_for(&index_a, &gen_a, "many_target", "src/many.c");
        assert_eq!(
            many_a,
            symbol_id_for(&index, &gen_b, "many_target", "src/many.c")
        );
        let external_a = external_symbol_id(&index_a, &gen_a);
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
        Self {
            _tmp: tmp,
            repo,
            index,
            index_a,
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
            many_id: many_a,
            cap_4096_id,
            cap_4097_id,
            big_identity_id,
            current_before,
            current_a_before,
        }
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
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

fn decode_chunked(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subsequence(data, b"\r\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing chunk line"))?;
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk line"))?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let total = size
            .checked_add(2)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "chunk overflow"))?;
        if data.len() < total || &data[size..total] != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated chunk body",
            ));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[total..];
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn http_request_raw(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let request = if let Some(bytes) = body {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        )
    };
    stream.write_all(request.as_bytes())?;
    if let Some(bytes) = body {
        stream.write_all(bytes)?;
    }
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response headers")
    })?;
    let headers_text = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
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
    let mut body = raw[header_end + 4..].to_vec();
    if chunked {
        body = decode_chunked(&body)?;
    } else if let Some(length) = content_length {
        if body.len() < length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated HTTP body",
            ));
        }
        body.truncate(length);
    }
    Ok(HttpResponse { status, body })
}

fn http_get(port: u16, path: &str) -> (u16, Value) {
    let res = http_request_raw(port, "GET", path, None).unwrap();
    (res.status, res.json())
}

fn http_post_raw(port: u16, path: &str, body: &Value) -> (u16, Value, usize) {
    let bytes = serde_json::to_vec(body).unwrap();
    let res = http_request_raw(port, "POST", path, Some(&bytes)).unwrap();
    let len = res.body.len();
    (res.status, res.json(), len)
}

fn location_uri(snapshot: &str, symbol_id: i64) -> String {
    format!(
        "/api/v1/symbols/location?snapshot_id={}&symbol_id={symbol_id}",
        query_encode(snapshot)
    )
}

fn exact_uri(
    snapshot: &str,
    symbol_id: i64,
    path: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut uri = format!(
        "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
        query_encode(snapshot),
        symbol_id,
        query_encode(path)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    uri
}

struct Server(Option<Child>);
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_server(binary: &str, corpus: &Path, index: &Path, port: u16) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(corpus)
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if let Ok(res) = http_request_raw(port, "GET", "/api/v1/health", None) {
            if res.status == 200 {
                return server;
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on port {port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn snapshot_of(port: u16) -> String {
    let (status, stats) = http_get(port, "/api/v1/stats");
    assert_eq!(status, 200, "{stats}");
    stats["snapshot_id"].as_str().unwrap().to_string()
}

struct McpClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
    stderr: Option<thread::JoinHandle<String>>,
    seen: Vec<String>,
    next_id: u64,
    expected_responses: usize,
}

impl McpClient {
    fn start(binary: &str, backend: &str) -> Self {
        let mut child = Command::new(binary)
            .args(["mcp", "--backend", backend])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn xref mcp");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = child.stdout.take().expect("mcp stdout");
        let stderr = child.stderr.take().expect("mcp stderr");
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let mut reader = BufReader::new(stderr);
            let _ = reader.read_to_string(&mut text);
            text
        });
        Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            stderr: Some(stderr),
            seen: Vec::new(),
            next_id: 0,
            expected_responses: 0,
        }
    }

    fn send_raw_expect_response(&mut self, line: &str) {
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{line}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
    }

    fn read_line(&mut self) -> String {
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(10))
            .expect("timed out waiting for MCP stdout response");
        self.seen.push(line.clone());
        line
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        self.expected_responses += 1;
        {
            let stdin = self.stdin.as_mut().expect("mcp stdin open");
            writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
            stdin.flush().unwrap();
        }
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(30))
            .expect("timed out waiting for MCP stdout response");
        self.seen.push(line.clone());
        let value: Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("MCP stdout line is not JSON: {error}: {line:?}"));
        assert_eq!(value["jsonrpc"], "2.0", "non JSON-RPC stdout line: {line}");
        assert_eq!(value["id"], id, "response id mismatch: {line}");
        value
    }

    fn notify(&mut self, method: &str, params: Value) {
        let mut message = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn init(&mut self, name: &str) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": name, "version": "1.0"}
            }),
        );
        self.notify("notifications/initialized", json!({}));
        init
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn finish(mut self) -> (Vec<String>, String) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut status = None;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(exited)) = child.try_wait() {
                    status = Some(exited);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        if status.is_none() {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            panic!("xref mcp did not exit after stdin close");
        }
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        while let Ok(line) = self.rx.try_recv() {
            self.seen.push(line);
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        for line in &self.seen {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("stdout contains non-JSON line {line:?}: {error}"));
            assert_eq!(
                value["jsonrpc"], "2.0",
                "stdout line is not JSON-RPC: {line}"
            );
            assert!(
                value.get("result").is_some() || value.get("error").is_some(),
                "stdout JSON is not a JSON-RPC response: {line}"
            );
        }
        assert_eq!(
            self.seen.len(),
            self.expected_responses,
            "stdout response count mismatch; stdout lines: {:?}",
            self.seen
        );
        (self.seen, stderr)
    }
}

struct RecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RecordingProxy {
    fn start(target_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut client, _)) => {
                        client.set_nonblocking(false).ok();
                        client.set_read_timeout(Some(Duration::from_secs(30))).ok();
                        client.set_write_timeout(Some(Duration::from_secs(30))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let header_end = loop {
                            match client.read(&mut buf) {
                                Ok(0) => break None,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
                                        break Some(pos);
                                    }
                                }
                                Err(_) => break None,
                            }
                        };
                        let Some(header_end) = header_end else {
                            continue;
                        };
                        let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
                        let content_length = headers
                            .lines()
                            .skip(1)
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.trim().eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        let total = header_end + 4 + content_length;
                        while raw.len() < total {
                            match client.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => raw.extend_from_slice(&buf[..n]),
                                Err(_) => break,
                            }
                        }
                        thread_requests
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&raw).to_string());
                        let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port))
                        else {
                            continue;
                        };
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(30)))
                            .ok();
                        upstream
                            .set_write_timeout(Some(Duration::from_secs(30)))
                            .ok();
                        let forwarded = &raw[..total.min(raw.len())];
                        if upstream.write_all(forwarded).is_err() || upstream.flush().is_err() {
                            continue;
                        }
                        let mut response = Vec::new();
                        let mut rbuf = [0u8; 65536];
                        loop {
                            match upstream.read(&mut rbuf) {
                                Ok(0) => break,
                                Ok(n) => response.extend_from_slice(&rbuf[..n]),
                                Err(_) => break,
                            }
                        }
                        let _ = client.write_all(&response);
                        let _ = client.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn take_requests(&self) -> Vec<String> {
        let mut guard = self.requests.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

fn parse_captured_post(raw: &str) -> (String, String, &str, Value) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: application/json"),
        "POST must use application/json: {head}"
    );
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let payload = serde_json::from_str::<Value>(body)
        .unwrap_or_else(|error| panic!("captured POST body is not JSON: {error}: {body:?}"));
    (method, target, body, payload)
}

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

fn mcp_context_call(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    args: &Value,
) -> (Value, String) {
    let result = client.call_tool("openxref_context", args.clone());
    let result = result["result"].clone();
    let requests = proxy.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "each structurally valid batch must send exactly one POST: {requests:?}"
    );
    let (method, target, body_text, sent) = parse_captured_post(&requests[0]);
    assert_eq!(method, "POST");
    assert_eq!(target, "/api/v1/context");
    assert_eq!(
        sent, *args,
        "the single POST body must preserve raw arguments exactly"
    );
    assert_mcp_text_matches_structured(&result);
    (result, body_text.to_string())
}

fn assert_context_success_parity(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    snapshot: &str,
    args: &Value,
) -> Value {
    let (result, body_text) = mcp_context_call(client, proxy, args);
    assert_eq!(result["isError"], false, "{result}");
    let structured = result["structuredContent"].clone();
    assert_eq!(structured["snapshot_id"], snapshot);
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/context", "snapshot_id": snapshot})
    );
    let (status, direct, len) = http_post_raw(port, "/api/v1/context", args);
    assert_eq!(status, 200, "{direct}");
    assert_eq!(
        direct["response_bytes"].as_u64().unwrap() as usize,
        len,
        "HTTP response_bytes must equal the real serialized response length"
    );
    assert_eq!(
        structured["response"], direct,
        "MCP context response must equal direct same-pin HTTP POST"
    );
    let work = &direct["work"];
    assert_eq!(
        structured["limits"],
        json!({
            "complete": direct["complete"],
            "partial_reason": direct["partial_reason"],
            "limit_status": direct["limit_status"],
            "response_bytes": direct["response_bytes"],
            "items_requested": work["items_requested"],
            "items_processed": work["items_processed"],
            "successful_items": work["successful_items"],
            "failed_items": work["failed_items"],
            "skipped_items": work["skipped_items"],
            "file_bytes_read": work["file_bytes_read"],
            "budget": work["budget"],
        })
    );
    assert_eq!(
        direct["work"]["budget"],
        json!({
            "items": 16,
            "request_bytes": 262144,
            "response_bytes": 2097152,
            "work_file_bytes": 8388608,
            "deadline_ms": 5000,
        })
    );
    // The raw HTTP response's response_bytes must match the captured MCP POST
    // body's own JSON serialization (no local MCP rewriting/dropping fields).
    let sent: Value = serde_json::from_str(&body_text).unwrap();
    assert_eq!(&sent, args);
    structured
}

fn assert_context_error_parity(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: &Value,
    expected_status: u16,
) -> Value {
    let (result, body_text) = mcp_context_call(client, proxy, args);
    assert_eq!(result["isError"], true, "{result}");
    let (status, direct, _) = http_post_raw(port, "/api/v1/context", args);
    assert_eq!(status, expected_status, "{direct}");
    let structured = &result["structuredContent"];
    assert_eq!(structured, &direct, "MCP/HTTP batch error parity");
    assert!(structured.get("response").is_none(), "{structured}");
    assert_eq!(structured["retryable"], false, "{structured}");
    assert_eq!(structured["code"], direct["code"], "{structured}");
    assert_eq!(
        result["_meta"]["http_status"], expected_status as u64,
        "{result}"
    );
    if direct["code"] == "snapshot_mismatch" {
        assert!(
            result["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
            "{result}"
        );
    }
    let sent: Value = serde_json::from_str(&body_text).unwrap();
    assert_eq!(&sent, args, "raw request must be forwarded unchanged");
    structured.clone()
}

fn assert_local_bad_request(client: &mut McpClient, proxy: &RecordingProxy, args: &Value) {
    let result = client.call_tool("openxref_context", args.clone());
    let requests = proxy.take_requests();
    assert!(
        requests.is_empty(),
        "locally rejected arguments must make zero backend requests: {requests:?}"
    );
    let result = &result["result"];
    assert_eq!(result["isError"], true, "{args}: {result}");
    assert_mcp_text_matches_structured(result);
    let error = &result["structuredContent"];
    assert_eq!(error["code"], "bad_request", "{args}: {result}");
    assert_eq!(error["retryable"], false, "{args}: {result}");
    assert!(error.get("response").is_none(), "{args}: {result}");
    assert_eq!(result["_meta"]["http_status"], 400, "{args}: {result}");
}

#[test]
fn mcp_context_symbol_location_real_git_scip_ab_oracle_errors_caps_and_pins() {
    let fx = Fixture::new();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &fx.repo, &fx.index_a, port_a);
    assert_eq!(snapshot_of(port_a), fx.gen_a);
    let port_b = free_port();
    let server_b = start_server(binary, &fx.repo, &fx.index, port_b);
    assert_eq!(snapshot_of(port_b), fx.gen_b);
    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let init_a = client_a.init("mcp-context-symbol-location-a");
    let init_b = client_b.init("mcp-context-symbol-location-b");
    assert_eq!(init_a["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init_b["result"]["protocolVersion"], "2025-03-26");
    assert!(proxy_a.take_requests().is_empty());
    assert!(proxy_b.take_requests().is_empty());

    // 27-tool discovery remains unchanged; openxref_context declares eight local
    // item branches including symbol_location, relationship_neighborhood and symbol_details.
    let listed = client_b.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 27);
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .expect("openxref_context tool");
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(branches.len(), 8);
    let kinds: Vec<&str> = branches
        .iter()
        .map(|branch| branch["properties"]["kind"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "file",
            "xref",
            "refs",
            "relationships",
            "search",
            "symbol_location",
            "relationship_neighborhood",
            "symbol_details"
        ]
    );
    let branch = &branches[5];
    assert_eq!(branch["type"], "object");
    assert_eq!(branch["additionalProperties"], false);
    assert_eq!(branch["required"], json!(["kind", "symbol_id"]));
    assert_eq!(
        branch["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["kind".to_string(), "symbol_id".to_string()]
    );
    assert_eq!(branch["properties"]["symbol_id"]["type"], "integer");
    assert_eq!(
        branch["properties"]["symbol_id"]["minimum"],
        json!(i64::MIN)
    );
    assert_eq!(
        branch["properties"]["symbol_id"]["maximum"],
        json!(i64::MAX)
    );
    let symbol_location_desc = branch["properties"]["symbol_id"]["description"]
        .as_str()
        .unwrap();
    for needle in [
        "signed i64",
        "never",
        "clamp",
        "string",
        "round",
        "bad_request",
        "zero backend",
        "item-local",
        "snapshot_id",
        "no_readable_location",
        "symbol_location_limit_exceeded",
        "UTF-8",
    ] {
        assert!(
            symbol_location_desc.contains(needle),
            "{needle}: {symbol_location_desc}"
        );
    }
    assert!(proxy_b.take_requests().is_empty());

    let mut blob_cache = HashMap::new();

    // Same bare ID across A/B generations resolves differently per fixed pin;
    // dirty live worktree content is never read.
    let args_a = json!({
        "snapshot_id": fx.gen_a,
        "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id}]
    });
    let batch_a =
        assert_context_success_parity(&mut client_a, &proxy_a, port_a, &fx.gen_a, &args_a);
    let data_a = batch_a["response"]["items"][0]["data"].clone();
    let direct_a = http_get(port_a, &location_uri(&fx.gen_a, fx.gen_symbol_id));
    assert_eq!(direct_a.0, 200, "{}", direct_a.1);
    assert_eq!(data_a, direct_a.1);
    assert_eq!(data_a["status"], "located", "{data_a}");
    assert_eq!(data_a["symbol_id"], json!(fx.gen_symbol_id));
    assert_eq!(data_a["location"]["path"], "src/demo.c");
    assert_ne!(data_a["name"], "dirty_only_marker");

    let args_b = json!({
        "snapshot_id": fx.gen_b,
        "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id}]
    });
    let batch_b =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &args_b);
    let data_b = batch_b["response"]["items"][0]["data"].clone();
    let direct_b = http_get(port_b, &location_uri(&fx.gen_b, fx.gen_symbol_id));
    assert_eq!(direct_b.0, 200, "{}", direct_b.1);
    assert_eq!(data_b, direct_b.1);
    assert_eq!(data_b["status"], "located", "{data_b}");
    assert_eq!(data_b["symbol_id"], json!(fx.gen_symbol_id));
    assert_eq!(data_b["location"]["path"], "src/demo.c");
    assert_ne!(data_b["name"], "dirty_only_marker");
    assert_ne!(
        data_a["location"]["start_byte"], data_b["location"]["start_byte"],
        "same bare ID must resolve to different generation location"
    );
    assert_ne!(data_a["location"]["line"], data_b["location"]["line"]);
    let blob_a = raw_git_blob(&mut blob_cache, &fx.repo, &fx.commit_a, "src/demo.c").unwrap();
    let blob_b = raw_git_blob(&mut blob_cache, &fx.repo, &fx.commit_b, "src/demo.c").unwrap();
    assert_eq!(blob_a, DEMO_A.as_bytes());
    assert_eq!(blob_b, DEMO_B.as_bytes());
    assert_raw_blob_coordinates(
        &mut blob_cache,
        &fx.repo,
        &fx.commit_a,
        &data_a,
        "src/demo.c",
        &blob_a,
        false,
    );
    assert_raw_blob_coordinates(
        &mut blob_cache,
        &fx.repo,
        &fx.commit_b,
        &data_b,
        "src/demo.c",
        &blob_b,
        false,
    );
    assert_eq!(
        batch_b["response"]["work"]["file_bytes_read"],
        DEMO_B.len() as u64
    );
    assert_eq!(batch_b["response"]["work"]["symbol_location_items_ok"], 1);

    // Same-name distinct identities resolve to their own file, never merged.
    let same_a = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.same_a_id}]}),
    );
    let same_a_data = same_a["response"]["items"][0]["data"].clone();
    let same_b = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.same_b_id}]}),
    );
    let same_b_data = same_b["response"]["items"][0]["data"].clone();
    assert_eq!(same_a_data["name"], "same_name");
    assert_eq!(same_b_data["name"], "same_name");
    assert_eq!(same_a_data["location"]["path"], "src/dual_a.c");
    assert_eq!(same_b_data["location"]["path"], "src/dual_b.c");
    assert_ne!(same_a_data["symbol_id"], same_b_data["symbol_id"]);
    assert_eq!(
        same_a_data,
        http_get(port_b, &location_uri(&fx.gen_b, fx.same_a_id)).1
    );
    assert_eq!(
        same_b_data,
        http_get(port_b, &location_uri(&fx.gen_b, fx.same_b_id)).1
    );

    // CRLF + multibyte UTF-8 and non-BMP raw byte coordinates (not UTF-16).
    let alpha = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.alpha_id}]}),
    );
    let alpha_data = alpha["response"]["items"][0]["data"].clone();
    assert_eq!(
        alpha_data,
        http_get(port_b, &location_uri(&fx.gen_b, fx.alpha_id)).1
    );
    assert_raw_blob_coordinates(
        &mut blob_cache,
        &fx.repo,
        &fx.commit_b,
        &alpha_data,
        "src/crlf_utf8.c",
        CRLF_B.as_bytes(),
        true,
    );
    let emoji = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.emoji_id}]}),
    );
    let emoji_data = emoji["response"]["items"][0]["data"].clone();
    assert_eq!(
        emoji_data,
        http_get(port_b, &location_uri(&fx.gen_b, fx.emoji_id)).1
    );
    assert_raw_blob_coordinates(
        &mut blob_cache,
        &fx.repo,
        &fx.commit_b,
        &emoji_data,
        "src/nonbmp.c",
        NONBMP_B.as_bytes(),
        true,
    );

    // Known external SCIP identity -> success no_readable_location with no
    // location field and zero source-work bytes.
    let external = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.external_id}]}),
    );
    let external_data = external["response"]["items"][0]["data"].clone();
    assert_eq!(
        external_data,
        http_get(port_b, &location_uri(&fx.gen_b, fx.external_id)).1
    );
    assert_eq!(external_data["status"], "no_readable_location");
    assert_eq!(external_data["scheme"], "scip");
    assert_eq!(external_data["kind"], "external");
    assert!(external_data.get("location").is_none());
    assert_eq!(external["response"]["work"]["file_bytes_read"], 0);

    // 4096 rows exactly selects the last valid declaration; 4097 rows fails
    // closed with item-local typed symbol_location_limit_exceeded, never
    // no_readable_location/empty success; direct GET keeps 500 same code.
    let cap_4096 = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.cap_4096_id}]}),
    );
    let cap_4096_data = cap_4096["response"]["items"][0]["data"].clone();
    assert_eq!(
        cap_4096_data,
        http_get(port_b, &location_uri(&fx.gen_b, fx.cap_4096_id)).1
    );
    assert_eq!(cap_4096_data["status"], "located");
    assert_eq!(cap_4096_data["location"]["role"], "declaration");
    assert_eq!(cap_4096_data["location"]["path"], "src/demo.c");
    let cap_4097 = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.cap_4097_id}]}),
    );
    let cap_4097_item = &cap_4097["response"]["items"][0];
    assert_eq!(cap_4097_item["ok"], false, "{cap_4097_item}");
    assert_eq!(
        cap_4097_item["error"]["code"],
        "symbol_location_limit_exceeded"
    );
    assert_eq!(cap_4097_item["error"]["retryable"], false);
    assert!(cap_4097_item.get("data").is_none());
    let (cap_get_status, cap_get) = http_get(port_b, &location_uri(&fx.gen_b, fx.cap_4097_id));
    assert_eq!(cap_get_status, 500, "{cap_get}");
    assert_eq!(cap_get["code"], "symbol_location_limit_exceeded");
    assert_eq!(cap_get["retryable"], false);
    assert_eq!(cap_4097["response"]["complete"], true);
    assert_eq!(cap_4097["response"]["work"]["symbol_location_items_ok"], 0);

    // Unknown positive and <=0 item-local isolation via MCP; no source scan.
    for (symbol_id, expected_code) in [
        (999_999_999i64, "not_found"),
        (0, "bad_request"),
        (-1, "bad_request"),
        (i64::MIN, "bad_request"),
    ] {
        let batch = assert_context_success_parity(
            &mut client_b,
            &proxy_b,
            port_b,
            &fx.gen_b,
            &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": symbol_id}]}),
        );
        let item = &batch["response"]["items"][0];
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], expected_code, "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(batch["response"]["complete"], true);
        assert_eq!(batch["response"]["work"]["file_bytes_read"], 0);
        let (get_status, get_body) = http_get(port_b, &location_uri(&fx.gen_b, symbol_id));
        assert_eq!(
            get_status,
            if expected_code == "not_found" {
                404
            } else {
                400
            },
            "{get_body}"
        );
        assert_eq!(get_body["code"], expected_code);
    }

    // Mixed batch: valid located / valid no_readable / <=0 item-local
    // bad_request / unknown positive not_found / 4097 limit item-local /
    // sibling success; repeated identical request deterministic; each call
    // exactly one POST.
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
        json!({"kind": "file", "path": "src/demo.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "search", "q": "gen_symbol", "limit": 1}),
    ];
    assert_eq!(mixed_items.len(), 11);
    let mixed_args = json!({"snapshot_id": fx.gen_b, "items": mixed_items});
    let mixed =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &mixed_args);
    let mixed_direct = mixed["response"].clone();
    assert_eq!(mixed_direct["complete"], true, "{mixed_direct}");
    assert_eq!(mixed_direct["limit_status"]["hit"], false);
    let out = mixed_direct["items"].as_array().unwrap();
    assert_eq!(out.len(), 11);
    assert_eq!(out[0]["data"], alpha_data);
    assert_eq!(out[1]["data"], external_data);
    for (index, code) in [
        (2usize, "bad_request"),
        (3, "bad_request"),
        (4, "bad_request"),
    ] {
        assert_eq!(out[index]["ok"], false, "{index}: {}", out[index]);
        assert_eq!(out[index]["error"]["code"], code, "{index}: {}", out[index]);
        assert_eq!(out[index]["error"]["retryable"], false);
        assert!(out[index].get("data").is_none());
    }
    for (index, code) in [(5usize, "not_found"), (6, "symbol_location_limit_exceeded")] {
        assert_eq!(out[index]["ok"], false, "{index}: {}", out[index]);
        assert_eq!(out[index]["error"]["code"], code, "{index}: {}", out[index]);
        assert_eq!(out[index]["error"]["retryable"], false);
        assert!(out[index].get("data").is_none());
    }
    assert_eq!(out[7]["data"], emoji_data);
    assert_eq!(out[8]["data"], cap_4096_data);
    assert_eq!(out[9]["ok"], true, "{}", out[9]);
    assert_eq!(out[9]["kind"], "file", "{}", out[9]);
    assert_eq!(
        out[9]["data"],
        http_get(
            port_b,
            &format!(
                "/api/v1/file?snapshot_id={}&path=src%2Fdemo.c&start_line=0&end_line=1",
                query_encode(&fx.gen_b)
            )
        )
        .1
    );
    assert_eq!(out[10]["ok"], true, "{}", out[10]);
    assert_eq!(out[10]["kind"], "search", "{}", out[10]);
    assert_eq!(
        out[10]["data"],
        http_get(
            port_b,
            &format!(
                "/api/v1/search?snapshot_id={}&q=gen_symbol&limit=1&offset=0",
                query_encode(&fx.gen_b)
            )
        )
        .1
    );
    assert_eq!(
        mixed_direct["work"]["symbol_location_items_ok"], 4,
        "{mixed_direct}"
    );
    assert_eq!(mixed_direct["work"]["successful_items"], 6);
    assert_eq!(mixed_direct["work"]["failed_items"], 5);
    assert_eq!(mixed_direct["work"]["skipped_items"], 0);
    assert_eq!(mixed_direct["work"]["items_processed"], 11);
    // Only the located items (alpha/crlf_utf8.c, emoji/nonbmp.c, cap_4096/
    // demo.c) build line indexes; external/no-such/<=0/4097-cheap-reject
    // items scan no content bytes; file and search still use the shared budget.
    assert!(
        mixed_direct["work"]["file_bytes_read"].as_u64().unwrap()
            >= (CRLF_B.len() + NONBMP_B.len() + DEMO_B.len()) as u64,
        "{mixed_direct}"
    );
    let mixed_repeat =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &mixed_args);
    assert_eq!(mixed_repeat["response"], mixed_direct);

    // Wrong raw pin wins before any item work (including <=0/unknown items),
    // is forwarded byte-literally (never trimmed), one POST, typed 409 with
    // re-pin hint, no retry/repin/items.
    let wrong_args = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "symbol_location", "symbol_id": 0},
            {"kind": "symbol_location", "symbol_id": i64::MAX}
        ]
    });
    let wrong = assert_context_error_parity(&mut client_b, &proxy_b, port_b, &wrong_args, 409);
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert!(wrong.get("items").is_none());
    let (direct_wrong_status, direct_wrong) =
        http_get(port_b, &location_uri(&fx.gen_a, fx.gen_symbol_id));
    assert_eq!(direct_wrong_status, 409, "{direct_wrong}");
    assert_eq!(direct_wrong["code"], "snapshot_mismatch");
    // Padded raw pin is also byte-literal (no trim) and pin-priority.
    let padded_pin = format!("{} ", fx.gen_b);
    let padded_args = json!({
        "snapshot_id": padded_pin,
        "items": [{"kind": "symbol_location", "symbol_id": i64::MIN}]
    });
    let padded = assert_context_error_parity(&mut client_b, &proxy_b, port_b, &padded_args, 409);
    assert_eq!(padded["code"], "snapshot_mismatch");
    assert!(padded["error"].as_str().unwrap().contains("snapshot"));

    // Local closed schema structural errors reject the entire batch with
    // typed 400 bad_request and zero backend requests.
    let raw_i64 = |raw: &str| -> Value { serde_json::from_str(raw).unwrap() };
    let local_cases = vec![
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": "1"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": 1.5}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": 1.0}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": true}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": null}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": [1]}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": {"id": 1}}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": raw_i64("9223372036854775808")}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": raw_i64("-9223372036854775809")}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "snapshot_id": fx.gen_b}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "root": "/tmp"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "path": "src/demo.c"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "origin": "A"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "offset": 0}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "cursor": "x"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location", "symbol_id": fx.gen_symbol_id, "extra": 1}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_location_v2", "symbol_id": fx.gen_symbol_id}]}),
        json!({"snapshot_id": fx.gen_b, "items": [
            {"kind": "refs", "symbol_id": fx.many_id, "exact_path": "src/many.c", "cursor": "refs1:x"},
            {"kind": "symbol_location"}
        ]}),
    ];
    for invalid in local_cases {
        assert_local_bad_request(&mut client_b, &proxy_b, &invalid);
    }
    // Wrong pin combined with local structural error still rejects locally
    // with zero backend requests (local schema before HTTP).
    assert_local_bad_request(
        &mut client_b,
        &proxy_b,
        &json!({
            "snapshot_id": fx.gen_a,
            "items": [{"kind": "symbol_location", "symbol_id": raw_i64("9223372036854775808")}]
        }),
    );

    // Mixed exact_path refs v2 cursor continuation + symbol_location item in
    // the same existing branch and same single POST, direct GET parity,
    // sibling preservation, and raw signed i64 forwarding.
    let page1_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": fx.many_id,
                "exact_path": "src/many.c",
                "limit": 1
            },
            {"kind": "symbol_location", "symbol_id": fx.alpha_id}
        ]
    });
    let (page1_result, _) = mcp_context_call(&mut client_b, &proxy_b, &page1_args);
    assert_eq!(page1_result["isError"], false, "{page1_result}");
    let page1_structured = page1_result["structuredContent"].clone();
    let (page1_status, page1_direct, page1_len) =
        http_post_raw(port_b, "/api/v1/context", &page1_args);
    assert_eq!(page1_status, 200, "{page1_direct}");
    assert_eq!(page1_structured["response"], page1_direct);
    assert_eq!(
        page1_direct["response_bytes"].as_u64().unwrap() as usize,
        page1_len
    );
    let page1_items = page1_direct["items"].as_array().unwrap();
    assert_eq!(page1_items[0]["ok"], true, "{}", page1_items[0]);
    assert_eq!(page1_items[0]["kind"], "refs", "{}", page1_items[0]);
    assert_eq!(page1_items[0]["data"]["exact_path"], "src/many.c");
    assert_eq!(
        page1_items[0]["data"]["references"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let cursor = page1_items[0]["data"]["next_cursor"]
        .as_str()
        .expect("first exact_path page must expose a v2 continuation cursor")
        .to_string();
    assert!(!cursor.is_empty());
    assert_eq!(
        page1_items[0]["data"],
        http_get(
            port_b,
            &exact_uri(&fx.gen_b, fx.many_id, "src/many.c", Some(1), None)
        )
        .1
    );
    assert_eq!(page1_items[1]["data"], alpha_data);

    let page2_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": fx.many_id,
                "exact_path": "src/many.c",
                "limit": 2,
                "cursor": cursor
            },
            {"kind": "symbol_location", "symbol_id": fx.emoji_id},
            {"kind": "symbol_location", "symbol_id": i64::MAX}
        ]
    });
    let page2_structured =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &page2_args);
    let page2_items = page2_structured["response"]["items"].as_array().unwrap();
    assert_eq!(page2_items.len(), 3);
    assert_eq!(page2_items[0]["ok"], true, "{}", page2_items[0]);
    assert_eq!(page2_items[0]["kind"], "refs", "{}", page2_items[0]);
    assert_eq!(page2_items[0]["data"]["exact_path"], "src/many.c");
    assert_eq!(
        page2_items[0]["data"],
        http_get(
            port_b,
            &exact_uri(&fx.gen_b, fx.many_id, "src/many.c", Some(2), Some(&cursor))
        )
        .1
    );
    assert_eq!(page2_items[1]["ok"], true, "{}", page2_items[1]);
    assert_eq!(page2_items[1]["data"], emoji_data);
    assert_eq!(page2_items[2]["ok"], false, "{}", page2_items[2]);
    assert_eq!(page2_items[2]["error"]["code"], "not_found");
    assert_eq!(page2_items[2]["error"]["retryable"], false);
    assert!(page2_items[2].get("data").is_none());

    // Invalid raw cursor null in exact_path refs still forwards once and its
    // item-local error preserves the new symbol_location sibling.
    let raw_cursor_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": fx.many_id,
                "exact_path": "src/many.c",
                "cursor": null
            },
            {"kind": "symbol_location", "symbol_id": fx.alpha_id}
        ]
    });
    let raw_cursor =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &raw_cursor_args);
    let raw_items = raw_cursor["response"]["items"].as_array().unwrap();
    assert_eq!(raw_items[0]["ok"], false, "{}", raw_items[0]);
    assert_eq!(raw_items[0]["error"]["code"], "bad_request");
    assert_eq!(raw_items[0]["error"]["retryable"], false);
    assert_eq!(raw_items[1]["ok"], true, "{}", raw_items[1]);
    assert_eq!(raw_items[1]["data"], alpha_data);

    // Large identity metadata enters the shared 2 MiB response_bytes budget;
    // triggering item is typed batch_limit_exceeded with no data and skipped
    // tail; completed scans are still charged. Strict MCP/direct parity.
    let big_items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "symbol_location", "symbol_id": fx.big_identity_id}))
        .collect();
    let big_args = json!({"snapshot_id": fx.gen_b, "items": big_items});
    let capped =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &big_args);
    let capped_response = &capped["response"];
    assert_eq!(capped_response["complete"], false, "{capped_response}");
    assert_eq!(capped_response["limit_status"]["hit"], true);
    assert_eq!(capped_response["limit_status"]["kind"], "response_bytes");
    assert_eq!(capped_response["limit_status"]["limit"], 2 * 1024 * 1024);
    assert!(capped_response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let capped_items = capped_response["items"].as_array().unwrap();
    assert_eq!(capped_items.len(), 16);
    let first_limit = capped_items
        .iter()
        .position(|item| item["ok"] == false)
        .expect("output budget must trigger");
    assert!(first_limit > 0, "{capped_response}");
    for item in &capped_items[..first_limit] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "symbol_location", "{item}");
        assert_eq!(item["data"]["container"].as_str().unwrap().len(), 160_000);
    }
    let limit_item = &capped_items[first_limit];
    assert!(limit_item.get("data").is_none(), "{limit_item}");
    assert_eq!(limit_item["error"]["code"], "batch_limit_exceeded");
    assert_eq!(limit_item["error"]["limit"]["kind"], "response_bytes");
    for item in &capped_items[first_limit + 1..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(
        capped_response["work"]["symbol_location_items_ok"],
        first_limit as u64
    );
    assert_eq!(
        capped_response["work"]["successful_items"],
        first_limit as u64
    );
    assert_eq!(capped_response["work"]["failed_items"], 1);
    assert_eq!(
        capped_response["work"]["skipped_items"],
        16 - first_limit as u64 - 1
    );
    assert_eq!(
        capped_response["work"]["file_bytes_read"],
        (first_limit as u64 + 1) * DEMO_B.len() as u64
    );

    // Read-only fixture: CURRENT and dirty worktree untouched by all reads.
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(
        fs::read(fx.index_a.join("CURRENT")).unwrap(),
        fx.current_a_before
    );
    assert_eq!(
        fs::read(fx.repo.join("src/demo.c")).unwrap(),
        b"int dirty_only_marker(void) { return 99; }\n"
    );

    let (stdout_a, stderr_a) = client_a.finish();
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_a.is_empty());
    assert!(!stdout_b.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    drop(server_a);
    drop(server_b);
}

#[test]
fn mcp_context_symbol_location_invalid_candidates_charge_actual_scan_before_no_readable() {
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

    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(binary, &repo, &index, port);
    assert_eq!(snapshot_of(port), gen);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    client.init("mcp-context-symbol-location-scan");
    assert!(proxy.take_requests().is_empty());

    let (scanned_status, direct_scanned) = http_get(port, &location_uri(&gen, scanned_id));
    assert_eq!(scanned_status, 200, "{direct_scanned}");
    assert_eq!(direct_scanned["status"], "no_readable_location");
    assert!(direct_scanned.get("location").is_none());
    let (no_rows_status, direct_no_rows) = http_get(port, &location_uri(&gen, no_rows_id));
    assert_eq!(no_rows_status, 200, "{direct_no_rows}");
    assert_eq!(direct_no_rows["status"], "no_readable_location");
    assert!(direct_no_rows.get("location").is_none());

    let args = json!({
        "snapshot_id": gen,
        "items": [
            {"kind": "symbol_location", "symbol_id": scanned_id},
            {"kind": "symbol_location", "symbol_id": no_rows_id}
        ]
    });
    let batch = assert_context_success_parity(&mut client, &proxy, port, &gen, &args);
    let response = &batch["response"];
    assert_eq!(response["complete"], true, "{response}");
    let out = response["items"].as_array().unwrap();
    assert_eq!(out.len(), 2, "{response}");
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["kind"], "symbol_location", "{}", out[0]);
    assert_eq!(out[0]["data"], direct_scanned, "{}", out[0]);
    assert_eq!(out[0]["data"]["status"], "no_readable_location");
    assert!(out[0]["data"].get("location").is_none());
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"], direct_no_rows, "{}", out[1]);
    assert_eq!(out[1]["data"]["status"], "no_readable_location");
    assert!(out[1]["data"].get("location").is_none());
    assert_eq!(response["work"]["symbol_location_items_ok"], 2);
    // Only the first item actually scans the pinned file; the second has no
    // candidate rows (never charged), and both still succeed as no_readable.
    assert_eq!(response["work"]["file_bytes_read"], content.len() as u64);
    let repeated = assert_context_success_parity(&mut client, &proxy, port, &gen, &args);
    assert_eq!(repeated["response"], *response);

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(server);
}

#[test]
fn mcp_context_symbol_location_large_file_10_repeats_shared_file_and_search_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let content = {
        let mut bytes = Vec::with_capacity(1024 * 1024 + 128);
        bytes.extend_from_slice(b"/* ");
        bytes.extend(std::iter::repeat_n(b'x', 1024 * 1024));
        bytes.extend_from_slice(b" */\n");
        bytes.extend_from_slice(b"int large_symbol(void) { return 1; }\n");
        bytes
    };
    write(&repo, "src/large.c", &content);
    let _commit = commit_all(&repo, "large generation");
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let symbol_id = symbol_id_for(&index, &gen, "large_symbol", "src/large.c");
    let file_size = content.len() as u64;
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(binary, &repo, &index, port);
    assert_eq!(snapshot_of(port), gen);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    client.init("mcp-context-symbol-location-large");
    assert!(proxy.take_requests().is_empty());

    let (get_status, direct_get) = http_get(port, &location_uri(&gen, symbol_id));
    assert_eq!(get_status, 200, "{direct_get}");
    assert_eq!(direct_get["status"], "located");

    // Ten repeated symbol_location items: 7 fit (each actually scans the
    // pinned ~1 MiB file and charges its length), the 8th is rejected before
    // scanning and the tail is skipped; one POST, exact direct parity.
    let repeated_items: Vec<Value> = (0..10)
        .map(|_| json!({"kind": "symbol_location", "symbol_id": symbol_id}))
        .collect();
    let repeated_args = json!({"snapshot_id": gen, "items": repeated_items});
    let repeated = assert_context_success_parity(&mut client, &proxy, port, &gen, &repeated_args);
    let repeated_response = &repeated["response"];
    assert_eq!(repeated_response["complete"], false, "{repeated_response}");
    assert_eq!(repeated_response["limit_status"]["hit"], true);
    assert_eq!(
        repeated_response["limit_status"]["kind"],
        "request_work_bytes"
    );
    assert_eq!(repeated_response["limit_status"]["limit"], 8 * 1024 * 1024);
    assert_eq!(
        repeated_response["limit_status"]["used"],
        7 * file_size,
        "{repeated_response}"
    );
    let repeated_out = repeated_response["items"].as_array().unwrap();
    assert_eq!(repeated_out.len(), 10, "{repeated_response}");
    for item in &repeated_out[..7] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "symbol_location", "{item}");
        assert_eq!(item["data"], direct_get, "{item}");
    }
    assert_eq!(repeated_out[7]["ok"], false, "{}", repeated_out[7]);
    assert_eq!(
        repeated_out[7]["error"]["code"], "batch_limit_exceeded",
        "{}",
        repeated_out[7]
    );
    assert_eq!(
        repeated_out[7]["error"]["limit"],
        json!({
            "kind": "request_work_bytes",
            "limit": 8 * 1024 * 1024,
            "used": 7 * file_size
        }),
        "{}",
        repeated_out[7]
    );
    assert!(repeated_out[7].get("data").is_none(), "{}", repeated_out[7]);
    for item in &repeated_out[8..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(repeated_response["work"]["file_bytes_read"], 7 * file_size);
    assert_eq!(repeated_response["work"]["symbol_location_items_ok"], 7);
    assert_eq!(repeated_response["work"]["successful_items"], 7);
    assert_eq!(repeated_response["work"]["failed_items"], 1);
    assert_eq!(repeated_response["work"]["skipped_items"], 2);
    assert_eq!(repeated_response["work"]["items_processed"], 8);

    // Search sibling uses 2x file bytes (candidate scan + render reread),
    // leaving room for exactly 5 located symbol_location items (search 2 +
    // symbols 5 = 7 file lengths); the next symbol is rejected before scanning.
    let search_uri = format!(
        "/api/v1/search?snapshot_id={}&q=large_symbol&limit=1&offset=0",
        query_encode(&gen)
    );
    let (search_status, direct_search) = http_get(port, &search_uri);
    assert_eq!(search_status, 200, "{direct_search}");
    let mut search_items = vec![json!({"kind": "search", "q": "large_symbol", "limit": 1})];
    search_items.extend((0..6).map(|_| json!({"kind": "symbol_location", "symbol_id": symbol_id})));
    let search_args = json!({"snapshot_id": gen, "items": search_items});
    let search_batch = assert_context_success_parity(&mut client, &proxy, port, &gen, &search_args);
    let search_response = &search_batch["response"];
    assert_eq!(search_response["complete"], false, "{search_response}");
    assert_eq!(
        search_response["limit_status"]["kind"],
        "request_work_bytes"
    );
    assert_eq!(
        search_response["limit_status"]["used"],
        7 * file_size,
        "{search_response}"
    );
    let search_out = search_response["items"].as_array().unwrap();
    assert_eq!(search_out.len(), 7, "{search_response}");
    assert_eq!(search_out[0]["ok"], true, "{}", search_out[0]);
    assert_eq!(search_out[0]["kind"], "search", "{}", search_out[0]);
    assert_eq!(
        search_out[0]["data"], direct_search,
        "context search data must equal direct GET first page"
    );
    for (index, item) in search_out[1..6].iter().enumerate() {
        assert_eq!(item["ok"], true, "{}: {}", index + 1, item);
        assert_eq!(item["kind"], "symbol_location", "{}", item);
        assert_eq!(item["data"], direct_get, "{}", item);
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
    assert_eq!(search_response["work"]["file_bytes_read"], 7 * file_size);
    assert_eq!(search_response["work"]["search_items_ok"], 1);
    assert_eq!(search_response["work"]["symbol_location_items_ok"], 5);

    // File sibling uses 1x file bytes; 6 located symbol_location items then
    // fill the shared 7x window and the next symbol is rejected before scan.
    let mut file_items = vec![json!({
        "kind": "file",
        "path": "src/large.c",
        "start_line": 0,
        "end_line": 1
    })];
    file_items.extend((0..7).map(|_| json!({"kind": "symbol_location", "symbol_id": symbol_id})));
    let file_args = json!({"snapshot_id": gen, "items": file_items});
    let file_batch = assert_context_success_parity(&mut client, &proxy, port, &gen, &file_args);
    let file_response = &file_batch["response"];
    assert_eq!(file_response["complete"], false, "{file_response}");
    assert_eq!(file_response["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(
        file_response["limit_status"]["used"],
        7 * file_size,
        "{file_response}"
    );
    let file_out = file_response["items"].as_array().unwrap();
    assert_eq!(file_out.len(), 8, "{file_response}");
    assert_eq!(file_out[0]["ok"], true, "{}", file_out[0]);
    assert_eq!(file_out[0]["kind"], "file", "{}", file_out[0]);
    for (index, item) in file_out[1..7].iter().enumerate() {
        assert_eq!(item["ok"], true, "{}: {}", index + 1, item);
        assert_eq!(item["kind"], "symbol_location", "{}", item);
        assert_eq!(item["data"], direct_get, "{}", item);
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
    assert_eq!(file_response["work"]["file_bytes_read"], 7 * file_size);
    assert_eq!(file_response["work"]["file_items_ok"], 1);
    assert_eq!(file_response["work"]["symbol_location_items_ok"], 6);

    // Unknown positive and legal <=0 items perform no content scan/charge at
    // all (early rejection does not fabricate source bytes).
    let early_items = vec![
        json!({"kind": "symbol_location", "symbol_id": i64::MAX}),
        json!({"kind": "symbol_location", "symbol_id": 0}),
        json!({"kind": "symbol_location", "symbol_id": -1}),
    ];
    let early_args = json!({"snapshot_id": gen, "items": early_items});
    let early = assert_context_success_parity(&mut client, &proxy, port, &gen, &early_args);
    let early_response = &early["response"];
    assert_eq!(early_response["complete"], true, "{early_response}");
    assert_eq!(early_response["work"]["file_bytes_read"], 0);
    assert_eq!(early_response["work"]["symbol_location_items_ok"], 0);
    assert_eq!(
        early_response["items"][0]["error"]["code"], "not_found",
        "{}",
        early_response["items"][0]
    );
    for index in [1usize, 2] {
        assert_eq!(
            early_response["items"][index]["error"]["code"], "bad_request",
            "{}",
            early_response["items"][index]
        );
        assert_eq!(early_response["items"][index]["error"]["retryable"], false);
        assert!(early_response["items"][index].get("data").is_none());
    }

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(server);
}

fn details_uri(snapshot_id: &str, symbol_id: i64, extra: &str) -> String {
    format!(
        "/api/v1/symbols/details?snapshot_id={}&symbol_id={}{extra}",
        query_encode(snapshot_id),
        symbol_id
    )
}

#[test]
fn mcp_context_symbol_details_real_git_scip_ab_parity_errors_cursor_and_pins() {
    let fx = Fixture::new();
    let high_odd_id: i64 = 9_007_199_254_740_993;
    let invalid_scan_id: i64 = {
        let conn = Connection::open(db_path(&fx.index, &fx.gen_b)).unwrap();
        conn.execute(
            "INSERT INTO symbols(id,scheme,key,raw_symbol,lang,name,kind,container,signature,params,scope,origin,confidence,is_local,internal_linkage)
             VALUES(?1,'scip','fixture::high_odd',NULL,'c','high_odd','function',NULL,NULL,NULL,NULL,'fixture','heuristic',0,0)",
            params![high_odd_id],
        )
        .unwrap();
        // Same-file duplicate plus cross-file raw location for the real odd high ID.
        for (role, origin) in [
            ("definition", "high-origin-a"),
            ("declaration", "high-origin-b"),
        ] {
            conn.execute(
                "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
                 SELECT ?1,file_id,start_byte,end_byte,line,col,end_line,end_col,?3,?4
                 FROM symbol_locations WHERE symbol_id=?2 ORDER BY id LIMIT 1",
                params![high_odd_id, fx.gen_symbol_id, role, origin],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
             SELECT ?1,file_id,start_byte,end_byte,line,col,end_line,end_col,'declaration','high-many'
             FROM symbol_locations WHERE symbol_id=?2 ORDER BY id LIMIT 1",
            params![high_odd_id, fx.many_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence,is_local,internal_linkage)
             VALUES('scip','fixture::invalid_scan',NULL,'c','invalid_scan','function','fixture','heuristic',0,0)",
            [],
        )
        .unwrap();
        let invalid_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
             SELECT ?1,file_id,start_byte,end_byte,line+100,col,end_line+100,end_col,'definition','invalid-scan'
             FROM symbol_locations WHERE symbol_id=?2 ORDER BY id LIMIT 1",
            params![invalid_id, fx.gen_symbol_id],
        )
        .unwrap();
        invalid_id
    };
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &fx.repo, &fx.index_a, port_a);
    assert_eq!(snapshot_of(port_a), fx.gen_a);
    let port_b = free_port();
    let server_b = start_server(binary, &fx.repo, &fx.index, port_b);
    assert_eq!(snapshot_of(port_b), fx.gen_b);
    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    client_a.init("mcp-context-symbol-details-a");
    client_b.init("mcp-context-symbol-details-b");
    assert!(proxy_a.take_requests().is_empty());
    assert!(proxy_b.take_requests().is_empty());

    // 27-tool discovery order/tail pin unchanged; openxref_context declares 8 branches.
    let listed = client_b.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 27);
    let tool_names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        &tool_names[tool_names.len() - 3..],
        &[
            "openxref_mount_file_diff",
            "openxref_mount_file_history",
            "openxref_mount_file_blame"
        ]
    );
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .unwrap();
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(branches.len(), 8);
    let details_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "symbol_details")
        .unwrap();
    assert_eq!(details_branch["additionalProperties"], false);
    assert_eq!(details_branch["required"], json!(["kind", "symbol_id"]));
    assert_eq!(
        details_branch["properties"]["location_limit"]["default"],
        20
    );
    assert_eq!(
        details_branch["properties"]["max_output_bytes"]["default"],
        262144
    );
    assert_eq!(
        details_branch["properties"]["max_source_read_bytes"]["default"],
        8388608
    );

    let direct_details = |port: u16, gen: &str, id: i64, extra: &str| {
        let (status, body) = http_get(port, &details_uri(gen, id, extra));
        assert_eq!(status, 200, "{body}");
        body
    };
    let gen_a_get = direct_details(port_a, &fx.gen_a, fx.gen_symbol_id, "");
    let gen_b_get = direct_details(port_b, &fx.gen_b, fx.gen_symbol_id, "");
    let high_default = direct_details(port_b, &fx.gen_b, high_odd_id, "");
    let high_limit2 = direct_details(port_b, &fx.gen_b, high_odd_id, "&location_limit=2");
    let high_limit3 = direct_details(port_b, &fx.gen_b, high_odd_id, "&location_limit=3");
    let external_get = direct_details(port_b, &fx.gen_b, fx.external_id, "");
    let invalid_get = direct_details(port_b, &fx.gen_b, invalid_scan_id, "");
    assert_eq!(high_default["locations"].as_array().unwrap().len(), 3);
    assert_eq!(high_default["locations_status"], "located");
    assert!(high_default["raw_symbol"].is_null());
    assert!(high_default["container"].is_null());
    assert!(high_default["signature"].is_null());
    assert_eq!(high_limit2["partial"]["reason"], "location_limit");
    assert!(high_limit3["partial"].is_null());
    assert_eq!(external_get["locations_status"], "no_stored_locations");
    assert_eq!(invalid_get["locations_status"], "no_readable_location");
    assert_eq!(invalid_get["partial"]["reason"], "invalid_location_rows");
    assert!(
        invalid_get["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap()
            > 0
    );

    // A/B fixed pin parity for same bare ID; B-only injected odd ID is not found on A.
    let a_args = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "symbol_details", "symbol_id": fx.gen_symbol_id},
            {"kind": "symbol_details", "symbol_id": high_odd_id}
        ]
    });
    let a_batch =
        assert_context_success_parity(&mut client_a, &proxy_a, port_a, &fx.gen_a, &a_args);
    assert_eq!(a_batch["response"]["items"][0]["data"], gen_a_get);
    assert_eq!(a_batch["response"]["items"][1]["ok"], false);
    assert_eq!(
        a_batch["response"]["items"][1]["error"]["code"],
        "not_found"
    );
    let b_gen_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [{"kind": "symbol_details", "symbol_id": fx.gen_symbol_id}]
    });
    let b_gen =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &b_gen_args);
    assert_eq!(b_gen["response"]["items"][0]["data"], gen_b_get);
    assert_ne!(
        gen_a_get["locations"][0]["start_byte"],
        gen_b_get["locations"][0]["start_byte"]
    );

    // Mixed real batch: GET field parity, K/K+1, metadata/null, compact bytes
    // error, unknown/no-stored/no-readable, semantic item-local errors and real shared work.
    let mixed_items = vec![
        json!({"kind": "file", "path": "src/demo.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "symbol_details", "symbol_id": fx.gen_symbol_id}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id, "location_limit": 2}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id, "location_limit": 3}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id, "max_output_bytes": 1}),
        json!({"kind": "symbol_details", "symbol_id": fx.external_id}),
        json!({"kind": "symbol_details", "symbol_id": invalid_scan_id}),
        json!({"kind": "symbol_details", "symbol_id": 9_007_199_254_740_992i64}),
        json!({"kind": "symbol_details", "symbol_id": 0}),
        json!({"kind": "symbol_details", "symbol_id": -1}),
        json!({"kind": "symbol_details", "symbol_id": i64::MIN}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id, "location_limit": 0}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id, "max_output_bytes": 262145}),
        json!({"kind": "symbol_details", "symbol_id": high_odd_id, "max_source_read_bytes": 67108865}),
    ];
    let mixed_args = json!({"snapshot_id": fx.gen_b, "items": mixed_items});
    let mixed =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &mixed_args);
    let response = &mixed["response"];
    let out = response["items"].as_array().unwrap();
    assert_eq!(out.len(), 15);
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[1]["data"], gen_b_get);
    assert_eq!(out[2]["data"], high_default);
    assert_eq!(out[3]["data"], high_limit2);
    assert_eq!(out[4]["data"], high_limit3);
    assert_eq!(out[5]["ok"], false);
    assert_eq!(
        out[5]["error"]["code"],
        "symbol_details_output_byte_budget_too_small"
    );
    assert!(out[5].get("data").is_none());
    assert_eq!(out[6]["data"], external_get);
    assert_eq!(out[7]["data"], invalid_get);
    assert_eq!(out[8]["ok"], false);
    assert_eq!(out[8]["error"]["code"], "not_found");
    for index in [9usize, 10, 11, 12, 13, 14] {
        assert_eq!(out[index]["ok"], false, "{}", out[index]);
        assert_eq!(out[index]["error"]["code"], "bad_request", "{}", out[index]);
        assert!(out[index].get("data").is_none());
    }
    assert_eq!(response["work"]["symbol_details_items_ok"], 6);
    assert_eq!(response["work"]["file_items_ok"], 1);
    let mut expected_bytes = DEMO_B.len() as u64;
    for index in [1usize, 2, 3, 4, 6, 7] {
        expected_bytes += out[index]["data"]["work"]["line_index_bytes_scanned"]
            .as_u64()
            .unwrap();
    }
    assert_eq!(response["work"]["file_bytes_read"], expected_bytes);
    assert_eq!(
        response["response_bytes"].as_u64().unwrap() as usize,
        serde_json::to_vec(response).unwrap().len()
    );

    // Real exact_path refs v2 cursor continuation mixed with symbol_details
    // siblings; cursor and omitted options forwarded unchanged.
    let page1_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {"kind": "refs", "symbol_id": fx.many_id, "exact_path": "src/many.c", "limit": 1},
            {"kind": "symbol_details", "symbol_id": high_odd_id}
        ]
    });
    let page1 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &page1_args);
    let page1_out = page1["response"]["items"].as_array().unwrap();
    assert_eq!(page1_out[0]["ok"], true);
    assert_eq!(page1_out[0]["data"]["exact_path"], "src/many.c");
    let cursor = page1_out[0]["data"]["next_cursor"]
        .as_str()
        .expect("real exact_path v2 cursor")
        .to_string();
    assert_eq!(page1_out[1]["data"], high_default);
    let page2_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": fx.many_id,
                "exact_path": "src/many.c",
                "limit": 2,
                "cursor": cursor
            },
            {"kind": "symbol_details", "symbol_id": fx.alpha_id},
            {"kind": "symbol_details", "symbol_id": high_odd_id, "location_limit": 2}
        ]
    });
    let page2 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &page2_args);
    let page2_out = page2["response"]["items"].as_array().unwrap();
    assert_eq!(page2_out[0]["ok"], true);
    assert_eq!(
        page2_out[0]["data"],
        http_get(
            port_b,
            &exact_uri(
                &fx.gen_b,
                fx.many_id,
                "src/many.c",
                Some(2),
                Some(cursor.as_str())
            )
        )
        .1
    );
    assert_eq!(
        page2_out[1]["data"],
        direct_details(port_b, &fx.gen_b, fx.alpha_id, "")
    );
    assert_eq!(page2_out[2]["data"], high_limit2);

    // Structurally valid business-invalid options forward once, stay item-local
    // and preserve the real cursor refs sibling.
    let semantic_args = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": fx.many_id,
                "exact_path": "src/many.c",
                "limit": 2,
                "cursor": cursor
            },
            {"kind": "symbol_details", "symbol_id": high_odd_id, "location_limit": 0},
            {"kind": "symbol_details", "symbol_id": high_odd_id, "max_output_bytes": 262145},
            {"kind": "symbol_details", "symbol_id": 0}
        ]
    });
    let semantic =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &fx.gen_b, &semantic_args);
    let semantic_out = semantic["response"]["items"].as_array().unwrap();
    assert_eq!(semantic_out[0]["ok"], true);
    assert_eq!(semantic_out[0]["data"], page2_out[0]["data"]);
    for index in [1usize, 2, 3] {
        assert_eq!(semantic_out[index]["ok"], false);
        assert_eq!(semantic_out[index]["error"]["code"], "bad_request");
        assert!(semantic_out[index].get("data").is_none());
    }

    // Local structural zero-request matrix including raw wire 1.0/1e0 lexemes.
    let raw_value = |raw: &str| -> Value { serde_json::from_str(raw).unwrap() };
    let local_cases = vec![
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": "1"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1.5}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1.0}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": true}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": null}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": [1]}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": {"id": 1}}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": raw_value("9223372036854775808")}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": raw_value("-9223372036854775809")}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": null}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": -1}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": 1.0}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": "1"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": true}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": raw_value("18446744073709551616")}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "max_output_bytes": null}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "max_output_bytes": []}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "max_source_read_bytes": {}}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "snapshot_id": fx.gen_b}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "root": "/tmp"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "path": "src/demo.c"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "origin": "A"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "cursor": "x"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "pin": "pin"}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details", "symbol_id": 1, "extra": 1}]}),
        json!({"snapshot_id": fx.gen_b, "items": [{"kind": "symbol_details_v2", "symbol_id": 1}]}),
        json!({"snapshot_id": fx.gen_b, "items": [
            {"kind": "refs", "symbol_id": fx.many_id, "exact_path": "src/many.c", "cursor": "refs1:raw"},
            {"kind": "symbol_details", "symbol_id": 1, "location_limit": null}
        ]}),
        json!({"snapshot_id": fx.gen_a, "items": [{"kind": "symbol_details", "symbol_id": raw_value("9223372036854775808")}]}),
    ];
    for invalid in local_cases {
        assert_local_bad_request(&mut client_b, &proxy_b, &invalid);
    }
    for (raw_item, label) in [
        (
            r#"{"kind":"symbol_details","symbol_id":1.0}"#,
            "symbol_id float",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1e0}"#,
            "symbol_id exponent",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"location_limit":1.0}"#,
            "location_limit float",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"max_source_read_bytes":1e2}"#,
            "max_source_read_bytes exponent",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"max_output_bytes":18446744073709551616}"#,
            "max_output_bytes overflow",
        ),
    ] {
        client_b.next_id += 1;
        let id = client_b.next_id;
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"openxref_context","arguments":{{"snapshot_id":"{}","items":[{raw_item}]}}}}}}"#,
            fx.gen_b
        );
        client_b.send_raw_expect_response(&line);
        let response: Value = serde_json::from_str(&client_b.read_line()).unwrap();
        let error = &response["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{label}: {response}");
        assert_eq!(error["retryable"], false, "{label}: {response}");
        assert_eq!(response["result"]["isError"], true, "{label}: {response}");
        assert_eq!(response["result"]["_meta"]["http_status"], 400);
    }
    assert!(
        proxy_b.take_requests().is_empty(),
        "local structural errors must make zero backend requests"
    );

    // Wrong pin wins before semantic item validation, one POST, typed 409.
    let wrong_args = json!({
        "snapshot_id": fx.gen_a,
        "items": [{"kind": "symbol_details", "symbol_id": 0, "location_limit": 0}]
    });
    let wrong = assert_context_error_parity(&mut client_b, &proxy_b, port_b, &wrong_args, 409);
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert!(wrong.get("items").is_none());

    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_b.is_empty());
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    drop(server_a);
    drop(server_b);
}

#[test]
fn mcp_context_symbol_details_large_file_8m_source_and_inner_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    const FILE_SIZE: usize = 1024 * 1024;
    let content = {
        let mut bytes = Vec::with_capacity(FILE_SIZE);
        bytes.extend_from_slice(b"int large_symbol(void) { return 1; }\n");
        while bytes.len() < FILE_SIZE {
            bytes.extend_from_slice(b"// pad 1MiB exact shared source work\n");
        }
        bytes.truncate(FILE_SIZE);
        if bytes.last() != Some(&b'\n') {
            let last = bytes.len() - 1;
            bytes[last] = b'\n';
        }
        bytes
    };
    assert_eq!(content.len(), FILE_SIZE);
    write(&repo, "src/large.c", &content);
    let _commit = commit_all(&repo, "large 1MiB generation");
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let symbol_id = symbol_id_for(&index, &gen, "large_symbol", "src/large.c");
    let zero_source_id: i64 = {
        let mut store = Store::open_rw(&db_path(&index, &gen)).unwrap();
        let conn = store.conn();
        // Duplicate raw location in the same file: one line index per item.
        conn.execute(
            "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
             SELECT ?1,file_id,start_byte,end_byte,line,col,end_line,end_col,'declaration','second-origin'
             FROM symbol_locations WHERE symbol_id=?1 ORDER BY id LIMIT 1",
            params![symbol_id],
        )
        .unwrap();
        store
            .upsert_symbol(
                "l1",
                "ctx_zero_source",
                None,
                "c",
                "zero_source",
                "function",
                None,
                None,
                None,
                None,
                false,
                "l1",
            )
            .unwrap()
    };
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(binary, &repo, &index, port);
    assert_eq!(snapshot_of(port), gen);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    client.init("mcp-context-symbol-details-large");
    assert!(proxy.take_requests().is_empty());

    let direct_default = {
        let (status, body) = http_get(port, &details_uri(&gen, symbol_id, ""));
        assert_eq!(status, 200, "{body}");
        body
    };
    assert_eq!(direct_default["locations"].as_array().unwrap().len(), 2);
    assert_eq!(direct_default["work"]["line_indexes_built"], 1);
    assert_eq!(
        direct_default["work"]["line_index_bytes_scanned"],
        FILE_SIZE as u64
    );
    let direct_zero = {
        let (status, body) = http_get(port, &details_uri(&gen, zero_source_id, ""));
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["locations_status"], "no_stored_locations");
        body
    };

    // 8 x 1MiB same-file details: each item reuses its own one-file cache but
    // re-scans across items, exactly filling the shared 8 MiB cap. A following
    // zero-source details sibling still succeeds; the next positive-byte item is
    // rejected at admission as a typed batch work limit with no data.
    let mut items: Vec<Value> = (0..8)
        .map(|_| json!({"kind": "symbol_details", "symbol_id": symbol_id}))
        .collect();
    items.push(json!({"kind": "symbol_details", "symbol_id": zero_source_id}));
    items.push(json!({"kind": "symbol_details", "symbol_id": symbol_id}));
    let args = json!({"snapshot_id": gen, "items": items});
    let batch = assert_context_success_parity(&mut client, &proxy, port, &gen, &args);
    let response = &batch["response"];
    assert_eq!(response["complete"], false, "{response}");
    assert_eq!(response["limit_status"]["hit"], true);
    assert_eq!(response["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(response["limit_status"]["limit"], 8 * 1024 * 1024);
    assert_eq!(response["limit_status"]["used"], 8 * FILE_SIZE as u64);
    let out = response["items"].as_array().unwrap();
    assert_eq!(out.len(), 10);
    for item in &out[..8] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["data"], direct_default, "{item}");
        assert_eq!(item["data"]["work"]["line_indexes_built"], 1, "{item}");
        assert_eq!(
            item["data"]["work"]["line_index_bytes_scanned"], FILE_SIZE as u64,
            "{item}"
        );
    }
    assert_eq!(out[8]["ok"], true, "{}", out[8]);
    assert_eq!(out[8]["data"], direct_zero);
    assert_eq!(out[8]["data"]["work"]["line_index_bytes_scanned"], 0);
    assert_eq!(out[9]["ok"], false, "{}", out[9]);
    assert_eq!(out[9]["error"]["code"], "batch_limit_exceeded");
    assert_eq!(out[9]["error"]["limit"]["kind"], "request_work_bytes");
    assert_eq!(out[9]["error"]["limit"]["used"], 8 * FILE_SIZE as u64);
    assert!(out[9].get("data").is_none());
    assert_eq!(response["work"]["file_bytes_read"], 8 * FILE_SIZE as u64);
    assert_eq!(response["work"]["symbol_details_items_ok"], 9);
    assert_eq!(response["work"]["successful_items"], 9);
    assert_eq!(response["work"]["failed_items"], 1);
    assert_eq!(response["work"]["skipped_items"], 0);
    assert_eq!(
        response["response_bytes"].as_u64().unwrap() as usize,
        serde_json::to_vec(response).unwrap().len()
    );

    // Inner item source cap smaller than the file is a successful item-local
    // partial (zero scan/charge); the same batch's file sibling still reads.
    let partial_cap_args = json!({
        "snapshot_id": gen,
        "items": [
            {
                "kind": "symbol_details",
                "symbol_id": symbol_id,
                "max_source_read_bytes": FILE_SIZE - 1
            },
            {
                "kind": "file",
                "path": "src/large.c",
                "start_line": 0,
                "end_line": 1
            }
        ]
    });
    let partial = assert_context_success_parity(&mut client, &proxy, port, &gen, &partial_cap_args);
    let partial_response = &partial["response"];
    assert_eq!(partial_response["complete"], true, "{partial_response}");
    let partial_out = partial_response["items"].as_array().unwrap();
    assert_eq!(partial_out[0]["ok"], true, "{}", partial_out[0]);
    assert_eq!(
        partial_out[0]["data"]["partial"]["reason"],
        "source_read_budget"
    );
    assert!(partial_out[0]["data"]["locations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        partial_out[0]["data"]["work"]["line_index_bytes_scanned"],
        0
    );
    assert_eq!(partial_out[0]["data"], {
        let (status, body) = http_get(
            port,
            &details_uri(
                &gen,
                symbol_id,
                &format!("&max_source_read_bytes={}", FILE_SIZE - 1),
            ),
        );
        assert_eq!(status, 200, "{body}");
        body
    });
    assert_eq!(partial_out[1]["ok"], true, "{}", partial_out[1]);
    assert_eq!(partial_out[1]["kind"], "file");
    assert_eq!(
        partial_response["work"]["file_bytes_read"],
        FILE_SIZE as u64
    );
    assert_eq!(partial_response["work"]["symbol_details_items_ok"], 1);
    assert_eq!(partial_response["work"]["file_items_ok"], 1);

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(server);
}
