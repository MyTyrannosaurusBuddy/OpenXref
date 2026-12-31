//! #210: opt-in retained fixed-generation GET /api/v1/file/symbols HTTP
//! adapter over real Git A/B/C C/C++/Java fixtures, independent SQLite
//! symbols/symbol_locations oracle + raw Git blob byte-to-UTF16 oracle,
//! default HTTP byte parity, duplicate declaration/definition positions,
//! >2000 real symbols limit cap and deterministic ownership barriers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request as AxumRequest, State as AxumState};
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use rusqlite::OpenFlags;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_router,
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const FILE_SYMBOLS_ROUTE: &str = "/api/v1/file/symbols";
const FILE_ROUTE: &str = "/api/v1/file";
const OUTLINE_C: &str = "src/outline.c";
const OUTLINE_H: &str = "src/outline.h";
const OUTLINE_JAVA: &str = "src/Outline.java";
const SHIFT_C: &str = "src/shift.c";
const NO_TRAILING_C: &str = "src/no_trailing.c";
const UNICODE_C: &str = "src/unicode.c";
const EMPTY_C: &str = "src/empty.c";
const ONLY_COMMENT_C: &str = "src/only_comment.c";
const ONE_SAME_C: &str = "src/one/same.c";
const TWO_SAME_C: &str = "src/two/same.c";
const A_ONLY_C: &str = "src/a_only.c";
const B_ONLY_C: &str = "src/b_only.c";
const C_ONLY_C: &str = "src/c_only.c";
const EXACT_SMALL_C: &str = "src/exact_small.c";
const MANY_SYMS_C: &str = "src/many_syms.c";
const SPECIAL_C: &str = "src/special dir/中文 空格+100%.c";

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
        &["config", "user.email", "retained-files@example.com"],
    );
    git(root, &["config", "user.name", "Retained Files Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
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

fn build_generation(repo: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    (generation, manifest)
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

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn utf16_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn utf16_position(text: &str, starts: &[usize], mut byte: usize) -> (u32, u32) {
    byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    let line = starts
        .partition_point(|start| *start <= byte)
        .saturating_sub(1);
    let line_start = starts[line];
    let character = text[line_start..byte].encode_utf16().count() as u32;
    (line as u32, character)
}

fn assert_file_symbols_shape(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["path", "snapshot_id", "symbols", "truncated"],
        "{body}"
    );
    assert!(body["snapshot_id"].is_string());
    assert!(body["path"].is_string());
    assert!(body["truncated"].is_boolean());
    let symbols = body["symbols"].as_array().expect("symbols array");
    assert!(symbols.len() <= 2000, "{body}");
    for symbol in symbols {
        let symbol = symbol
            .as_object()
            .unwrap_or_else(|| panic!("not symbol object: {symbol}"));
        let mut symbol_keys: Vec<&str> = symbol.keys().map(String::as_str).collect();
        symbol_keys.sort_unstable();
        assert_eq!(
            symbol_keys,
            [
                "end_byte",
                "end_character",
                "end_line",
                "kind",
                "name",
                "start_byte",
                "start_character",
                "start_line",
                "symbol_id"
            ],
            "{symbol:?}"
        );
        assert!(symbol["symbol_id"].is_i64());
        assert!(symbol["name"].is_string());
        assert!(symbol["kind"].is_string());
        for key in [
            "start_byte",
            "end_byte",
            "start_line",
            "start_character",
            "end_line",
            "end_character",
        ] {
            assert!(symbol[key].is_u64() || symbol[key].is_i64(), "{symbol:?}");
        }
    }
}

#[derive(Debug, Clone)]
struct OutlineRow {
    symbol_id: i64,
    name: String,
    kind: String,
    line: i64,
    col: i64,
    location_id: i64,
    start_byte: i64,
    end_byte: i64,
}

struct FileSymbolsFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

fn many_symbols_source() -> String {
    (0..2005)
        .map(|index| format!("int many_{index:04}(void) {{ return {index}%3; }}\n"))
        .collect()
}

impl FileSymbolsFixture {
    fn outline_c_a() -> Vec<u8> {
        "#include \"outline.h\"\r\n\
         /* 中文 😀 */\r\n\
         struct Widget {\r\n\
         \x20 int field_a;\r\n\
         \x20 int field_b;\r\n\
         };\r\n\
         int global_var = 1;\r\n\
         int helper(int x) {\r\n\
         \x20 int local_x = x + global_var;\r\n\
         \x20 return local_x;\r\n\
         }\r\n\
         int fwd(void);\r\n\
         int fwd(void) { return 7; }\r\n\
         int same_line_a(void) { return 0; } int same_line_b(void) { return 1; }\r\n"
            .as_bytes()
            .to_vec()
    }

    fn outline_c_b() -> Vec<u8> {
        "// B shifted header 1\n\
         // B shifted header 2\n\
         #include \"outline.h\"\n\
         struct Widget {\n\
         \x20 int field_a;\n\
         };\n\
         int global_var = 22;\n\
         int helper(int x) {\n\
         \x20 int local_x = x * 2;\n\
         \x20 return local_x;\n\
         }\n\
         int b_added_fn(void) { return 99; }\n\
         int fwd(void);\n\
         int fwd(void) { return 77; }\n\
         int same_line_a(void) { return 10; } int same_line_b(void) { return 11; }\n"
            .as_bytes()
            .to_vec()
    }

    fn outline_c_c() -> Vec<u8> {
        "/* C header 中文 */\n\
         /* second line */\n\
         /* third line */\n\
         #include \"outline.h\"\n\
         /* 中文 😀 shifted */\n\
         struct Widget {\n\
         \x20 int field_a;\n\
         \x20 int field_b;\n\
         };\n\
         int global_var = 333;\n\
         int helper(int x) {\n\
         \x20 int local_x = x + global_var;\n\
         \x20 return local_x;\n\
         }\n\
         int c_added_fn(void) { return 123; }\n\
         int fwd(void);\n\
         int fwd(void) { return 777; }\n\
         int same_line_a(void) { return 100; } int same_line_b(void) { return 101; }\n"
            .as_bytes()
            .to_vec()
    }

    fn outline_java(label: &str) -> Vec<u8> {
        format!(
            "// {label} shift\nclass Outline {{\n    int field_val;\n    int method(int x) {{ int local = x + {label_len}; return local; }}\n    int other;\n}}\n",
            label_len = label.len()
        )
        .into_bytes()
    }

    fn shift_source(label: &str) -> Vec<u8> {
        format!(
            "/* {label} */\nint shifted_{lower}(void) {{ return {len}; }}\n",
            lower = label.to_lowercase(),
            len = label.len()
        )
        .into_bytes()
    }

    fn write_initial(repo: &Path) {
        write(
            repo,
            OUTLINE_C,
            &String::from_utf8(Self::outline_c_a()).unwrap(),
        );
        write(
            repo,
            OUTLINE_H,
            "#pragma once\nint helper(int x);\nint only_decl(void);\n",
        );
        write(
            repo,
            OUTLINE_JAVA,
            &String::from_utf8(Self::outline_java("A")).unwrap(),
        );
        write(
            repo,
            SHIFT_C,
            &String::from_utf8(Self::shift_source("A")).unwrap(),
        );
        write(repo, NO_TRAILING_C, "int no_nl(void) { return 1; }");
        write(
            repo,
            UNICODE_C,
            "/* 😀中文 */ int unicode_fn(void) { return 0; }\n",
        );
        write(repo, EMPTY_C, "");
        write(repo, ONLY_COMMENT_C, "/* nothing here */\n");
        write(repo, ONE_SAME_C, "int same_fn(void) { return 1; }\n");
        write(
            repo,
            TWO_SAME_C,
            "// other dir\nint same_fn(void) { return 2; }\n",
        );
        write(repo, A_ONLY_C, "int a_only_fn(void) { return 1; }\n");
        write(
            repo,
            EXACT_SMALL_C,
            "int small_0(void) { return 0; }\nint small_1(void) { return 1; }\nint small_2(void) { return 2; }\n",
        );
        write(repo, MANY_SYMS_C, &many_symbols_source());
        write(repo, SPECIAL_C, "int special_fn(void) { return 0; }\n");
    }

    fn apply_b(repo: &Path) {
        fs::remove_file(repo.join(A_ONLY_C)).unwrap();
        fs::remove_file(repo.join(MANY_SYMS_C)).unwrap();
        write(repo, B_ONLY_C, "int b_only_fn(void) { return 1; }\n");
        write(
            repo,
            OUTLINE_C,
            &String::from_utf8(Self::outline_c_b()).unwrap(),
        );
        write(
            repo,
            OUTLINE_JAVA,
            &String::from_utf8(Self::outline_java("B")).unwrap(),
        );
        write(
            repo,
            SHIFT_C,
            &String::from_utf8(Self::shift_source("B")).unwrap(),
        );
    }

    fn apply_c(repo: &Path) {
        fs::remove_file(repo.join(B_ONLY_C)).unwrap();
        write(repo, C_ONLY_C, "int c_only_fn(void) { return 1; }\n");
        write(
            repo,
            OUTLINE_C,
            &String::from_utf8(Self::outline_c_c()).unwrap(),
        );
        write(
            repo,
            OUTLINE_JAVA,
            &String::from_utf8(Self::outline_java("C")).unwrap(),
        );
        write(
            repo,
            SHIFT_C,
            &String::from_utf8(Self::shift_source("C")).unwrap(),
        );
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        Self::write_initial(&repo);
        let commit_a = commit_all(&repo, "outline A");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));

        Self::apply_b(&repo);
        let commit_b = commit_all(&repo, "outline B");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));

        Self::apply_c(&repo);
        let commit_c = commit_all(&repo, "outline C");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

        // Live dirty/untracked changes after all three snapshots were built.
        write(
            &repo,
            SHIFT_C,
            "int live_dirty_shift(void) { return 999; }\n",
        );
        write(
            &repo,
            OUTLINE_C,
            "// live dirty outline\nint live_dirty_only(void) { return 1; }\n",
        );
        write(
            &repo,
            "src/dirty_untracked.c",
            "int untracked_fn(void) { return 0; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_a,
            commit_b,
            commit_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn commit_for(&self, gen: &str) -> &str {
        if gen == self.gen_a {
            &self.commit_a
        } else if gen == self.gen_b {
            &self.commit_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.commit_c
        }
    }

    fn raw_blob(&self, gen: &str, path: &str) -> Vec<u8> {
        let commit = self.commit_for(gen);
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args([
                "-c",
                "core.quotepath=false",
                "show",
                &format!("{commit}:{path}"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git show {commit}:{path} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn file_id(&self, gen: &str, path: &str) -> Option<i64> {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        con.query_row(
            "SELECT id FROM files WHERE path=?1",
            rusqlite::params![path],
            |row| row.get(0),
        )
        .ok()
    }

    fn sqlite_outline_rows(&self, gen: &str, path: &str) -> Vec<OutlineRow> {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let Some(file_id) = self.file_id(gen, path) else {
            return Vec::new();
        };
        let mut stmt = con
            .prepare(
                "SELECT s.id, s.name, s.kind, l.line, l.col, l.id, l.start_byte, l.end_byte
                 FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
                 WHERE l.file_id=?1",
            )
            .unwrap();
        let mut rows: Vec<OutlineRow> = stmt
            .query_map(rusqlite::params![file_id], |row| {
                Ok(OutlineRow {
                    symbol_id: row.get(0)?,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    line: row.get(3)?,
                    col: row.get(4)?,
                    location_id: row.get(5)?,
                    start_byte: row.get(6)?,
                    end_byte: row.get(7)?,
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows.sort_by_key(|row| (row.line, row.col, row.location_id));
        rows
    }

    fn oracle_outline(
        &self,
        gen: &str,
        path: &str,
        limit: Option<usize>,
        include_variables: Option<bool>,
        include_fields: Option<bool>,
    ) -> Value {
        let effective_limit = limit.unwrap_or(500).clamp(1, 2000);
        let vars = include_variables.unwrap_or(false);
        let fields = include_fields.unwrap_or(false);
        let mut rows = self.sqlite_outline_rows(gen, path);
        rows.retain(|row| (vars || row.kind != "variable") && (fields || row.kind != "field"));
        let truncated = rows.len() > effective_limit;
        rows.truncate(effective_limit);
        let raw = self.raw_blob(gen, path);
        let text = String::from_utf8_lossy(&raw).into_owned();
        assert_eq!(text.as_bytes(), raw.as_slice(), "fixture is valid UTF-8");
        let starts = utf16_starts(&text);
        let symbols: Vec<Value> = rows
            .iter()
            .map(|row| {
                let start = row.start_byte as usize;
                let end = row.end_byte as usize;
                assert_eq!(
                    &text[start..end],
                    row.name.as_str(),
                    "raw Git blob byte range {}..{} for {gen}:{path} {}",
                    row.start_byte,
                    row.end_byte,
                    row.name
                );
                let (sl, sc) = utf16_position(&text, &starts, start);
                let (el, ec) = utf16_position(&text, &starts, end);
                json!({
                    "symbol_id": row.symbol_id,
                    "name": row.name,
                    "kind": row.kind,
                    "start_byte": row.start_byte as u32,
                    "end_byte": row.end_byte as u32,
                    "start_line": sl,
                    "start_character": sc,
                    "end_line": el,
                    "end_character": ec,
                })
            })
            .collect();
        json!({
            "snapshot_id": gen,
            "path": path,
            "symbols": symbols,
            "truncated": truncated,
        })
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
        assert!(!self.repo.join(".git").join("index.lock").exists());
    }
}

fn file_symbols_url(
    snapshot_id: Option<&str>,
    path: Option<&str>,
    limit: Option<usize>,
    include_variables: Option<bool>,
    include_fields: Option<bool>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(pin) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(pin)));
    }
    if let Some(path) = path {
        params.push(format!("path={}", query_encode(path)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    if let Some(vars) = include_variables {
        params.push(format!("include_variables={vars}"));
    }
    if let Some(fields) = include_fields {
        params.push(format!("include_fields={fields}"));
    }
    let mut url = if params.is_empty() {
        FILE_SYMBOLS_ROUTE.to_string()
    } else {
        format!("{FILE_SYMBOLS_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

#[allow(clippy::too_many_arguments)]
async fn parity_outline(
    retained_port: u16,
    default_port: u16,
    fx: &FileSymbolsFixture,
    gen: &str,
    path: &str,
    limit: Option<usize>,
    include_variables: Option<bool>,
    include_fields: Option<bool>,
    extra: &str,
) -> Value {
    let url = file_symbols_url(
        Some(gen),
        Some(path),
        limit,
        include_variables,
        include_fields,
        extra,
    );
    let (status, payload, _body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_file_symbols_shape(&payload);
    let expected = fx.oracle_outline(gen, path, limit, include_variables, include_fields);
    assert_eq!(payload, expected, "{url}");
    payload
}

async fn read_snapshot_file(port: u16, path: &str, snapshot: &str) -> Value {
    let url = format!(
        "{FILE_ROUTE}?path={}&snapshot_id={}",
        query_encode(path),
        query_encode(snapshot)
    );
    let (status, _headers, body) = http_raw(port, "GET", &url).await;
    assert_eq!(status, 200, "{url}: {:?}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

fn service_options(
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: 2,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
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
    let app = xref_server::router_with_workers_and_limits(pool, None, 2, Vec::new(), None, None);
    start_router(app).await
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

fn parse_http_response(method: &str, raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let header_end = find_subsequence(raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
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
    let mut body = raw[header_end + 4..].to_vec();
    if method != "HEAD" {
        if chunked {
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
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
        let parsed = parse_http_response(method, &raw);
        if method == "HEAD" {
            assert!(parsed.2.is_empty(), "HEAD body must be empty: {raw:?}");
        }
        parsed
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

fn assert_error_envelope(status: u16, body: &Value, expected_status: u16, expected_code: &str) {
    assert_eq!(status, expected_status, "{body}");
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    assert_eq!(object.len(), 3, "{body}");
    for key in ["error", "code", "retryable"] {
        assert!(object.contains_key(key), "{body}");
    }
    assert!(
        body["error"].as_str().is_some_and(|text| !text.is_empty()),
        "{body}"
    );
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], expected_code == "busy", "{body}");
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, "GET", target).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, "GET", target).await;
    assert_eq!(
        status,
        default_status,
        "{target}: status mismatch retained_body={} default_body={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        header_value(&default_headers, "content-type"),
        "{target}: content-type mismatch"
    );
    assert_eq!(
        header_value(&headers, "content-length"),
        header_value(&default_headers, "content-length"),
        "{target}: content-length mismatch"
    );
    assert_eq!(
        body,
        default_body,
        "{target}: retained/default bytes differ\nretained={}\ndefault={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value, body)
}

async fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool, label: &str) {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_admission_idle(service: &RetainedService) {
    wait_until(
        Duration::from_secs(10),
        || {
            let stats = service.admission_stats();
            stats.executing_now == 0
                && stats.in_flight_now == 0
                && stats.waiting_now == 0
                && stats.available_permits == service.max_concurrent_requests()
        },
        "retained admission idle",
    )
    .await;
}

async fn start_blocking_holder(
    service: Arc<RetainedService>,
) -> (tokio::task::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = tokio::spawn(async move {
        service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
            .unwrap();
    });
    entered_rx.await.expect("blocking holder must enter worker");
    (holder, release_tx)
}

#[derive(Clone)]
struct BodyGate {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

impl BodyGate {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            resume: Arc::new(Notify::new()),
        }
    }
}

async fn gate_file_symbols_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == FILE_SYMBOLS_ROUTE
        && request.headers().contains_key("x-test-body-gate");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
    let gate = gate.clone();
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), true),
        move |(mut original, first)| {
            let gate = gate.clone();
            async move {
                let frame = original.next().await?;
                if first {
                    gate.entered.notify_one();
                    gate.resume.notified().await;
                }
                Some((frame, (original, false)))
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

async fn oneshot_status(app: axum::Router, method: &str, uri: &str) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_symbols_fixed_generations_oracle_routes_parity_and_chain() {
    let fx = FileSymbolsFixture::new();
    // Fixture sanity: duplicate same-id declaration/definition positions exist
    // in one real C file; real kinds include struct/field/variable/function.
    let outline_rows = fx.sqlite_outline_rows(&fx.gen_a, OUTLINE_C);
    let fwd_ids: Vec<i64> = outline_rows
        .iter()
        .filter(|row| row.name == "fwd")
        .map(|row| row.symbol_id)
        .collect();
    assert_eq!(fwd_ids.len(), 2, "real forward declaration + definition");
    assert_eq!(
        fwd_ids[0], fwd_ids[1],
        "same symbol_id for declaration/definition"
    );
    for kind in ["struct", "field", "variable", "function"] {
        assert!(
            outline_rows.iter().any(|row| row.kind == kind),
            "missing kind {kind}"
        );
    }
    let java_rows = fx.sqlite_outline_rows(&fx.gen_a, OUTLINE_JAVA);
    for kind in ["class", "field", "method", "variable"] {
        assert!(
            java_rows.iter().any(|row| row.kind == kind),
            "missing Java kind {kind}"
        );
    }

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let c_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(c_service.pin_generation(&fx.gen_c).unwrap());

    let probe = file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, "");
    // All fourteen previous constructors keep their exact path sets.
    for (label, app) in [
        ("file_xref", retained_file_xref_router(Arc::clone(&service))),
        (
            "file_xref_history",
            retained_file_xref_history_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs",
            retained_file_xref_history_refs_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs_blame",
            retained_file_xref_history_refs_blame_router(Arc::clone(&service)),
        ),
        (
            "search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "search_with_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "symbols_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
        ),
        (
            "files_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
                &service,
            )),
        ),
        (
            "tree_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "include_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
                Arc::clone(&service),
            ),
        ),
        (
            "include_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    for (label, uri, expected) in [
        (
            "file mounted",
            format!(
                "{FILE_ROUTE}?path={}&snapshot_id={}",
                query_encode(OUTLINE_C),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "refs mounted",
            "/api/v1/refs?symbol_id=abc".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "blame mounted",
            "/api/v1/file/blame?path=src/outline.c".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "history mounted",
            "/api/v1/file/history/pages".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "search mounted",
            "/api/v1/search?q=helper&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "symbols mounted",
            "/api/v1/symbols?name=helper&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "files mounted",
            "/api/v1/files?path=outline&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "tree mounted",
            "/api/v1/tree?path=src&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "include mounted",
            "/api/v1/include?path=src/outline.c&target=outline.h&snapshot_id=not-resident"
                .to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "file symbols mounted",
            file_symbols_url(Some("not-resident"), Some(OUTLINE_C), None, None, None, ""),
            StatusCode::CONFLICT,
        ),
        (
            "file symbols valid pin mounted",
            file_symbols_url(Some(&fx.gen_b), Some(OUTLINE_C), Some(5), None, None, ""),
            StatusCode::OK,
        ),
        (
            "tree descendants not mounted",
            format!(
                "/api/v1/tree/descendants?snapshot_id={}&directory=src",
                query_encode(&fx.gen_a)
            ),
            StatusCode::NOT_FOUND,
        ),
        (
            "health not mounted",
            "/api/v1/health".to_string(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            oneshot_status(
                retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
                    Arc::clone(&service)
                ),
                "GET",
                &uri,
            )
            .await,
            expected,
            "{label}"
        );
    }

    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
            Arc::clone(&service),
        ),
    )
    .await;
    let (c_port, c_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
            Arc::clone(&c_service),
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| {
        if gen == fx.gen_a || gen == fx.gen_b {
            port
        } else {
            c_port
        }
    };
    let default_for = |gen: &str| {
        if gen == fx.gen_a {
            default_a_port
        } else if gen == fx.gen_b {
            default_b_port
        } else {
            default_c_port
        }
    };

    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        for (include_variables, include_fields) in [
            (None, None),
            (Some(false), Some(false)),
            (Some(true), Some(false)),
            (Some(false), Some(true)),
            (Some(true), Some(true)),
        ] {
            for path in [OUTLINE_C, OUTLINE_JAVA] {
                parity_outline(
                    port_for(&gen),
                    default_for(&gen),
                    &fx,
                    &gen,
                    path,
                    Some(2000),
                    include_variables,
                    include_fields,
                    "",
                )
                .await;
            }
        }
    }
    // Filter independence and same-id duplicate locations.
    let default_a_payload = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        OUTLINE_C,
        None,
        None,
        None,
        "",
    )
    .await;
    let all_a = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        OUTLINE_C,
        Some(2000),
        Some(true),
        Some(true),
        "",
    )
    .await;
    let vars_a = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        OUTLINE_C,
        Some(2000),
        Some(true),
        Some(false),
        "",
    )
    .await;
    let fields_a = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        OUTLINE_C,
        Some(2000),
        Some(false),
        Some(true),
        "",
    )
    .await;
    let names = |payload: &Value| -> Vec<(String, String, i64)> {
        payload["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|symbol| {
                (
                    symbol["name"].as_str().unwrap().to_string(),
                    symbol["kind"].as_str().unwrap().to_string(),
                    symbol["symbol_id"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    let default_names = names(&default_a_payload);
    let all_names = names(&all_a);
    let vars_names = names(&vars_a);
    let fields_names = names(&fields_a);
    assert!(!default_names.iter().any(|(_, kind, _)| kind == "variable"));
    assert!(!default_names.iter().any(|(_, kind, _)| kind == "field"));
    assert!(default_names
        .iter()
        .any(|(name, kind, _)| name == "Widget" && kind == "struct"));
    assert!(default_names
        .iter()
        .any(|(name, kind, _)| name == "helper" && kind == "function"));
    assert!(vars_names
        .iter()
        .any(|(name, kind, _)| name == "global_var" && kind == "variable"));
    assert!(vars_names
        .iter()
        .any(|(name, kind, _)| name == "local_x" && kind == "variable"));
    assert!(!vars_names.iter().any(|(_, kind, _)| kind == "field"));
    assert!(fields_names
        .iter()
        .any(|(name, kind, _)| name == "field_a" && kind == "field"));
    assert!(fields_names
        .iter()
        .any(|(name, kind, _)| name == "field_b" && kind == "field"));
    assert!(!fields_names.iter().any(|(_, kind, _)| kind == "variable"));
    assert!(all_names.len() > vars_names.len() && vars_names.len() > default_names.len());
    assert!(all_names.len() > fields_names.len() && fields_names.len() > default_names.len());
    let fwd_entries: Vec<&Value> = all_a["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|symbol| symbol["name"] == "fwd")
        .collect();
    assert_eq!(fwd_entries.len(), 2);
    assert_eq!(fwd_entries[0]["symbol_id"], fwd_entries[1]["symbol_id"]);
    assert_ne!(fwd_entries[0]["start_byte"], fwd_entries[1]["start_byte"]);
    assert_ne!(fwd_entries[0]["start_line"], fwd_entries[1]["start_line"]);
    assert!(
        fwd_entries[0]["start_byte"].as_u64().unwrap()
            < fwd_entries[1]["start_byte"].as_u64().unwrap()
    );
    let same_line_a = all_a["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "same_line_a")
        .unwrap();
    let same_line_b = all_a["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "same_line_b")
        .unwrap();
    assert_eq!(same_line_a["start_line"], same_line_b["start_line"]);
    assert!(
        same_line_a["start_character"].as_u64().unwrap()
            < same_line_b["start_character"].as_u64().unwrap()
    );

    // Java class/field/method/variable filters.
    let java_default = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        OUTLINE_JAVA,
        Some(2000),
        None,
        None,
        "",
    )
    .await;
    let java_vars = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        OUTLINE_JAVA,
        Some(2000),
        Some(true),
        Some(true),
        "",
    )
    .await;
    let java_default_names = names(&java_default);
    let java_all_names = names(&java_vars);
    assert!(java_default_names
        .iter()
        .any(|(n, k, _)| n == "Outline" && k == "class"));
    assert!(java_default_names
        .iter()
        .any(|(n, k, _)| n == "method" && k == "method"));
    assert!(!java_default_names.iter().any(|(_, k, _)| k == "field"));
    assert!(!java_default_names.iter().any(|(_, k, _)| k == "variable"));
    assert!(java_all_names
        .iter()
        .any(|(n, k, _)| n == "field_val" && k == "field"));
    assert!(java_all_names
        .iter()
        .any(|(n, k, _)| n == "other" && k == "field"));
    assert!(java_all_names
        .iter()
        .any(|(n, k, _)| n == "x" && k == "variable"));
    assert!(java_all_names
        .iter()
        .any(|(n, k, _)| n == "local" && k == "variable"));
    assert!(java_all_names.len() > java_default_names.len());

    // A/B/C same path different source/ranges; pinned A while CURRENT=C.
    for (gen, server_port, default_port) in [
        (fx.gen_a.clone(), port, default_a_port),
        (fx.gen_b.clone(), port, default_b_port),
        (fx.gen_c.clone(), c_port, default_c_port),
    ] {
        let shift = parity_outline(
            server_port,
            default_port,
            &fx,
            &gen,
            SHIFT_C,
            Some(100),
            Some(true),
            Some(true),
            "",
        )
        .await;
        let shifted_name = shift["symbols"][0]["name"].as_str().unwrap().to_string();
        let expected_name = if gen == fx.gen_a {
            "shifted_a"
        } else if gen == fx.gen_b {
            "shifted_b"
        } else {
            "shifted_c"
        };
        assert_eq!(shifted_name, expected_name, "{gen}");
        let outline = parity_outline(
            server_port,
            default_port,
            &fx,
            &gen,
            OUTLINE_C,
            Some(2000),
            Some(true),
            Some(true),
            "",
        )
        .await;
        assert!(outline["symbols"].as_array().unwrap().len() >= 8);
        let file_payload = read_snapshot_file(server_port, SHIFT_C, &gen).await;
        let raw = fx.raw_blob(&gen, SHIFT_C);
        let expected_lines: Vec<&str> = std::str::from_utf8(&raw).unwrap().split('\n').collect();
        let actual_lines: Vec<&str> = file_payload["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect();
        assert_eq!(
            actual_lines, expected_lines,
            "{gen}: pinned GET file raw blob"
        );
        let symbol = &shift["symbols"][0];
        let start = symbol["start_byte"].as_u64().unwrap() as usize;
        let end = symbol["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(
            &raw[start..end],
            symbol["name"].as_str().unwrap().as_bytes(),
            "{gen}: byte range raw blob"
        );
    }
    assert_eq!(
        fx.raw_blob(&fx.gen_c, SHIFT_C),
        b"/* C */\nint shifted_c(void) { return 1; }\n"
    );
    assert_ne!(
        fx.raw_blob(&fx.gen_c, SHIFT_C),
        fs::read(fx.repo.join(SHIFT_C)).unwrap()
    );

    // Same symbol name in different files; add/delete across generations.
    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let one = parity_outline(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            ONE_SAME_C,
            None,
            None,
            None,
            "",
        )
        .await;
        let two = parity_outline(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            TWO_SAME_C,
            None,
            None,
            None,
            "",
        )
        .await;
        assert_eq!(one["symbols"][0]["name"], "same_fn");
        assert_eq!(two["symbols"][0]["name"], "same_fn");
        assert_ne!(
            one["symbols"][0]["symbol_id"],
            two["symbols"][0]["symbol_id"]
        );
        assert_ne!(
            one["symbols"][0]["start_line"],
            two["symbols"][0]["start_line"]
        );
        assert_eq!(one["path"], ONE_SAME_C);
        assert_eq!(two["path"], TWO_SAME_C);
    }
    let outline_404 =
        |gen: &str, path: &str| file_symbols_url(Some(gen), Some(path), None, None, None, "");
    for (gen, port_value, default_value, path, expect_ok) in [
        (fx.gen_a.clone(), port, default_a_port, A_ONLY_C, true),
        (fx.gen_b.clone(), port, default_b_port, A_ONLY_C, false),
        (fx.gen_c.clone(), c_port, default_c_port, A_ONLY_C, false),
        (fx.gen_a.clone(), port, default_a_port, B_ONLY_C, false),
        (fx.gen_b.clone(), port, default_b_port, B_ONLY_C, true),
        (fx.gen_c.clone(), c_port, default_c_port, B_ONLY_C, false),
        (fx.gen_a.clone(), port, default_a_port, C_ONLY_C, false),
        (fx.gen_b.clone(), port, default_b_port, C_ONLY_C, false),
        (fx.gen_c.clone(), c_port, default_c_port, C_ONLY_C, true),
    ] {
        if expect_ok {
            let payload = parity_outline(
                port_value,
                default_value,
                &fx,
                &gen,
                path,
                None,
                None,
                None,
                "",
            )
            .await;
            assert_eq!(payload["path"], path);
            assert_eq!(payload["symbols"].as_array().unwrap().len(), 1);
        } else {
            let url = outline_404(&gen, path);
            let (status, payload, _body) = parity_get(port_value, default_value, &url).await;
            assert_eq!(status, 404, "{url}: {payload}");
            assert_eq!(payload["code"], "not_found");
        }
    }

    // UTF-16 / CRLF / no-trailing-newline / empty / no-symbol / special path.
    let trailing = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        NO_TRAILING_C,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(trailing["symbols"][0]["name"], "no_nl");
    let unicode = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        UNICODE_C,
        None,
        None,
        None,
        "",
    )
    .await;
    let unicode_entry = &unicode["symbols"][0];
    assert_eq!(unicode_entry["name"], "unicode_fn");
    assert!(
        unicode_entry["start_byte"].as_u64().unwrap()
            > unicode_entry["start_character"].as_u64().unwrap(),
        "{unicode_entry:?}"
    );
    let empty = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        EMPTY_C,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(empty["symbols"], json!([]));
    assert_eq!(empty["truncated"], false);
    let only_comment = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        ONLY_COMMENT_C,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(only_comment["symbols"], json!([]));
    assert_eq!(only_comment["truncated"], false);
    let special = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        SPECIAL_C,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(special["path"], SPECIAL_C);
    assert_eq!(special["symbols"][0]["name"], "special_fn");
    let raw_special_url = format!(
        "{FILE_SYMBOLS_ROUTE}?snapshot_id={}&path=src%2Fspecial+dir%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B100%25.c",
        query_encode(&fx.gen_a)
    );
    let (status, _headers, body) = http_raw(port, "GET", &raw_special_url).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let raw_special: Value = serde_json::from_slice(&body).unwrap();
    assert_file_symbols_shape(&raw_special);
    assert_eq!(raw_special, special);
    let raw_special_pct20_url = format!(
        "{FILE_SYMBOLS_ROUTE}?snapshot_id={}&path=src%2Fspecial%20dir%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B100%25.c",
        query_encode(&fx.gen_a)
    );
    let (status, _headers, body) = http_raw(port, "GET", &raw_special_pct20_url).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let raw_special_pct20: Value = serde_json::from_slice(&body).unwrap();
    assert_file_symbols_shape(&raw_special_pct20);
    assert_eq!(raw_special_pct20, special);
    let special_file = read_snapshot_file(port, SPECIAL_C, &fx.gen_a).await;
    let raw_special_blob = fx.raw_blob(&fx.gen_a, SPECIAL_C);
    let expected_special_lines: Vec<&str> = std::str::from_utf8(&raw_special_blob)
        .unwrap()
        .split('\n')
        .collect();
    assert_eq!(
        special_file["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect::<Vec<_>>(),
        expected_special_lines
    );

    // Limit default/clamp/real >2000 cap and last item/truncated flags.
    let many_default = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MANY_SYMS_C,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(many_default["symbols"].as_array().unwrap().len(), 500);
    assert_eq!(many_default["truncated"], true);
    assert_eq!(many_default["symbols"][0]["name"], "many_0000");
    assert_eq!(many_default["symbols"][499]["name"], "many_0499");
    let many_zero = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MANY_SYMS_C,
        Some(0),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(many_zero["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(many_zero["truncated"], true);
    let many_2000 = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MANY_SYMS_C,
        Some(2000),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(many_2000["symbols"].as_array().unwrap().len(), 2000);
    assert_eq!(many_2000["truncated"], true);
    assert_eq!(many_2000["symbols"][0]["name"], "many_0000");
    assert_eq!(many_2000["symbols"][1999]["name"], "many_1999");
    for big_limit in [2001usize, 999_999] {
        let clamped = parity_outline(
            port,
            default_a_port,
            &fx,
            &fx.gen_a,
            MANY_SYMS_C,
            Some(big_limit),
            None,
            None,
            "",
        )
        .await;
        assert_eq!(clamped["symbols"].as_array().unwrap().len(), 2000);
        assert_eq!(clamped["truncated"], true);
        assert_eq!(clamped, many_2000);
    }
    let exact3 = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        EXACT_SMALL_C,
        Some(3),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(exact3["symbols"].as_array().unwrap().len(), 3);
    assert_eq!(exact3["truncated"], false);
    let under2 = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        EXACT_SMALL_C,
        Some(2),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(under2["symbols"].as_array().unwrap().len(), 2);
    assert_eq!(under2["truncated"], true);
    let one_limit = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        EXACT_SMALL_C,
        Some(1),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(one_limit["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(one_limit["symbols"][0]["name"], "small_0");
    assert_eq!(one_limit["truncated"], true);
    let zero_small = parity_outline(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        EXACT_SMALL_C,
        Some(0),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(zero_small["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(zero_small["symbols"], one_limit["symbols"]);
    assert_eq!(zero_small["truncated"], true);

    // Unknown query extras ignored byte-identically; GET-only HEAD/405.
    let base_url = file_symbols_url(
        Some(&fx.gen_a),
        Some(OUTLINE_C),
        Some(5),
        Some(false),
        Some(false),
        "",
    );
    let (base_status, _h, base_raw) = http_raw(port, "GET", &base_url).await;
    assert_eq!(base_status, 200);
    for extra in [
        "&future=1",
        "&future=1&future=2",
        "&root=/etc/passwd",
        "&repo=/elsewhere",
        "&commit=deadbeef",
        "&deadline_ms=0",
        "&max%5Fbytes=1",
        "&directory=../../etc",
    ] {
        let (status, _headers, body) = http_raw(port, "GET", &format!("{base_url}{extra}")).await;
        assert_eq!(status, 200, "{extra}");
        assert_eq!(body, base_raw, "{extra}");
    }
    for target in [
        file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, ""),
        file_symbols_url(None, Some(OUTLINE_C), None, None, None, ""),
        file_symbols_url(None, None, None, None, None, ""),
        file_symbols_url(
            Some(&fx.gen_a),
            Some(OUTLINE_C),
            None,
            None,
            None,
            "&origin=",
        ),
        file_symbols_url(Some(&fx.gen_a), Some("src/missing.c"), None, None, None, ""),
    ] {
        let (get_status, get_headers, get_body) = http_raw(port, "GET", &target).await;
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &target).await;
        assert_eq!(head_status, get_status, "{target}");
        assert_eq!(head_body, b"", "{target}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&get_headers, "content-type")
        );
        if let Some(length) = header_value(&get_headers, "content-length") {
            assert_eq!(
                header_value(&head_headers, "content-length"),
                Some(length),
                "{target}"
            );
        }
        if get_status == 200 {
            assert_eq!(
                header_value(&get_headers, "content-length"),
                Some(get_body.len().to_string().as_str())
            );
        }
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(
            port,
            method,
            &file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), None, None, None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }

    // Errors / origin / pin precedence / typed error envelope.
    let pin_a = query_encode(&fx.gen_a);
    let error_queries = [
        (format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}"), 400, "bad_request"),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&limit=-1"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&limit=abc"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&limit=18446744073709551616"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&limit=1&limit=2"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&include_variables=maybe"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&include_fields=maybe"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&include_variables=true&include_variables=false"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&include_fields=true&include_fields=false"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&path=src/shift.c"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&snapshot_id={pin_a}&path=src/outline.c"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&origin="),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/outline.c&origin=scip-a"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=src/missing.c"),
            404,
            "not_found",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path="),
            404,
            "not_found",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={pin_a}&path=%20"),
            404,
            "not_found",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=wrong&path=src/outline.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=&path=src/outline.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=%20{pin_a}&path=src/outline.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=CURRENT&path=src/outline.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=..%2Fgen&path=src/outline.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id={}&path=src/outline.c", fx.gen_c),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=wrong&path=src/outline.c&origin="),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=wrong&path=src/missing.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=wrong&path=src/outline.c&limit=abc"),
            400,
            "bad_request",
        ),
        (
            format!("{FILE_SYMBOLS_ROUTE}?snapshot_id=wrong"),
            400,
            "bad_request",
        ),
    ];
    for (query, expected_status, expected_code) in error_queries {
        let (status, headers, body) = http_raw(port, "GET", &query).await;
        assert_eq!(
            status,
            expected_status,
            "{query}: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        let error: Value = serde_json::from_slice(&body).unwrap();
        let object = error.as_object().unwrap();
        assert_eq!(object.len(), 3, "{query}: {error}");
        assert!(object.contains_key("error"));
        assert_eq!(error["code"], expected_code, "{query}: {error}");
        assert_eq!(error["retryable"], false, "{query}: {error}");
    }
    let (status, _headers, body) = http_raw(
        default_b_port,
        "GET",
        &file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), None, None, None, ""),
    )
    .await;
    assert_eq!(status, 409, "{:?}", String::from_utf8_lossy(&body));
    let load_before = service.registry_status().load_attempts_total;
    for bad_pin in ["", "   ", "CURRENT", "../gen", "/etc/passwd", "gen-unknown"] {
        let stats_before = service.admission_stats();
        let url = file_symbols_url(Some(bad_pin), Some(OUTLINE_C), Some(5), None, None, "");
        let (status, headers, body) = http_raw(port, "GET", &url).await;
        assert_eq!(status, 409, "{bad_pin}: {}", String::from_utf8_lossy(&body));
        assert_eq!(header_value(&headers, "retry-after"), None);
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], "snapshot_mismatch");
        let stats_after = service.admission_stats();
        assert_eq!(
            stats_after.executions_started_total,
            stats_before.executions_started_total
        );
    }
    assert_eq!(service.registry_status().load_attempts_total, load_before);
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));

    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(c_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(c_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_symbols_deadline_constructor_compatibility_and_no_default() {
    let fx = FileSymbolsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
            Arc::clone(&service),
        ),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let fs_url_a = file_symbols_url(
        Some(&fx.gen_a),
        Some(OUTLINE_C),
        Some(5),
        Some(false),
        Some(false),
        "",
    );
    let (status, normal_payload, _) = parity_get(normal_port, default_a_port, &fs_url_a).await;
    assert_eq!(status, 200, "{normal_payload}");
    assert_file_symbols_shape(&normal_payload);
    assert_eq!(
        normal_payload,
        fx.oracle_outline(&fx.gen_a, OUTLINE_C, Some(5), Some(false), Some(false))
    );
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("local"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");

    let before = service.admission_stats();
    let (status, headers, error, _) = http_json(zero_port, "GET", &search_url).await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(
        after.executions_finished_total,
        before.executions_finished_total + 1
    );
    assert_eq!(
        after.executions_errored_total,
        before.executions_errored_total + 1
    );
    assert_eq!(after.search_cancelled_executions_total, 0);
    assert_eq!(after.search_cancelled_before_start_total, 0);
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, 1);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let (status, zero_file_symbols, _) = parity_get(zero_port, default_a_port, &fs_url_a).await;
    assert_eq!(status, 200, "{zero_file_symbols}");
    assert_eq!(zero_file_symbols, normal_payload);
    for (url, label) in [
        (
            format!(
                "/api/v1/files?path=outline&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "files",
        ),
        (
            format!(
                "/api/v1/symbols?name=helper&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "symbols",
        ),
        (
            format!(
                "/api/v1/tree?path=src&depth=1&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "tree",
        ),
        (
            format!(
                "/api/v1/include?path={}&line=0&target=outline.h&quoted=true&snapshot_id={}",
                query_encode(OUTLINE_C),
                query_encode(&fx.gen_a)
            ),
            "include",
        ),
    ] {
        let (status, payload, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_eq!(status, 200, "{label}: {payload}");
    }
    let (status, recovered_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{recovered_search}");

    for (label, app) in [
        ("old_search_default", retained_file_xref_history_refs_blame_search_router(Arc::clone(&service))),
        (
            "old_search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(&service), Duration::ZERO),
        ),
        ("old_symbols_default", retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service))),
        (
            "old_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(&service), Duration::ZERO),
        ),
        ("old_files_default", retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service))),
        (
            "old_files_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(&service), Duration::ZERO),
        ),
        ("old_tree_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(&service))),
        (
            "old_tree_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(&service), Duration::ZERO),
        ),
        ("old_include_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(&service))),
        (
            "old_include_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(&service), Duration::ZERO),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &fs_url_a).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &search_url,
        )
        .await,
        StatusCode::GATEWAY_TIMEOUT
    );
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &search_url,
        )
        .await,
        StatusCode::GATEWAY_TIMEOUT
    );
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &format!(
                "/api/v1/tree?path=src&depth=1&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
        )
        .await,
        StatusCode::OK
    );

    for url in [
        format!(
            "{FILE_SYMBOLS_ROUTE}?snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
        format!("{FILE_SYMBOLS_ROUTE}?path=src/outline.c&limit=-1"),
        format!("{FILE_SYMBOLS_ROUTE}?path=src/outline.c&limit=abc"),
        format!("{FILE_SYMBOLS_ROUTE}?path=src/outline.c&path=src/shift.c"),
        format!("{FILE_SYMBOLS_ROUTE}?path=src/outline.c&include_variables=maybe"),
        format!("{FILE_SYMBOLS_ROUTE}?path=src/outline.c&origin="),
        format!("{FILE_SYMBOLS_ROUTE}?path=src/outline.c&origin=scip-a"),
    ] {
        let (status, error, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let (status, error, _) = parity_get(
        zero_port,
        default_a_port,
        &file_symbols_url(Some(&fx.gen_a), Some("src/missing.c"), None, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 404, "not_found");
    let before_bad_pin = service.admission_stats();
    let bad_pin_url = file_symbols_url(
        Some("wrong-pin"),
        Some(OUTLINE_C),
        None,
        None,
        None,
        "&origin=scip-a",
    );
    let (status, headers, error, _) = http_json(zero_port, "GET", &bad_pin_url).await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after_bad_pin = service.admission_stats();
    assert_eq!(
        after_bad_pin.executions_started_total,
        before_bad_pin.executions_started_total
    );
    assert_eq!(
        after_bad_pin.queue_entries_total,
        before_bad_pin.queue_entries_total
    );

    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
            Arc::clone(&no_default),
        ),
    )
    .await;
    let load_attempts_before = no_default.registry_status().load_attempts_total;
    let no_pin_url = file_symbols_url(None, Some(OUTLINE_C), Some(5), None, None, "");
    let (status, headers, error, _) = http_json(no_default_port, "GET", &no_pin_url).await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("no default generation"),
        "{error}"
    );
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );
    let (status, _headers, pinned_a, _) = http_json(no_default_port, "GET", &fs_url_a).await;
    assert_eq!(status, 200, "{pinned_a}");
    assert_file_symbols_shape(&pinned_a);
    assert_eq!(pinned_a["snapshot_id"], fx.gen_a);
    assert_eq!(
        pinned_a,
        fx.oracle_outline(&fx.gen_a, OUTLINE_C, Some(5), Some(false), Some(false))
    );
    let (status, _headers, error, _) = http_json(
        no_default_port,
        "GET",
        &file_symbols_url(Some("gen_unknown"), Some(OUTLINE_C), None, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(zero_server).await;
    stop_router(normal_server).await;
    stop_router(no_default_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_symbols_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp()
{
    let fx = FileSymbolsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
            Arc::clone(&service),
        ),
    )
    .await;
    let queued_url = file_symbols_url(None, Some(OUTLINE_C), Some(5), None, None, "");
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP file symbols request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(port, "GET", &queued_url).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (queued_status, _, queued_payload, _) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_file_symbols_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        queued_payload,
        fx.oracle_outline(&fx.gen_a, OUTLINE_C, Some(5), None, None)
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );
    let (status, _, unpinned_b, _) = http_json(port, "GET", &queued_url).await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    assert_eq!(
        unpinned_b,
        fx.oracle_outline(&fx.gen_b, OUTLINE_C, Some(5), None, None)
    );
    assert_ne!(unpinned_b, queued_payload);
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a, queued_payload);

    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("idle SQLite connection"),
        "{error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_no_idle.executions_started_total
    );
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &file_symbols_url(Some(&fx.gen_b), Some(OUTLINE_C), Some(5), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let stats_holder_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, "")
    );
    client.write_all(rst_request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1
                || stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued RST request waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0
                && stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder_rst.executions_started_total,
        "queued RST must never execute blocking outline work"
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &file_symbols_url(Some(&fx.gen_b), Some(OUTLINE_C), Some(5), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
            Arc::clone(&timeout_service),
            Duration::from_secs(5),
        ),
    )
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(
            timeout_port,
            "GET",
            &file_symbols_url(Some(&fx.gen_a), Some(OUTLINE_C), Some(5), None, None, ""),
        ),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert!(timeout_result.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _, timeout_b, _) = http_json(
        timeout_port,
        "GET",
        &file_symbols_url(Some(&fx.gen_b), Some(OUTLINE_C), Some(5), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_symbols_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = FileSymbolsFixture::new();
    let held_url = file_symbols_url(
        Some(&fx.gen_a),
        Some(OUTLINE_C),
        Some(5),
        Some(true),
        Some(true),
        "",
    );
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
        Arc::clone(&service),
    )
    .layer(axum::middleware::from_fn_with_state(
        gate.clone(),
        gate_file_symbols_body_first_frame,
    ));
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        normal_payload,
        fx.oracle_outline(&fx.gen_a, OUTLINE_C, Some(5), Some(true), Some(true))
    );
    let mut held_client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let held_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    held_client
        .write_all(held_request.as_bytes())
        .await
        .unwrap();
    held_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated outline response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _, b_payload, _) = http_json(
        port,
        "GET",
        &file_symbols_url(
            Some(&fx.gen_b),
            Some(OUTLINE_C),
            Some(5),
            Some(true),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_outline(&fx.gen_b, OUTLINE_C, Some(5), Some(true), Some(true))
    );
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    let admission_before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(normal_body.len().to_string().as_str())
    );
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total + 1
    );
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated outline response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_body, normal_body);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated outline body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &file_symbols_url(
            Some(&fx.gen_c),
            Some(OUTLINE_C),
            Some(5),
            Some(true),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(
        c_payload,
        fx.oracle_outline(&fx.gen_c, OUTLINE_C, Some(5), Some(true), Some(true))
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
        Arc::clone(&direct_service),
        Duration::from_secs(5),
    );
    let (direct_port, direct_server) = start_router(direct_app.clone()).await;
    let held_direct = direct_app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&held_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(held_direct.status(), StatusCode::OK);
    assert!(matches!(
        direct_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
    wait_until(
        Duration::from_secs(10),
        || matches!(direct_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after dropping direct unpolled Response",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, direct_c, _) = http_json(
        direct_port,
        "GET",
        &file_symbols_url(
            Some(&fx.gen_c),
            Some(OUTLINE_C),
            Some(5),
            Some(true),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(
        direct_c,
        fx.oracle_outline(&fx.gen_c, OUTLINE_C, Some(5), Some(true), Some(true))
    );
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
        Arc::clone(&rst_service),
    )
    .layer(axum::middleware::from_fn_with_state(
        rst_gate.clone(),
        gate_file_symbols_body_first_frame,
    ));
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(rst_request.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("round2 gated outline response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at outline body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &file_symbols_url(
            Some(&fx.gen_c),
            Some(OUTLINE_C),
            Some(5),
            Some(true),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}
