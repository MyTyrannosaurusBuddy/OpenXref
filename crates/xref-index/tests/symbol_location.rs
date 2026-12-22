//! Library-only fixed-snapshot selected-symbol identity location tests (#104).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    Searcher, SearcherBindingError, SymbolLocationQueryError, SymbolLocationResolution,
    SymbolLocationWork, MAX_SYMBOL_LOCATION_ROWS,
};
use xref_index::store::Store;

const UTF8_CONTENT: &str = "/* é */\nint utf8_fn(void) { return 0; }\n";
const CRLF_UTF8_CONTENT: &str =
    "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";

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

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(
        root,
        &["config", "user.email", "symbol-location@example.test"],
    );
    run_git(root, &["config", "user.name", "Symbol Location Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[allow(clippy::too_many_arguments)]
fn add_symbol(store: &mut Store, key: &str, name: &str) -> i64 {
    store
        .upsert_symbol(
            "l1", key, None, "c", name, "function", None, None, None, None, false, "l1",
        )
        .unwrap()
}

fn file_id(store: &Store, path: &str) -> i64 {
    store
        .conn()
        .query_row("SELECT id FROM files WHERE path=?1", params![path], |row| {
            row.get(0)
        })
        .unwrap()
}

struct ControlledIds {
    prio: i64,
    tie: i64,
    decl: i64,
    other: i64,
    bad_fallback: i64,
    all_bad: i64,
    orphan: i64,
    empty: i64,
    p2_coords: i64,
    p2_utf16_bad: i64,
    p2_definition: i64,
}

fn inject_controlled_rows(index: &Path, gen: &str) -> ControlledIds {
    let db = index.join("generations").join(gen).join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    let fa = file_id(&store, "src/dual_a.c");
    let fb = file_id(&store, "src/dual_b.c");
    let f_utf8 = file_id(&store, "src/utf8.c");
    let f_crlf = file_id(&store, "src/crlf_utf8.c");
    let size_a: i64 = store
        .conn()
        .query_row("SELECT size FROM files WHERE id=?1", params![fa], |row| {
            row.get(0)
        })
        .unwrap();
    let mid = UTF8_CONTENT.find('é').unwrap() as u32 + 1;

    // Definition priority over an earlier declaration row.
    let prio = add_symbol(&mut store, "ctrl_prio", "ctrl_prio");
    store
        .insert_symbol_location(prio, fa, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();
    store
        .insert_symbol_location(prio, fb, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();

    // Two definitions tie: stable lowest location id wins.
    let tie = add_symbol(&mut store, "ctrl_tie", "ctrl_tie");
    store
        .insert_symbol_location(tie, fa, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();
    store
        .insert_symbol_location(tie, fb, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();

    // No definition: declaration outranks an earlier "other" role.
    let decl = add_symbol(&mut store, "ctrl_decl", "ctrl_decl");
    store
        .insert_symbol_location(decl, fa, 0, 3, 1, 1, 1, 4, "reference")
        .unwrap();
    store
        .insert_symbol_location(decl, fb, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();

    // Only another readable role: return its raw role, never "definition".
    let other = add_symbol(&mut store, "ctrl_other", "ctrl_other");
    store
        .insert_symbol_location(other, fa, 0, 3, 1, 1, 1, 4, "reference")
        .unwrap();

    // Bad definition row is skipped; valid declaration fallback is returned.
    let bad_fallback = add_symbol(&mut store, "ctrl_bad_fallback", "ctrl_bad_fallback");
    store
        .insert_symbol_location(
            bad_fallback,
            fa,
            0,
            (size_a as u32).saturating_add(10),
            1,
            1,
            1,
            4,
            "definition",
        )
        .unwrap();
    store
        .insert_symbol_location(bad_fallback, fb, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();

    // A corrupt file record with a root-outside path, copied from a valid
    // file's content range so only path ownership rejects it.
    store
        .conn()
        .execute(
            "INSERT INTO files(doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,
                               content_pack,content_offset,content_length,indexed_at)
             SELECT (SELECT COALESCE(MAX(doc_id),0)+1 FROM files),
                    '../outside.c','../outside.c',repo,lang,size,mtime,hash,is_ascii,
                    content_pack,content_offset,content_length,indexed_at
             FROM files WHERE path='src/dual_a.c'",
            [],
        )
        .unwrap();
    let outside_id = store.conn().last_insert_rowid();

    // Every row of this symbol is a bad record (outside root, out-of-bounds,
    // missing file row, invalid stored line, mid-UTF8 byte offset, empty role).
    let all_bad = add_symbol(&mut store, "ctrl_all_bad", "ctrl_all_bad");
    store
        .insert_symbol_location(all_bad, outside_id, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();
    store
        .insert_symbol_location(
            all_bad,
            fa,
            0,
            (size_a as u32).saturating_add(10),
            1,
            1,
            1,
            4,
            "definition",
        )
        .unwrap();
    store
        .conn()
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO symbol_locations
             (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin)
             VALUES(?1,999999999,0,3,1,1,1,4,'definition','l1')",
            params![all_bad],
        )
        .unwrap();
    store
        .conn()
        .execute_batch("PRAGMA foreign_keys=ON;")
        .unwrap();
    store
        .insert_symbol_location(all_bad, fb, 0, 3, 0, 1, 1, 4, "definition")
        .unwrap();
    store
        .insert_symbol_location(all_bad, f_utf8, mid, mid + 1, 1, 1, 1, 2, "definition")
        .unwrap();
    store
        .insert_symbol_location(all_bad, fb, 0, 3, 1, 1, 1, 4, "")
        .unwrap();

    let orphan = store
        .upsert_external_symbol("scip", "ext_ctrl_orphan")
        .unwrap();
    let empty = add_symbol(&mut store, "ctrl_empty", "ctrl_empty");

    // P2: line/col cache must agree with the authoritative byte interval on a
    // CRLF + multi-byte file. Line 2 starts after "// é\r\n" and contains
    // "/* é */ int alpha...": "int alpha" starts at byte column 10 (bytes,
    // not UTF-16 units). Line 3 "int beta" starts at line 3/byte column 1.
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u32;
    let beta = CRLF_UTF8_CONTENT.find("int beta").unwrap() as u32;
    let p2_definition = add_symbol(&mut store, "ctrl_p2_definition", "ctrl_p2_definition");
    store
        .insert_symbol_location(
            p2_definition,
            f_crlf,
            alpha,
            alpha + 3,
            2,
            10,
            2,
            13,
            "definition",
        )
        .unwrap();
    // Bad definition (wrong cached line 100 on the same file) is skipped and
    // the correct declaration on line 2/col 10 is selected; both rows share
    // one built line-start index.
    let p2_coords = add_symbol(&mut store, "ctrl_p2_coords", "ctrl_p2_coords");
    store
        .insert_symbol_location(
            p2_coords,
            f_crlf,
            beta,
            beta + 3,
            100,
            1,
            100,
            4,
            "definition",
        )
        .unwrap();
    store
        .insert_symbol_location(
            p2_coords,
            f_crlf,
            alpha,
            alpha + 3,
            2,
            10,
            2,
            13,
            "declaration",
        )
        .unwrap();
    // UTF-16-style column 9 (instead of the byte column 10 after é) is
    // contradictory; skip it and select the CRLF line-3 declaration.
    let p2_utf16_bad = add_symbol(&mut store, "ctrl_p2_utf16_bad", "ctrl_p2_utf16_bad");
    store
        .insert_symbol_location(
            p2_utf16_bad,
            f_crlf,
            alpha,
            alpha + 3,
            2,
            9,
            2,
            12,
            "definition",
        )
        .unwrap();
    store
        .insert_symbol_location(
            p2_utf16_bad,
            f_crlf,
            beta,
            beta + 3,
            3,
            1,
            3,
            4,
            "declaration",
        )
        .unwrap();

    ControlledIds {
        prio,
        tie,
        decl,
        other,
        bad_fallback,
        all_bad,
        orphan,
        empty,
        p2_coords,
        p2_utf16_bad,
        p2_definition,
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleIdentity {
    snapshot_id: String,
    symbol_id: i64,
    name: String,
    scheme: String,
    kind: String,
    lang: String,
    container: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OracleResolution {
    Unknown,
    NoReadable(OracleIdentity),
    Located(OracleIdentity, OracleLocation),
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
    // The oracle validates line/col independently from bytes below; no
    // library helper is called for the expected coordinates.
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

fn oracle_lookup(
    conn: &Connection,
    files: &HashMap<i64, OracleFile>,
    root: Option<&Path>,
    snapshot_id: &str,
    symbol_id: i64,
) -> OracleResolution {
    let identity = conn
        .query_row(
            "SELECT id,name,scheme,kind,lang,container FROM symbols WHERE id=?1",
            params![symbol_id],
            |row| {
                Ok(OracleIdentity {
                    snapshot_id: snapshot_id.to_string(),
                    symbol_id: row.get(0)?,
                    name: row.get(1)?,
                    scheme: row.get(2)?,
                    kind: row.get(3)?,
                    lang: row.get(4)?,
                    container: row.get(5)?,
                })
            },
        )
        .optional()
        .unwrap();
    let Some(identity) = identity else {
        return OracleResolution::Unknown;
    };
    let mut stmt = conn
        .prepare(
            "SELECT l.id,l.file_id,l.role,l.start_byte,l.end_byte,l.line,l.col,l.end_line,l.end_col,
                    f.path,f.hash,f.size,f.content_pack
             FROM symbol_locations l LEFT JOIN files f ON f.id=l.file_id
             WHERE l.symbol_id=?1
             ORDER BY CASE l.role WHEN 'definition' THEN 0
                                  WHEN 'declaration' THEN 1 ELSE 2 END,
                      l.id ASC",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![symbol_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, Option<String>>(12)?,
            ))
        })
        .unwrap();
    for row in rows {
        let (
            location_id,
            fid,
            role,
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
        let Some(oracle_file) = files.get(&fid) else {
            continue;
        };
        if oracle_file.path != db_path
            || oracle_file.hash != db_hash
            || oracle_file.size != db_size as u64
            || oracle_file.content_pack != db_pack
        {
            continue;
        }
        if !oracle_safe_path(&oracle_file.path) {
            continue;
        }
        if let Some(root) = root {
            if !root.join(&oracle_file.path).starts_with(root) {
                continue;
            }
        }
        let start = start_byte as usize;
        let end = end_byte as usize;
        if end > oracle_file.bytes.len()
            || !oracle_boundary(&oracle_file.bytes, start)
            || !oracle_boundary(&oracle_file.bytes, end)
        {
            continue;
        }
        if oracle_line_col(&oracle_file.bytes, start) != (line, col)
            || oracle_line_col(&oracle_file.bytes, end) != (end_line, end_col)
        {
            continue;
        }
        return OracleResolution::Located(
            identity,
            OracleLocation {
                location_id,
                path: oracle_file.path.clone(),
                role,
                start_byte,
                end_byte,
                line,
                col,
                end_line,
                end_col,
            },
        );
    }
    OracleResolution::NoReadable(identity)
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

fn assert_work_sane(work: SymbolLocationWork, located: bool) {
    assert_eq!(work.algorithm, "sqlite_symbol_locations_identity_index");
    assert_eq!(work.symbol_rows_accessed, 1);
    assert!(work.location_rows_accessed <= MAX_SYMBOL_LOCATION_ROWS);
    assert!(work.invalid_location_rows_skipped <= work.location_rows_accessed);
    assert!(work.line_indexes_built <= work.location_rows_accessed);
    if located {
        assert!(work.location_rows_accessed >= 1);
        assert!(work.line_indexes_built >= 1);
        assert!(work.line_index_bytes_scanned > 0);
    }
    assert!(work.sqlite_vm_steps > 0);
}

fn assert_generation_matches_sqlite_oracle(
    searcher: &Searcher,
    index: &Path,
    gen: &str,
) -> (usize, usize) {
    let pin = searcher.snapshot_id();
    assert_eq!(pin, gen);
    let db = index.join("generations").join(gen).join("index.sqlite");
    let conn = Connection::open(&db).unwrap();
    let files = load_oracle_files(index, gen);
    let root = manifest_root(index, gen);
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM symbols ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    let mut located = 0usize;
    let mut no_location = 0usize;
    for id in &ids {
        let expected = oracle_lookup(&conn, &files, root.as_deref(), gen, *id);
        match expected {
            OracleResolution::Unknown => unreachable!(),
            OracleResolution::NoReadable(identity) => {
                no_location += 1;
                match searcher.symbol_location_by_id(pin, *id).unwrap() {
                    SymbolLocationResolution::NoReadableLocation {
                        identity: got,
                        work,
                    } => {
                        assert_eq!(
                            (
                                &got.snapshot_id,
                                got.symbol_id,
                                &got.name,
                                &got.scheme,
                                &got.kind,
                                &got.lang,
                                &got.container
                            ),
                            (
                                &identity.snapshot_id,
                                identity.symbol_id,
                                &identity.name,
                                &identity.scheme,
                                &identity.kind,
                                &identity.lang,
                                &identity.container
                            ),
                            "identity mismatch for no-location symbol {id}"
                        );
                        assert_work_sane(work, false);
                    }
                    other => panic!("expected NoReadableLocation for {id}, got {other:?}"),
                }
            }
            OracleResolution::Located(identity, expected_location) => {
                located += 1;
                match searcher.symbol_location_by_id(pin, *id).unwrap() {
                    SymbolLocationResolution::Located {
                        identity: got,
                        location,
                        work,
                    } => {
                        assert_eq!(
                            (
                                &got.snapshot_id,
                                got.symbol_id,
                                &got.name,
                                &got.scheme,
                                &got.kind,
                                &got.lang,
                                &got.container
                            ),
                            (
                                &identity.snapshot_id,
                                identity.symbol_id,
                                &identity.name,
                                &identity.scheme,
                                &identity.kind,
                                &identity.lang,
                                &identity.container
                            ),
                            "identity mismatch for located symbol {id}"
                        );
                        assert_eq!(
                            (
                                location.location_id,
                                &location.path,
                                &location.role,
                                location.start_byte,
                                location.end_byte,
                                location.line,
                                location.col,
                                location.end_line,
                                location.end_col
                            ),
                            (
                                expected_location.location_id,
                                &expected_location.path,
                                &expected_location.role,
                                expected_location.start_byte,
                                expected_location.end_byte,
                                expected_location.line,
                                expected_location.col,
                                expected_location.end_line,
                                expected_location.end_col
                            ),
                            "location oracle mismatch for symbol {id}"
                        );
                        assert_work_sane(work, true);
                    }
                    other => panic!("expected Located for {id}, got {other:?}"),
                }
            }
        }
    }
    // Also exercise unknown ids through the public pinned entry.
    for unknown in [-1i64, 0, i64::MAX] {
        match searcher.symbol_location_by_id(pin, unknown) {
            Err(SymbolLocationQueryError::UnknownSymbol {
                snapshot_id,
                symbol_id,
            }) => {
                assert_eq!(snapshot_id, pin);
                assert_eq!(symbol_id, unknown);
            }
            other => panic!("expected UnknownSymbol for {unknown}, got {other:?}"),
        }
    }
    (located, no_location)
}

#[test]
fn symbol_location_two_real_git_generations_oracle_priority_bad_rows_and_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_git_repo(&repo);
    write(
        &repo,
        "src/dual_a.c",
        "int shared_name(void) { return 1; }\n",
    );
    write(
        &repo,
        "src/dual_b.c",
        "int shared_name(void) { return 2; }\n",
    );
    write(&repo, "include/api.h", "int api_fn(int x);\n");
    write(&repo, "src/api_impl.c", "int api_fn(int x) { return x; }\n");
    write(&repo, "src/utf8.c", UTF8_CONTENT);
    write(&repo, "src/crlf_utf8.c", CRLF_UTF8_CONTENT);
    write(&repo, "src/rename.c", "int old_name(void) { return 4; }\n");
    write(
        &repo,
        "src/removed.c",
        "int removed_name(void) { return 5; }\n",
    );
    write(&repo, "src/keep.c", "int keep_name(void) { return 6; }\n");
    run_git(&repo, &["add", "-A"]);
    run_git(&repo, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen_a = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();

    // Generation B: rename old_name file/function, remove removed.c, add
    // added.c, keep keep.c unchanged.
    fs::rename(repo.join("src/rename.c"), repo.join("src/renamed.c")).unwrap();
    write(
        &repo,
        "src/renamed.c",
        "int renamed_name(void) { return 4; }\n",
    );
    fs::remove_file(repo.join("src/removed.c")).unwrap();
    write(&repo, "src/added.c", "int added_name(void) { return 7; }\n");
    run_git(&repo, &["add", "-A"]);
    run_git(&repo, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen_b = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);

    let ctrl_a = inject_controlled_rows(&index, &gen_a);
    let ctrl_b = inject_controlled_rows(&index, &gen_b);
    let a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();

    // Independent SQLite oracle item-by-item for every symbol in both fixed
    // generations (including real symbols and all injected controlled rows).
    let (a_located, a_no_loc) = assert_generation_matches_sqlite_oracle(&a, &index, &gen_a);
    let (b_located, b_no_loc) = assert_generation_matches_sqlite_oracle(&b, &index, &gen_b);
    assert!(a_located >= 8, "A located symbols: {a_located}");
    assert!(b_located >= 8, "B located symbols: {b_located}");
    assert!(a_no_loc >= 3, "A no-location symbols: {a_no_loc}");
    assert!(b_no_loc >= 3, "B no-location symbols: {b_no_loc}");

    // Same-name different identities: selecting each exact id never mixes.
    let store_a =
        Store::open(&index.join("generations").join(&gen_a).join("index.sqlite")).unwrap();
    let mut stmt = store_a
        .conn()
        .prepare("SELECT id FROM symbols WHERE name='shared_name' ORDER BY id")
        .unwrap();
    let shared_ids: Vec<i64> = stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert_eq!(shared_ids.len(), 2, "two same-name identities");
    let mut shared_paths = Vec::new();
    for id in &shared_ids {
        let SymbolLocationResolution::Located {
            identity, location, ..
        } = a.symbol_location_by_id(&gen_a, *id).unwrap()
        else {
            panic!("same-name symbol {id} must be located");
        };
        assert_eq!(identity.symbol_id, *id);
        assert_eq!(identity.name, "shared_name");
        shared_paths.push(location.path);
    }
    shared_paths.sort();
    assert_eq!(shared_paths, vec!["src/dual_a.c", "src/dual_b.c"]);

    // Real C header/source symbols named api_fn: each exact id resolves its
    // own stored role/path (definition is never inferred from the name).
    let api_ids: Vec<i64> = store_a
        .conn()
        .prepare("SELECT id FROM symbols WHERE name='api_fn' ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert!(!api_ids.is_empty());
    let mut saw_api_definition = false;
    for api_id in &api_ids {
        let SymbolLocationResolution::Located { location, .. } =
            a.symbol_location_by_id(&gen_a, *api_id).unwrap()
        else {
            panic!("api_fn symbol {api_id} must be located");
        };
        if location.path == "src/api_impl.c" {
            assert_eq!(location.role, "definition");
            saw_api_definition = true;
        }
        if location.path == "include/api.h" {
            assert_eq!(location.role, "declaration");
        }
    }
    assert!(
        saw_api_definition,
        "api_fn definition identity must be located"
    );

    // Controlled definition priority, stable tie, declaration/other raw role,
    // bad-row skip/fallback, all-bad, orphan/external and no-location.
    let SymbolLocationResolution::Located {
        location: prio_loc,
        work: prio_work,
        ..
    } = a.symbol_location_by_id(&gen_a, ctrl_a.prio).unwrap()
    else {
        panic!("ctrl_prio must be located");
    };
    assert_eq!(prio_loc.role, "definition");
    assert_eq!(prio_loc.path, "src/dual_b.c");
    assert_eq!(prio_work.invalid_location_rows_skipped, 0);
    assert_eq!(prio_work.location_rows_accessed, 2);

    let SymbolLocationResolution::Located {
        location: tie_loc, ..
    } = a.symbol_location_by_id(&gen_a, ctrl_a.tie).unwrap()
    else {
        panic!("ctrl_tie must be located");
    };
    assert_eq!(tie_loc.role, "definition");
    assert_eq!(tie_loc.path, "src/dual_a.c");

    let SymbolLocationResolution::Located {
        location: decl_loc, ..
    } = a.symbol_location_by_id(&gen_a, ctrl_a.decl).unwrap()
    else {
        panic!("ctrl_decl must be located");
    };
    assert_eq!(decl_loc.role, "declaration");
    assert_eq!(decl_loc.path, "src/dual_b.c");

    let SymbolLocationResolution::Located {
        location: other_loc,
        ..
    } = a.symbol_location_by_id(&gen_a, ctrl_a.other).unwrap()
    else {
        panic!("ctrl_other must be located");
    };
    assert_eq!(other_loc.role, "reference");
    assert_eq!(other_loc.path, "src/dual_a.c");

    let SymbolLocationResolution::Located {
        location: fallback_loc,
        work: fallback_work,
        ..
    } = a
        .symbol_location_by_id(&gen_a, ctrl_a.bad_fallback)
        .unwrap()
    else {
        panic!("ctrl_bad_fallback must fall back to declaration");
    };
    assert_eq!(fallback_loc.role, "declaration");
    assert_eq!(fallback_loc.path, "src/dual_b.c");
    assert_eq!(fallback_work.invalid_location_rows_skipped, 1);
    assert_eq!(fallback_work.location_rows_accessed, 2);

    let SymbolLocationResolution::NoReadableLocation {
        identity: all_bad_identity,
        work: all_bad_work,
    } = a.symbol_location_by_id(&gen_a, ctrl_a.all_bad).unwrap()
    else {
        panic!("ctrl_all_bad must have no readable location");
    };
    assert_eq!(all_bad_identity.symbol_id, ctrl_a.all_bad);
    assert_eq!(all_bad_work.location_rows_accessed, 6);
    assert_eq!(all_bad_work.invalid_location_rows_skipped, 6);

    let SymbolLocationResolution::NoReadableLocation {
        identity: orphan_identity,
        work: orphan_work,
    } = a.symbol_location_by_id(&gen_a, ctrl_a.orphan).unwrap()
    else {
        panic!("external orphan must have no readable location");
    };
    assert_eq!(orphan_identity.scheme, "scip");
    assert_eq!(orphan_identity.kind, "external");
    assert_eq!(orphan_identity.lang, "");
    assert_eq!(orphan_identity.container, None);
    assert_eq!(orphan_work.location_rows_accessed, 0);
    assert_eq!(orphan_work.invalid_location_rows_skipped, 0);

    let SymbolLocationResolution::NoReadableLocation {
        work: empty_work, ..
    } = a.symbol_location_by_id(&gen_a, ctrl_a.empty).unwrap()
    else {
        panic!("symbol with no locations must be no readable location");
    };
    assert_eq!(empty_work.location_rows_accessed, 0);

    // P2: CRLF + multi-byte file coordinates are checked against bytes.
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u32;
    let beta = CRLF_UTF8_CONTENT.find("int beta").unwrap() as u32;
    let SymbolLocationResolution::Located {
        location: p2_definition_loc,
        work: p2_definition_work,
        ..
    } = a
        .symbol_location_by_id(&gen_a, ctrl_a.p2_definition)
        .unwrap()
    else {
        panic!("ctrl_p2_definition must be located");
    };
    assert_eq!(p2_definition_loc.path, "src/crlf_utf8.c");
    assert_eq!(p2_definition_loc.role, "definition");
    assert_eq!(
        (p2_definition_loc.start_byte, p2_definition_loc.end_byte),
        (alpha, alpha + 3)
    );
    assert_eq!(
        (
            p2_definition_loc.line,
            p2_definition_loc.col,
            p2_definition_loc.end_line,
            p2_definition_loc.end_col
        ),
        (2, 10, 2, 13),
        "byte column 10 after multi-byte é on CRLF line 2"
    );
    assert_eq!(p2_definition_work.invalid_location_rows_skipped, 0);
    assert_eq!(p2_definition_work.line_indexes_built, 1);
    assert_eq!(
        p2_definition_work.line_index_bytes_scanned,
        CRLF_UTF8_CONTENT.len()
    );

    let SymbolLocationResolution::Located {
        location: p2_coords_loc,
        work: p2_coords_work,
        ..
    } = a.symbol_location_by_id(&gen_a, ctrl_a.p2_coords).unwrap()
    else {
        panic!("ctrl_p2_coords must fall back to declaration");
    };
    assert_eq!(p2_coords_loc.role, "declaration");
    assert_eq!(p2_coords_loc.location_id > 0, true);
    assert_eq!(
        (p2_coords_loc.line, p2_coords_loc.col),
        (2, 10),
        "contradictory line-100 definition must be skipped"
    );
    assert_eq!(p2_coords_work.location_rows_accessed, 2);
    assert_eq!(p2_coords_work.invalid_location_rows_skipped, 1);
    assert_eq!(
        p2_coords_work.line_indexes_built, 1,
        "both same-file candidates reuse one line-start index"
    );
    assert_eq!(
        p2_coords_work.line_index_bytes_scanned,
        CRLF_UTF8_CONTENT.len(),
        "reuse must scan the file bytes only once"
    );

    let SymbolLocationResolution::Located {
        location: p2_utf16_loc,
        work: p2_utf16_work,
        ..
    } = a
        .symbol_location_by_id(&gen_a, ctrl_a.p2_utf16_bad)
        .unwrap()
    else {
        panic!("ctrl_p2_utf16_bad must fall back to declaration");
    };
    assert_eq!(p2_utf16_loc.role, "declaration");
    assert_eq!(
        (p2_utf16_loc.start_byte, p2_utf16_loc.end_byte),
        (beta, beta + 3)
    );
    assert_eq!(
        (
            p2_utf16_loc.line,
            p2_utf16_loc.col,
            p2_utf16_loc.end_line,
            p2_utf16_loc.end_col
        ),
        (3, 1, 3, 4),
        "CRLF line 3 starts at byte column 1"
    );
    assert_eq!(p2_utf16_work.location_rows_accessed, 2);
    assert_eq!(p2_utf16_work.invalid_location_rows_skipped, 1);
    assert_eq!(p2_utf16_work.line_indexes_built, 1);
    assert_eq!(
        p2_utf16_work.line_index_bytes_scanned,
        CRLF_UTF8_CONTENT.len()
    );

    // Wrong/empty pin is checked before identity/rows, never falls back to
    // CURRENT or the other loaded generation; unknown ids are distinct.
    for wrong in ["", "not-the-loaded-pin", gen_b.as_str()] {
        match a.symbol_location_by_id(wrong, ctrl_a.prio) {
            Err(SymbolLocationQueryError::SnapshotMismatch { requested, loaded }) => {
                assert_eq!(requested, wrong);
                assert_eq!(loaded, gen_a);
            }
            other => panic!("expected SnapshotMismatch for {wrong:?}, got {other:?}"),
        }
        assert!(matches!(
            a.symbol_location_by_id(wrong, i64::MAX),
            Err(SymbolLocationQueryError::SnapshotMismatch { .. })
        ));
    }
    match b.symbol_location_by_id(&gen_a, ctrl_b.prio) {
        Err(SymbolLocationQueryError::SnapshotMismatch { requested, loaded }) => {
            assert_eq!(requested, gen_a);
            assert_eq!(loaded, gen_b);
        }
        other => panic!("expected B searcher to reject pin A, got {other:?}"),
    }

    // Real rename/delete/add behavior and old-generation retention.
    let old_id: i64 = store_a
        .conn()
        .query_row("SELECT id FROM symbols WHERE name='old_name'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let removed_id: i64 = store_a
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE name='removed_name'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let SymbolLocationResolution::Located {
        location: old_loc, ..
    } = a.symbol_location_by_id(&gen_a, old_id).unwrap()
    else {
        panic!("A old_name must be located");
    };
    assert_eq!(old_loc.path, "src/rename.c");
    let SymbolLocationResolution::Located {
        location: removed_loc,
        ..
    } = a.symbol_location_by_id(&gen_a, removed_id).unwrap()
    else {
        panic!("A removed_name must be located");
    };
    assert_eq!(removed_loc.path, "src/removed.c");

    for removed_name in ["old_name", "removed_name"] {
        let found: Option<i64> = b
            .store()
            .conn()
            .query_row(
                "SELECT id FROM symbols WHERE name=?1",
                params![removed_name],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert!(found.is_none(), "B must not contain {removed_name}");
    }
    for (name, path) in [
        ("renamed_name", "src/renamed.c"),
        ("added_name", "src/added.c"),
    ] {
        let id: i64 = b
            .store()
            .conn()
            .query_row(
                "SELECT id FROM symbols WHERE name=?1",
                params![name],
                |row| row.get(0),
            )
            .unwrap();
        let SymbolLocationResolution::Located { location, .. } =
            b.symbol_location_by_id(&gen_b, id).unwrap()
        else {
            panic!("B {name} must be located");
        };
        assert_eq!(location.path, path);
    }
    // Old A symbol id under B pin must never return A's old path or identity.
    match b.symbol_location_by_id(&gen_b, old_id) {
        Err(SymbolLocationQueryError::UnknownSymbol { .. }) => {}
        Ok(SymbolLocationResolution::Located {
            identity, location, ..
        }) => {
            assert_ne!(identity.name, "old_name");
            assert_ne!(location.path, "src/rename.c");
        }
        Ok(SymbolLocationResolution::NoReadableLocation { identity, .. }) => {
            assert_ne!(identity.name, "old_name");
        }
        Err(other) => panic!("unexpected B old_id outcome: {other:?}"),
    }

    // P1: Searcher construction binds Store and SnapshotData by the store's
    // generation identity. Normal A/B open_generation is the positive
    // control; a same-generation different read connection is also accepted.
    let snapshot_a2 = xref_index::search::load_generation(&index, &gen_a).unwrap();
    let store_a2 =
        Store::open(&index.join("generations").join(&gen_a).join("index.sqlite")).unwrap();
    let a2 = Searcher::from_snapshot(snapshot_a2, store_a2).unwrap();
    assert_eq!(a2.snapshot_id(), gen_a);
    assert_eq!(
        a2.symbol_location_by_id(&gen_a, ctrl_a.prio).unwrap(),
        a.symbol_location_by_id(&gen_a, ctrl_a.prio).unwrap(),
        "same-generation independent read connection is a positive control"
    );
    // A snapshot + B store (and B snapshot + A store) must be typed rejected
    // at construction, never returning identity/coordinates under a pin.
    let snapshot_a_for_b = xref_index::search::load_generation(&index, &gen_a).unwrap();
    let store_b_for_mix =
        Store::open(&index.join("generations").join(&gen_b).join("index.sqlite")).unwrap();
    match Searcher::from_snapshot(snapshot_a_for_b, store_b_for_mix) {
        Err(SearcherBindingError::StorePathMismatch {
            snapshot_path,
            store_path,
        }) => {
            assert_eq!(
                snapshot_path,
                fs::canonicalize(index.join("generations").join(&gen_a).join("index.sqlite"))
                    .unwrap()
                    .display()
                    .to_string()
            );
            assert_eq!(
                store_path,
                fs::canonicalize(index.join("generations").join(&gen_b).join("index.sqlite"))
                    .unwrap()
                    .display()
                    .to_string()
            );
        }
        Ok(_) => panic!("A snapshot + B store must be typed rejected"),
        Err(other) => panic!("unexpected A/B binding error: {other:?}"),
    }
    let snapshot_b_for_a = xref_index::search::load_generation(&index, &gen_b).unwrap();
    let store_a_for_mix =
        Store::open(&index.join("generations").join(&gen_a).join("index.sqlite")).unwrap();
    match Searcher::from_snapshot(snapshot_b_for_a, store_a_for_mix) {
        Err(SearcherBindingError::StorePathMismatch { .. }) => {}
        Ok(_) => panic!("B snapshot + A store must be typed rejected"),
        Err(other) => panic!("unexpected B/A binding error: {other:?}"),
    }

    // Publish B moved CURRENT; dirty worktree must not affect either fixed
    // generation, and the old generation remains readable unchanged.
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    write(
        &repo,
        "src/dirty.c",
        "int dirty_name(void) { return 99; }\n",
    );
    write(
        &repo,
        "src/keep.c",
        "int dirty_edit(void) { return 100; }\n",
    );
    let SymbolLocationResolution::Located {
        location: old_after,
        ..
    } = a.symbol_location_by_id(&gen_a, old_id).unwrap()
    else {
        panic!("A old_name must remain located after B/dirty");
    };
    assert_eq!(old_after.path, "src/rename.c");
    let keep_id: i64 = b
        .store()
        .conn()
        .query_row("SELECT id FROM symbols WHERE name='keep_name'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let SymbolLocationResolution::Located {
        location: keep_b, ..
    } = b.symbol_location_by_id(&gen_b, keep_id).unwrap()
    else {
        panic!("B keep_name must stay located");
    };
    assert_eq!(keep_b.path, "src/keep.c");
    assert!(b
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE name='dirty_name'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .unwrap()
        .is_none());
    // Re-run oracle parity after dirty worktree changes.
    let (a_located_after, _) = assert_generation_matches_sqlite_oracle(&a, &index, &gen_a);
    let (b_located_after, _) = assert_generation_matches_sqlite_oracle(&b, &index, &gen_b);
    assert_eq!(a_located_after, a_located);
    assert_eq!(b_located_after, b_located);
}

fn force_generation_name_for_test(index: &Path, old_gen: &str, new_gen: &str) {
    if old_gen == new_gen {
        return;
    }
    let generations = index.join("generations");
    fs::rename(generations.join(old_gen), generations.join(new_gen)).unwrap();
    let manifest_path = generations.join(new_gen).join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["generation"] = Value::String(new_gen.to_string());
    if let Some(segments) = manifest["segments"].as_array_mut() {
        for segment in segments {
            if segment.get("generation").is_some() {
                segment["generation"] = Value::String(new_gen.to_string());
            }
        }
    }
    if let Some(packs) = manifest["content"]["packs"].as_array_mut() {
        for pack in packs {
            if pack.get("generation").is_some() {
                pack["generation"] = Value::String(new_gen.to_string());
            }
        }
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let db = generations.join(new_gen).join("index.sqlite");
    {
        let rw = Store::open_rw(&db).unwrap();
        rw.set_meta("generation", new_gen).unwrap();
    }
    fs::write(index.join("CURRENT"), new_gen).unwrap();
}

#[test]
fn same_generation_name_in_different_index_dirs_is_rejected_by_store_file_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let root_a = tmp.path().join("root_a");
    let root_b = tmp.path().join("root_b");
    let index_a = tmp.path().join("index_a");
    let index_b = tmp.path().join("index_b");
    let anchor = "int anchor_fn(void) { return 0; }\n";
    write(&root_a, "anchor.c", anchor);
    write(&root_b, "anchor.c", anchor);
    build_index(&IndexOptions::new(&root_a, &index_a)).unwrap();
    let gen_a = fs::read_to_string(index_a.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    build_index(&IndexOptions::new(&root_b, &index_b)).unwrap();
    let gen_b = fs::read_to_string(index_b.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    // Generation names are only unique inside one index directory; reproduce
    // two distinct index directories that use the same generation name.
    force_generation_name_for_test(&index_b, &gen_b, &gen_a);
    let b_db = index_b
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite");
    let b_only_id = {
        let mut store = Store::open_rw(&b_db).unwrap();
        let file_id = file_id(&store, "anchor.c");
        let id = add_symbol(&mut store, "b_only_key", "b_only_symbol");
        store
            .insert_symbol_location(id, file_id, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        id
    };

    // Direct A open still knows only A: the B-only identity id is unknown.
    let a = Searcher::open_generation(Path::new(""), &index_a, &gen_a).unwrap();
    match a.symbol_location_by_id(&gen_a, b_only_id) {
        Err(SymbolLocationQueryError::UnknownSymbol {
            snapshot_id,
            symbol_id,
        }) => {
            assert_eq!(snapshot_id, gen_a);
            assert_eq!(symbol_id, b_only_id);
        }
        other => panic!("A direct open must not know B-only symbol {b_only_id}: {other:?}"),
    }
    // B's own pin/gen name + B store is self-consistent and positive.
    let b = Searcher::open_generation(Path::new(""), &index_b, &gen_a).unwrap();
    match b.symbol_location_by_id(&gen_a, b_only_id).unwrap() {
        SymbolLocationResolution::Located {
            identity, location, ..
        } => {
            assert_eq!(identity.snapshot_id, gen_a);
            assert_eq!(identity.symbol_id, b_only_id);
            assert_eq!(identity.name, "b_only_symbol");
            assert_eq!(location.path, "anchor.c");
            assert_eq!(location.role, "definition");
        }
        other => panic!("B direct open must locate B-only symbol: {other:?}"),
    }

    // Same generation name (and same anchor.c bytes/content hash) in two
    // different index directories must still be rejected by database file
    // identity; it must never return B's identity/location under A's pin.
    let snapshot_a = xref_index::search::load_generation(&index_a, &gen_a).unwrap();
    let store_b = Store::open(&b_db).unwrap();
    match Searcher::from_snapshot(snapshot_a, store_b) {
        Err(SearcherBindingError::StorePathMismatch {
            snapshot_path,
            store_path,
        }) => {
            assert_eq!(
                snapshot_path,
                fs::canonicalize(
                    index_a
                        .join("generations")
                        .join(&gen_a)
                        .join("index.sqlite")
                )
                .unwrap()
                .display()
                .to_string()
            );
            assert_eq!(
                store_path,
                fs::canonicalize(&b_db).unwrap().display().to_string()
            );
            assert_ne!(snapshot_path, store_path);
        }
        Ok(_) => panic!("same generation name in another index dir must be typed rejected"),
        Err(other) => panic!("unexpected cross-index binding error: {other:?}"),
    }
    // B snapshot + B store same database file remains a positive control.
    let snapshot_b = xref_index::search::load_generation(&index_b, &gen_a).unwrap();
    let store_b2 = Store::open(&b_db).unwrap();
    let same_b = Searcher::from_snapshot(snapshot_b, store_b2).unwrap();
    assert_eq!(same_b.snapshot_id(), gen_a);
    assert!(matches!(
        same_b.symbol_location_by_id(&gen_a, b_only_id).unwrap(),
        SymbolLocationResolution::Located { location, .. } if location.path == "anchor.c"
    ));
}
